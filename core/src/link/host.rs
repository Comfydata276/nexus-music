//! What a device does with the judge's word: one-host mode (design D2, fifth round, 4.4 to
//! 4.9, with the lead's rulings of 30 Nov).
//!
//! Pure, as the judge is (`nexus/host.rs`): no clock, no randomness, no I/O. The app hands
//! in what its line hears (Ready, the server's words, which report went out under which
//! number, the close), what its player does (an activation made, sound confirmed or lost, a
//! pause), the car, and the time on the clock that counts through sleep; it reads back what
//! to report, whether to stop on the player's turn, whose commands to carry out, what to show
//! and where a press goes.
//!
//! Two things are kept apart (4.4): **authority**, the host in the newest word on the current
//! line, which decides the commands carried out and the stopping; and **shown**, what the
//! device shows and where its presses go, which is the authority's host except nobody in the
//! car and nobody with no word. No tap sets either.
//!
//! **A start carried out for another device** (L28; it changes what b5 and b9 come to). A
//! device that slept reads what waited for it in the order it was sent: a press for the host,
//! then the news that somebody else has had the music since. The press is carried out, for the
//! newest word still names this device, and as the later start it would win at the judge and
//! take the music back. So such a start gives way: from the word it was carried out under until
//! its claim is written, the first word that names somebody else stops it, before anybody has
//! been told of it. (A claim handed to the line waits there for up to 100 ms, and the player can
//! sound before the news behind the press has been read: the line is asked to take it back, and
//! does so only if it has not begun to write it. The line reads a word before the player does.
//! From then on it does not write such a claim, and says that the start is not sounding, until
//! the player has come to the word, or another word follows that does not stop the start. So
//! each report carries what its start gives way to. On the phone the player can come to the word
//! before the line has been handed the claim, so the rule is asked again every 250 ms until the
//! start has stopped or been answered.) Once the claim is out the ordinary rule holds,
//! since the judge may have given this device the music by then, and a stop would leave both
//! silent. For the same reason the word must have seen the last claim this device handed to its
//! line for the start before: one still on its way may yet win. Only that last one is remembered.
//! With three starts here within about a fifth of a second, where the second's claim is
//! replaced before it is written, the first's is forgotten, and both can still fall silent. A
//! press made on this device argues its case as ever, and so does a move put here. The judge is
//! unchanged.
//!
//! The price: when a press for the host and a start elsewhere come close together, the start
//! elsewhere can win though the press was the later. So can older music that comes back into
//! reach just as `start` from the list is carried out here. If the music elsewhere has been
//! paused since, nobody plays until Play is pressed again.
//!
//! What is left: a device that wakes, carries the press out and claims it before the other has
//! sounded still takes the music, as b5 says; and so does one whose claim is written at once,
//! before the line has read the news: a player that sounds with no gap, on a line that has
//! written no report for 100 ms.

use std::collections::VecDeque;

use crate::nexus::{
    account::DeviceId,
    client::{HostLineEffect, LineGivesWay, LineId, LineJudging, LineReport},
    line::{Act, Sound, Word},
};

/// How a device speaking one-host mode says it speaks (5.3). Steer mode says
/// [`super::message::SPEAKS`].
pub const SPEAKS_ONE_HOST: u64 = 3;
/// The car counts as gone once it has stayed disconnected this long (4.9).
pub const CAR_GONE_MS: u64 = 5_000;
/// A phone sounding in the car reports this often, to renew its lease (4.9).
pub const RENEW_MS: u64 = 5_000;
/// A press on a follower with no answer this long says the host isn't answering (4.6).
pub const NO_ANSWER_MS: u64 = 5_000;
/// How long this device's own view stays held after its own line went down while another
/// device was the host: the server's ten seconds of away, from this side.
pub const HELD_MS: u64 = 10_000;
/// How many retired activations the writer's fence remembers.
const RETIRED_KEPT: usize = 16;

/// The two modes of `link` (5.5, 5.6): chosen by the app with one switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Today's steering, byte for byte: speaks 2.
    #[default]
    Steer,
    /// The server judges the host: speaks 3.
    OneHost,
}

impl Mode {
    pub const fn speaks(self) -> u64 {
        match self {
            Mode::Steer => super::message::SPEAKS,
            Mode::OneHost => SPEAKS_ONE_HOST,
        }
    }
}

/// "This is my state now", for the line client to report (4.2): C21's `LineReport`. Only the
/// latest unsent one matters, and the line paces the reports: hand it over every time it
/// changes.
pub type State = LineReport;

impl LineReport {
    /// The report claims its activation: as sounding, or as holding.
    pub fn claims(&self) -> bool {
        self.act.is_some() && (self.sounding || self.holding)
    }

    /// The activation this report claims, unless it is a leaving report (which holds off no
    /// stop: written, it closes the line).
    pub fn held_claim(&self) -> Option<Act> {
        self.act.filter(|_| self.claims() && !self.leaving)
    }

    /// The frame, with its number on the line and its age worked out at `now_ms` (the write),
    /// as the line client makes it: a start in the future is an unknown age.
    pub fn frame(&self, seq: u64, now_ms: u64) -> Sound {
        Sound {
            seq,
            act: self.act,
            sounding: self.sounding,
            age_ms: self.act.and(self.started_at_ms).and_then(|at| now_ms.checked_sub(at)),
            car: self.car,
            deliberate: self.deliberate,
            holding: self.holding,
            leaving: self.leaving,
        }
    }
}

/// What the line hands up, strictly in order (C21's `HostLineEffect`, with Ready and the close
/// from the line's own events).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    /// A socket that asked for words had Ready. It does not judge until its first word.
    Ready(LineId),
    /// No word came within five seconds of Ready: this server does not judge, for now (4.10).
    /// A late first word on the same socket still turns judging on (the lead's ruling of
    /// 21:30); judging never turns off on the same socket.
    NotJudging(LineId),
    /// A word from the server on that line.
    Word { line: LineId, word: Word },
    /// The line closed.
    Closed(LineId),
}

impl Heard {
    /// C21's effect, as the rule hears it. `Judging` comes with the first word, which is what
    /// turns judging on here; `Waiting` is Ready's.
    pub fn from_line(effect: HostLineEffect) -> Option<Heard> {
        match effect {
            HostLineEffect::Word { line, word } => Some(Heard::Word { line, word }),
            HostLineEffect::Judging { line, status: LineJudging::Unsupported } => Some(Heard::NotJudging(line)),
            HostLineEffect::Judging { .. } | HostLineEffect::Jams { .. } | HostLineEffect::Jam { .. } => None,
        }
    }
}

/// How long a claim awaiting its write defers a stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimHold {
    /// A word names a host. Bound the overlap to the first two seconds of owed work.
    Bounded,
    /// A word names nobody. Preserve the claim while it awaits a write on this line.
    UntilWritten,
    /// Ask if the current line has a rival verdict after two uncovered retirements.
    /// The client answers with sequence zero (which is never a report number) or None.
    GiveWay,
    /// Take back the claim of a start that gives way (L28). Zero: the line held it, had not
    /// begun to write it, and will not: until the next report it says the start is not sounding.
    /// (Or it had read the word itself, before the player, and has said so already.)
    /// A number: it is out, or on its way out, under that number. None: the line knows of none
    /// (a report still on its way to it), and nothing was done. Asked last, by a stop that
    /// follows from zero; asked again before the next report, it is zero again.
    TakeBack,
}

/// The line client's latest claim, read at the player's turn. A pending claim covered by
/// the hold is returned as a report number the word could not have seen.
pub type LatestClaim<'a> = &'a dyn Fn(LineId, Act, ClaimHold) -> Option<u64>;

/// What the line is handed: this device's state, every time it changes (4.2). The line client
/// numbers it, stamps its age at the write, paces the writes, replaces an older unsent state
/// with it, and keeps it while the line does not judge.
pub trait HostLine {
    fn report(&mut self, state: State);
}

/// Whether the current line's server judges (4.10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Judging {
    /// Ready, and no word yet.
    Waiting,
    Yes,
    /// No first word within five seconds: a single device, sharing as today.
    No,
}

/// The authority (4.4): the host in the newest word on the current line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Authority {
    /// No line, no word yet, or a server that does not judge.
    Unknown,
    Nobody,
    Host { device: DeviceId, act: Act, away: bool, car: bool },
}

/// What this device shows and where its own presses go (4.4, 4.6, 4.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Shown {
    /// Nobody is the host, or there is no word, or this phone is in the car: presses act here.
    Nobody,
    /// This device is the host, or (instead of another device) it is sounding, holding or
    /// starting an activation of its own that no word has stopped (C26).
    Here,
    /// Another device is the host: presses go to it. `car`: it holds a fresh car lease.
    There { device: DeviceId, car: bool },
    /// Another device was the host and the view is held: that host is away, or this
    /// device's own line is down. The transport is disabled; a tapped song starts here.
    Held { device: DeviceId },
}

/// A command another device asks this one to carry out, as the fence sees it (4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// `start`, from the list with nobody the host.
    Start,
    /// `adopt`, the host handing its music over.
    Adopt { from: DeviceId },
    /// Anything else: today's commands, `play_this`, `hand`.
    Other,
}

/// The fence refused: this device is not the host (`not_host`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotHost;

/// A press on this device, as routing sees it (4.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressed {
    /// Play, Pause, Next, Previous, seek, volume, the queue's controls.
    Transport,
    /// A song, album or list tapped.
    Song,
}

/// Where a press goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    /// The player here.
    Here,
    /// To the host, as a command (`play_this` for a tapped song).
    Host(DeviceId),
    /// Not pressable: the view is held.
    Disabled,
}

/// How a press sent to the host ended (4.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// `done`, or "already so".
    Done,
    /// `not_host`, `changed`, `busy`, `late`, `cannot`, `invalid`.
    Refused,
    /// The server says the message was not delivered.
    NotDelivered,
    /// No answer in five seconds.
    NoAnswer,
}

/// The line shown under the controls for a press that did not get through (3.1, 4.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Trouble {
    /// "… couldn't do that."
    CouldNot,
    /// "… didn't get that."
    DidNotGet,
    /// "… isn't answering."
    NotAnswering,
    /// "… can't be started from here."
    CannotStart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Notice {
    pub trouble: Trouble,
    pub host: DeviceId,
    /// "Play on this phone" (or computer) is offered. Not while the host holds the car's lease.
    pub offer: bool,
}

/// What the player's turn must do: the activation is over (4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Stop {
    pub act: Act,
    /// It was only holding: drop the hold.
    pub holding: bool,
    /// It was a deliberate start pressed on this device (a take, the offer) that never had the
    /// music: it lost to a start elsewhere, and the device says so (4.7). Had the music: a word
    /// named this device the host and that naming stood [`OWED_HOLD_MS`] on a live line (a
    /// later move is what someone asked for, C56); one overturned sooner was a race lost
    /// (C62). Not one carried out for another device (nobody pressed here, C56), nor one this
    /// device gave away itself (its own move, C62).
    pub lost: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Playing {
    act: Act,
    started_ms: u64,
    deliberate: bool,
    /// Started by a press on this device, not by a command carried out for another (C56).
    pressed_here: bool,
    /// Since when the words have named this device the host under this activation, while they
    /// still do on a live line (C62).
    named_since: Option<u64>,
    /// A naming of this device under this activation stood [`OWED_HOLD_MS`]: it had the music,
    /// on any line since it began (C56, C62).
    had: bool,
    /// This device gave this activation's music to another itself ("Play on <device>", a give
    /// sent): a stop that follows is its own doing (C62).
    gave: bool,
    sounding: bool,
    holding: bool,
    /// Started to sound and not paused since (C26): a start under way counts as its own.
    under_way: bool,
    /// Carried out for another device, and not paused since: it gives way (L28).
    gives_way: Option<GivesWay>,
}

/// A start carried out for another device stops at a word that names somebody else, while its
/// own claim is not written (L28).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GivesWay {
    /// The number of the word it was carried out under: only a newer one counts.
    under: u64,
    /// The last claim handed to the line before this start: the word must have seen it.
    before: Option<Act>,
    /// Its own claim has been handed to the line, which must take it back first.
    claimed: bool,
}

impl Playing {
    /// Stopped now, it was a start pressed here that lost (4.7, C56, C62): see [`Stop::lost`].
    fn lost(&self) -> bool {
        self.deliberate && self.pressed_here && !self.gave && !self.had
    }

    /// The words stopped naming this device at `now_ms` (another named, nobody, or the line
    /// gone): the naming counts as having had the music if it stood long enough (C62).
    fn naming_ended(&mut self, now_ms: u64) {
        if let Some(since) = self.named_since.take()
            && now_ms.saturating_sub(since) >= OWED_HOLD_MS
        {
            self.had = true;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Current {
    id: LineId,
    judging: Judging,
    newest: Option<Word>,
}

/// The most an owed claim holds off a stop, from the moment the claim became owed (C32; C31
/// round 2's number, the line's own limit for writing a report, inside the design's three
/// seconds). No word restarts it, so it always ends before the line's five-second report
/// watchdog, and every fresh claim has all of it. A healthy line has written the claim and
/// been answered well inside it; a line whose writes are stuck stops the device after it.
pub const OWED_HOLD_MS: u64 = 2_000;
/// How soon the stopping rule is asked again for a start that gives way, whose claim was handed
/// over and which the newest word would stop (L28): the line may have been told only since.
pub const YIELD_AGAIN_MS: u64 = 250;
/// A line with a report still owed at this age is retired.
pub(crate) const REPORT_WATCHDOG_MS: u64 = 5_000;
/// Maximum time a granted report may take to write to its socket.
pub(crate) const REPORT_WRITE_MS: u64 = 2_000;
const RIVAL_RETIREMENTS_TO_GIVE_WAY: u8 = 2;

/// C6 counts retired judging lines for one activation. Hearing and coverage come from
/// the account driver, which can be ahead of the player. The drive to stop still needs
/// a live line and an applied rival word on the player's side.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RivalRetirements {
    act: Option<Act>,
    retired: u8,
    heard_rival: bool,
    latest_rival: bool,
    covered: bool,
}

impl RivalRetirements {
    pub(crate) fn activation(&mut self, act: Option<Act>) {
        if self.act != act {
            *self = Self { act, ..Self::default() };
        }
    }

    pub(crate) fn word(&mut self, rival: bool, covers_claim: bool) {
        if covers_claim {
            self.retired = 0;
            self.covered = true;
        }
        self.heard_rival |= rival;
        self.latest_rival = rival;
    }

    pub(crate) fn retire(&mut self, sounding: bool) {
        if sounding && self.act.is_some() && self.heard_rival && !self.covered {
            self.retired = (self.retired + 1).min(RIVAL_RETIREMENTS_TO_GIVE_WAY);
        }
        self.heard_rival = false;
        self.latest_rival = false;
        self.covered = false;
    }

    pub(crate) fn give_way(&self, act: Act) -> Option<u64> {
        (self.act == Some(act) && self.retired == RIVAL_RETIREMENTS_TO_GIVE_WAY && self.latest_rival).then_some(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Dropped {
    at_ms: u64,
    host: DeviceId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Car {
    connected: bool,
    /// As reported: on at once, off after five seconds of staying off.
    in_car: bool,
    gone_since: Option<u64>,
}

/// One device's side of the one-host rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// This device, once a Ready has said who it is. Before that the player's facts are kept.
    me: Option<DeviceId>,
    line: Option<Current>,
    dropped: Option<Dropped>,
    play: Option<Playing>,
    car: Car,
    retired: VecDeque<Act>,
    owed: bool,
    /// The claim owed (the activation the owed state claims), and the rule's clock when the
    /// first claim of this owed stretch became owed: the hold is measured from then (C32; C34:
    /// a newer claim, a pause or another activation before the state is handed over keeps it).
    owed_claim: Option<Act>,
    owed_at: Option<u64>,
    /// The last state handed to the line named an activation.
    reported: bool,
    /// The app is closing the line on purpose (quit, sign-out): every state handed over says
    /// `leaving` until the next socket's Ready.
    leave: bool,
    /// The stop handed to the player and not finished yet (round 3, MUST 1): reports no longer
    /// claim its activation, and it is committed when the player has stopped, whatever arrives
    /// meanwhile. (A cell: handing a stop over is a question asked of the rule.)
    stopping: std::cell::Cell<Option<Stop>>,
    /// The last state handed to the line claimed its activation.
    claimed: bool,
    /// The activation of the last claim handed to a line, written or not: the line's record says
    /// under which number, if it was written on the line that is open. Earlier ones are not kept.
    last_claimed: Option<Act>,
    /// When to ask the stopping rule again, while [`Rule::may_yield`] (L28).
    yield_again_at: Option<u64>,
    renew_at: Option<u64>,
    /// The latest time this rule was told (a word, a tick, a report, the car): what the owed
    /// claim's hold is measured by.
    clock: u64,
    /// PH1: the device the newest word that named a host named, on any line of this run, and
    /// the account generation of that line: kept while later words name nobody, forgotten at
    /// a sign-out (`leave`), a new sign-in (another generation, or another device) and when
    /// linking is switched off (a server that does not judge, or `forget_left`). Only this
    /// run's words: a device started again has heard none (so a restored queue never makes its
    /// device the one whose music was left).
    left: Option<(DeviceId, u64)>,
}

fn newer(line: LineId, than: LineId) -> bool {
    (line.account_generation, line.line_generation) > (than.account_generation, than.line_generation)
}

impl Rule {
    pub fn new(me: DeviceId) -> Self {
        Self { me: Some(me), ..Self::unnamed() }
    }

    /// A rule made before the first Ready (review MUST 2): what the player does is kept, and
    /// handed over, until the line says who this device is.
    pub fn unnamed() -> Self {
        Self { me: None, line: None, dropped: None, play: None, car: Car::default(), retired: VecDeque::new(), owed: false, owed_claim: None, owed_at: None, reported: false, leave: false, stopping: std::cell::Cell::new(None), claimed: false, last_claimed: None, yield_again_at: None, renew_at: None, clock: 0, left: None }
    }

    pub fn me(&self) -> Option<DeviceId> {
        self.me
    }

    /// The line says who this device is. Another device (a new sign-in) forgets the lines and
    /// words of the old one; the player's facts are this device's and stay.
    pub fn named(&mut self, me: DeviceId) {
        if self.me.is_some_and(|known| known != me) {
            self.line = None;
            self.dropped = None;
            self.left = None;
        }
        self.me = Some(me);
    }

    fn current(&self, line: LineId) -> Option<&Current> {
        self.line.as_ref().filter(|current| current.id == line)
    }

    /// What the line heard. A word or a write for a line that is not current changes nothing.
    pub fn heard(&mut self, heard: Heard, now_ms: u64) {
        self.clock = self.clock.max(now_ms);
        match heard {
            Heard::Ready(line) => {
                if self.line.as_ref().is_none_or(|current| newer(line, current.id)) {
                    if let Some(old) = self.line.take() {
                        self.drop_line(old, now_ms);
                    }
                    self.line = Some(Current { id: line, judging: Judging::Waiting, newest: None });
                    self.leave = false;
                }
            }
            Heard::NotJudging(line) => {
                if let Some(current) = self.line.as_mut().filter(|current| current.id == line && current.judging == Judging::Waiting) {
                    current.judging = Judging::No;
                    self.dropped = None;
                    // Linking is off at the server: nothing is left here to take.
                    self.left = None;
                }
            }
            Heard::Word { line, word } => {
                let Some(current) = self.line.as_mut().filter(|current| current.id == line) else { return };
                if current.newest.as_ref().is_some_and(|newest| word.n <= newest.n) {
                    return;
                }
                // The first word, even after the five seconds, turns judging on.
                current.judging = Judging::Yes;
                if let Some(play) = self.play.as_mut() {
                    if word.device.is_some() && word.device == self.me && word.act == Some(play.act) {
                        play.named_since.get_or_insert(now_ms);
                    } else {
                        play.naming_ended(now_ms);
                    }
                }
                if let (Some(host), Some(_)) = (word.device, word.act) {
                    self.left = Some((host, line.account_generation));
                }
                current.newest = Some(word);
                self.dropped = None;
                self.yield_again();
            }
            Heard::Closed(line) => {
                if self.current(line).is_some()
                    && let Some(old) = self.line.take()
                {
                    self.drop_line(old, now_ms);
                }
            }
        }
    }

    fn drop_line(&mut self, old: Current, now_ms: u64) {
        // A naming lasts only while its line does (C62).
        if let Some(play) = self.play.as_mut() {
            play.naming_ended(now_ms);
            // Words are told apart by number on one line only.
            play.gives_way = None;
        }
        // A replacement that closed before the judge spoke cannot change the held view.
        if let Some(word) = old.newest {
            let host = word.device.filter(|host| Some(*host) != self.me);
            self.dropped = host.map(|host| Dropped { at_ms: now_ms, host });
        }
    }

    /// A new activation (4.1): a press here, a command carried out here that starts sound or
    /// different music, a move taken, the car. `started_ms` is when the person pressed (a
    /// take) or when this device began to carry the command out. `paused`: a paused move or
    /// a pick held paused, which holds. A new press is not reported until it sounds, unless
    /// it holds; but if the last report named an activation, the server's picture of this
    /// device names one it no longer holds (that sound has stopped, or that hold or pause is
    /// over), and the new one is reported at once (4.2; the model's M1 and M2).
    pub fn activate(&mut self, act: Act, started_ms: u64, deliberate: bool, paused: bool) {
        // Music started again while a stop was being carried out is a new activation, made
        // after that stop commits.
        if let Some(stop) = self.stopping.get() {
            self.commit_stop(stop);
        }
        self.play = Some(Playing {
            act, started_ms, deliberate, pressed_here: true, named_since: None, had: false, gave: false,
            sounding: false, holding: paused, under_way: !paused, gives_way: None,
        });
        if paused || self.reported {
            self.owe();
        }
    }

    /// As [`Rule::activate`], for a command carried out here for another device (its `adopt`,
    /// `start`, `play`): nobody pressed anything on this device, so if it loses, nothing is said
    /// here (C56).
    pub fn activate_carried(&mut self, act: Act, started_ms: u64, deliberate: bool, paused: bool) {
        self.activate(act, started_ms, deliberate, paused);
        if let Some(play) = self.play.as_mut() {
            play.pressed_here = false;
        }
    }

    /// The start just carried out was another device's press for the host, not a move: until its
    /// claim is written, it gives way to the first news that somebody else has the music (L28).
    pub fn gives_way(&mut self) {
        let way = self.newest().map(|word| GivesWay { under: word.n, before: self.last_claimed, claimed: false });
        if let Some(play) = self.play.as_mut() {
            play.gives_way = way;
        }
    }

    /// This device sent the music it is playing to another itself ("Play on <device>", a give
    /// sent): if the words then stop it, that is its own move, and nothing is said (C62). (A
    /// song sent to play there is not a give: in one-host mode it goes only to another host.)
    pub fn gave(&mut self) {
        if let Some(play) = self.play.as_mut() {
            play.gave = true;
        }
    }

    /// The player confirms its sound, or has lost it (a stall, buffering). A stream that
    /// recovers by itself keeps its activation.
    pub fn sounding(&mut self, sounding: bool) {
        if let Some(play) = self.play.as_mut()
            && play.sounding != sounding
        {
            play.sounding = sounding;
            if sounding {
                play.holding = false;
            }
            self.owe();
            self.renew_at = None;
        }
    }

    /// The person paused here, or the player's intent to play ended. The activation stays,
    /// not sounding and not holding.
    pub fn paused(&mut self) {
        if let Some(play) = self.play.as_mut() {
            play.under_way = false;
            // Paused, it takes the music from nobody: there is nothing to stop.
            play.gives_way = None;
            if play.sounding || play.holding {
                play.sounding = false;
                play.holding = false;
                self.owe();
            }
        }
    }

    /// The player has nothing (emptied, or given up as a taker that never sounded).
    pub fn ended(&mut self) {
        if self.play.take().is_some() {
            self.owe();
        }
    }

    /// The car's connection, as the phone sees it (4.9): connecting takes effect at once,
    /// disconnecting after five seconds of staying so.
    pub fn car(&mut self, connected: bool, now_ms: u64) {
        self.clock = self.clock.max(now_ms);
        self.car.connected = connected;
        if connected {
            self.car.gone_since = None;
            if !self.car.in_car {
                self.car.in_car = true;
                self.owe();
                self.renew_at = None;
            }
        } else if self.car.in_car && self.car.gone_since.is_none() {
            self.car.gone_since = Some(now_ms);
        }
    }

    pub fn in_car(&self) -> bool {
        self.car.in_car
    }

    /// Time passed: the car's five seconds, the renewal, a held view's ten seconds.
    pub fn tick(&mut self, now_ms: u64) {
        self.clock = self.clock.max(now_ms);
        if self.car.gone_since.is_some_and(|since| now_ms >= since.saturating_add(CAR_GONE_MS)) {
            self.car = Car::default();
            self.owe();
            self.renew_at = None;
        }
        if self.renew_at.is_some_and(|at| now_ms >= at) && self.renewing() {
            self.owe();
        }
        if self.yield_again_at.is_some_and(|at| self.clock >= at) {
            self.yield_again();
        }
        if self.dropped.is_some_and(|dropped| now_ms >= dropped.at_ms.saturating_add(HELD_MS)) {
            self.dropped = None;
        }
    }

    /// The state has changed since it was last handed to the line. The first claim of an owed
    /// stretch (nothing owed before it, or nothing owed that claimed) anchors the hold, by the
    /// rule's clock (C32); later claims before the hand-over keep that anchor (C34).
    fn owe(&mut self) {
        let claim = self.state().held_claim();
        if !self.owed {
            self.owed_at = None;
        }
        if claim.is_some() && self.owed_at.is_none() {
            self.owed_at = Some(self.clock);
        }
        self.owed = true;
        self.owed_claim = claim;
    }

    /// A start that gives way has been claimed, the newest word names somebody else, and it has
    /// not been handed a stop. It goes on because the line said that the claim is out, or that it
    /// knows of none: the phone's report goes there by another thread, and the line may then
    /// withhold it, with nobody left to tell the player so (L28). An answer to a claim that is
    /// out ends this, as does a pause, another start or the end of the line.
    fn may_yield(&self) -> bool {
        self.stopping.get().is_none()
            && self.play.and_then(|play| play.gives_way).is_some_and(|way| way.claimed
                && self.newest().is_some_and(|word| word.device.is_some_and(|host| Some(host) != self.me)
                    && !word.away && word.n > way.under))
    }

    fn yield_again(&mut self) {
        self.yield_again_at = self.may_yield().then(|| self.clock.saturating_add(YIELD_AGAIN_MS));
    }

    fn renewing(&self) -> bool {
        self.car.in_car && self.play.is_some_and(|play| play.sounding)
    }

    /// The deadline for a locally held view while the line has no judge's word.
    pub fn held_view_deadline(&self) -> Option<u64> {
        self.dropped.map(|dropped| dropped.at_ms.saturating_add(HELD_MS))
    }

    /// When [`Rule::tick`] must next be called if nothing else happens first.
    pub fn next_deadline(&self) -> Option<u64> {
        [
            self.car.gone_since.map(|since| since.saturating_add(CAR_GONE_MS)),
            self.renew_at.filter(|_| self.renewing()),
            self.held_view_deadline(),
            self.hold_until(),
            self.yield_again_at.filter(|_| self.may_yield()),
        ].into_iter().flatten().min()
    }

    /// While a claim of the activation playing is owed here, less than [`OWED_HOLD_MS`] since
    /// it became owed (C32: no word restarts it): when the hold ends. Only once a word has
    /// come: before it, nothing can stop the device.
    fn hold_until(&self) -> Option<u64> {
        let play = self.play?;
        self.line.as_ref()?.newest.as_ref()?;
        let until = self.owed_at?.saturating_add(OWED_HOLD_MS);
        (self.has_owed_claim(play.act) && self.clock < until).then_some(until)
    }

    fn has_owed_claim(&self, act: Act) -> bool {
        self.owed && self.owed_claim == Some(act) && self.state().held_claim() == Some(act)
    }

    /// How this device stands now.
    pub fn state(&self) -> State {
        // An activation whose stop is being carried out is claimed no more.
        let stopping = self.stopping.get().is_some_and(|stop| self.play.is_some_and(|play| play.act == stop.act));
        match self.play {
            Some(play) => State {
                act: Some(play.act),
                sounding: play.sounding && !stopping,
                holding: play.holding && !play.sounding && !stopping,
                car: self.car.in_car,
                deliberate: play.deliberate,
                leaving: self.leave,
                started_at_ms: Some(play.started_ms),
                gives_way: play.gives_way.zip(self.line())
                    .map(|(way, line)| LineGivesWay { line, under: way.under, before: way.before }),
            },
            None => State { car: self.car.in_car, leaving: self.leave, ..State::default() },
        }
    }

    /// Whether the state has changed since it was last handed to the line (or a renewal is
    /// due). It is handed over whatever the line's judging: the line holds it, and sends it
    /// first thing once it judges (4.10).
    pub fn owed(&self) -> bool {
        // A claim handed over and withdrawn since (a stop handed to the player) is owed.
        self.owed || (self.claimed && !self.state().claims())
    }

    /// The state to hand the line now, if it is owed; it is no longer owed once taken.
    pub fn report(&mut self, now_ms: u64) -> Option<State> {
        self.clock = self.clock.max(now_ms);
        if !self.owed() {
            return None;
        }
        self.owed = false;
        self.renew_at = self.renewing().then(|| now_ms.saturating_add(RENEW_MS));
        let state = self.state();
        self.reported = state.act.is_some();
        self.claimed = state.claims();
        if self.claimed {
            self.last_claimed = state.act;
            if let Some(way) = self.play.as_mut().and_then(|play| play.gives_way.as_mut()) {
                way.claimed = true;
            }
        }
        self.yield_again();
        Some(state)
    }

    /// Hand the owed report, if any, to the line.
    pub fn report_to(&mut self, line: &mut dyn HostLine, now_ms: u64) {
        if let Some(state) = self.report(now_ms) {
            line.report(state);
        }
    }

    /// The state handed over just before the device closes its line on purpose (4.2, 4.8).
    pub fn leaving(&self) -> State {
        State { leaving: true, ..self.state() }
    }

    /// The app closes its line on purpose (quit, sign-out; the lead's ruling of 1 Dec): from
    /// now until the next socket's Ready, the state handed over says `leaving`. Safe to call
    /// twice: the same state again.
    pub fn leave(&mut self) -> State {
        self.leave = true;
        self.left = None;
        self.owe();
        self.leaving()
    }

    /// The current line, if any.
    pub fn line(&self) -> Option<LineId> {
        self.line.as_ref().map(|current| current.id)
    }

    pub fn judging(&self) -> Judging {
        self.line.as_ref().map_or(Judging::Waiting, |current| current.judging)
    }

    /// Whether this device's line is up at all.
    pub fn has_line(&self) -> bool {
        self.line.is_some()
    }

    fn newest(&self) -> Option<&Word> {
        self.line.as_ref().filter(|current| current.judging == Judging::Yes)?.newest.as_ref()
    }

    /// The stopping rule (the lead's ruling 1): the activation now playing is to stop when
    /// the newest word on the current line does not name this device the host under it, and
    /// that word's `seen` is at or past the latest report on this line that claimed it, read
    /// from the line client's record as it stands now. An unwritten claim defers a stop.
    /// When a word names a host, the deferral is bounded to limit overlap. Under Nobody,
    /// the recovered claim can wait for the write without silencing the only player.
    ///
    /// A start carried out for another device needs no claim to be stopped (L28), but the word
    /// must have seen the last claim made here, for the start before it: the judge may give this
    /// device the music for that one, and stop the other. Its own claim, if it was handed over,
    /// must be taken back from the line first ([`ClaimHold::TakeBack`]), so whoever is told of a
    /// stop here carries it out. A host whose line is down (`away`) does not stop it: that seat
    /// is open to whoever plays.
    pub fn due(&self, latest_claim: LatestClaim<'_>) -> Option<Stop> {
        let play = self.play?;
        let current = self.line.as_ref()?;
        let word = current.newest.as_ref()?;
        let stop = Stop { act: play.act, holding: play.holding && !play.sounding, lost: play.lost() };
        let elsewhere = word.device.is_some_and(|host| Some(host) != self.me);
        if elsewhere && !word.away && let Some(way) = play.gives_way && word.n > way.under
            && way.before.and_then(|act| latest_claim(current.id, act, ClaimHold::UntilWritten))
                .is_none_or(|claim| word.seen >= claim)
            && (!way.claimed || latest_claim(current.id, play.act, ClaimHold::TakeBack)
                .is_some_and(|claim| word.seen >= claim))
        {
            return Some(stop);
        }
        if play.sounding && elsewhere
            && latest_claim(current.id, play.act, ClaimHold::GiveWay) == Some(0)
        {
            return Some(stop);
        }
        let hold = if word.device.is_none() {
            if self.has_owed_claim(play.act) {
                return None;
            }
            ClaimHold::UntilWritten
        } else {
            if self.hold_until().is_some() {
                return None;
            }
            ClaimHold::Bounded
        };
        let claim = latest_claim(current.id, play.act, hold)?;
        let named = word.device.is_some() && word.device == self.me && word.act == Some(play.act);
        (word.seen >= claim && !named).then_some(stop)
    }

    /// The stopping rule without the owed claim's hold: for the harness's H7 (C31 round 2).
    #[cfg(test)]
    pub fn due_unheld(&self, latest_claim: LatestClaim<'_>) -> Option<Stop> {
        let play = self.play?;
        let current = self.line.as_ref()?;
        let word = current.newest.as_ref()?;
        let claim = latest_claim(current.id, play.act, ClaimHold::Bounded)?;
        let named = word.device.is_some() && word.device == self.me && word.act == Some(play.act);
        (word.seen >= claim && !named).then_some(Stop { act: play.act, holding: play.holding && !play.sounding, lost: play.lost() })
    }

    /// The player's turn: checked again against the activation playing now. The stopped
    /// activation is retired (the writer's fence, in memory) and the device reports it has
    /// none; the app ends the player's intent as nobody's choice, and only then writes
    /// "handed on" to disk.
    pub fn turn(&mut self, latest_claim: LatestClaim<'_>) -> Option<Stop> {
        let stop = self.due(latest_claim)?;
        self.play = None;
        if self.retired.len() == RETIRED_KEPT {
            self.retired.pop_front();
        }
        self.retired.push_back(stop.act);
        self.owe();
        Some(stop)
    }

    /// The stop is handed to the player (`LiveDevice::host_stop_due`): from now its activation
    /// is not claimed, and it commits when the player has stopped.
    pub fn hand_stop(&self, stop: Stop) {
        self.stopping.set(Some(stop));
    }

    /// The stop handed to the player and not finished yet.
    pub fn stopping(&self) -> Option<Stop> {
        self.stopping.get()
    }

    /// The player declined the stop: the claim resumes, and the stop may be handed again.
    pub fn stop_declined(&mut self, act: Act) {
        if self.stopping.get().is_some_and(|stop| stop.act == act) {
            self.stopping.set(None);
            self.owe();
        }
    }

    /// The player has stopped the activation it was handed: committed, whatever arrived
    /// meanwhile (a new claim, a new word).
    pub fn stop_finished(&mut self, act: Act) -> Option<Stop> {
        let stop = self.stopping.get().filter(|stop| stop.act == act)?;
        self.commit_stop(stop);
        Some(stop)
    }

    fn commit_stop(&mut self, stop: Stop) {
        self.stopping.set(None);
        if self.play.is_some_and(|play| play.act == stop.act) {
            self.play = None;
        }
        if !self.retired.contains(&stop.act) {
            if self.retired.len() == RETIRED_KEPT {
                self.retired.pop_front();
            }
            self.retired.push_back(stop.act);
        }
        self.owe();
    }

    /// The writer's fence: this activation was stopped by the word, and must not save.
    pub fn retired(&self, act: Act) -> bool {
        self.retired.contains(&act)
    }

    /// The activation playing (or held) now.
    pub fn act(&self) -> Option<Act> {
        self.play.map(|play| play.act)
    }

    pub fn authority(&self) -> Authority {
        match self.newest() {
            None => Authority::Unknown,
            Some(Word { device: Some(device), act: Some(act), away, car, .. }) => {
                Authority::Host { device: *device, act: *act, away: *away, car: *car }
            }
            Some(_) => Authority::Nobody,
        }
    }

    pub fn shown(&self) -> Shown {
        if self.car.in_car {
            return Shown::Nobody;
        }
        let shown = match self.authority() {
            Authority::Host { device, .. } if Some(device) == self.me => Shown::Here,
            Authority::Host { device, away: true, .. } => Shown::Held { device },
            Authority::Host { device, car, .. } => Shown::There { device, car },
            Authority::Nobody => Shown::Nobody,
            // The own line is down (or the new one has had no word yet) while another
            // device was the host: held for the server's ten seconds, not "nobody", so a
            // follower's Play does not start a second device meanwhile.
            Authority::Unknown => match self.dropped.filter(|_| self.judging() != Judging::No) {
                Some(dropped) => Shown::Held { device: dropped.host },
                None => Shown::Nobody,
            },
        };
        // Sounding, holding or starting an activation of its own not handed a stop: this
        // device, not the host the word or a dropped line remembers (C26).
        match shown {
            Shown::There { .. } | Shown::Held { .. } if self.own_start() => Shown::Here,
            shown => shown,
        }
    }

    fn own_start(&self) -> bool {
        self.play.is_some_and(|play| (play.sounding || play.holding || play.under_way)
            && self.stopping.get().is_none_or(|stop| stop.act != play.act))
    }

    /// The command fence (4.5), checked at admission and again at the final apply.
    pub fn admits(&self, asked: Asked) -> Result<(), NotHost> {
        let Some(word) = self.newest() else { return Err(NotHost) };
        // `start` and `adopt` are their own cases, ahead of "this device is the host": a
        // `start` only when the word names nobody, an `adopt` only from the host it names.
        let allowed = match (word.device, asked) {
            (host, Asked::Start) => host.is_none(),
            (host, Asked::Adopt { from }) => host == Some(from) && Some(from) != self.me,
            (Some(host), Asked::Other) => Some(host) == self.me,
            (None, Asked::Other) => false,
        };
        if allowed { Ok(()) } else { Err(NotHost) }
    }

    /// Where a press here goes (4.6, 4.9).
    pub fn route(&self, pressed: Pressed) -> Route {
        match (self.shown(), pressed) {
            (Shown::Nobody | Shown::Here, _) => Route::Here,
            (Shown::There { device, .. }, _) => Route::Host(device),
            (Shown::Held { .. }, Pressed::Transport) => Route::Disabled,
            (Shown::Held { .. }, Pressed::Song) => Route::Here,
        }
    }

    /// Before a press that would start the host is sent: a paused host that says it cannot
    /// be started from elsewhere gets the words and the offer at once (3.1).
    pub fn before_start(&self, host: DeviceId, host_can_start: bool, host_sounding: bool) -> Option<Notice> {
        (!host_can_start && !host_sounding).then(|| Notice { trouble: Trouble::CannotStart, host, offer: self.offer() })
    }

    /// A press sent to the host is resolved once (4.6). `starts`: Play, or a tapped song or
    /// list. None: nothing to say (done, or a press that does not start was refused and the
    /// view puts itself right).
    pub fn resolve(&self, host: DeviceId, reply: Reply, starts: bool) -> Option<Notice> {
        let trouble = match reply {
            Reply::Done => return None,
            Reply::Refused if !starts => return None,
            Reply::Refused => Trouble::CouldNot,
            Reply::NotDelivered => Trouble::DidNotGet,
            Reply::NoAnswer => Trouble::NotAnswering,
        };
        Some(Notice { trouble, host, offer: self.offer() })
    }

    /// The offer is not shown while the newest word says the host holds the car's lease; it is
    /// asked again of every newest word, so it appears when a lease lapses.
    pub fn offer(&self) -> bool {
        !matches!(self.authority(), Authority::Host { car: true, .. })
    }

    /// The host this device may ask for its queue to take the music (4.7): another device
    /// named by the authority.
    pub fn may_take_from(&self) -> Option<DeviceId> {
        match self.authority() {
            Authority::Host { device, .. } if Some(device) != self.me => Some(device),
            _ => None,
        }
    }

    /// Whether this device may give its music to another (4.7): it is the host.
    pub fn may_give(&self) -> bool {
        matches!(self.authority(), Authority::Host { device, .. } if Some(device) == self.me)
    }

    /// PH1: whose music was left here (a restart, a quit or a sign-out of the host): the
    /// device the newest naming word named, while the newest word names nobody. Never this
    /// device, and none in the car or while this device starts or holds music of its own
    /// (that is shown, not someone's left music). It changes nothing in who holds the turn
    /// or where a press goes: it is what the device list offers to take ("This phone").
    pub fn left_by(&self) -> Option<DeviceId> {
        if self.car.in_car || self.own_start() || self.authority() != Authority::Nobody {
            return None;
        }
        let generation = self.line.as_ref().map(|current| current.id.account_generation);
        self.left.filter(|(left, of)| Some(*left) != self.me && Some(*of) == generation).map(|(left, _)| left)
    }

    /// PH1: linking was switched off: the music left here is forgotten.
    pub fn forget_left(&mut self) {
        self.left = None;
    }

    /// Stage A's list of devices (3.1): rows other than this device are tappable only when
    /// this device is the host or nobody is. Never in a held view.
    pub fn may_pick(&self) -> bool {
        matches!(self.authority(), Authority::Nobody) || self.may_give()
    }
}

#[cfg(test)]
pub(crate) mod recovery_overlap;

#[cfg(test)]
mod tests;
