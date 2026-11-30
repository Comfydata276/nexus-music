use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use nexus_core::nexus::host::Cause;
use nexus_core::nexus::line::{End, MAX_WAITING_BYTES, MAX_WAITING_MESSAGES, ServerFrame};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use super::encode;

/// Why a line stops. Every cause but `PeerClosed` and `Ended` closes the socket without a
/// word, as the one cause they replace (`Silent`) did; the judge tells them apart (D2, 4.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// 75 seconds without a frame.
    Silence,
    /// A read or a write failed, or a write did not finish in time.
    Transport,
    /// A newer line of the same device took its place.
    Replaced,
    /// A frame the server could not read.
    Unreadable,
    /// Too many messages.
    TooMany,
    /// Its waiting frames could not be written: a full mailbox.
    Stalled,
    /// The session check refused it for a reason other than an ended session.
    Refused,
    PeerClosed,
    Ended(End),
}

impl Stop {
    pub(super) fn cause(self) -> Cause {
        match self {
            Self::Silence => Cause::Silence,
            Self::Transport => Cause::Transport,
            Self::Replaced => Cause::Replaced,
            Self::Unreadable => Cause::Unreadable,
            Self::TooMany => Cause::TooMany,
            Self::Stalled => Cause::Unwritable,
            Self::Refused | Self::Ended(_) => Cause::Ended,
            Self::PeerClosed => Cause::DeviceClosed,
        }
    }
}

/// How many written words a line remembers the sending time of (D2, 4.3).
pub(super) const REMEMBERED_WORDS: usize = 4;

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
    /// The one slot for a host word (D2, 4.2): a word made later takes the place of one made
    /// earlier and not yet written. It is outside the message and byte budget, so it is never
    /// dropped for room. It is written only after the line's first frame, Ready.
    word: Option<(u64, Bytes)>,
    writing_word: Option<u64>,
    said_first: bool,
    /// When the last few words were written, by serial.
    written: VecDeque<(u64, Instant)>,
    /// When a frame was last read on the line.
    heard: Option<Instant>,
}

impl Default for Mailbox {
    fn default() -> Self {
        Self { queue: Mutex::default(), ready: Notify::new(), stop: watch::channel(None).0 }
    }
}

impl Queue {
    fn fits(&self, bytes: usize) -> bool {
        !self.stopped && self.waiting.len() + usize::from(self.writing.is_some()) < MAX_WAITING_MESSAGES
            && MAX_WAITING_BYTES.checked_sub(self.bytes).is_some_and(|space| bytes <= space)
    }

    fn push(&mut self, kind: OutputKind, text: Bytes) {
        self.bytes += text.len();
        self.waiting.push_back((kind, text));
    }

    fn recover_notice(&mut self) {
        if self.fetch_pending
            && let Some(fetch) = encode(ServerFrame::FetchAll {})
            && self.fits(fetch.len())
        {
            self.push(OutputKind::FetchAll, fetch);
            self.fetch_pending = false;
        }
    }
}

impl Mailbox {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn fits(&self, bytes: usize) -> bool {
        self.queue().fits(bytes)
    }

    pub(super) fn push(&self, kind: OutputKind, text: Bytes) -> bool {
        let mut queue = self.queue();
        if !queue.fits(text.len()) {
            return false;
        }
        queue.push(kind, text);
        self.ready.notify_one();
        true
    }

    pub(super) fn notice(&self, text: Bytes) {
        let mut queue = self.queue();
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
            queue.bytes = queue.bytes.saturating_sub(removed);
            queue.fetch_pending = true;
            queue.recover_notice();
        }
        self.ready.notify_one();
    }

    pub(super) async fn next(&self) -> Bytes {
        loop {
            {
                let mut queue = self.queue();
                if queue.writing.is_none() && queue.writing_word.is_none() {
                    if queue.said_first
                        && let Some((n, text)) = queue.word.take()
                    {
                        queue.writing_word = Some(n);
                        return text;
                    }
                    if let Some((_, text)) = queue.waiting.pop_front() {
                        queue.writing = Some(text.len());
                        return text;
                    }
                }
            }
            self.ready.notified().await;
        }
    }

    pub(super) fn sent(&self) {
        let mut queue = self.queue();
        if let Some(n) = queue.writing_word.take() {
            if queue.written.len() == REMEMBERED_WORDS {
                queue.written.pop_front();
            }
            queue.written.push_back((n, Instant::now()));
            if !queue.waiting.is_empty() {
                self.ready.notify_one();
            }
        } else if let Some(bytes) = queue.writing.take() {
            queue.bytes = queue.bytes.saturating_sub(bytes);
            queue.said_first = true;
            queue.recover_notice();
            if !queue.waiting.is_empty() || queue.word.is_some() {
                self.ready.notify_one();
            }
        }
    }

    /// Put a host word in the line's slot, in place of any word not yet written.
    pub(super) fn word(&self, n: u64, text: Bytes) {
        let mut queue = self.queue();
        if queue.stopped {
            return;
        }
        queue.word = Some((n, text));
        self.ready.notify_one();
    }

    /// When the word with this serial was written, if it is one of the last few.
    pub(super) fn written(&self, n: u64) -> Option<Instant> {
        self.queue().written.iter().find(|(serial, _)| *serial == n).map(|(_, at)| *at)
    }

    pub(super) fn heard(&self, at: Instant) {
        self.queue().heard = Some(at);
    }

    pub(super) fn last_heard(&self) -> Option<Instant> {
        self.queue().heard
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<Option<Stop>> {
        self.stop.subscribe()
    }

    pub(super) fn is_discarded(&self) -> bool {
        self.queue().stopped
    }

    pub(super) fn discard(&self) {
        let mut queue = self.queue();
        let heard = queue.heard;
        *queue = Queue { stopped: true, heard, ..Queue::default() };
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
        output.stop(Stop::Transport);
        assert!(output.queue.lock().unwrap().waiting.is_empty());
        assert!(!output.fits(1));
    }

    #[tokio::test]
    async fn a_roster_push_with_zero_slack_can_lose_one_byte_and_retires_that_line() {
        use std::sync::Arc;
        use nexus_core::nexus::account::{AccountId, DeviceId, DeviceKind, Name, SessionId};
        use nexus_core::nexus::line::{Place, PlaceId, PlaceList, Places, Revisions};
        use nexus_core::nexus::proto::SPEAKS;
        use super::super::Registry;

        let registry = Arc::new(Registry::new(2));
        let account = AccountId::new(1).unwrap();
        let register = |id| registry.register(
            account, SessionId::new(id).unwrap(), 0,
            Place {
                place: PlaceId::from_bytes([id as u8; 16]),
                device: DeviceId::new(id).unwrap(),
                name: Name::new("Fixture device").unwrap(),
                kind: DeviceKind::Pc,
                speaks: SPEAKS,
            },
            Revisions { record: 0, queue: 0, recent: 0 },
        ).unwrap();
        let stalled = register(1);
        let survivor = register(2);
        for output in [&stalled.output, &stalled.output, &survivor.output] {
            output.next().await;
            output.sent();
        }
        let roster = encode(ServerFrame::Places(Places {
            places: PlaceList::new(vec![stalled.place.clone(), survivor.place.clone()]).unwrap(),
        })).unwrap();
        let heartbeat = encode(ServerFrame::Heartbeat {}).unwrap();
        let fetch_all = encode(ServerFrame::FetchAll {}).unwrap();
        // C12 currently encodes both as 16 bytes. Stage the audit's one-byte
        // growth at the mailbox boundary using a shorter in-flight write.
        assert_eq!(heartbeat.len(), fetch_all.len());
        let short = heartbeat.slice(..heartbeat.len() - 1);
        let ballast = MAX_WAITING_BYTES - roster.len() - short.len();
        assert!(stalled.output.push(OutputKind::Other, short));
        assert!(stalled.output.push(OutputKind::Other, Bytes::from(vec![b'a'; ballast])));
        stalled.output.next().await;
        stalled.output.queue().fetch_pending = true;

        let mut state = registry.state();
        let lines = state.accounts.get_mut(&account).unwrap();
        assert!(lines.keep_places(None, |output| output.fits(roster.len())));
        // A socket finishes its write while the registry still has its lock.
        stalled.output.sent();
        assert!(!lines.enqueue_roster(None, roster));
        assert!(lines.current(stalled.key).is_none());
        assert!(matches!(*stalled.output.subscribe().borrow(), Some(Stop::Stalled)));

        lines.publish_places(None);
        assert!(lines.current(survivor.key).is_some());
        drop(state);
        // The corrected roster follows the one accepted before the eviction.
        survivor.output.next().await;
        survivor.output.sent();
        let text = survivor.output.next().await;
        let ServerFrame::Places(places) = ServerFrame::read(&text).unwrap() else { panic!("corrected roster") };
        assert_eq!(places.places.as_slice().len(), 1);
        assert!(places.places.find(survivor.key.place).is_some());
    }

    /// D2 4.12's `a_later_word_always_takes_the_slot`.
    #[tokio::test]
    async fn a_later_word_always_takes_the_slot() {
        let output = Mailbox::default();
        assert!(output.push(OutputKind::Other, Bytes::from_static(b"ready")));
        output.word(1, Bytes::from_static(b"word 1"));
        assert_eq!(output.next().await, b"ready".as_slice(), "Ready goes first");
        output.word(2, Bytes::from_static(b"word 2"));
        output.sent();
        // The slot is outside the message and byte budget: a full mailbox does not drop it.
        for _ in 0..MAX_WAITING_MESSAGES {
            assert!(output.push(OutputKind::Other, Bytes::from_static(b"other")));
        }
        assert!(!output.fits(1));
        output.word(3, Bytes::from_static(b"word 3"));
        assert_eq!(output.next().await, b"word 3".as_slice(), "the later word took the place of the earlier");
        assert_eq!(output.written(3), None, "not yet written");
        output.sent();
        assert!(output.written(3).is_some());
        assert_eq!(output.written(2), None, "a word that was replaced was never written");
        for n in 4..=7 {
            output.word(n, Bytes::from_static(b"word"));
            assert_eq!(output.next().await, b"word".as_slice());
            output.sent();
        }
        assert_eq!(output.written(3), None, "the last four are remembered");
        assert!((4..=7).all(|n| output.written(n).is_some()));
        assert_eq!(output.next().await, b"other".as_slice());
        output.stop(Stop::Transport);
        output.word(8, Bytes::from_static(b"late"));
        assert!(output.queue().word.is_none(), "a stopped line takes no word");
    }

    #[tokio::test]
    async fn one_deferred_fetch_uses_the_first_free_message_slot() {
        let output = Mailbox::default();
        for _ in 0..MAX_WAITING_MESSAGES {
            assert!(output.push(OutputKind::Other, encode(ServerFrame::Heartbeat {}).unwrap()));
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
