//! What waits for one guest. Every guest has its own, so that a slow one holds up nobody: past
//! its bounds it is closed, and comes back by its two-minute way.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use nexus_core::nexus::jam::guest::{Closing, ToGuest};
use nexus_core::nexus::jam::limits::GUEST_OUT_MAX;
use tokio::sync::Notify;

/// As many small frames as this, however few their bytes.
const FRAMES: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// Takes the place of any unsent one, where that one stood.
    View,
    Cover,
    Other,
}

impl Kind {
    pub fn of(say: &ToGuest) -> Self {
        match say {
            ToGuest::View(_) => Self::View,
            ToGuest::Cover(_) => Self::Cover,
            _ => Self::Other,
        }
    }
}

#[derive(Default)]
pub(super) struct Outbox {
    waiting: Mutex<Waiting>,
    ready: Notify,
}

#[derive(Default)]
struct Waiting {
    frames: VecDeque<(Kind, Bytes)>,
    /// The bytes of them, with those of the one being written.
    bytes: usize,
    writing: usize,
    over: Option<Closing>,
}

impl Outbox {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// False: there is no room, and it is to be closed. One closed already takes nothing.
    pub fn push(&self, kind: Kind, text: Bytes) -> bool {
        let mut waiting = self.waiting();
        if waiting.over.is_some() {
            return true;
        }
        let older = (kind != Kind::Other).then(|| waiting.frames.iter().position(|(other, _)| *other == kind)).flatten();
        let freed = older.map_or(0, |at| waiting.frames[at].1.len());
        if waiting.bytes - freed + text.len() > GUEST_OUT_MAX || older.is_none() && waiting.frames.len() >= FRAMES {
            return false;
        }
        waiting.bytes = waiting.bytes - freed + text.len();
        match older {
            Some(at) => waiting.frames[at].1 = text,
            None => waiting.frames.push_back((kind, text)),
        }
        self.ready.notify_one();
        true
    }

    /// Nothing more is said but why.
    pub fn close(&self, why: Closing) {
        let mut waiting = self.waiting();
        waiting.frames.clear();
        waiting.bytes = waiting.writing;
        waiting.over.get_or_insert(why);
        self.ready.notify_one();
    }

    pub fn closed(&self) -> Option<Closing> {
        self.waiting().over
    }

    /// The next frame, or why there is no other. The one before has been written.
    pub async fn next(&self) -> Result<Bytes, Closing> {
        loop {
            {
                let mut waiting = self.waiting();
                waiting.bytes -= std::mem::take(&mut waiting.writing);
                if let Some(why) = waiting.over {
                    return Err(why);
                }
                if let Some((_, text)) = waiting.frames.pop_front() {
                    waiting.writing = text.len();
                    return Ok(text);
                }
            }
            self.ready.notified().await;
        }
    }
}

pub(super) fn encode(say: &ToGuest) -> Option<Bytes> {
    say.encode().ok().map(|body| Bytes::copy_from_slice(body.bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(byte: u8, length: usize) -> Bytes {
        Bytes::from(vec![byte; length])
    }

    #[tokio::test]
    async fn the_newest_view_takes_the_place_of_one_unsent() {
        let outbox = Outbox::default();
        for (kind, byte) in [(Kind::View, 1), (Kind::Other, 2), (Kind::Cover, 3), (Kind::View, 4), (Kind::Other, 5)] {
            assert!(outbox.push(kind, text(byte, 4)));
        }
        for byte in [4, 2, 3, 5] {
            assert_eq!(outbox.next().await.unwrap()[0], byte);
        }
        outbox.push(Kind::Other, text(6, 4));
        outbox.close(Closing::Removed);
        outbox.close(Closing::Silent);
        assert!(outbox.push(Kind::Other, text(7, 4)), "and takes nothing more");
        assert_eq!(outbox.next().await, Err(Closing::Removed));
    }

    #[tokio::test]
    async fn the_frame_being_written_is_counted() {
        let outbox = Outbox::default();
        assert!(outbox.push(Kind::Other, text(1, GUEST_OUT_MAX / 2)));
        assert!(outbox.push(Kind::View, text(2, GUEST_OUT_MAX / 2)));
        assert!(!outbox.push(Kind::Other, text(3, 1)));
        assert!(outbox.push(Kind::View, text(2, GUEST_OUT_MAX / 2)), "in the place of its older self");
        outbox.next().await.unwrap();
        assert!(!outbox.push(Kind::Other, text(3, 1)));
        outbox.next().await.unwrap();
        assert!(outbox.push(Kind::Other, text(3, GUEST_OUT_MAX / 2)));

        let small = Outbox::default();
        for _ in 0..FRAMES {
            assert!(small.push(Kind::Other, text(1, 1)));
        }
        assert!(!small.push(Kind::Other, text(1, 1)));
    }
}
