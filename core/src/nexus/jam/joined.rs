//! A person in somebody else's Jam, inside one of our own apps (`docs/JAMS.md`, "A guest in an
//! app"): what the guest page does, as one state machine for both apps. No socket, clock, player
//! or randomness here, and nothing on disk.
//!
//! The app hands in what happens (a press, its line, being in or out of sight), with the time,
//! and does each [`Do`]; it calls [`Joined::tick`] when [`Joined::due`] says; and it paints
//! [`Joined::shown`], what the screens show and what can be pressed ([`shown`]). Every sentence
//! is in [`words`].
//!
//! The rules are the guest page's (`server/src/jam/page.html`), function by function, and what
//! the page has not: Play now, and a song of one's own library looked for in the host's. One
//! change at a time; what the server has heard is never said twice; what it has not is said again
//! with the target it was pressed for, but for what would be wrong late: a Clear, and the jump
//! of a Play now.

pub mod aims;
pub mod shown;
pub mod words;

mod change;
mod find;
mod line;
mod paint;

#[cfg(test)]
mod tests;

use super::Time;
use super::guest::{FromGuest, View, Welcome};
use super::ids::{Handle, Link, Proof, SongId};
use change::Job;
use find::Finding;
use shown::{End, Message, Press, Stage, Stands};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;

/// Between two frames, whatever is pressed: never more than the server takes in a second.
const GAP: Time = 300;
/// A sign of life; how long it may go unanswered before what is shown is no longer called live;
/// and before the line is given up.
const BEAT: Time = 2_000;
const STALE: Time = 2_000;
const DEAD: Time = 10_000;
/// Out of sight for so long, the line is let go and the place held.
const HIDDEN: Time = 30_000;
/// A place is held while the Jam lasts, which is twelve hours at most.
const HELD: Time = 43_500_000;
/// After the last letter typed, before it is searched for.
const PAUSE: Time = 500;
const UNANSWERED: Time = 5_000;
/// A line that has stood for so long is a good one: the next loss is tried again soon.
const STOOD: Time = 20_000;
/// How long before the same is asked for again, while the host's player is busy.
const AGAIN: [Time; 5] = [2_000, 4_000, 8_000, 8_000, 8_000];
const TOO_FAST: Time = 6_000;
const SLOW_START: Time = 2_000;
/// A Clear is for the queue as it was when the question was answered.
const CLEAR_AGE: Time = 30_000;
/// And a Play now for the moment it was tapped in.
const PLAY_AGE: Time = 30_000;
/// A song that comes silent after one that played is being loaded by the host's player, and is no
/// pause, for so long at most. (At the end of its queue the host stands at its first song, stopped, and
/// says no more of it than that: the button is then so much late.)
const LOADS: Time = 3_000;
/// How much nearer to each other two views may come than they were said.
const UNEVEN: Time = 500;
const READ_EVERY: Time = 1_100;
/// Searches and changes are numbered apart, from one each, and a refusal names only the number.
/// The server asks of a search's that it rises: so they begin where no change's will come.
const SEARCH_FROM: u64 = 1_000_000_000;
const NEARLY: usize = 35;
const SAID_FOR: Time = 9_000;
/// Changes whose answer may still come, as many as the server remembers.
const LATE: usize = 32;

/// What the app does now, in order.
#[derive(Clone, PartialEq, Eq)]
pub enum Do {
    /// Open the Jam's socket, `wss` at the link's origin and path with [`super::ids::LIVE`] after
    /// it, saying that origin as its `Origin` and nothing of the person's account; follow no
    /// redirect. Everything that comes of it is said to [`Joined::line`] with this number. (The
    /// line before it may still be saying goodbye.)
    Open { line: u64, link: Link },
    /// Say this, a whole text message.
    Send { line: u64, text: String },
    /// Close it. Nothing more of it need be said.
    Close { line: u64 },
}

impl fmt::Debug for Do {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open { line, .. } => write!(f, "Open({line})"),
            Self::Send { line, .. } => write!(f, "Send({line})"),
            Self::Close { line } => write!(f, "Close({line})"),
        }
    }
}

/// What came of a line.
#[derive(Clone, Copy)]
pub enum Heard<'a> {
    Opened,
    /// The server answered with this status, and no socket was opened.
    Refused(u16),
    /// A whole text message. Anything else a server may send that is no sign of life, a message
    /// that is not text or is longer than [`super::limits::GUEST_VIEW_MAX`], is said as an empty one.
    Message(&'a [u8]),
    /// It is gone, or never came to be, and nobody said why.
    Closed,
}

/// A guest in one Jam after another.
pub struct Joined {
    random: Box<dyn FnMut(&mut [u8]) -> bool + Send>,
    now: Time,
    todo: Vec<Do>,
    /// Rises with every message, song looked for and text put in the box, in every Jam.
    count: u64,

    stage: Stage,
    door: DoorState,
    ended: Option<End>,
    message: Option<Message>,
    message_until: Option<Time>,

    hidden: bool,
    /// Out of sight since, and when the line is let go for it.
    hiding: Option<Time>,

    /// The number of the last line opened.
    lines: u64,
    /// The one line that counts. Whatever another says is of the past.
    line: Option<OneLine>,
    /// Lines that have only their goodbye to say, and when.
    leaving: Vec<(u64, Time)>,
    proof: Option<Proof>,
    /// This very line has said welcome.
    inside: bool,
    stale: bool,
    /// When what is shown stopped being live.
    stopped: Time,
    tries: u32,
    lost: Option<Time>,
    later: Option<Time>,
    came_at: Time,

    /// All there is of this Jam, and nothing of the last.
    jam: InJam,
}

/// The join page's two boxes and what is wrong with them.
#[derive(Default)]
struct DoorState {
    /// The name the account gave last, as it was given.
    account: String,
    link: Option<Link>,
    /// What the link box starts with.
    link_text: String,
    name: String,
    wrong: Wrong,
}

#[derive(Default)]
struct Wrong {
    link: Option<&'static str>,
    name: Option<&'static str>,
    other: Option<&'static str>,
    browser: bool,
}

struct OneLine {
    id: u64,
    open: bool,
    /// Another was let in to speak before this one had.
    slow: bool,
    heard: Time,
    beaten: Time,
    /// Nothing was heard since the last beat.
    unanswered: bool,
}

enum Said {
    Frame(FromGuest),
    /// The first of the jobs. It is numbered as it goes.
    Job,
}

#[derive(Default)]
struct InJam {
    me: Option<Welcome>,
    /// The last there was, on whichever line.
    view: Option<View>,
    /// When it came.
    since: Time,
    /// The number of the last view on this line.
    seen: Option<u64>,
    art: Option<(SongId, Arc<[u8]>)>,
    /// What the last answered Play or Pause left a station at.
    silenced: bool,
    /// The last answered press of a guest was Pause, and no state has said since that the song sounds.
    hushed: bool,
    /// The song shown is silent because it is still being loaded: until then it counts as playing.
    loading: Option<Time>,

    sending: VecDeque<Said>,
    /// The next frame goes no sooner.
    gap: Time,
    jobs: VecDeque<Job>,
    next_change: u64,
    late: BTreeMap<u64, Job>,
    /// A queue was cleared, and the view that shows it is not here yet.
    cleared: bool,

    read_at: Option<Time>,
    read_for: Option<u64>,
    read_tries: usize,
    reading: Option<Time>,

    /// What each result stands at, where that is anything.
    songs: HashMap<Handle, Stands>,
    find: Finding,
}

#[derive(Clone, Copy)]
enum Timer {
    Goodbye,
    Later,
    Clock,
    Hiding,
    Flush,
    Read,
    Job(usize),
    Ask,
    Unanswered,
    Message,
    Loading,
}

impl Joined {
    /// `random` fills the bytes it is given, or says that it could not.
    pub fn new(random: impl FnMut(&mut [u8]) -> bool + Send + 'static) -> Self {
        Self {
            random: Box::new(random), now: 0, todo: Vec::new(), count: 0, stage: Stage::Door, door: DoorState::default(), ended: None, message: None, message_until: None, hidden: false, hiding: None,
            lines: 0, line: None, leaving: Vec::new(), proof: None, inside: false, stale: false, stopped: 0, tries: 0, lost: None, later: None, came_at: 0, jam: InJam::default(),
        }
    }

    /// Whose account the app is signed in to, by its name and never its email address; empty for
    /// nobody's. The name box starts with it.
    pub fn account(&mut self, name: &str) {
        if self.door.account != name {
            self.door.account = name.to_owned();
            self.door.name = line::usable(name);
        }
    }

    pub fn press(&mut self, press: Press, now: Time) -> Vec<Do> {
        self.at(now);
        match press {
            Press::Join { link, name } => self.join(&link, &name),
            Press::Leave => self.leave(),
            Press::Dismiss => {
                if self.stage == Stage::Over {
                    (self.stage, self.ended) = (Stage::Door, None);
                }
            }
            press if self.stage == Stage::In => self.pressed(press),
            _ => {}
        }
        self.done()
    }

    /// Out of any Jam at once, because another account, no line at all or the end of the app is
    /// next: unlike [`Press::Leave`] the goodbye does not wait its turn.
    pub fn part(&mut self, now: Time) -> Vec<Do> {
        self.at(now);
        self.leave();
        self.goodbye_now();
        self.done()
    }

    pub fn line(&mut self, line: u64, heard: Heard<'_>, now: Time) -> Vec<Do> {
        self.at(now);
        let gone = matches!(heard, Heard::Closed | Heard::Refused(_));
        if gone {
            self.leaving.retain(|(leaving, _)| *leaving != line);
        }
        if self.line.as_ref().is_some_and(|it| it.id == line) {
            match heard {
                Heard::Opened => self.opened(),
                Heard::Message(body) => self.hear(body),
                Heard::Refused(status) => self.turned_away(status),
                Heard::Closed => self.line_gone(),
            }
        }
        self.done()
    }

    /// Whether anybody can see the app. A phone says so as its screen goes off or another app
    /// comes in front; Windows, whose Jam goes on from the tray, never says that it is hidden.
    pub fn sight(&mut self, seen: bool, now: Time) -> Vec<Do> {
        self.at(now);
        if self.hidden == seen {
            self.hidden = !seen;
            if seen {
                // What was said meanwhile was said to nobody.
                self.message_until = self.message.as_ref().map(|_| self.now + SAID_FOR);
                self.seen_again();
            } else {
                self.put_away();
            }
        }
        self.done()
    }

    /// The device's network came, or went.
    pub fn network(&mut self, up: bool, now: Time) -> Vec<Do> {
        self.at(now);
        if up {
            self.seen_again();
        } else if self.stage == Stage::In {
            self.come_back(false);
        }
        self.done()
    }

    /// When [`Self::tick`] is to be called next, if nothing else happens first.
    pub fn due(&self) -> Option<Time> {
        self.timer().map(|(at, _)| at)
    }

    pub fn tick(&mut self, now: Time) -> Vec<Do> {
        self.at(now);
        // Each that is due, the oldest first; and never for ever.
        for _ in 0..64 {
            let Some((_, timer)) = self.timer().filter(|(at, _)| *at <= self.now) else { break };
            self.ring(timer);
        }
        self.done()
    }

    // ----- Time ------------------------------------------------------------------------------

    fn at(&mut self, now: Time) {
        self.now = self.now.max(now);
    }

    fn done(&mut self) -> Vec<Do> {
        std::mem::take(&mut self.todo)
    }

    fn timer(&self) -> Option<(Time, Timer)> {
        let (jam, find) = (&self.jam, &self.jam.find);
        let flush = (!jam.sending.is_empty() && self.line.as_ref().is_some_and(|line| line.open)).then_some(jam.gap);
        let unanswered = find.ask.as_ref().filter(|_| find.later.is_none() && self.live()).map(|ask| ask.at + UNANSWERED);
        let jobs = jam.jobs.iter().enumerate().filter_map(|(at, job)| Some((job.wait?, Timer::Job(at))));
        let single = [
            (self.leaving.iter().map(|(_, at)| *at).min(), Timer::Goodbye), (self.later, Timer::Later), (self.clock(), Timer::Clock), (self.hiding, Timer::Hiding), (flush, Timer::Flush),
            (jam.reading, Timer::Read), (find.later, Timer::Ask), (unanswered, Timer::Unanswered), (self.message_until.filter(|_| !self.hidden), Timer::Message),
            (jam.loading, Timer::Loading),
        ];
        single.into_iter().filter_map(|(at, timer)| Some((at?, timer))).chain(jobs).min_by_key(|(at, _)| *at)
    }

    fn ring(&mut self, timer: Timer) {
        match timer {
            Timer::Goodbye => self.goodbye(),
            Timer::Later => self.retry(),
            Timer::Clock => self.ask_whether_it_is_there(),
            Timer::Hiding => {
                self.hiding = None;
                if self.stage == Stage::In {
                    self.come_back(true);
                }
            }
            Timer::Flush => self.flush(),
            Timer::Read => self.read_now(),
            Timer::Job(at) => {
                if let Some(job) = self.jam.jobs.get_mut(at) {
                    job.wait = None;
                }
                self.work();
            }
            Timer::Ask => self.find(),
            Timer::Unanswered => self.slower(),
            Timer::Message => self.say_nothing(),
            Timer::Loading => self.jam.loading = None,
        }
    }

    /// From none to nearly one.
    fn luck(&mut self) -> f64 {
        let mut bytes = [0; 8];
        if (self.random)(&mut bytes) { u64::from_be_bytes(bytes) as f64 / (u64::MAX as f64 + 1.0) } else { 0.5 }
    }

    /// No two apps ask again at the same moment.
    fn spread(&mut self, ms: Time) -> Time {
        (ms as f64 * (0.75 + self.luck() / 2.0)).round() as Time
    }

    // ----- Words -----------------------------------------------------------------------------

    fn say(&mut self, words: impl Into<String>) {
        self.count += 1;
        self.message = Some(Message { n: self.count, words: words.into() });
        self.message_until = Some(self.now + SAID_FOR);
    }

    fn say_nothing(&mut self) {
        (self.message, self.message_until) = (None, None);
    }

    fn live(&self) -> bool {
        self.stage == Stage::In && self.inside && !self.stale
    }
}
