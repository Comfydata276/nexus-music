use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use nexus_core::nexus::host::Cause;
use nexus_core::nexus::jam::app::Unsent;
use nexus_core::nexus::jam::limits::{HOST_UNHEARD_MAX, SEARCHES_OUT, SLOT_BYTES, SLOT_FRAMES, TO_HOST_MAX};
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


#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OutputKind {
    Other,
    Notice,
    FetchAll,
}

/// One writer consumes a mailbox. Count its in-flight write along with the queue,
/// even while the socket has stopped accepting bytes.
pub(crate) struct Mailbox {
    queue: Mutex<Queue>,
    ready: Notify,
    stop: watch::Sender<Option<Stop>>,
}

struct JamFrame {
    lane: u8,
    what: Option<Unsent>,
    text: Bytes,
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
    word: Option<Bytes>,
    writing_word: bool,
    said_first: bool,
    /// A word has been written to the line: until then no report is read from it (4.2).
    word_written: bool,
    /// A test fixture: host words wait in the slot and are not written while this is set.
    held: bool,
    /// Jam messages, in the order they go (`docs/JAMS.md`): a slot of their own, outside the
    /// budget above and written only when nothing else waits, so that they never cost the line
    /// a place in it.
    jam: VecDeque<JamFrame>,
    jam_bytes: usize,
    writing_jam: usize,
    /// What has been written of them since a frame was last read.
    jam_unheard: usize,
    /// One of them could not be written, and part of it may wait in the socket still.
    jam_stuck: bool,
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

impl Queue {
    fn take_back(&mut self, what: Unsent) -> bool {
        let Some(at) = self.jam.iter().position(|frame| frame.what == Some(what)) else { return false };
        let taken = self.jam.remove(at).map_or(0, |frame| frame.text.len());
        self.jam_bytes = self.jam_bytes.saturating_sub(taken);
        true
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
                if queue.writing.is_none() && !queue.writing_word && queue.writing_jam == 0 {
                    if queue.said_first
                        && !queue.held
                        && let Some(text) = queue.word.take()
                    {
                        queue.writing_word = true;
                        return text;
                    }
                    if let Some((_, text)) = queue.waiting.pop_front() {
                        queue.writing = Some(text.len());
                        return text;
                    }
                    let unheard = queue.jam_unheard;
                    if queue.word.is_none()
                        && !queue.jam_stuck
                        && let Some(frame) = queue.jam.pop_front_if(|frame| unheard + frame.text.len() <= HOST_UNHEARD_MAX)
                    {
                        queue.jam_unheard += frame.text.len();
                        queue.writing_jam = frame.text.len();
                        return frame.text;
                    }
                }
            }
            self.ready.notified().await;
        }
    }

    pub(super) fn sent(&self) {
        let mut queue = self.queue();
        if std::mem::take(&mut queue.writing_word) {
            (queue.word_written, queue.jam_stuck) = (true, false);
        } else if let Some(bytes) = queue.writing.take() {
            queue.jam_stuck = false;
            queue.bytes = queue.bytes.saturating_sub(bytes);
            queue.said_first = true;
            queue.recover_notice();
        } else {
            let bytes = std::mem::take(&mut queue.writing_jam);
            queue.jam_bytes = queue.jam_bytes.saturating_sub(bytes);
        }
        if !queue.waiting.is_empty() || queue.word.is_some() || !queue.jam.is_empty() {
            self.ready.notify_one();
        }
    }

    /// Put a Jam message in the line's slot for them, behind those that go before it. One
    /// list of people takes the place of another. False: the slot is full, and it is dropped;
    /// the host asks again, or the change it carried runs out of time.
    pub(crate) fn jam(&self, lane: u8, what: Option<Unsent>, text: Bytes) -> bool {
        let mut queue = self.queue();
        if queue.stopped {
            return false;
        }
        if what == Some(Unsent::People) {
            queue.take_back(Unsent::People);
        }
        // Answers leave room for the one change, the searches and the list, whose number is
        // bounded where they are made.
        let (frames, bytes) = match what {
            Some(_) => (SLOT_FRAMES, SLOT_BYTES),
            None => (SLOT_FRAMES - SEARCHES_OUT - 2, SLOT_BYTES - 2 * TO_HOST_MAX),
        };
        if queue.jam.len() + usize::from(queue.writing_jam != 0) >= frames || queue.jam_bytes + text.len() > bytes {
            return false;
        }
        queue.jam_bytes += text.len();
        let at = queue.jam.partition_point(|frame| frame.lane <= lane);
        queue.jam.insert(at, JamFrame { lane, what, text });
        self.ready.notify_one();
        true
    }

    /// Take back a Jam message that is still waiting. One being written has gone.
    pub(crate) fn take_back(&self, what: Unsent) -> bool {
        self.queue().take_back(what)
    }

    #[cfg(test)]
    pub(crate) fn waiting_jam(&self) -> usize {
        self.queue().jam.len()
    }

    /// Put a host word in the line's slot, in place of any word not yet written.
    pub(super) fn word(&self, text: Bytes) {
        let mut queue = self.queue();
        if queue.stopped {
            return;
        }
        queue.word = Some(text);
        self.ready.notify_one();
    }

    /// Test fixture: hold the line's host words in the slot, or let them go.
    pub(super) fn hold_words(&self, held: bool) {
        self.queue().held = held;
        self.ready.notify_one();
    }

    /// Whether a word has been written to this line yet.
    pub(super) fn word_written(&self) -> bool {
        self.queue().word_written
    }

    pub(super) fn heard(&self, at: Instant) {
        let mut queue = self.queue();
        queue.heard = Some(at);
        queue.jam_unheard = 0;
        if !queue.jam.is_empty() {
            self.ready.notify_one();
        }
    }

    /// Whether what is being written, and will not go, is a Jam message. No other goes until
    /// one of the line's own has been written whole, and what is left of this one before it:
    /// the WebSocket keeps room for the rest of one, and another that will not go either would
    /// fail the line, however lately it was heard from.
    pub(super) fn jam_is_stuck(&self) -> bool {
        let mut queue = self.queue();
        queue.jam_stuck |= queue.writing_jam != 0;
        queue.writing_jam != 0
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

    /// Take and finish writes until nothing waits.
    async fn written(output: &Mailbox) -> Vec<u8> {
        let mut bytes = Vec::new();
        while let Ok(text) = tokio::time::timeout(std::time::Duration::ZERO, output.next()).await {
            bytes.push(text[0]);
            output.sent();
        }
        bytes
    }

    #[tokio::test(start_paused = true)]
    async fn a_jam_message_goes_when_nothing_else_waits_and_takes_no_room() {
        let output = Mailbox::default();
        let text = |byte: u8, length: usize| Bytes::from(vec![byte; length]);
        // A change on the wire, and the slot full behind it.
        assert!(output.jam(1, Some(Unsent::Change(1)), text(b'c', TO_HOST_MAX)));
        assert_eq!(output.next().await[0], b'c');
        assert!(!output.take_back(Unsent::Change(1)), "it has gone");
        for query in 1..=4 {
            assert!(output.jam(2, Some(Unsent::Search(query)), text(b'0' + query as u8, 64)));
        }
        for _ in 0..500 {
            assert!(output.jam(3, Some(Unsent::People), text(b'p', TO_HOST_MAX)), "one list, however often");
            output.jam(0, None, text(b'a', 4_000));
        }
        let answers = output.queue().jam.iter().filter(|frame| frame.what.is_none()).count();
        assert_eq!(answers, 4);
        assert!(output.queue().jam_bytes <= SLOT_BYTES);
        assert!(output.jam(1, Some(Unsent::Change(2)), text(b'C', 64)), "answers leave room for the change");
        // The line's own budget is whole: sixteen messages, and all its bytes.
        assert!(output.fits(MAX_WAITING_BYTES));
        for _ in 0..MAX_WAITING_MESSAGES {
            assert!(output.push(OutputKind::Other, text(b'.', MAX_WAITING_BYTES / MAX_WAITING_MESSAGES)));
        }
        output.word(text(b'w', 10));
        assert!(output.take_back(Unsent::Search(2)) && !output.take_back(Unsent::Search(2)));
        output.sent();
        let order = written(&output).await;
        // The word waits for the line's first frame, as ever, and then goes before the rest.
        let mut expected = b".w".to_vec();
        expected.extend([b'.'; MAX_WAITING_MESSAGES - 1]);
        expected.extend(vec![b'a'; answers]);
        expected.extend(b"C134p");
        assert_eq!(String::from_utf8(order), String::from_utf8(expected));
        let left = { let queue = output.queue(); (queue.jam_bytes, queue.bytes) };
        assert_eq!(left, (0, 0));

        // Each of the line's own that comes while a Jam message is written goes before the next.
        for query in 1..=3 {
            output.jam(2, Some(Unsent::Search(query)), text(b'0' + query as u8, 8));
        }
        assert_eq!(output.next().await[0], b'1');
        output.push(OutputKind::Other, text(b'.', 8));
        output.word(text(b'w', 8));
        output.sent();
        assert_eq!(written(&output).await, b"w.23");
        // Nor does it pass a word that is held.
        output.hold_words(true);
        output.word(text(b'w', 8));
        output.jam(0, None, text(b'a', 8));
        assert_eq!(written(&output).await, b"");
        output.hold_words(false);
        assert_eq!(written(&output).await, b"wa");
        output.jam(0, None, text(b'a', 8));
        output.stop(Stop::Transport);
        let left = output.queue().jam.len();
        assert!(left == 0 && !output.jam(0, None, text(b'a', 8)));
    }

    /// A line that has gone quiet is sent only so much of a Jam, and all of its own.
    #[tokio::test(start_paused = true)]
    async fn jam_messages_wait_for_a_line_that_is_not_heard() {
        let output = Mailbox::default();
        let text = |byte: u8, length: usize| Bytes::from(vec![byte; length]);
        let fill = || for query in 0..4 {
            assert!(output.jam(2, Some(Unsent::Search(query)), text(b'0' + query as u8, TO_HOST_MAX)));
        };
        fill();
        assert_eq!(written(&output).await, b"0123");
        fill();
        assert_eq!(written(&output).await, b"");
        assert!(output.push(OutputKind::Other, text(b'.', 8)));
        output.word(text(b'w', 8));
        assert_eq!(written(&output).await, b".w");
        output.heard(Instant::now());
        assert_eq!(output.next().await[0], b'0');
        assert!(output.jam_is_stuck(), "it is the Jam's that is being written");
        output.sent();
        assert_eq!(written(&output).await, b"", "nothing more of the Jam's behind one that would not go");
        output.heard(Instant::now());
        assert_eq!(written(&output).await, b"", "though it is heard from");
        output.push(OutputKind::Other, text(b'.', 8));
        assert_eq!(output.next().await[0], b'.');
        assert!(!output.jam_is_stuck());
        output.sent();
        assert_eq!(written(&output).await, b"123", "what was left has gone, and the rest goes on");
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

    /// D2 4.2: the newest word made always takes the place of what waits.
    #[tokio::test]
    async fn a_later_word_always_takes_the_slot() {
        let output = Mailbox::default();
        assert!(output.push(OutputKind::Other, Bytes::from_static(b"ready")));
        output.word(Bytes::from_static(b"word 1"));
        assert_eq!(output.next().await, b"ready".as_slice(), "Ready goes first");
        output.word(Bytes::from_static(b"word 2"));
        output.sent();
        assert!(!output.word_written());
        // The slot is outside the message and byte budget: a full mailbox does not drop it.
        for _ in 0..MAX_WAITING_MESSAGES {
            assert!(output.push(OutputKind::Other, Bytes::from_static(b"other")));
        }
        assert!(!output.fits(1));
        output.word(Bytes::from_static(b"word 3"));
        assert_eq!(output.next().await, b"word 3".as_slice(), "the later word took the place of the earlier");
        assert!(!output.word_written(), "not until the write completes");
        output.sent();
        assert!(output.word_written());
        assert_eq!(output.next().await, b"other".as_slice());
        output.stop(Stop::Transport);
        output.word(Bytes::from_static(b"late"));
        assert!(output.queue().word.is_none(), "a stopped line takes no word");
    }

    /// D2 4.2: the word counter has an end. Past it the account's seat is dropped and its
    /// judged lines are closed, so that the devices rebuild it on new ones.
    #[tokio::test]
    async fn the_word_counter_s_end_closes_the_account_s_judged_lines() {
        use std::sync::Arc;
        use nexus_core::nexus::account::{AccountId, DeviceId, DeviceKind, Name, SessionId};
        use nexus_core::nexus::host::{self, Happened, Kept};
        use nexus_core::nexus::line::{Act, Place, PlaceId, Revisions, Sound};
        use nexus_core::nexus::proto::SPEAKS;
        use super::super::Registry;

        let registry = Arc::new(Registry::new(2));
        let account = AccountId::new(1).unwrap();
        let register = |id: u64, host: bool| registry.register_line(
            account, SessionId::new(id).unwrap(), 0,
            Place {
                place: PlaceId::from_bytes([id as u8; 16]),
                device: DeviceId::new(id).unwrap(),
                name: Name::new("Fixture device").unwrap(),
                kind: DeviceKind::Pc,
                speaks: SPEAKS,
            },
            Revisions { record: 0, queue: 0, recent: 0 },
            host,
        ).unwrap();
        let judged = register(1, true);
        let old_style = register(2, false);
        {
            // The account's record, with its counter one word short of the end.
            let mut state = registry.state();
            let lines = state.accounts.get_mut(&account).unwrap();
            let line = lines.places[&judged.key.device].host.unwrap();
            let opened = Happened::Opened { line, device: judged.key.device, session: judged.key.session };
            lines.judge = Some(host::judge(Kept::with_counter(u64::MAX - 1), opened, 0).0);
        }
        let sound = Sound { seq: 1, act: Act::new(5), sounding: true, age_ms: Some(0), car: false, deliberate: false, holding: false, leaving: false };
        assert!(registry.report(judged.key, sound));
        assert!(matches!(*judged.output.subscribe().borrow(), Some(Stop::Stalled)), "the judged line is closed");
        assert!(!registry.is_current(account, judged.key.device, judged.key.place));
        assert!(registry.is_current(account, old_style.key.device, old_style.key.place), "a line that did not ask is untouched");
        assert_eq!(registry.state().accounts[&account].judge.as_ref().and_then(Kept::seat), None);
    }

    /// The re-check's finding 6: the account's timer makes the lease's word at its instant.
    /// The clock is held; the queued word is read from the line's slot, so a wake one
    /// millisecond late fails.
    #[tokio::test(start_paused = true)]
    async fn the_lease_word_is_queued_at_its_instant() {
        use std::sync::Arc;
        use std::time::Duration;
        use nexus_core::nexus::account::{AccountId, DeviceId, DeviceKind, Name, SessionId};
        use nexus_core::nexus::host::LEASE_MS;
        use nexus_core::nexus::line::{Act, Place, PlaceId, Revisions, Sound, Word};
        use nexus_core::nexus::proto::SPEAKS;
        use super::super::Registry;

        let registry = Arc::new(Registry::new(2));
        registry.keep_time();
        let account = AccountId::new(1).unwrap();
        let line = registry.register_line(
            account, SessionId::new(1).unwrap(), 0,
            Place {
                place: PlaceId::from_bytes([1; 16]),
                device: DeviceId::new(1).unwrap(),
                name: Name::new("Fixture phone").unwrap(),
                kind: DeviceKind::Phone,
                speaks: SPEAKS,
            },
            Revisions { record: 0, queue: 0, recent: 0 },
            true,
        ).unwrap();
        let slot = |output: &Mailbox| -> Word {
            let text = output.queue().word.clone().expect("a word in the slot");
            let ServerFrame::Host(word) = ServerFrame::read(&text).unwrap() else { panic!("a host word") };
            word
        };
        let settle = || async {
            for _ in 0..50 {
                tokio::task::yield_now().await;
            }
        };
        settle().await;
        let sound = Sound { seq: 1, act: Act::new(5), sounding: true, age_ms: Some(0), car: true, deliberate: false, holding: false, leaving: false };
        assert!(registry.report(line.key, sound));
        assert!(slot(&line.output).car);
        tokio::time::advance(Duration::from_millis(LEASE_MS as u64 - 1)).await;
        settle().await;
        assert!(slot(&line.output).car, "fresh until twelve seconds");
        tokio::time::advance(Duration::from_millis(1)).await;
        settle().await;
        assert!(!slot(&line.output).car, "the lapse is queued at the instant");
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
