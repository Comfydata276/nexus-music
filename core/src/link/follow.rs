//! "Following my PC": whether a phone that has left the screen goes on showing the PC it
//! follows, what it shows, and which presses on that display may still reach the PC (slice F1).
//!
//! A pure decision. [`Follow::on`] takes one fact and the time, and returns what to do, in
//! order; [`Follow::showing`] is what is shown. It starts no service and posts nothing: what
//! does is its host (a service of its own in F1), and the host decides nothing. Nothing here
//! may touch, wait for or speak for the phone's own player, or the car.
//!
//! **One PC, one visit.** An episode begins only with the app on screen, follows the PC that
//! was the host then, and is never repaired: the first doubt ends it, and nothing begins again
//! until the app is next *brought* on screen. There is no saved intention, retry or recovery.
//!
//! What the facts must be (each has one writer, and is handed in on one thread):
//! - [`Fence`]: the numbers only rise. `cut` rises each time any blocker is set **and** each
//!   time one is cleared, so a blocker that came and went between two facts still ends it.
//! - [`Turn`]: a finished link turn, stamped with the fence read **before** the turn took its
//!   input. `until_ms`: when the PC's word lapses if no newer turn comes.
//! - a *life* is one life of the hosting service. The caller gives a first number no earlier
//!   run of the app can have used, so that a tap from before a restart names no life here,
//!   and takes down what an earlier run left showing before it makes a [`Follow`].
//! - life and revision together name one thing put up, for good: neither is ever used twice.

use super::device::LivePeer;
use crate::nexus::account::DeviceId;

/// Whose phone this is and what has come between: the account, the server sign-in (its door),
/// and the count of blockers set and cleared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fence {
    pub account: u64,
    pub door: u64,
    pub cut: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Car {
    Away,
    Here,
    /// Not read yet, or unreadable: taken as present.
    #[default]
    Unknown,
}

/// What keeps the phone from following, as things stand.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Blocks {
    pub signed_out: bool,
    pub offline: bool,
    pub link_off: bool,
    /// Music of the phone's own: asked for, starting or playing.
    pub local: bool,
    /// Swiped from Recents, until the app is opened again.
    pub recents: bool,
    pub car: Car,
}

impl Blocks {
    fn why(&self) -> Option<Over> {
        let named = [
            (self.signed_out, Over::SignedOut),
            (self.offline, Over::Offline),
            (self.link_off, Over::LinkOff),
            (self.local, Over::PlaysHere),
            (self.recents, Over::Swiped),
            (self.car != Car::Away, Over::Car),
        ];
        named.into_iter().find_map(|(blocked, why)| blocked.then_some(why))
    }
}

/// One playing of one song in the PC's queue: what a button was drawn over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Occurrence {
    pub queue_number: u64,
    /// The song's id; empty while only its title is known.
    pub entry: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Play,
    Pause,
    Next,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Controls {
    pub play: bool,
    pub pause: bool,
    pub next: bool,
}

impl Controls {
    pub fn has(self, control: Control) -> bool {
        match control {
            Control::Play => self.play,
            Control::Pause => self.pause,
            Control::Next => self.next,
        }
    }
}

/// The PC that is the host, as a link turn left it.
#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    pub pc: DeviceId,
    pub name: String,
    /// Where a press on it goes now. None while the PC is away or the phone's own line is
    /// down: shown without controls until the turn lapses.
    pub aim: Option<LivePeer>,
    pub occurrence: Occurrence,
    pub song: String,
    pub artist: String,
    pub duration_ms: u64,
    pub playing: bool,
    /// Where the song was, at `at_ms` on the link's clock.
    pub position_ms: u64,
    pub at_ms: u64,
    /// What the PC permits now; in a [`Render`], the buttons there are to be.
    pub controls: Controls,
}

impl Host {
    /// With only the controls that can be buttons now.
    fn with_buttons(mut self) -> Self {
        let Controls { play, pause, next } = self.controls;
        let reached = self.aim.is_some();
        self.controls = Controls {
            play: reached && play && !self.playing,
            pause: reached && pause && self.playing,
            next: reached && next,
        };
        self
    }

    /// Whether `next` is anything new to say. The place in the song alone is not: a card keeps
    /// its own clock, so only a seek is (and a paused row shows no place).
    fn differs(&self, next: &Host) -> bool {
        let same_place = Host { position_ms: self.position_ms, at_ms: self.at_ms, ..next.clone() };
        let reached = self.position_ms.saturating_add(next.at_ms.saturating_sub(self.at_ms));
        same_place != *self || next.playing && reached.abs_diff(next.position_ms) > SEEK_MS
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub fence: Fence,
    pub seq: u64,
    pub until_ms: u64,
    /// None: no other device is the host.
    pub host: Option<Host>,
}

/// A press on a button of the display, as the button was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Press {
    /// Rises with each press delivered: one press is acted on once.
    pub tap: u64,
    pub life: u64,
    pub revision: u64,
    pub occurrence: Occurrence,
    pub aim: LivePeer,
    pub control: Control,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The app is on screen, or is not.
    Screen(bool),
    May { fence: Fence, blocks: Blocks },
    Turn(Turn),
    /// The service of this life holds its foreground, with its plain row.
    Up { life: u64 },
    /// Every write of this revision has been made (`ok`), or one failed or is uncertain.
    Written { life: u64, revision: u64, ok: bool },
    /// The service could not start, was refused its foreground, or met any other error.
    Failed { life: u64 },
    /// The service has ended and everything it showed is **seen** to be gone. Never said on a
    /// guess: until it is, nothing new begins.
    Gone { life: u64 },
    Press(Press),
    /// Only the time: see [`Follow::next_deadline_ms`].
    Tick,
}

/// What the display is to say. The plain row is always up; the card only while the PC plays.
/// The buttons are on the card while it plays and on the row while it is paused.
#[derive(Debug, Clone, PartialEq)]
pub struct Render {
    pub life: u64,
    /// New for each change a person could see or a press could rest on.
    pub revision: u64,
    pub host: Host,
}

/// Why an episode ended, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over {
    SignedOut,
    Offline,
    LinkOff,
    PlaysHere,
    Swiped,
    Car,
    /// Something came and went, or a turn was made under another fence.
    Cut,
    /// The app left the screen before the service was up.
    NeverUp,
    /// No other device is the host.
    NoHost,
    AnotherPc,
    Lapsed,
    WriteFailed,
    ServiceFailed,
    ServiceGone,
}

/// To be carried out in order. A press is only ever sent by `Send`.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Start the service of this life and take its foreground with the plain row (no buttons).
    Start(Render),
    /// The link has this one more reason to stay open, or has it no longer.
    Hold(bool),
    /// Take the card and its session away.
    NoCard { life: u64 },
    /// Write the plain row (its buttons only when not `playing`).
    Row(Render),
    /// Write the card.
    Card(Render),
    Send { control: Control, aim: LivePeer, occurrence: Occurrence },
    /// Take down all this life has put up, and end it. Answered by `Gone`, once seen.
    Stop { life: u64, why: Over },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Showing {
    Off,
    Playing(Render),
    Paused(Render),
}

/// A seek on the PC: further than this from where the shown clock has got to.
const SEEK_MS: u64 = 2_000;

#[derive(Debug)]
struct Episode {
    fence: Fence,
    pc: DeviceId,
    up: bool,
    card: bool,
    /// The revision last handed out to be written, and the last one seen written.
    asked: u64,
    written: u64,
    tap: u64,
    now: Render,
}

#[derive(Debug)]
pub struct Follow {
    next_life: u64,
    revision: u64,
    visible: bool,
    /// The app has come on screen since the last episode ended.
    visit: bool,
    fence: Fence,
    blocks: Blocks,
    turn: Option<Turn>,
    on: Option<Episode>,
    /// The life told to stop that has not been seen gone.
    leaving: Option<u64>,
}

impl Follow {
    pub fn new(first_life: u64) -> Self {
        Self {
            next_life: first_life, revision: 0, visible: false, visit: false, fence: Fence::default(),
            blocks: Blocks::default(), turn: None, on: None, leaving: None,
        }
    }

    pub fn on(&mut self, event: Event, now_ms: u64) -> Vec<Effect> {
        let mut out = Vec::new();
        let mut press = None;
        match event {
            Event::Screen(visible) => {
                self.visit |= visible && !self.visible;
                self.visible = visible;
            }
            Event::May { fence, blocks } if fence >= self.fence => {
                (self.fence, self.blocks) = (fence, blocks);
            }
            Event::Turn(turn) if turn.fence >= self.fence && self.newer(&turn) => self.turn = Some(turn),
            Event::Up { life } => if let Some(on) = self.life(life) {
                on.up = true;
            }
            Event::Written { life, revision, ok } => if let Some(on) = self.life(life) {
                on.written = revision;
                if !ok {
                    self.end(Over::WriteFailed, &mut out);
                }
            }
            Event::Failed { life } => if self.life(life).is_some() {
                self.end(Over::ServiceFailed, &mut out);
            }
            Event::Gone { life } => {
                if self.life(life).is_some() {
                    self.end(Over::ServiceGone, &mut out);
                    out.retain(|effect| !matches!(effect, Effect::Stop { .. }));
                }
                self.leaving.take_if(|leaving| *leaving == life);
            }
            Event::Press(made) => press = Some(made),
            Event::Tick | Event::May { .. } | Event::Turn(_) => {}
        }
        self.settle(now_ms, &mut out);
        out.extend(press.and_then(|press| self.press(press)));
        out
    }

    pub fn showing(&self) -> Showing {
        match &self.on {
            Some(on) if on.up && on.now.host.playing => Showing::Playing(on.now.clone()),
            Some(on) if on.up => Showing::Paused(on.now.clone()),
            _ => Showing::Off,
        }
    }

    /// When a `Tick` is due if nothing else comes first.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.on.as_ref().and(self.turn.as_ref()).map(|turn| turn.until_ms)
    }

    fn newer(&self, turn: &Turn) -> bool {
        self.turn.as_ref().is_none_or(|last| turn.seq > last.seq)
    }

    fn life(&mut self, life: u64) -> Option<&mut Episode> {
        self.on.as_mut().filter(|on| on.now.life == life)
    }

    /// The whole decision, from the facts as they now stand.
    fn settle(&mut self, now_ms: u64, out: &mut Vec<Effect>) {
        if let Some(why) = self.on.as_ref().and_then(|on| self.over(on, now_ms)) {
            return self.end(why, out);
        }
        let current = self.turn.as_ref().filter(|turn| turn.fence == self.fence && now_ms < turn.until_ms);
        let Some(host) = current.and_then(|turn| turn.host.clone()).map(Host::with_buttons) else { return };
        if let Some(on) = self.on.as_mut() {
            if on.now.host.differs(&host) {
                self.revision += 1;
                on.now = Render { life: on.now.life, revision: self.revision, host };
            }
            if on.up && on.asked != on.now.revision {
                if on.asked == 0 {
                    out.push(Effect::Hold(true));
                }
                on.asked = on.now.revision;
                // The old buttons go before anything new is drawn.
                if on.card && !on.now.host.playing {
                    out.push(Effect::NoCard { life: on.now.life });
                }
                out.push(Effect::Row(on.now.clone()));
                if on.now.host.playing {
                    out.push(Effect::Card(on.now.clone()));
                }
                on.card = on.now.host.playing;
            }
        } else if self.visible && self.visit && self.leaving.is_none() && self.blocks.why().is_none() && host.aim.is_some() {
            self.revision += 1;
            let (life, pc) = (self.next_life, host.pc);
            self.next_life += 1;
            let now = Render { life, revision: self.revision, host };
            out.push(Effect::Start(now.clone()));
            let fence = self.fence;
            self.on = Some(Episode { fence, pc, up: false, card: false, asked: 0, written: 0, tap: 0, now });
        }
    }

    fn over(&self, on: &Episode, now_ms: u64) -> Option<Over> {
        if let Some(why) = self.blocks.why() {
            return Some(why);
        }
        if !on.up && !self.visible {
            return Some(Over::NeverUp);
        }
        let turn = self.turn.as_ref().filter(|turn| turn.fence == on.fence && self.fence == on.fence);
        let Some(turn) = turn else { return Some(Over::Cut) };
        match &turn.host {
            None => Some(Over::NoHost),
            Some(host) if host.pc != on.pc => Some(Over::AnotherPc),
            Some(_) => (now_ms >= turn.until_ms).then_some(Over::Lapsed),
        }
    }

    fn end(&mut self, why: Over, out: &mut Vec<Effect>) {
        let Some(on) = self.on.take() else { return };
        self.visit = false;
        self.leaving = Some(on.now.life);
        if on.asked != 0 {
            out.push(Effect::Hold(false));
        }
        out.push(Effect::Stop { life: on.now.life, why });
    }

    /// Asked after `settle`: an episode still here has its PC's word, its fence and no blocker.
    fn press(&mut self, press: Press) -> Option<Effect> {
        let on = self.life(press.life)?;
        let shown = &on.now;
        let holds = press.revision == shown.revision
            && on.written == shown.revision
            && press.tap > on.tap
            && press.occurrence == shown.host.occurrence
            && Some(press.aim) == shown.host.aim
            && shown.host.controls.has(press.control);
        if !holds {
            return None;
        }
        on.tap = press.tap;
        Some(Effect::Send { control: press.control, aim: press.aim, occurrence: press.occurrence })
    }
}

#[cfg(test)]
mod tests;
