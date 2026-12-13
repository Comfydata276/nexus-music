//! The guest wire: what a browser says ([`FromGuest`]) and is told ([`ToGuest`]). Everything
//! read here comes from a stranger.

use super::app::{Ending, Playing, Song, WhyNot, fit};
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
object!(Add { n: u64, run: RunId, generation: u64, handle: Handle });
object!(TakeBack { n: u64, run: RunId, generation: u64, pick: SongId });
object!(Ask { n: u64, text: Typed });

says!(
    /// What a guest says.
    FromGuest {
        Join(Join) => "join",
        Resume(Resume) => "resume",
        Read(Read) => "read",
        Add(Add) => "add",
        Withdraw(TakeBack) => "withdraw",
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
object!(Pick { pick: SongId, by: u64, name: Option<Label>, title: Shown, artist: Shown });
object!(
    /// The whole state, the same for every guest. A guest may take back the picks whose `by`
    /// is its own number.
    View {
        run: RunId,
        generation: u64,
        n: u64,
        state: State,
        open: bool,
        search: bool,
        here: u64,
        people: Upto<Person, PLACES>,
        now: Option<Now>,
        picks: Upto<Pick, PICKS>,
    }
);

impl View {
    pub(super) fn fitted(mut self) -> Self {
        fit(GUEST_VIEW_MAX - 64, &mut self, |view, bytes| {
            for pick in view.picks.each() {
                pick.title.cut(bytes);
                pick.artist.cut(bytes);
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
            WhyNot::Changed | WhyNot::Expired => Self::Changed,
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
