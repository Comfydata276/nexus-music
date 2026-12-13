//! What waits for one guest. Every guest has its own, so that a slow one holds up nobody: past
//! its bounds it is closed, and comes back by its two-minute way.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use nexus_core::nexus::jam::guest::{Closing, No, ToGuest, Why};
use nexus_core::nexus::jam::limits::GUEST_OUT_MAX;
use tokio::sync::Notify;

/// As many small frames as this, however few their bytes.
const FRAMES: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// Takes the place of any unsent one, where that one stood.
    View,
    /// A picture, which a guest may do without.
    Cover,
    Other,
    /// What one who has not come in is told when there is nothing to put right. It may try
    /// again, on another connection: there are few that have not joined, and they are wanted.
    Last,
}

impl Kind {
    pub fn of(say: &ToGuest) -> Self {
        match say {
            ToGuest::View(_) => Self::View,
            ToGuest::Cover(_) => Self::Cover,
            ToGuest::No(No { why: Why::Unavailable | Why::PlaceGone | Why::Full | Why::Busy, n: None }) => Self::Last,
            _ => Self::Other,
        }
    }
}

/// One frame, as it is written.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Frame {
    pub text: Bytes,
    /// Nothing comes after it.
    pub last: bool,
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
        let place = |waiting: &Waiting, kind| waiting.frames.iter().position(|(other, _)| *other == kind);
        let mut older = matches!(kind, Kind::View | Kind::Cover).then(|| place(&waiting, kind)).flatten();
        let fits = |waiting: &Waiting, older: Option<usize>| {
            let freed = older.map_or(0, |at| waiting.frames[at].1.len());
            waiting.bytes - freed + text.len() <= GUEST_OUT_MAX && (older.is_some() || waiting.frames.len() < FRAMES)
        };
        if !fits(&waiting, older) {
            // The picture is the first thing to go: the one that has no room, or the one that
            // is in the way.
            if kind == Kind::Cover {
                return true;
            }
            if let Some(at) = place(&waiting, Kind::Cover) && let Some((_, cover)) = waiting.frames.remove(at) {
                waiting.bytes -= cover.len();
                older = older.map(|older| older - usize::from(at < older));
            }
            if !fits(&waiting, older) {
                return false;
            }
        }
        let freed = older.map_or(0, |at| waiting.frames[at].1.len());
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
    pub async fn next(&self) -> Result<Frame, Closing> {
        loop {
            {
                let mut waiting = self.waiting();
                waiting.bytes -= std::mem::take(&mut waiting.writing);
                if let Some(why) = waiting.over {
                    return Err(why);
                }
                if let Some((kind, text)) = waiting.frames.pop_front() {
                    waiting.writing = text.len();
                    return Ok(Frame { text, last: kind == Kind::Last });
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
            assert_eq!(outbox.next().await.unwrap().text[0], byte);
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

        // The answers to its own signs of life are such frames, and the newest does not take the
        // place of the one before: one that asks and never reads comes to the end of them.
        let (asks, beat) = (Outbox::default(), ToGuest::Beat(Default::default()));
        let taken = (0..).take_while(|_| asks.push(Kind::of(&beat), encode(&beat).unwrap())).count();
        assert_eq!(taken, FRAMES);
    }

    /// A slow guest loses the picture before its place.
    #[tokio::test]
    async fn the_picture_goes_before_the_guest_does() {
        let outbox = Outbox::default();
        assert!(outbox.push(Kind::Other, text(1, 4)));
        assert!(outbox.push(Kind::Cover, text(2, 16 * 1024)));
        assert!(outbox.push(Kind::View, text(3, 1024)));
        // It stays for as long as there is room for it.
        assert!(outbox.push(Kind::Other, text(4, GUEST_OUT_MAX - 17 * 1024 - 4)));
        assert!(outbox.push(Kind::View, text(5, 2 * 1024)), "in place of the one before, which came after the picture");
        assert!(outbox.push(Kind::Cover, text(6, 16 * 1024)), "no room for it, and nothing lost by that");
        assert!(outbox.push(Kind::Other, text(7, 15 * 1024)));
        assert!(!outbox.push(Kind::Other, text(8, 1)));
        for byte in [1, 5, 4, 7] {
            assert_eq!(outbox.next().await.unwrap().text[0], byte);
        }
        // By their number too.
        let small = Outbox::default();
        assert!(small.push(Kind::Cover, text(2, 1)));
        for _ in 0..FRAMES {
            assert!(small.push(Kind::Other, text(1, 1)));
        }
        assert!(!small.push(Kind::View, text(3, 1)));
    }

    #[tokio::test]
    async fn one_who_cannot_come_in_is_told_once() {
        let outbox = Outbox::default();
        let no = |why, n| ToGuest::No(No { why, n });
        for (say, last) in [(no(Why::Name, None), false), (no(Why::Busy, Some(1)), false), (no(Why::Unavailable, None), true), (no(Why::PlaceGone, None), true), (no(Why::Full, None), true), (no(Why::Busy, None), true)] {
            assert!(outbox.push(Kind::of(&say), encode(&say).unwrap()));
            assert_eq!(outbox.next().await.unwrap(), Frame { text: encode(&say).unwrap(), last }, "{say:?}");
        }
    }
}
