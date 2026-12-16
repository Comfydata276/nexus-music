//! The guest wire: what a browser says ([`FromGuest`]) and is told ([`ToGuest`]). Everything
//! read here comes from a stranger.

use super::app::{Ending, MoveTo, OnEntry, OnSong, Playing, Repeat, RepeatTo, SeekTo, Song, Switch, WhyNot, fit};
use super::form::{Nothing, Upto, whole};
use super::ids::{Handle, Pixels, Proof, RunId, SongId};
use super::limits::*;
use super::text::{Label, Shown, Typed};
use crate::nexus::wire::{self, BadMessage, Message, WireBody};

/// The version of the notice a guest agrees to by joining.
pub const TERMS: u64 = 1;

object!(Join { name: Typed, terms: u64 });
object!(Resume { proof: Proof });
object!(Read { n: Option<u64> });
/// `next`: before everything ahead, which only one who steers may ask. Not said is no: so a
/// page of release 1 is read as it was.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Add {
    pub n: u64,
    pub run: RunId,
    pub generation: u64,
    pub handle: Handle,
    pub next: bool,
}

impl wire::Value for Add {
    fn read(raw: &serde_json::value::RawValue) -> Result<Self, BadMessage> {
        let fields = wire::Fields::read(raw)?;
        let said = fields.0.contains_key("next");
        if fields.0.len() != 4 + usize::from(said) {
            return Err(BadMessage::Form);
        }
        let it = Self {
            n: fields.get("n")?,
            run: fields.get("run")?,
            generation: fields.get("generation")?,
            handle: fields.get("handle")?,
            next: if said { fields.get("next")? } else { false },
        };
        wire::Value::check(&it)?;
        Ok(it)
    }

    fn check(&self) -> Result<(), BadMessage> {
        wire::Value::check(&self.n)?;
        wire::Value::check(&self.run)?;
        wire::Value::check(&self.generation)?;
        wire::Value::check(&self.handle)?;
        wire::Value::check(&self.next)
    }
}
object!(TakeBack { n: u64, run: RunId, generation: u64, pick: SongId });
object!(Ask { n: u64, text: Typed });

says!(
    /// What a guest steers. Each names what it is meant for, as the guest was shown it: the song
    /// playing (`View.now.song`), or an entry ahead (`View.queue[].entry`).
    Act {
        Play(OnSong) => "play",
        Pause(OnSong) => "pause",
        Skip(OnSong) => "skip",
        Back(OnSong) => "back",
        Seek(SeekTo) => "seek",
        Jump(OnEntry) => "jump",
        Remove(OnEntry) => "remove",
        Move(MoveTo) => "move",
        Clear(Nothing) => "clear",
        Shuffle(Switch) => "shuffle",
        Repeat(RepeatTo) => "repeat",
    }
);
object!(
    /// Numbered with the adds and take-backs, from the same count. `revision` is that of the
    /// view the guest acted on.
    Steer { n: u64, run: RunId, generation: u64, revision: u64, r#do: Act }
    check(it) { whole(&[it.revision]) }
);

says!(
    /// What a guest says.
    FromGuest {
        Join(Join) => "join",
        Resume(Resume) => "resume",
        Read(Read) => "read",
        Add(Add) => "add",
        Withdraw(TakeBack) => "withdraw",
        Steer(Steer) => "steer",
        Search(Ask) => "search",
        Leave(Nothing) => "leave",
        Beat(Nothing) => "beat",
    }
);

impl Message for FromGuest {
    const MAX_BYTES: usize = FROM_GUEST_MAX;
}

impl FromGuest {
    pub fn read(body: &[u8]) -> Result<Self, BadMessage> {
        // Shallower than the other messages, and looked at whole before a member is read.
        wire::read_raw_at_depth(body, FROM_GUEST_MAX, FROM_GUEST_DEPTH)?;
        wire::read(body)
    }

    pub fn encode(&self) -> Result<WireBody, BadMessage> {
        wire::encode(self)
    }
}

words!(
    State {
        Waiting => "waiting",
        Changing => "changing",
        Playing => "playing",
        Radio => "radio",
        /// No fresh word from the host.
        HostAway => "host_away",
    }
);

impl From<Playing> for State {
    fn from(playing: Playing) -> Self {
        match playing {
            Playing::Waiting => Self::Waiting,
            Playing::Changing => Self::Changing,
            Playing::Playing => Self::Playing,
            Playing::Radio => Self::Radio,
        }
    }
}

object!(Now {
    song: SongId,
    title: Shown,
    artist: Shown,
    duration_ms: u64,
    position_ms: u64,
    ago_ms: u64,
    sounding: bool,
    by: Option<u64>,
    name: Option<Label>,
} check(now) { whole(&[now.duration_ms, now.position_ms, now.ago_ms]) });
object!(
    /// One who is in the Jam now. The host is not among them, and has no number.
    Person { participant: u64, name: Label }
);
object!(
    /// One entry of the queue ahead. `by` and `name`: the guest whose request it is while it
    /// waits, which that guest may take back; nothing for the host's own.
    Entry { entry: SongId, title: Shown, artist: Shown, by: Option<u64>, name: Option<Label> }
);
object!(
    /// The whole state, the same for every guest. `queue` is the first stretch of what plays
    /// after `now`, in order, and `more` how many follow it; `later` the guests' requests that wait
    /// among those, in order, so that each guest always sees its own and may take them back.
    /// `steer`: the host lets the guests steer. `revision`: the host's, which a clear is said
    /// against.
    View {
        run: RunId,
        generation: u64,
        n: u64,
        revision: u64,
        state: State,
        open: bool,
        search: bool,
        steer: bool,
        here: u64,
        people: Upto<Person, PLACES>,
        now: Option<Now>,
        queue: Upto<Entry, QUEUE_SHOWN>,
        more: u64,
        later: Upto<Entry, PICKS>,
        shuffle: bool,
        repeat: Repeat,
    }
    check(it) { whole(&[it.n, it.revision, it.here, it.more]) }
);

impl View {
    pub(super) fn fitted(mut self) -> Self {
        fit(GUEST_VIEW_MAX - 64, &mut self, |view, bytes| {
            for entry in view.queue.each().chain(view.later.each()) {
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

object!(Welcome {
    participant: u64,
    name: Label,
    proof: Proof,
    run: RunId,
    generation: u64,
    next: u64,
    next_search: u64,
    picks_max: u64,
    terms: u64,
});
object!(Cover { song: SongId, pixels: Pixels });
object!(Number { n: u64 });
object!(Told { n: u64, outcome: Outcome });
object!(Matches { n: u64, found: Upto<Song, FOUND_MAX> });
object!(No { why: Why, n: Option<u64> });
object!(Over { why: Closing });

words!(
    /// What became of a change.
    Outcome {
        Added => "added",
        Withdrawn => "withdrawn",
        AlreadyWaiting => "already_waiting",
        Playing => "playing",
        Unavailable => "unavailable",
        Full => "full",
        FiveWaiting => "five_waiting",
        Gone => "gone",
        NotYours => "not_yours",
        SearchAgain => "search_again",
        Changed => "changed",
        HostAway => "host_away",
        TooFast => "too_fast",
        Busy => "busy",
        /// It was sent and no answer came: it may have been done.
        Unknown => "unknown",
        Moved => "moved",
        Removed => "removed",
        Cleared => "cleared",
        Skipped => "skipped",
        /// Played, paused, went back, moved through, played from the queue, shuffle or repeat set.
        Done => "done",
        /// It was meant for a song that is no longer the one playing: somebody was first.
        Already => "already",
        /// The host does not let the guests steer.
        NotAllowed => "not_allowed",
        /// A station plays, which has no queue.
        Radio => "radio",
    }
);

impl From<WhyNot> for Outcome {
    fn from(why: WhyNot) -> Self {
        match why {
            WhyNot::AlreadyWaiting => Self::AlreadyWaiting,
            WhyNot::Playing => Self::Playing,
            WhyNot::Unavailable => Self::Unavailable,
            WhyNot::Full => Self::Full,
            WhyNot::Gone => Self::Gone,
            WhyNot::SearchAgain => Self::SearchAgain,
            WhyNot::Changed => Self::Changed,
            // Not done in its time at the PC, and nothing else is known to have changed: as one
            // that ran out waiting at the server (the lead's ruling, 16 Dec).
            WhyNot::Expired => Self::Busy,
            WhyNot::NotAllowed => Self::NotAllowed,
            WhyNot::Already => Self::Already,
            WhyNot::Radio => Self::Radio,
        }
    }
}

words!(
    Why {
        /// A link that is unknown, ended or replaced: one answer for all.
        Unavailable => "unavailable",
        /// There is a Jam by this link, and nobody's place in it is held by this proof.
        PlaceGone => "place_gone",
        Full => "full",
        Busy => "busy",
        Name => "name",
        Terms => "terms",
        TooFast => "too_fast",
        /// Nothing in it to search for, or more than a search may be.
        Text => "text",
        SearchUnavailable => "search_unavailable",
        SearchSlow => "search_slow",
        /// A number already used, whose outcome is no longer kept.
        ReadAgain => "read_again",
        /// A number that is not the next.
        OutOfOrder => "out_of_order",
    }
);

words!(
    /// Why the socket is closed.
    Closing {
        Ended => "ended",
        Removed => "removed",
        LinkReplaced => "link_replaced",
        Left => "left",
        /// This member came back on another connection.
        Replaced => "replaced",
        Unreadable => "unreadable",
        TooMany => "too_many",
        TooSlow => "too_slow",
        Silent => "silent",
    }
);

impl From<Ending> for Closing {
    /// A guest is not told why: the host's devices, account and car are the host's business.
    fn from(_: Ending) -> Self {
        Self::Ended
    }
}

says!(
    /// What a guest is told.
    ToGuest {
        Welcome(Welcome) => "welcome",
        View(View) => "view",
        Cover(Cover) => "cover",
        Pending(Number) => "pending",
        Result(Told) => "result",
        Matches(Matches) => "matches",
        No(No) => "no",
        Over(Over) => "over",
        Beat(Nothing) => "beat",
    }
);

impl Message for ToGuest {
    const MAX_BYTES: usize = GUEST_VIEW_MAX;
}

impl ToGuest {
    pub fn read(body: &[u8]) -> Result<Self, BadMessage> {
        wire::read(body)
    }

    pub fn encode(&self) -> Result<WireBody, BadMessage> {
        wire::encode(self)
    }
}
