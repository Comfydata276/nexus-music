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

use std::collections::VecDeque;

use crate::nexus::{
    account::DeviceId,
    client::LineId,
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

/// "This is my state now", for the line client to report (4.2). Only the latest unsent one
/// matters, and the line paces the reports: hand it over every time it changes. (C21's
/// `LineReport` has the same members; this becomes that type when C21 is merged.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct State {
    pub act: Option<Act>,
    pub sounding: bool,
    /// A paused move, or a pick held paused (the lead's ruling 2). Never with `sounding`.
    pub holding: bool,
    pub car: bool,
    pub deliberate: bool,
    pub leaving: bool,
    /// The instant the start was made, on the clock that counts through sleep: the age is
    /// worked out from it when the frame is written. None with no activation.
    pub started_at_ms: Option<u64>,
}

impl State {
    /// The report claims its activation: as sounding, or as holding.
    pub fn claims(&self) -> bool {
        self.act.is_some() && (self.sounding || self.holding)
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

/// The line's record of its claims (the lead's ruling of 21:30): for each activation, the
/// number of the latest report written on this socket that claimed it, as sounding or as
/// holding. It is kept by the line client, recorded at the write, and handed up with each
/// word; the link reads the record as last handed up and keeps none of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Claims(Vec<(Act, u64)>);

impl Claims {
    /// The line records a report written under `seq` that claims `act`.
    pub fn claimed(&mut self, act: Act, seq: u64) {
        match self.0.iter_mut().find(|(known, _)| *known == act) {
            Some((_, at)) => *at = (*at).max(seq),
            None => self.0.push((act, seq)),
        }
    }

    /// The latest report on this socket that claimed `act`.
    pub fn latest(&self, act: Act) -> Option<u64> {
        self.0.iter().find(|(known, _)| *known == act).map(|(_, at)| *at)
    }
}

impl From<&[(Act, u64)]> for Claims {
    fn from(claims: &[(Act, u64)]) -> Self {
        let mut record = Claims::default();
        for (act, seq) in claims {
            record.claimed(*act, *seq);
        }
        record
    }
}

/// What the line hands up, strictly in order (C21). Until C21's final shape lands this is
/// C22's own, with the same meaning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    /// A socket that asked for words had Ready. It does not judge until its first word.
    Ready(LineId),
    /// No word came within five seconds of Ready: this server does not judge, for now (4.10).
    /// A late first word on the same socket still turns judging on (the lead's ruling of
    /// 21:30); judging never turns off on the same socket.
    NotJudging(LineId),
    /// A word from the server on that line, with the line's claim record as it stands.
    Word { line: LineId, word: Word, claims: Claims },
    /// The line's claim record as it stands, when the line hands it up between words.
    Claims { line: LineId, claims: Claims },
    /// The line closed.
    Closed(LineId),
}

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
    /// This device is the host.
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Playing {
    act: Act,
    started_ms: u64,
    deliberate: bool,
    sounding: bool,
    holding: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Current {
    id: LineId,
    judging: Judging,
    newest: Option<Word>,
    /// The line's claim record, as it last handed it up.
    claims: Claims,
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
    me: DeviceId,
    line: Option<Current>,
    dropped: Option<Dropped>,
    play: Option<Playing>,
    car: Car,
    retired: VecDeque<Act>,
    owed: bool,
    /// The last state handed to the line named an activation.
    reported: bool,
    renew_at: Option<u64>,
}

fn newer(line: LineId, than: LineId) -> bool {
    (line.account_generation, line.line_generation) > (than.account_generation, than.line_generation)
}

impl Rule {
    pub fn new(me: DeviceId) -> Self {
        Self { me, line: None, dropped: None, play: None, car: Car::default(), retired: VecDeque::new(), owed: false, reported: false, renew_at: None }
    }

    pub fn me(&self) -> DeviceId {
        self.me
    }

    fn current(&self, line: LineId) -> Option<&Current> {
        self.line.as_ref().filter(|current| current.id == line)
    }

    /// What the line heard. A word or a write for a line that is not current changes nothing.
    pub fn heard(&mut self, heard: Heard, now_ms: u64) {
        match heard {
            Heard::Ready(line) => {
                if self.line.as_ref().is_none_or(|current| newer(line, current.id)) {
                    if let Some(old) = self.line.take() {
                        self.drop_line(old, now_ms);
                    }
                    self.line = Some(Current { id: line, judging: Judging::Waiting, newest: None, claims: Claims::default() });
                }
            }
            Heard::NotJudging(line) => {
                if let Some(current) = self.line.as_mut().filter(|current| current.id == line && current.judging == Judging::Waiting) {
                    current.judging = Judging::No;
                    self.dropped = None;
                }
            }
            Heard::Word { line, word, claims } => {
                let Some(current) = self.line.as_mut().filter(|current| current.id == line) else { return };
                current.claims = claims;
                if current.newest.as_ref().is_some_and(|newest| word.n <= newest.n) {
                    return;
                }
                // The first word, even after the five seconds, turns judging on.
                current.judging = Judging::Yes;
                current.newest = Some(word);
                self.dropped = None;
            }
            Heard::Claims { line, claims } => {
                if let Some(current) = self.line.as_mut().filter(|current| current.id == line) {
                    current.claims = claims;
                }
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
        let host = old.newest.and_then(|word| word.device).filter(|host| *host != self.me);
        self.dropped = host.map(|host| Dropped { at_ms: now_ms, host });
    }

    /// A new activation (4.1): a press here, a command carried out here that starts sound or
    /// different music, a move taken, the car. `started_ms` is when the person pressed (a
    /// take) or when this device began to carry the command out. `paused`: a paused move or
    /// a pick held paused, which holds. A new press is not reported until it sounds, unless
    /// it holds; but if the last report named an activation, the server's picture of this
    /// device names one it no longer holds (that sound has stopped, or that hold or pause is
    /// over), and the new one is reported at once (4.2; the model's M1 and M2).
    pub fn activate(&mut self, act: Act, started_ms: u64, deliberate: bool, paused: bool) {
        self.play = Some(Playing { act, started_ms, deliberate, sounding: false, holding: paused });
        if paused || self.reported {
            self.owed = true;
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
            self.owed = true;
            self.renew_at = None;
        }
    }

    /// The person paused here, or the player's intent to play ended. The activation stays,
    /// not sounding and not holding.
    pub fn paused(&mut self) {
        if let Some(play) = self.play.as_mut()
            && (play.sounding || play.holding)
        {
            play.sounding = false;
            play.holding = false;
            self.owed = true;
        }
    }

    /// The player has nothing (emptied, or given up as a taker that never sounded).
    pub fn ended(&mut self) {
        if self.play.take().is_some() {
            self.owed = true;
        }
    }

    /// The car's connection, as the phone sees it (4.9): connecting takes effect at once,
    /// disconnecting after five seconds of staying so.
    pub fn car(&mut self, connected: bool, now_ms: u64) {
        self.car.connected = connected;
        if connected {
            self.car.gone_since = None;
            if !self.car.in_car {
                self.car.in_car = true;
                self.owed = true;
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
        if self.car.gone_since.is_some_and(|since| now_ms >= since.saturating_add(CAR_GONE_MS)) {
            self.car = Car::default();
            self.owed = true;
            self.renew_at = None;
        }
        if self.renew_at.is_some_and(|at| now_ms >= at) && self.renewing() {
            self.owed = true;
        }
        if self.dropped.is_some_and(|dropped| now_ms >= dropped.at_ms.saturating_add(HELD_MS)) {
            self.dropped = None;
        }
    }

    fn renewing(&self) -> bool {
        self.car.in_car && self.play.is_some_and(|play| play.sounding)
    }

    /// When [`Rule::tick`] must next be called if nothing else happens first.
    pub fn next_deadline(&self) -> Option<u64> {
        [
            self.car.gone_since.map(|since| since.saturating_add(CAR_GONE_MS)),
            self.renew_at.filter(|_| self.renewing()),
            self.dropped.map(|dropped| dropped.at_ms.saturating_add(HELD_MS)),
        ].into_iter().flatten().min()
    }

    /// How this device stands now.
    pub fn state(&self) -> State {
        match self.play {
            Some(play) => State {
                act: Some(play.act),
                sounding: play.sounding,
                holding: play.holding && !play.sounding,
                car: self.car.in_car,
                deliberate: play.deliberate,
                leaving: false,
                started_at_ms: Some(play.started_ms),
            },
            None => State { act: None, sounding: false, holding: false, car: self.car.in_car, deliberate: false, leaving: false, started_at_ms: None },
        }
    }

    /// Whether the state has changed since it was last handed to the line (or a renewal is
    /// due). It is handed over whatever the line's judging: the line holds it, and sends it
    /// first thing once it judges (4.10).
    pub fn owed(&self) -> bool {
        self.owed
    }

    /// The state to hand the line now, if it is owed; it is no longer owed once taken.
    pub fn report(&mut self, now_ms: u64) -> Option<State> {
        if !self.owed() {
            return None;
        }
        self.owed = false;
        self.renew_at = self.renewing().then(|| now_ms.saturating_add(RENEW_MS));
        let state = self.state();
        self.reported = state.act.is_some();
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
    /// that word's `seen` is at or past the latest report on this line that claimed it (read
    /// from the line's record).
    pub fn due(&self) -> Option<Stop> {
        let play = self.play?;
        let current = self.line.as_ref()?;
        let word = current.newest.as_ref()?;
        let claim = current.claims.latest(play.act)?;
        let named = word.device == Some(self.me) && word.act == Some(play.act);
        (word.seen >= claim && !named).then_some(Stop { act: play.act, holding: play.holding && !play.sounding })
    }

    /// The player's turn: checked again against the activation playing now. The stopped
    /// activation is retired (the writer's fence, in memory) and the device reports it has
    /// none; the app ends the player's intent as nobody's choice, and only then writes
    /// "handed on" to disk.
    pub fn turn(&mut self) -> Option<Stop> {
        let stop = self.due()?;
        self.play = None;
        if self.retired.len() == RETIRED_KEPT {
            self.retired.pop_front();
        }
        self.retired.push_back(stop.act);
        self.owed = true;
        Some(stop)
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
        match self.authority() {
            Authority::Host { device, .. } if device == self.me => Shown::Here,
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
        }
    }

    /// The command fence (4.5), checked at admission and again at the final apply.
    pub fn admits(&self, asked: Asked) -> Result<(), NotHost> {
        let Some(word) = self.newest() else { return Err(NotHost) };
        let allowed = match (word.device, asked) {
            (Some(host), _) if host == self.me => true,
            (None, Asked::Start) => true,
            (Some(host), Asked::Adopt { from }) => host == from,
            _ => false,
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

    /// The offer is not shown while the newest word says the host holds the car's lease.
    fn offer(&self) -> bool {
        !matches!(self.authority(), Authority::Host { car: true, .. })
    }

    /// The host this device may ask for its queue to take the music (4.7): another device
    /// named by the authority.
    pub fn may_take_from(&self) -> Option<DeviceId> {
        match self.authority() {
            Authority::Host { device, .. } if device != self.me => Some(device),
            _ => None,
        }
    }

    /// Whether this device may give its music to another (4.7): it is the host.
    pub fn may_give(&self) -> bool {
        matches!(self.authority(), Authority::Host { device, .. } if device == self.me)
    }

    /// Stage A's list of devices (3.1): rows other than this device are tappable only when
    /// this device is the host or nobody is. Never in a held view.
    pub fn may_pick(&self) -> bool {
        matches!(self.authority(), Authority::Nobody) || self.may_give()
    }
}

#[cfg(test)]
mod tests;
