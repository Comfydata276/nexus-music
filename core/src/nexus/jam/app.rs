//! The app line's Jam envelope: what a hosting app says ([`FromHost`]) and is told
//! ([`ToHost`]). The line carries each as one bounded object it does not read
//! ([`crate::nexus::line::Envelope`]), so that nothing wrong inside one costs a line its place.

use super::form::{Says, Upto, exact, sure, whole};
use super::ids::{DraftId, Handle, Link, Pixels, Proof, RunId, SongId};
use super::text::Track;
use super::limits::*;
use super::text::{Label, Query, Shown};
use crate::nexus::wire::{self, BadMessage, Fields, Message, Value, WireBody};
use serde::Serialize;
use serde_json::value::RawValue;
use std::collections::HashSet;

/// The envelope's own version.
pub const VERSION: u64 = 1;

words!(
    /// What the host's player is doing, as far as a guest may know.
    Playing {
        /// A silent start: requests wait for the first song.
        Waiting => "waiting",
        /// The music is being replaced.
        Changing => "changing",
        Playing => "playing",
        /// A station, whose songs are not shown and which has no end to queue behind.
        Radio => "radio",
    }
);

words!(
    /// Where an edit lands: the silent waiting list, or the queue.
    Mode { Waiting => "waiting", Playing => "playing" }
);

object!(
    /// The song playing, as measured at the player.
    Now {
        song: SongId,
        title: Shown,
        artist: Shown,
        duration_ms: u64,
        position_ms: u64,
        /// How old the measure was when this was written.
        age_ms: u64,
        sounding: bool,
        by: Option<u64>,
    }
    check(now) { whole(&[now.duration_ms, now.position_ms, now.age_ms]) }
);

object!(
    /// One request waiting to play.
    Pick { pick: SongId, by: u64, title: Shown, artist: Shown }
);

words!(
    /// What the player does at the end of its queue, or of a song.
    Repeat { Off => "off", All => "all", One => "one" }
);

object!(
    /// One entry of the queue ahead, by its handle: a number of the host's own for that place in
    /// the queue, which moves with it, and never a library's. A guest's request is its pick.
    /// `by` is the guest whose request it is while it waits.
    Entry { entry: SongId, title: Shown, artist: Shown, by: Option<u64> }
);

/// The whole of what the host publishes. `queue` is the first stretch of what plays after `now`,
/// in order, and `more` how many follow it; `picks` are the requests waiting, wherever they are,
/// by which the server counts them. `steer`: the host lets the guests steer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostView {
    pub revision: u64,
    pub clock: u64,
    pub library: u64,
    pub search: bool,
    pub state: Playing,
    pub now: Option<Now>,
    pub picks: Upto<Pick, PICKS>,
    pub queue: Upto<Entry, QUEUE_SHOWN>,
    pub more: u64,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub steer: bool,
}

impl Value for HostView {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        if raw.get().len() > HOST_VIEW_MAX {
            return Err(BadMessage::TooLarge);
        }
        let fields = exact(raw, 12)?;
        let view = Self {
            revision: fields.get("revision")?,
            clock: fields.get("clock")?,
            library: fields.get("library")?,
            search: fields.get("search")?,
            state: fields.get("state")?,
            now: fields.get("now")?,
            picks: fields.get("picks")?,
            queue: fields.get("queue")?,
            more: fields.get("more")?,
            shuffle: fields.get("shuffle")?,
            repeat: fields.get("repeat")?,
            steer: fields.get("steer")?,
        };
        view.check()?;
        Ok(view)
    }

    fn check(&self) -> Result<(), BadMessage> {
        whole(&[self.revision, self.clock, self.library, self.more])?;
        self.now.as_ref().map_or(Ok(()), Value::check)?;
        self.picks.check()?;
        self.queue.check()?;
        let once = |others: &mut dyn Iterator<Item = SongId>| {
            let mut songs = HashSet::new();
            self.now.iter().map(|now| now.song).chain(others).all(|song| songs.insert(song))
        };
        let picks = once(&mut self.picks.iter().map(|pick| pick.pick));
        let queue = once(&mut self.queue.iter().map(|entry| entry.entry));
        let by = self.queue.iter().filter_map(|entry| entry.by).all(|by| by != 0);
        sure(self.revision != 0 && picks && queue && by && self.now.is_some() == (self.state == Playing::Playing))
    }
}

impl Message for HostView {
    const MAX_BYTES: usize = HOST_VIEW_MAX;
}

impl HostView {
    /// The same state within its size, its longest titles cut if they must be. Nothing but
    /// what is shown is ever shortened.
    pub fn fitted(mut self) -> Self {
        fit(HOST_VIEW_MAX, &mut self, |view, bytes| {
            for pick in view.picks.each() {
                pick.title.cut(bytes);
                pick.artist.cut(bytes);
            }
            for entry in view.queue.each() {
                entry.title.cut(bytes);
                entry.artist.cut(bytes);
            }
            if let Some(now) = &mut view.now {
                now.title.cut(bytes);
                now.artist.cut(bytes);
            }
        });
        self
    }
}

/// Shorten what is shown, a third at a time, until the whole fits in `max`.
pub(super) fn fit<T: Serialize>(max: usize, it: &mut T, mut cut: impl FnMut(&mut T, usize)) {
    let mut bytes = SHOWN_BYTES;
    while bytes > 8 && serde_json::to_vec(&*it).is_ok_and(|text| text.len() > max) {
        bytes = bytes * 2 / 3;
        cut(it, bytes);
    }
}

object!(Ask { ask: u64 } check(it) { whole(&[it.ask]) });
object!(
    /// `record` is the number of the words about a history that the host was shown
    /// ([`super::history::NOTICE`]), and that one is to be kept. Null: none is, whatever the host
    /// chooses later.
    Start { ask: u64, draft: DraftId, view: HostView, record: Option<u64> }
    check(it) { whole(&[it.ask, it.record.unwrap_or(1)])?; sure(it.record != Some(0)) }
);
object!(Attach { ask: u64, run: RunId, proof: Proof, view: HostView } check(it) { whole(&[it.ask]) });
object!(Publish { run: RunId, grant: u64, view: HostView });
object!(Pulse { run: RunId, grant: u64, revision: u64, clock: u64 } check(it) { whole(&[it.revision, it.clock]) });
object!(Cover { run: RunId, song: SongId, pixels: Pixels });
/// `pick`: the request added or taken back. A guest's steering has none.
object!(Applied { run: RunId, op: u64, pick: Option<SongId>, view: HostView });
object!(Refused { run: RunId, op: u64, why: WhyNot, view: Option<HostView> });
object!(
    /// One song a search found.
    Song { handle: Handle, title: Shown, artist: Shown }
);
object!(
    /// `found` is null when the library could not be searched.
    Matches { run: RunId, query: u64, library: u64, found: Option<Upto<Song, FOUND_MAX>> }
    check(it) {
        let mut handles = HashSet::new();
        sure(it.library <= WHOLE_MAX && it.found.iter().flat_map(|found| found.iter()).all(|song| handles.insert(song.handle)))
    }
);
words!(
    /// What only the host knows of a song in a Jam that is recorded.
    Noted {
        /// The library's number for a song a guest added.
        Number => "number",
        /// The host moved a request in the list.
        Moved => "moved",
        /// The host took a request off it.
        HostRemoved => "host_removed",
        /// It sounded.
        Played => "played",
        /// It was left long before its end, or never sounded; or a guest skipped it.
        Skipped => "skipped",
        /// A guest took it out of the queue, whoever's it was.
        Removed => "removed",
        /// A guest played it from the queue.
        Jumped => "jumped",
        /// A guest went back to it.
        WentBack => "went_back",
        /// A guest cleared the queue ahead: `before` is how many songs went.
        Cleared => "cleared",
        Paused => "paused",
        Resumed => "resumed",
        /// A guest moved through it, once however often or far.
        Seeked => "seeked",
        /// `after`: 1 on, 0 off.
        Shuffle => "shuffle",
        /// `after`: 0 off, 1 all, 2 one.
        Repeat => "repeat",
    }
);

impl Default for Repeat {
    fn default() -> Self {
        Self::Off
    }
}

impl Repeat {
    /// As a history keeps it.
    pub fn number(self) -> u64 {
        match self {
            Self::Off => 0,
            Self::All => 1,
            Self::One => 2,
        }
    }
}
object!(
    /// `by` is the guest who asked for it, if one did; `actor` the guest who did this, if one did,
    /// and otherwise the host, or for what plays and is skipped the player. `pick` is the song it
    /// was done to, or that played when it was done. A move has its places, in the list of
    /// requests from 1 for the host's and in the queue for a guest's; a clear has how many went
    /// before; a shuffle or a repeat what it was set to after.
    Note {
        what: Noted,
        pick: SongId,
        song: Option<Track>,
        title: Shown,
        artist: Shown,
        by: Option<u64>,
        actor: Option<u64>,
        before: Option<u64>,
        after: Option<u64>,
    }
    check(it) {
        whole(&[it.by.unwrap_or(1), it.actor.unwrap_or(1), it.before.unwrap_or(1), it.after.unwrap_or(1)])?;
        let (before, after) = (it.before.is_some(), it.after.is_some());
        let places = match it.what {
            Noted::Moved => before && after,
            Noted::Cleared => before && !after,
            Noted::Shuffle => !before && it.after.is_some_and(|after| after <= 1),
            Noted::Repeat => !before && it.after.is_some_and(|after| after <= 2),
            _ => !before && !after,
        };
        // Only a guest steers; what the host does by itself it says without one.
        let steered = matches!(it.what, Noted::Removed | Noted::Jumped | Noted::WentBack | Noted::Cleared | Noted::Paused | Noted::Resumed | Noted::Seeked | Noted::Shuffle | Noted::Repeat);
        sure(it.by != Some(0) && it.actor != Some(0) && places && (!steered || it.actor.is_some()))
    }
);
object!(
    /// Several at once, as they happened. `n` is the number of the first: one that is missing
    /// shows.
    Record { run: RunId, n: u64, notes: Upto<Note, NOTES_IN_ONE> }
    check(it) { whole(&[it.n])?; sure(it.n != 0 && !it.notes.is_empty()) }
);
object!(Remove { ask: u64, run: RunId, participant: u64 } check(it) { whole(&[it.ask]) });
object!(Replace { ask: u64, run: RunId, generation: u64 } check(it) { whole(&[it.ask]) });
object!(
    /// With the last there is for the history, if one is kept: there will be no other message.
    /// `last` is the number of the newest note there has been, 0 with none: by it the server
    /// knows whether it has them all. Null: the host has no history of this Jam, or lost it.
    EndRun { ask: u64, run: RunId, record: Option<Record>, last: Option<u64> }
    check(it) { whole(&[it.ask, it.last.unwrap_or(0)])?; sure(it.record.as_ref().is_none_or(|record| record.run == it.run)) }
);

words!(
    /// Why the host did not do it.
    WhyNot {
        AlreadyWaiting => "already_waiting",
        Playing => "playing",
        Unavailable => "unavailable",
        Full => "full",
        Gone => "gone",
        SearchAgain => "search_again",
        Changed => "changed",
        Expired => "expired",
        /// The host does not let the guests steer.
        NotAllowed => "not_allowed",
        /// What it was meant for has been done already: the song is no longer the one playing.
        Already => "already",
        /// A station plays, which has no queue.
        Radio => "radio",
    }
);

says!(
    /// What the hosting app says.
    FromHost {
        Prepare(Ask) => "prepare",
        Start(Start) => "start",
        Read(Ask) => "read",
        Attach(Attach) => "attach",
        Publish(Publish) => "publish",
        Pulse(Pulse) => "pulse",
        Cover(Cover) => "cover",
        Applied(Applied) => "applied",
        Refused(Refused) => "refused",
        Matches(Matches) => "matches",
        Record(Record) => "record",
        Remove(Remove) => "remove",
        Replace(Replace) => "replace",
        End(EndRun) => "end",
    }
);

object!(Prepared { ask: u64, draft: DraftId, mode: Mode, within_ms: u64 });
object!(Started {
    ask: u64,
    run: RunId,
    proof: Proof,
    grant: u64,
    generation: u64,
    link: Link,
    lasts_ms: u64,
    quiet_ms: Option<u64>,
});
object!(Person { participant: u64, name: Label, here: bool });
object!(
    /// What the server knows of the app's own Jam. The link is not in it: only its digest is
    /// kept.
    Mine {
        run: RunId,
        grant: u64,
        generation: u64,
        revision: u64,
        lasts_ms: u64,
        quiet_ms: Option<u64>,
        people: Upto<Person, PLACES>,
    }
);
object!(ReadBack { ask: u64, jam: Option<Mine> });
object!(Attached { ask: u64, jam: Mine });
object!(Show { run: RunId, grant: u64 });
object!(People { run: RunId, n: u64, people: Upto<Person, PLACES> });
object!(
    /// The one search result to queue. The host checks that it made `handle` for this query of
    /// this participant, under this link and this state of its library. `next`: before everything
    /// ahead, which only one who steers may ask.
    AddSong { handle: Handle, query: u64, library: u64, next: bool }
);
object!(Withdraw { pick: SongId });

// What a guest steers by, said alike by the guest and by the server to the host. Each names the
// entry it is meant for, never a place: the song playing, or one ahead.
object!(
    /// The song playing, as the guest was shown it: done only while it still is. Null is for
    /// play and pause while no song is shown: a station, or a silent start.
    OnSong { song: Option<SongId> }
);
object!(SeekTo { song: SongId, to_ms: u64 } check(it) { whole(&[it.to_ms]) });
object!(OnEntry { entry: SongId });
object!(
    /// To go after `after`, or before everything ahead (to play next) when that is null.
    MoveTo { entry: SongId, after: Option<SongId> }
    check(it) { sure(it.after != Some(it.entry)) }
);
object!(Switch { on: bool });
object!(RepeatTo { mode: Repeat });
object!(
    /// Everything ahead as it stood at `revision`: what came after that stays.
    ClearTo { revision: u64 }
    check(it) { whole(&[it.revision]) }
);
says!(Change {
    Add(AddSong) => "add",
    Withdraw(Withdraw) => "withdraw",
    Play(OnSong) => "play",
    Pause(OnSong) => "pause",
    Skip(OnSong) => "skip",
    Back(OnSong) => "back",
    Seek(SeekTo) => "seek",
    Jump(OnEntry) => "jump",
    Remove(OnEntry) => "remove",
    Move(MoveTo) => "move",
    Clear(ClearTo) => "clear",
    Shuffle(Switch) => "shuffle",
    Repeat(RepeatTo) => "repeat",
});

impl Change {
    /// Whether only one who steers may ask it.
    pub fn steers(&self) -> bool {
        !matches!(self, Self::Add(AddSong { next: false, .. }) | Self::Withdraw(_))
    }

    /// Whether it is said of the player rather than the queue: a share of its own.
    pub fn transport(&self) -> bool {
        matches!(self, Self::Play(_) | Self::Pause(_) | Self::Skip(_) | Self::Back(_) | Self::Seek(_) | Self::Jump(_))
    }
}
object!(
    /// One change, sent once. Every member is a condition the host checks at its player.
    Apply {
        run: RunId,
        op: u64,
        grant: u64,
        generation: u64,
        participant: u64,
        name: Label,
        mode: Mode,
        change: Change,
        revision: u64,
        clock: u64,
        since_ms: u64,
        within_ms: u64,
    }
);

impl Apply {
    /// Whether the host's own `clock`, which counts through sleep, is still inside the time
    /// this may be done in.
    pub fn in_time(&self, clock: u64) -> bool {
        clock >= self.clock && clock < self.ends()
    }

    pub fn ends(&self) -> u64 {
        self.clock.saturating_add(self.since_ms).saturating_add(self.within_ms)
    }
}

object!(Search { run: RunId, query: u64, generation: u64, participant: u64, text: Query, within_ms: u64 });
object!(Done { ask: u64, run: RunId });
object!(Replaced { ask: u64, run: RunId, generation: u64, link: Link });
object!(No { ask: Option<u64>, why: Why });
object!(Over { run: RunId, why: Ending });
object!(
    /// Something of the history could not be written, and it will say that it is not whole.
    Incomplete { run: RunId }
);

words!(
    /// Why the host was refused.
    Why {
        Unreadable => "unreadable",
        /// The line did not ask for the judge's words.
        NotJudged => "not_judged",
        /// The state said to be playing, with no seat.
        NoSeat => "no_seat",
        OtherDevice => "other_device",
        Car => "car",
        Already => "already",
        Busy => "busy",
        DraftGone => "draft_gone",
        NoJam => "no_jam",
        NoOne => "no_one",
        Changed => "changed",
    }
);

words!(
    /// Why a run is over.
    Ending {
        Ended => "ended",
        OtherDevice => "other_device",
        HostLost => "host_lost",
        SignedOut => "signed_out",
        Restored => "restored",
        Left => "left",
        Car => "car",
        Quiet => "quiet",
        TwelveHours => "twelve_hours",
        /// The host deleted their listening data, and the history of this Jam with it.
        Erased => "erased",
    }
);

impl Ending {
    /// What a past Jam's host reads first of it, or nothing. `whole`: the server wrote all the app
    /// said, up to its own `end`, and there is nothing to say but how long it lasted. The ends the
    /// server makes itself are never whole, as the app was not there to say its last: they are said
    /// as what they were. "Incomplete" is left for a history that may truly lack its end or more:
    /// the app's own end with something of it unwritten (a full disk, the history's limits), data
    /// put back from a copy, a server that stopped before any end was written, and a word this
    /// version does not know. The history is the account's and names no device: lost contact is
    /// said as what the server knows, on whichever device of the account reads it.
    pub fn past(ended: Option<Self>, whole: bool) -> Option<String> {
        if whole {
            return None;
        }
        Some(match ended {
            Some(Self::Quiet) => format!("Ended after {} minutes with nothing playing", QUIET_MS / MINUTE),
            Some(Self::TwelveHours) => format!("Ended after {} hours", LASTS_MS / (60 * MINUTE)),
            Some(Self::HostLost) => "Ended when the server lost contact with the host".to_owned(),
            _ => "Incomplete".to_owned(),
        })
    }
}

says!(
    /// What the hosting app is told.
    ToHost {
        Prepared(Prepared) => "prepared",
        Started(Started) => "started",
        Mine(ReadBack) => "mine",
        Attached(Attached) => "attached",
        Show(Show) => "show",
        People(People) => "people",
        Apply(Apply) => "apply",
        Search(Search) => "search",
        Done(Done) => "done",
        Replaced(Replaced) => "replaced",
        No(No) => "no",
        Over(Over) => "over",
        Incomplete(Incomplete) => "incomplete",
    }
);

impl ToHost {
    /// Which unsent frame goes first: answers and endings, then the change, then a search,
    /// then the list of people.
    pub fn lane(&self) -> u8 {
        match self {
            Self::Apply(_) => 1,
            Self::Search(_) => 2,
            Self::People(_) => 3,
            _ => 0,
        }
    }

    /// What an unsent frame can be taken back, or replaced, by.
    pub fn unsent(&self) -> Option<Unsent> {
        match self {
            Self::Apply(apply) => Some(Unsent::Change(apply.op)),
            Self::Search(search) => Some(Unsent::Search(search.query)),
            Self::People(_) => Some(Unsent::People),
            _ => None,
        }
    }
}

/// A frame that may still be waiting in the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsent {
    Change(u64),
    Search(u64),
    People,
}

/// `{"v":1,"<word>":{…}}`.
#[derive(Serialize)]
struct Versioned<T> {
    v: u64,
    #[serde(flatten)]
    said: T,
}

impl<T: Says + Value> Value for Versioned<T> {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields: Fields<'_> = exact(raw, 2)?;
        sure(fields.get::<u64>("v")? == VERSION)?;
        Ok(Self { v: VERSION, said: T::said(&fields)? })
    }

    fn check(&self) -> Result<(), BadMessage> {
        self.said.check()
    }
}

impl<T: Says + Value + Serialize> Message for Versioned<T> {
    const MAX_BYTES: usize = FROM_HOST_MAX;
}

macro_rules! envelope {
    ($name:ident, $max:expr) => {
        impl $name {
            /// Reads an envelope's inside: complete, of this version, one word, every form exact.
            pub fn read(body: &[u8]) -> Result<Self, BadMessage> {
                wire::read_bounded::<Versioned<Self>>(body, $max).map(|it| it.said)
            }

            pub fn encode(&self) -> Result<WireBody, BadMessage> {
                let body = wire::encode(&Versioned { v: VERSION, said: self.clone() })?;
                if body.bytes().len() > $max { Err(BadMessage::TooLarge) } else { Ok(body) }
            }
        }
    };
}

envelope!(FromHost, FROM_HOST_MAX);
envelope!(ToHost, TO_HOST_MAX);
