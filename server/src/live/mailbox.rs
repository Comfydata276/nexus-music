use std::collections::VecDeque;
use std::sync::Mutex;

use axum::body::Bytes;
use nexus_core::nexus::line::{End, MAX_WAITING_BYTES, MAX_WAITING_MESSAGES, ServerFrame};
use tokio::sync::{Notify, watch};

use super::fixed;

#[derive(Clone, Copy)]
pub(super) enum Stop {
    Silent,
    PeerClosed,
    Ended(End),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OutputKind {
    Other,
    Notice,
    FetchAll,
}

/// One writer consumes a mailbox. Count its in-flight write along with the queue,
/// even while the socket has stopped accepting bytes.
pub(super) struct Mailbox {
    queue: Mutex<Queue>,
    ready: Notify,
    stop: watch::Sender<Option<Stop>>,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<(OutputKind, Bytes)>,
    writing: Option<usize>,
    bytes: usize,
    fetch_pending: bool,
    stopped: bool,
}

impl Default for Mailbox {
    fn default() -> Self {
        Self { queue: Mutex::default(), ready: Notify::new(), stop: watch::channel(None).0 }
    }
}

impl Queue {
    fn fits(&self, bytes: usize) -> bool {
        !self.stopped && self.waiting.len() + usize::from(self.writing.is_some()) < MAX_WAITING_MESSAGES
            && bytes <= MAX_WAITING_BYTES - self.bytes
    }

    fn push(&mut self, kind: OutputKind, text: Bytes) {
        self.bytes += text.len();
        self.waiting.push_back((kind, text));
    }

    fn recover_notice(&mut self) {
        if self.fetch_pending {
            let fetch = fixed(ServerFrame::FetchAll {});
            if self.fits(fetch.len()) {
                self.push(OutputKind::FetchAll, fetch);
                self.fetch_pending = false;
            }
        }
    }
}

impl Mailbox {
    pub(super) fn fits(&self, bytes: usize) -> bool {
        self.queue.lock().unwrap().fits(bytes)
    }

    pub(super) fn push(&self, kind: OutputKind, text: Bytes) -> bool {
        let mut queue = self.queue.lock().unwrap();
        if !queue.fits(text.len()) {
            return false;
        }
        queue.push(kind, text);
        self.ready.notify_one();
        true
    }

    pub(super) fn notice(&self, text: Bytes) {
        let mut queue = self.queue.lock().unwrap();
        if queue.stopped || queue.fetch_pending || queue.waiting.iter().any(|(kind, _)| *kind == OutputKind::FetchAll) {
            return;
        }
        if queue.fits(text.len()) {
            queue.push(OutputKind::Notice, text);
        } else {
            // One fetch covers all the queued notices. Keep a single bit until the
            // marker fits, reserving the next space which the socket frees.
            let mut removed = 0;
            queue.waiting.retain(|(kind, bytes)| {
                if *kind == OutputKind::Notice {
                    removed += bytes.len();
                    false
                } else {
                    true
                }
            });
            queue.bytes -= removed;
            queue.fetch_pending = true;
            queue.recover_notice();
        }
        self.ready.notify_one();
    }

    pub(super) async fn next(&self) -> Bytes {
        loop {
            {
                let mut queue = self.queue.lock().unwrap();
                if let Some((_, text)) = queue.waiting.pop_front() {
                    debug_assert!(queue.writing.is_none());
                    queue.writing = Some(text.len());
                    return text;
                }
            }
            self.ready.notified().await;
        }
    }

    pub(super) fn sent(&self) {
        let mut queue = self.queue.lock().unwrap();
        if let Some(bytes) = queue.writing.take() {
            queue.bytes -= bytes;
            queue.recover_notice();
        }
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<Option<Stop>> {
        self.stop.subscribe()
    }

    pub(super) fn discard(&self) {
        *self.queue.lock().unwrap() = Queue { stopped: true, ..Queue::default() };
    }

    pub(super) fn ended(&self, reason: Stop) {
        self.stop.send_replace(Some(reason));
    }

    pub(super) fn stop(&self, reason: Stop) {
        self.discard();
        self.ended(reason);
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_in_flight_write_still_uses_the_byte_budget() {
        let output = Mailbox::default();
        let frame = Bytes::from(vec![b'a'; MAX_WAITING_BYTES / 2]);
        assert!(output.push(OutputKind::Other, frame.clone()));
        assert!(output.push(OutputKind::Other, frame.clone()));
        assert!(!output.push(OutputKind::Other, Bytes::from_static(b"a")));
        let _writing = output.next().await;
        assert!(!output.push(OutputKind::Other, Bytes::from_static(b"a")));
        output.sent();
        assert!(output.push(OutputKind::Other, frame));
        output.stop(Stop::Silent);
        assert!(output.queue.lock().unwrap().waiting.is_empty());
        assert!(!output.fits(1));
    }

    #[tokio::test]
    async fn one_deferred_fetch_uses_the_first_free_message_slot() {
        let output = Mailbox::default();
        for _ in 0..MAX_WAITING_MESSAGES {
            assert!(output.push(OutputKind::Other, fixed(ServerFrame::Heartbeat {})));
        }
        let _writing = output.next().await;
        for _ in 0..4 {
            output.notice(Bytes::from_static(b"dropped"));
        }
        assert!(!output.fits(1));
        output.sent();
        assert!(!output.fits(1));
        for _ in 1..MAX_WAITING_MESSAGES {
            assert_eq!(output.next().await, b"{\"heartbeat\":{}}".as_slice());
            output.sent();
        }
        assert_eq!(output.next().await, b"{\"fetch_all\":{}}".as_slice());
        output.sent();
        assert!(output.queue.lock().unwrap().waiting.is_empty());
    }
}
