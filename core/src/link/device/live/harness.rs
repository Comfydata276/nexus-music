//! A harness for the live device in one-host mode (C22, second round): two and three real
//! [`LiveDevice::one_host`] devices, the real judge (`nexus/host.rs`), and around them:
//!
//! - a stand-in for C21's line client, as far as one-host mode goes: it holds the latest state
//!   handed to it (a newer one replaces one not yet written), writes nothing on a socket before
//!   that socket's first word and the held state first thing after it, numbers reports per
//!   socket, and records at each write the latest report that claimed each activation, which
//!   the player's turn reads as `Client::line_claim_for_stop` would. (The real client needs its
//!   sign-in and permit machinery to run; this keeps only what one-host mode uses of it.)
//! - a stand-in player that buffers, sounds, stalls and recovers, can refuse a stop once, and
//!   can fail to sound;
//! - a scripted wire: every line (a device's reports, the server's words to it, the frames from
//!   one device to another) is a queue delivered in order, and the queues are delivered in any
//!   order between them. A line can close, reopen, and close before its replacement's Ready
//!   reaches the device.
//!
//! Seeded runs alternate stretches of random actions with rests: everything in flight is
//! delivered on healthy lines, and the properties of the judge's model are checked there. A
//! failing run prints its seed and its action list, shortened as far as it still fails.
//!
//! Each device has a clock of its own, a different one from its neighbour's, and a device can
//! sleep: its app and its player stand still, its clock and everybody else go on, and what is
//! sent to it waits in its line. How old a press may be is checked as each one is read (AGE).

use super::*;
use std::{cell::Cell, rc::Rc};
use crate::link::host::{Authority, ClaimHold, RivalRetirements, Shown, REPORT_WATCHDOG_MS, REPORT_WRITE_MS};
use crate::link::host::recovery_overlap::{FIRST_REOPEN_OVERLAP_MS, OLD_OVERLAP_MS, PLAYER_STOP_MS, REVIEW_GRANT_MS, TWO_RETIRED_OVERLAP_MS, successful_writes};
use crate::{
    link::{host::{Heard, Pressed, Route, State}, message::Entry, view::Press as Key},
    nexus::{
        account::{DeviceKind, Name, SessionId},
        host::{self as judge, Cause, Happened, Kept, LineId as JudgeLine},
        line::{Sound, Word},
        proto::Speaks,
    },
    holdings::{AlbumRef, SongRef},
};

const NEAR_MS: u64 = 3_000;

/// How far each device's clock is ahead of the world's: a day and a bit, nothing, an hour and
/// a bit. Nothing makes two devices' clocks agree.
const AHEAD_MS: [u64; 3] = [86_400_500, 0, 3_661_003];

/// A device that has slept this long does nothing more until it wakes: the server ends a line
/// that has been silent for 75 seconds.
const MOST_ASLEEP_MS: u64 = 55_000;

/// A press that waited this long in the line, and was in time, is counted as evidence.
const LONG_WAY_MS: u64 = 5_000;

/// C52: how far apart painted presses come: together, a quick double tap, and the walk's 60 ms.
const PRESS_GAPS: [u64; 3] = [0, 30, 60];

thread_local! {
    /// Actions left out of this thread's runs, to see past a failure already listed.
    static MASK: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn masked(name: &str) -> bool {
    MASK.with(|mask| mask.borrow().contains(&name))
}

fn trace() -> bool {
    std::env::var("NEXUS_HARNESS_TRACE").is_ok_and(|v| v == "1")
}

/// How a device's app stops its player for the word (4.4).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum StopStyle {
    /// `host_turn`, and the player stops at once.
    #[default]
    Sync,
    /// `host_turn`, and the player finishes stopping a step later (`FinishStop`).
    Async,
    /// `host_stop_due`, the stop handed to the player, finished a step later, then
    /// `host_stopped` (the calls W20 builds on).
    Split,
}

#[derive(Debug, Default)]
struct Player {
    queue: u64,
    intends: bool,
    sounding: bool,
    stalled: bool,
    holding: bool,
    /// Refuses the next stop (`Pause` or `Moved`), which the player interface allows.
    refuse_stop: bool,
    /// A Pause from another device was carried out here.
    paused_by_command: bool,
    style: StopStyle,
    /// A Jump (or a Play of what it holds) while sounding goes on sounding with no gap.
    gapless: bool,
    /// A stop handed to the player and not finished yet; with the activation it is for (split).
    stopping: bool,
    stop_requested_at: Option<u64>,
    stop_requests: usize,
    stop_act: Option<Act>,
    /// The host named by the word when the stop was handed over.
    stop_winner: Option<usize>,
    /// The stop was handed while the player was stalled: a stall-out, whatever it does
    /// before it finishes (C31 round 2, seed 102914).
    stop_stalled: bool,
    /// C52: the song now playing in this queue; Next moves it on, so a view of the song
    /// before a skip is a different song.
    song: u64,
    /// C52: how many commands were handed to the player, and what came of the last.
    carried: u64,
    last_carried: Option<Carried>,
}

const AHEAD: [&str; 2] = ["a1", "a2"];

impl Player {
    fn song_id(&self) -> String {
        format!("q{}s{}", self.queue, self.song)
    }

    /// New music loaded while a stop is still being finished: the stop was of what played
    /// before, and does not reach what plays now (C30, seed 105714). Core committed it when
    /// the new activation was made.
    fn overtake_stop(&mut self) {
        self.stopping = false;
        self.stop_requested_at = None;
        self.stop_act = None;
        self.stop_winner = None;
        self.stop_stalled = false;
    }
}

impl LivePlayer for Player {
    fn catch_up(&mut self) -> bool { false }
    fn facts(&self) -> LiveFacts {
        LiveFacts {
            queue_number: self.queue, playing: self.intends, sounding_queue: self.sounding.then_some(self.queue),
            can_set_volume: true, accepts_control: true,
        }
    }
    fn brief(&self) -> Brief {
        Brief { playing: self.intends, title: format!("q{}", self.queue), artist: "Pine Atlas".into() }
    }
    fn full(&self) -> Full {
        let entry = |id: &str| Entry { id: id.into(), title: id.into(), artist: "Pine Atlas".into(), duration: 200, ..Entry::default() };
        Full::fitted(10.0, Some(entry(&self.song_id())), AHEAD.iter().map(|id| entry(id)), AHEAD.len(), "Evening", false, 0, 0.5)
    }
    fn handed(&self) -> Handed {
        Handed::fitted(&["s0".into(), "a1".into(), "a2".into()], 0, 10.0, "Evening")
    }
    fn has_song(&self) -> bool { true }
    fn entry_at(&self, at: usize) -> Option<String> { AHEAD.get(at).map(|id| id.to_string()) }
    fn ahead(&self) -> Vec<String> { AHEAD.iter().map(|id| id.to_string()).collect() }
    fn to_come(&self) -> usize { AHEAD.len() }
    fn carry_out(&mut self, command: &Command, _: &Ready, _: Who) -> Carried {
        let carried = self.carry(command);
        self.carried += 1;
        self.last_carried = Some(carried);
        carried
    }
}

impl Player {
    fn carry(&mut self, command: &Command) -> Carried {
        let start = |player: &mut Player| {
            player.overtake_stop();
            player.intends = true;
            player.sounding = false;
            player.stalled = false;
            player.holding = false;
        };
        if matches!(command, Command::Moved) {
            self.stop_requests += 1;
        }
        match command {
            Command::Play if self.intends => Carried::AlreadySo,
            Command::Play => {
                start(self);
                Carried::Changed
            }
            Command::Pause | Command::Moved if self.refuse_stop => {
                self.refuse_stop = false;
                Carried::Refused
            }
            Command::Pause | Command::Moved if !self.intends && !self.holding => Carried::AlreadySo,
            // An asynchronous stop: handed over now, finished later.
            Command::Moved if self.style == StopStyle::Async => {
                self.stopping = true;
                self.stop_stalled = self.stalled;
                Carried::Changed
            }
            Command::Pause | Command::Moved => {
                self.paused_by_command |= matches!(command, Command::Pause);
                self.intends = false;
                self.sounding = false;
                self.stalled = false;
                self.holding = false;
                Carried::Changed
            }
            // A Jump starts the chosen song, paused or not (the Windows player does); a gapless
            // player that is sounding goes on sounding.
            Command::Jump { .. } if self.gapless && self.sounding => Carried::Changed,
            Command::Jump { .. } => {
                start(self);
                Carried::Changed
            }
            Command::Adopt(_) | Command::PlayThis(_) => {
                self.queue += 1;
                start(self);
                Carried::Changed
            }
            Command::AdoptPaused(_) => {
                self.queue += 1;
                self.overtake_stop();
                self.intends = false;
                self.sounding = false;
                // Music loaded paused: a stall of what played before is over (C30, seed 104235).
                self.stalled = false;
                self.holding = true;
                Carried::Changed
            }
            Command::Next => {
                self.song += 1;
                Carried::Changed
            }
            _ => Carried::Changed,
        }
    }
}

struct Everything;
impl Library for Everything {
    fn albums(&self) -> Box<dyn Iterator<Item = AlbumRef<'_>> + '_> { Box::new(std::iter::empty()) }
    fn songs(&self) -> Box<dyn Iterator<Item = SongRef<'_>> + '_> { Box::new(std::iter::empty()) }
    fn artists(&self) -> Box<dyn Iterator<Item = &str> + '_> { Box::new(std::iter::empty()) }
    fn has_songs(&self, ids: &[String]) -> Vec<bool> { ids.iter().map(|_| true).collect() }
}

#[derive(Debug, Clone)]
struct GrantedReport {
    sound: Sound,
    owed_since: u64,
    hold_from: Option<u64>,
    write_by: u64,
}

/// A device's socket, as the server and the line client see it.
#[derive(Debug)]
struct Sock {
    id: LineId,
    /// This socket's place at the server: new for every socket.
    place: PlaceId,
    judge: JudgeLine,
    /// The device has been handed this socket's Ready.
    ready: bool,
    /// The first word has come: the line client may write.
    judging: bool,
    /// The line client holds a state not yet written.
    owed: bool,
    owed_since: Option<u64>,
    /// The first recovered report on a fresh rival line is owed through receipt of its word.
    first_recovery_due: Option<u64>,
    granted: Option<GrantedReport>,
    seq: u64,
    claims: Vec<(Act, u64)>,
    up: VecDeque<Sound>,
    slot: Option<Word>,
    down: Option<Word>,
    /// The claim the line client holds unwritten, and when it became owed while judging
    /// (C32: the owed claim's hold is measured from then, as the line client's).
    hold_from: Option<u64>,
    /// The line's writes are stuck while its words still arrive (C31 round 2).
    stuck: bool,
    /// The claim taken back before it was granted: not said until the next report (L28).
    taken_back: Rc<Cell<Option<Act>>>,
    /// The newest word's number and `seen`, if it names another device that has not gone away.
    elsewhere: Option<(u64, u64)>,
    /// The last report granted did not say that a start that gives way sounds, for the line had
    /// read the word that stops it (L28).
    withheld: bool,
}

impl Sock {
    fn claim_out(&self, act: Act) -> Option<u64> {
        self.granted.as_ref()
            .filter(|grant| grant.sound.act == Some(act) && (grant.sound.sounding || grant.sound.holding))
            .map(|grant| grant.sound.seq)
            .or_else(|| self.claims.iter().find(|(known, _)| *known == act).map(|(_, seq)| *seq))
    }

    /// As the line client's `start_gives_way`.
    fn start_gives_way(&self, report: &State) -> bool {
        let (Some(act), Some(way), Some((n, seen))) =
            (report.held_claim(), report.gives_way.filter(|way| way.line == self.id), self.elsewhere)
        else { return false };
        n > way.under && self.claim_out(act).is_none()
            && way.before.and_then(|before| self.claim_out(before)).is_none_or(|claim| seen >= claim)
    }

    /// As the line client's `note_claim` (C32): a claim held unwritten is anchored when it
    /// first becomes owed while judging; another claim, or none, ends the old anchor.
    fn note_claim(&mut self, now: u64, claim: Option<Act>) {
        if claim.is_some() && self.hold_from.is_none() {
            self.hold_from = Some(now);
        }
    }
}

struct Dev {
    device: LiveDevice,
    player: Player,
    place: line::Place,
    sock: Option<Sock>,
    /// The latest state handed to the line client (kept across sockets, as C21 keeps it).
    policy: State,
    rival_retirements: RivalRetirements,
    /// What the app last told the device about its player: (intends, sounding).
    told: (bool, bool),
    /// The activation the app last saw (a pause is not told for one core has just made).
    told_act: Option<Act>,
    works: VecDeque<AskId>,
    pulls: VecDeque<AskId>,
    marks: VecDeque<MarkRequest>,
    pauses: VecDeque<MarkKey>,
    /// The last other host named by a word that had seen this device's claim.
    beaten_by: Option<usize>,
    /// H7's own record of the rule's owed claims (C32, C34): when the harness first saw a claim
    /// owed in the current owed stretch (not handed to the line yet).
    rule_owed: Option<u64>,
    /// Set only by this device's own local Pause, cleared by its next transport press.
    local_pause_at: Option<u64>,
    /// C62: the activation whose music this device gave to another itself (a give sent).
    gave: Option<Act>,
    /// C52: what this device's surface shows of the host's player, as last painted.
    painted: Option<RemoteView>,
    /// C52: this device's run of presses to each peer, in the person's order (core keeps it per peer).
    runs: Vec<(Option<LivePeer>, ModelRun)>,
    /// C52: when the person last did anything else here that sends or changes the host.
    other_act_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Open(usize),
    DeliverReady(usize),
    Close(usize),
    /// The socket is replaced, and the replacement closes before its Ready reaches the device.
    Flap(usize),
    Press(usize),
    /// "Play on this …" taken from the line under the controls: a deliberate start here.
    Offer(usize),
    Pause(usize),
    Sound(usize),
    Stall(usize),
    Recover(usize),
    /// A start that never sounds: the player gives up.
    Fail(usize),
    /// The player finishes a stop it was handed.
    FinishStop(usize),
    RefuseStop(usize),
    FPlay(usize),
    FPause(usize),
    FNext(usize),
    FVolume(usize),
    FPlayThis(usize),
    FJump(usize),
    /// C52: the surface repaints from what the device presents now.
    Paint(usize),
    /// C52: presses on the painted surface, this many ms after the act before.
    PNext(usize, u64),
    PPlay(usize, u64),
    PPause(usize, u64),
    Take(usize),
    Give(usize, usize),
    Pick(usize, usize),
    CarOn(usize),
    CarOff(usize),
    GrantReport(usize),
    WriteReport(usize),
    DeliverReport(usize),
    WriteWord(usize),
    DeliverWord(usize),
    DeliverPeer(usize, usize),
    Finish(usize),
    Turn(usize),
    Housekeep(usize),
    Advance(u64),
    /// Deliver everything on healthy lines and check the properties.
    Rest,
    /// At rest: a deliberate start on a device that is not the host must take the seat.
    TryStart(usize),
    /// C30: the account's life moves (its history deleted on another device). The same account
    /// goes on: the app hands the line nothing new (Windows' `Driver::set_scope`).
    LifeMove(usize),
    /// C31 round 2: device 0 hands the rule's report to its line late, after a turn may have
    /// come (Windows' order: observe, the turn, then the report).
    HandOver(usize),
    /// C31 round 2: the line's writes are stuck from now, while its words still arrive.
    StallWrites(usize),
    /// The device falls asleep (a laptop closed, a phone's app frozen), and wakes.
    Sleep(usize),
    Wake(usize),
}

#[derive(Debug, Clone, Copy)]
struct ExpectedGive {
    pressed_at: u64,
    loaded: Option<Act>,
}

/// A press that can play, and whether the person has since cancelled it, or been told what
/// became of it: for a follower's start, the line with the offer (4.6); for a move, the words
/// the apps already have (4.7).
#[derive(Debug, Clone, Copy)]
struct Expect {
    device: usize,
    moving: bool,
    cancelled: bool,
    /// The press's own identity (a follower's press or a move), for its words and notice.
    press: Option<Nonce>,
    /// The device the expected music would play on, when known.
    on: Option<usize>,
    /// The device whose activation won against it, when the word stopped it: the family the
    /// judge cannot see stays accepted (S25, the lead's ruling of 20:52) when that winner is
    /// then ended outside the judge's sight.
    lost_to: Option<usize>,
    /// That winner was then ended by the person (paused) or by its player (failed, stalled).
    winner_ended: bool,
    /// A follower's plain Play: it is about the named host's music, wherever that now is.
    plain: bool,
    /// A take, and whether its queue was loaded.
    take: bool,
    loaded: bool,
    give: Option<ExpectedGive>,
}

/// Evidence from the driver's press order and observed terminal outcomes.
struct FollowerPress {
    earlier: Option<Nonce>,
    earlier_failed: bool,
    depends: bool,
    volume: bool,
}

pub(super) struct World {
    devs: Vec<Dev>,
    kept: Kept,
    now: u64,
    lines: u64,
    peers: BTreeMap<(usize, usize), VecDeque<(LineId, line::Place, ToPeer)>>,
    nonces: u64,
    expected: Option<Expect>,
    follower_presses: BTreeMap<Nonce, FollowerPress>,
    press_fault: Option<String>,
    cancelled_paused_give: bool,
    /// The person's follower Pause, since their last start, and the host it went to: a move
    /// from that host made now may find the music paused when it lands, and is then paused.
    paused_since_start: Option<usize>,
    /// A device whose stalled activation the word stopped (a contender that never recovered).
    stalled_out: Option<usize>,
    /// Device 0's report is being handed over now (its own action, C31 round 2).
    handing: bool,
    /// F16: the takes made with a bounded wait, as the Windows app makes "This computer".
    bounded_takes: std::collections::BTreeSet<Nonce>,
    /// F16: the bounded takes that have their terminal outcome (refused, or replaced) and those
    /// sent to the host (from then the move's own outcome resolves them).
    takes_ended: std::collections::BTreeSet<Nonce>,
    takes_sent: std::collections::BTreeSet<Nonce>,
    /// C52's model: every press made with a view, what reached the player, and when.
    c52: C52Model,
    /// The device asleep, and since when. One at a time.
    asleep: Option<(usize, u64)>,
    /// The roster changed while it slept.
    roster_owed: bool,
    age: AgeModel,
}

/// AGE: how old each press may be, by the world's own time, whatever the devices' clocks show.
#[derive(Debug, Default)]
struct AgeModel {
    sent: BTreeMap<Nonce, SentPress>,
    /// Presses held back by the pace of asking, and when each took its slot: their time, and
    /// their sender's wait, run from then and not from when they leave.
    held: BTreeMap<Nonce, u64>,
    /// The press a device is reading now.
    reading: Option<Nonce>,
    /// Presses refused as late, and presses carried out after `LONG_WAY_MS` or more.
    late: usize,
    long_way: usize,
}

#[derive(Debug, Clone, Copy)]
struct SentPress {
    /// When it took its slot, which is when it was sent unless the pace of asking held it.
    at: u64,
    /// Until when it says it is good, on the clock of the device it is for.
    until: u64,
    /// How long that was, counted from `at`.
    good_for: u64,
}

/// C52: the driver's own record of presses with a view (C52 (a) to (c)), kept apart from
/// core's chain, and the cells of first-press state by spacing that the runs reached.
#[derive(Debug, Default)]
struct C52Model {
    presses: BTreeMap<Nonce, ViewPress>,
    /// The press's command as sent: when, and the version it quoted.
    sent: BTreeMap<Nonce, (u64, (u64, u64))>,
    /// When the press's success reached the pressing device.
    confirmed_at: BTreeMap<Nonce, u64>,
    /// What the press did at the host: the version before and after, and the song after.
    produced: BTreeMap<Nonce, ((u64, u64), (u64, u64), String)>,
    /// Presses carried out on the song they quoted, or on their own chain: only these can be
    /// continued from their confirmation.
    on_view: std::collections::BTreeSet<Nonce>,
    cells: BTreeMap<(&'static str, &'static str), usize>,
}

/// C52: the model's own run, judged by the person's order of presses to one peer. A run of
/// painted presses goes on while each press quotes a view the run started from or produced
/// itself and its latest press is still open, or was confirmed within the bound. Another
/// press of the device may be followed while it is open (C50). Any other press, a take, or a
/// press refused as it came in ends the run.
#[derive(Debug, Clone)]
struct ModelRun {
    latest: Nonce,
    painted: bool,
    open: bool,
    members: std::collections::BTreeSet<Nonce>,
    views: std::collections::BTreeSet<(u64, u64)>,
}

#[derive(Debug, Clone)]
struct ViewPress {
    device: usize,
    painted: bool,
    host: Option<usize>,
    /// The peer the view is of, and the device's selected peer at the finger-down.
    peer: Option<LivePeer>,
    selected: Option<LivePeer>,
    quoted: Option<(u64, u64)>,
    song: Option<String>,
    pressed_at: u64,
    earlier: Option<Nonce>,
    /// When the earlier press's success had reached this device, if it had by this finger-down.
    earlier_confirmed_at: Option<u64>,
    /// The host's own version when the finger came down.
    host_version: Option<(u64, u64)>,
    /// Nothing else was done here since the earlier press, and it was the only one open.
    clean: bool,
    resolved: bool,
    /// By the model's run: this press may continue its earlier press, and whether by (c).
    eligible: bool,
    by_confirmation: bool,
}

fn place(i: usize) -> line::Place {
    let id = i as u8 + 1;
    line::Place {
        place: PlaceId::from_bytes([id; 16]),
        device: DeviceId::new(u64::from(id)).unwrap(),
        name: Name::new(["Den", "Pocket", "Slate"][i]).unwrap(),
        kind: if i == 0 { DeviceKind::Pc } else { DeviceKind::Phone },
        speaks: Speaks::new(1, 1).unwrap(),
    }
}

impl World {
    pub(super) fn new(count: usize) -> Self {
        let devs = (0..count).map(|i| {
            let here = if i == 0 { Here::Pc } else { Here::Phone };
            let device = LiveDevice::one_host(here, 0xC22 + i as u64);
            // Each device's app stops its player its own way; two have gapless players.
            let style = [StopStyle::Split, StopStyle::Async, StopStyle::Sync][i % 3];
            let player = Player { style, gapless: i % 2 == 0, ..Player::default() };
            Dev {
                device, player, place: place(i), sock: None,
                policy: State::default(), rival_retirements: RivalRetirements::default(), told: (false, false), told_act: None,
                works: VecDeque::new(), pulls: VecDeque::new(), marks: VecDeque::new(), pauses: VecDeque::new(),
                beaten_by: None,
                rule_owed: None,
                local_pause_at: None,
                gave: None,
                painted: None,
                runs: Vec::new(),
                other_act_at: 0,
            }
        }).collect();
        World { devs, kept: Kept::new(), now: 1_000_000, lines: 0, peers: BTreeMap::new(), nonces: 0, expected: None, follower_presses: BTreeMap::new(), press_fault: None, cancelled_paused_give: false, paused_since_start: None, stalled_out: None, handing: false, bounded_takes: Default::default(), takes_ended: Default::default(), takes_sent: Default::default(), c52: C52Model::default(),
            asleep: None, roster_owed: false, age: AgeModel::default() }
    }

    /// What device `i`'s own clock shows.
    fn clock(&self, i: usize) -> u64 {
        self.now + AHEAD_MS[i]
    }

    fn sleeps(&self, i: usize) -> bool {
        self.asleep.is_some_and(|(asleep, _)| asleep == i)
    }

    fn nonce(&mut self) -> Nonce {
        self.nonces += 1;
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&self.nonces.to_le_bytes());
        Nonce::from_bytes(bytes)
    }

    fn peer_of(&self, i: usize, j: usize) -> Option<LivePeer> {
        let sock = self.devs[i].sock.as_ref().filter(|sock| sock.ready)?;
        let theirs = self.devs[j].sock.as_ref()?;
        Some(LivePeer { line: sock.id, place: theirs.place, device: self.devs[j].place.device })
    }

    /// Device `i`'s place on its current socket.
    fn current_place(&self, i: usize) -> Option<line::Place> {
        let sock = self.devs[i].sock.as_ref()?;
        Some(line::Place { place: sock.place, ..self.devs[i].place.clone() })
    }

    /// The roster the server tells each line: every device with a socket, at its place.
    fn roster(&self) -> Vec<line::Place> {
        (0..self.devs.len()).filter_map(|i| self.current_place(i)).collect()
    }

    /// The server tells every other device's line the new roster. (Applied at once, not
    /// queued behind that line's frames: a simplification of the harness.)
    fn tell_roster(&mut self, except: usize) {
        for j in (0..self.devs.len()).filter(|j| *j != except) {
            if self.sleeps(j) {
                self.roster_owed = true;
            } else {
                self.tell_places(j);
            }
        }
    }

    fn tell_places(&mut self, j: usize) {
        let Some(id) = self.devs[j].sock.as_ref().filter(|sock| sock.ready).map(|sock| sock.id) else { return };
        let Ok(list) = PlaceList::new(self.roster()) else { return };
        let now = self.clock(j);
        self.call(j, |device, _| device.places(id, list, now));
    }

    /// Call into device `i` on a player turn, with today's roster check, and handle its effects.
    fn call<T>(&mut self, i: usize, f: impl FnOnce(&mut LiveDevice, &mut LiveTurn<'_>) -> T) -> T
    where T: Effects {
        assert!(!self.sleeps(i), "the harness called a device that sleeps");
        let authorized = self.authorized(i);
        let now = self.clock(i);
        let dev = &mut self.devs[i];
        let mut result = f(&mut dev.device, &mut LiveTurn { now_ms: now, authorized: &authorized, player: &mut dev.player });
        let mut effects = result.take();
        self.age_held(i);
        // A dependent press can now end before it ever gets a request number.
        // Read the same terminal drain as the player adapters on each turn.
        effects.extend(self.devs[i].device.take_press_outcomes());
        self.effects(i, effects);
        // A pause carried out on the host clears what was expected there (as the judge's model
        // has it), and ends a winner that was paused.
        if std::mem::take(&mut self.devs[i].player.paused_by_command) {
            self.paused_on(i);
        }
        // The expected press got its words and offer: the person was told (they may go later).
        self.told_of_press();
        self.sync(i);
        result
    }

    fn authorized(&self, i: usize) -> impl Fn(LivePeer, u64) -> bool + use<> {
        let connected: Vec<(PlaceId, DeviceId)> = self.devs.iter().filter_map(|dev| dev.sock.as_ref().map(|sock| (sock.place, dev.place.device))).collect();
        let mine = self.devs[i].sock.as_ref().filter(|sock| sock.ready).map(|sock| sock.id);
        move |peer: LivePeer, _: u64| Some(peer.line) == mine && connected.contains(&(peer.place, peer.device))
    }

    fn effects(&mut self, i: usize, effects: Vec<LiveEffect>) {
        let mut not_there = Vec::new();
        let mut failed_exchanges = Vec::new();
        self.told_of_bounded_takes(i, &effects);
        for effect in effects {
            if trace() {
                match &effect {
                    LiveEffect::Send { peer, .. } => eprintln!("    {i} sends {:?} {}", peer.kind, String::from_utf8_lossy(peer.payload.bytes()).chars().take(160).collect::<String>()),
                    other => eprintln!("    {i}: {other:?}"),
                }
            }
            match effect {
                LiveEffect::Send { line, peer, .. } => {
                    if self.c52.presses.contains_key(&peer.nonce) && !self.c52.sent.contains_key(&peer.nonce)
                        && let Some((LiveAsk::Do { against, .. }, _)) = LiveAsk::read(&peer.payload)
                    {
                        self.c52.sent.insert(peer.nonce, (self.now, player_order(against)));
                    }
                    self.age_sent(&peer);
                    let from = self.current_place(i).filter(|_| self.devs[i].sock.as_ref().is_some_and(|sock| sock.id == line));
                    let to = self.devs.iter().position(|dev| dev.sock.as_ref().is_some_and(|sock| sock.place == peer.to));
                    match (from, to) {
                        (Some(from), Some(j)) => self.peers.entry((i, j)).or_default().push_back((line, from, peer)),
                        // No such place now: the server says so to the sender.
                        (Some(_), None) => not_there.push((line, line::Reply { to: peer.to, nonce: peer.nonce, delivery: line::Delivery::NotThere })),
                        _ => {}
                    }
                }
                LiveEffect::Work { id, .. } => {
                    self.age_admitted(i, id.nonce);
                    self.devs[i].works.push_back(id);
                }
                LiveEffect::LoadPull { id, .. } => {
                    if let Some(expect) = self.expected.as_mut().filter(|expect| expect.take && expect.press == Some(id.nonce)) {
                        expect.loaded = true;
                    }
                    self.devs[i].pulls.push_back(id);
                }
                LiveEffect::WriteMark(request) => self.devs[i].marks.push_back(request),
                LiveEffect::PauseMarked(key) => self.devs[i].pauses.push_back(key),
                // A move is resolved by its own answer, not by other words.
                LiveEffect::Answered { id, answer } => {
                    let failed = !matches!(answer, Some(LiveAnswer::Done | LiveAnswer::Changed | LiveAnswer::AlreadySo | LiveAnswer::Added(_)) | None);
                    if !failed && answer.is_some() && self.c52.presses.contains_key(&id.nonce) {
                        self.c52.confirmed_at.entry(id.nonce).or_insert(self.now);
                        self.c52_confirmed(i, id.nonce);
                    }
                    self.follower_receipt(id.nonce, failed);
                    if failed {
                        failed_exchanges.push(id.peer);
                        self.press_failed(i, id.nonce);
                    }
                }
                LiveEffect::NotDelivered(id) | LiveEffect::Unknown(id) => {
                    self.follower_receipt(id.nonce, true);
                    failed_exchanges.push(id.peer);
                    self.press_failed(i, id.nonce);
                }
                LiveEffect::PressRefused { peer, nonce, reason, .. } => {
                    self.follower_refusal(i, nonce, reason, peer.is_some_and(|peer| failed_exchanges.contains(&peer)));
                }
                LiveEffect::PressOutcomesLost => panic!("the harness did not drain press outcomes"),
                LiveEffect::Say(words) => {
                    // The words of a move that gave up here: it did not start in time.
                    if words.contains("didn't start in time") || words.contains("couldn't load") || words.contains("queue never came")
                        || words.contains("None of those songs") || words.contains("was chosen here") || words.contains("can't get")
                    {
                        if let Some(expect) = self.expected.as_mut().filter(|expect| expect.moving && expect.device == i) {
                            expect.cancelled = true;
                        }
                    }
                }
                _ => {}
            }
        }
        for (line, reply) in not_there {
            self.call(i, |device, _| device.delivery(line, reply));
        }
    }

    /// AGE: a press that has its slot and waits for the pace of asking is counted from now.
    fn age_held(&mut self, i: usize) {
        let now = self.now;
        let held: Vec<Nonce> = self.devs[i].device.session.iter().flat_map(|session| session.peers.values())
            .filter_map(|peer| peer.outgoing.as_ref()).filter(|sent| sent.deferred_ask.is_some())
            .map(|sent| sent.id.nonce).collect();
        for press in held {
            self.age.held.entry(press).or_insert(now);
        }
    }

    /// How long a device waits for the answer to a press, by the design and not by core.
    fn patience(command: &Command) -> u64 {
        match command {
            Command::PlayThis(_) | Command::Adopt(_) | Command::AdoptPaused(_) => 30_000,
            _ => 12_000,
        }
    }

    /// AGE, on every frame a device sends. A press is given as long as its sender waits,
    /// whatever the two clocks show and however old what was heard before it is; and at most
    /// what a look may take to be answered besides. A press refused as late was late.
    fn age_sent(&mut self, frame: &ToPeer) {
        let fault = match frame.kind {
            PeerKind::Ask => {
                let Some(AskRead { ask: LiveAsk::Do { command, .. }, until, .. }) = LiveAsk::read_all(&frame.payload) else { return };
                let Some(to) = self.devs.iter().position(|dev| dev.sock.as_ref().is_some_and(|sock| sock.place == frame.to)) else { return };
                let Some(until) = until else {
                    self.press_fault.get_or_insert_with(|| format!("AGE: {command:?} was sent without its time"));
                    return;
                };
                // (The same press sent again says the same time.)
                if self.age.sent.get(&frame.nonce).is_some_and(|sent| sent.until == until) {
                    return;
                }
                let at = self.age.held.get(&frame.nonce).copied().unwrap_or(self.now);
                let good_for = (until + (self.now - at)).saturating_sub(self.clock(to));
                self.age.sent.insert(frame.nonce, SentPress { at, until, good_for });
                let waits = Self::patience(&command);
                (!(waits..=waits + WAIT_MS).contains(&good_for)).then(|| format!("AGE: {command:?} to device {to} was given {good_for} ms to arrive"))
            }
            PeerKind::Answer if self.age.reading == Some(frame.nonce)
                && LiveAnswer::read(&frame.payload) == Some(LiveAnswer::Refused(Why::Late)) =>
            {
                self.age.late += 1;
                self.age.sent.get(&frame.nonce).filter(|sent| self.now - sent.at <= sent.good_for)
                    .map(|sent| format!("AGE: a press {} ms old was refused as late", self.now - sent.at))
            }
            _ => None,
        };
        if let Some(fault) = fault {
            self.press_fault.get_or_insert(fault);
        }
    }

    /// AGE, the other half: a press taken in to be carried out was in time.
    fn age_admitted(&mut self, i: usize, press: Nonce) {
        let Some(sent) = self.age.sent.get(&press).filter(|_| self.age.reading == Some(press)) else { return };
        let old = self.now - sent.at;
        self.age.long_way += usize::from(old >= LONG_WAY_MS);
        if old > sent.good_for {
            self.press_fault.get_or_insert_with(|| format!("AGE: device {i} carries out a press {old} ms old"));
        }
    }

    /// F16 (closing round, the slice's rule 1), on every batch of effects: every bounded take
    /// (Windows' "This computer") gets exactly one terminal outcome. Replaced by a later press
    /// is one. Refused, for any reason, live or not, it is announced, a notice with a recorded
    /// reason about that host is said with it, once (so it stays until read), no plain count
    /// is said for it, and nothing for that press (a send, a pull loaded) follows. Sent, the
    /// move's own outcome resolves it, and it is refused no more. (A take with no host at all,
    /// NoSelection, has no host to name: "Not here just now".)
    fn told_of_bounded_takes(&mut self, i: usize, effects: &[LiveEffect]) {
        for effect in effects {
            let (nonce, what) = match effect {
                LiveEffect::Send { peer, .. } => (peer.nonce, "sent"),
                LiveEffect::LoadPull { id, .. } => (id.nonce, "loaded"),
                _ => continue,
            };
            if !self.bounded_takes.contains(&nonce) {
                continue;
            }
            if self.takes_ended.contains(&nonce) {
                self.press_fault.get_or_insert_with(|| format!("F16: device {i}'s bounded take {nonce:?} was {what} after it ended: {effects:?}"));
                return;
            }
            self.takes_sent.insert(nonce);
        }
        let refused: Vec<(Nonce, PressRefusalReason, bool, Option<DeviceId>)> = effects.iter().filter_map(|effect| match effect {
            LiveEffect::PressRefused { nonce, reason, announced, peer, .. } if self.bounded_takes.contains(nonce) =>
                Some((*nonce, *reason, *announced, peer.map(|peer| peer.device))),
            _ => None,
        }).collect();
        // What core recorded with each notice, read once (reading takes the record).
        let notices: Vec<crate::link::notice::Said> = effects.iter().filter_map(|effect| match effect {
            LiveEffect::Say(words) => Some(self.devs[i].device.said(words)),
            LiveEffect::PressNotice(said) => Some(said.clone()),
            // (Said as the line closed, kept to the account: F16 M3.)
            LiveEffect::ScopedRefusal(refusal) => Some(refusal.said.clone()),
            _ => None,
        }).collect();
        // (Refused with no peer, the host shown but not reachable: a notice about any device.)
        let reasoned_about = |device: Option<DeviceId>| notices.iter().filter(|said| said.reason.is_some()
            && said.about.is_some_and(|about| device.is_none_or(|device| about == device))).count();
        // Once: no notice with a reason is said twice in the batch. (Other presses ended with
        // the take may have their own notices about the same host.)
        let repeated = notices.iter().enumerate().any(|(at, said)| said.reason.is_some()
            && notices[..at].iter().any(|earlier| earlier.words == said.words));
        let plain_count = notices.iter().any(|said| said.reason.is_none() && said.words.contains("queued press"));
        let others_counted = effects.iter().any(|effect| matches!(effect, LiveEffect::PressRefused { nonce, announced: true, .. }
            if !self.bounded_takes.contains(nonce)));
        for (nonce, reason, announced, device) in refused {
            let fault = if !self.takes_ended.insert(nonce) {
                Some("got a second terminal outcome")
            } else if self.takes_sent.contains(&nonce) {
                Some("was refused after it was sent")
            } else if reason == PressRefusalReason::Superseded {
                None
            } else if !announced {
                Some("was refused unannounced")
            } else if reason == PressRefusalReason::NoSelection {
                None
            } else if reasoned_about(device) == 0 {
                Some("was refused without a notice with its reason about its host")
            } else if repeated {
                Some("was refused with its notice said twice")
            } else if plain_count && !others_counted {
                Some("was counted in a plain notice")
            } else {
                None
            };
            if let Some(fault) = fault {
                self.press_fault.get_or_insert_with(|| format!("F16: device {i}'s bounded take {nonce:?} ({reason:?}) {fault}: {effects:?}"));
                return;
            }
        }
    }

    /// F16 at rest: every bounded take has had its terminal outcome, or was sent.
    fn bounded_takes_resolved(&self) -> Result<(), String> {
        match self.bounded_takes.iter().find(|nonce| !self.takes_ended.contains(nonce) && !self.takes_sent.contains(nonce)) {
            Some(nonce) => Err(format!("F16: the bounded take {nonce:?} has no terminal outcome at rest")),
            None => Ok(()),
        }
    }

    fn observe_follower_press(&mut self, i: usize, nonce: Nonce, depends: bool, volume: bool) {
        let device = &self.devs[i].device;
        let earlier = device.selected_peer().and_then(|target| device.peer(target)).and_then(|peer| {
            if let Some(press) = peer.pressed.back() {
                // A take pulls its own queue and does not produce a command reply.
                return (!matches!(press.action, PressAction::PlayHere { .. })).then_some(press.nonce);
            }
            peer.outgoing.as_ref().filter(|sent| !sent.resend
                && !matches!(sent.purpose, Purpose::StopGiver { .. })).map(|sent| sent.id.nonce)
        });
        self.follower_presses.insert(nonce, FollowerPress {
            earlier, earlier_failed: false, depends, volume,
        });
    }

    fn follower_receipt(&mut self, nonce: Nonce, failed: bool) {
        if let Some(press) = self.c52.presses.get_mut(&nonce) {
            press.resolved = true;
        }
        self.follower_presses.remove(&nonce);
        for later in self.follower_presses.values_mut().filter(|later| later.earlier == Some(nonce)) {
            later.earlier_failed = failed;
        }
    }

    fn follower_refusal(&mut self, i: usize, nonce: Nonce, reason: PressRefusalReason, exchange_failed: bool) {
        if matches!(reason, PressRefusalReason::OlderView | PressRefusalReason::ViewUnavailable) {
            self.c52_refused(i, nonce);
        }
        let expected = self.expected.filter(|expected| expected.device == i && expected.press == Some(nonce));
        match reason {
            // F16: a bounded take is replaced by a later press here ("This computer" again, or
            // a choice that let go): that later press is the person's act, judged by itself.
            PressRefusalReason::Superseded if self.bounded_takes.contains(&nonce) => {
                self.follower_presses.remove(&nonce);
                self.press_failed(i, nonce);
                return;
            }
            PressRefusalReason::Superseded => {
                if let Some(press) = self.c52.presses.get_mut(&nonce) {
                    press.resolved = true;
                    let earlier = press.earlier;
                    for later in self.c52.presses.values_mut().filter(|later| later.earlier == Some(nonce)) {
                        later.earlier = earlier;
                    }
                }
                let replaced = self.follower_presses.remove(&nonce);
                if expected.is_some() || replaced.as_ref().is_some_and(|press| !press.volume) {
                    self.press_fault.get_or_insert_with(|| format!("C50: device {i} replaced a playback press {nonce:?}"));
                }
                if let Some(replaced) = replaced {
                    for later in self.follower_presses.values_mut().filter(|later| later.earlier == Some(nonce)) {
                        later.earlier = replaced.earlier;
                        later.earlier_failed = replaced.earlier_failed;
                    }
                }
                return;
            }
            PressRefusalReason::EarlierRefused => {
                let press = self.follower_presses.get(&nonce);
                // A take waits on the slot, so a failed exchange can end it.
                // Relative playback instead needs failure of its own predecessor.
                let justified = press.is_some_and(|press| press.depends && press.earlier_failed)
                    || expected.is_some_and(|expected| expected.take && exchange_failed);
                if (expected.is_some() || press.is_some_and(|press| press.depends)) && !justified {
                    self.press_fault.get_or_insert_with(|| format!(
                        "C50: device {i} refused {nonce:?} without a failed predecessor"));
                    return;
                }
            }
            _ => {}
        }
        self.follower_receipt(nonce, true);
        self.press_failed(i, nonce);
    }

    /// The host's own player version, as its answers quote it.
    fn host_version(&self, h: usize) -> (u64, u64) {
        (self.devs[h].device.rule().generation(), self.devs[h].player.queue)
    }

    /// C52: a press with a view. The model keeps the person's order of presses to each peer,
    /// judges by its own run whether the press may continue the one before it, and records the
    /// state that earlier press was in at this finger-down, by spacing.
    fn c52_pressed(&mut self, i: usize, nonce: Nonce, view: Option<&RemoteView>, host: Option<usize>, painted: bool)
        -> Option<ModelRun>
    {
        let now = self.now;
        let to = self.devs[i].device.selected_peer();
        let previous = self.devs[i].runs.iter().find(|(peer, _)| *peer == to).map(|(_, run)| run.clone());
        let earlier = previous.as_ref().map(|run| run.latest);
        let open = self.c52.presses.values().filter(|press| press.device == i && !press.resolved).count();
        let before = earlier.and_then(|earlier| self.c52.presses.get(&earlier)).cloned();
        if painted && let Some(before) = &before {
            let state = match earlier {
                Some(earlier) if self.c52.confirmed_at.contains_key(&earlier) => "confirmed",
                _ if before.resolved => "ended",
                Some(earlier) if self.c52.sent.contains_key(&earlier) => "sent",
                _ => "waiting here",
            };
            let spacing = match now - before.pressed_at {
                0 => "0 ms",
                1..60 => "1-59 ms",
                60..100 => "60-99 ms",
                100..1_000 => "100-999 ms",
                1_000..=CONFIRMED_CHAIN_MS => "1-2 s",
                _ => "over 2 s",
            };
            *self.c52.cells.entry((state, spacing)).or_default() += 1;
        }
        let quoted = view.map(|view| player_order(view.against));
        let still_open = |earlier: &Nonce| self.c52.presses.get(earlier).is_some_and(|press| !press.resolved);
        let (eligible, by_confirmation) = match &previous {
            Some(run) if painted && run.painted && run.open && quoted.is_some_and(|quoted| run.views.contains(&quoted)) => {
                if still_open(&run.latest) {
                    (true, false)
                } else {
                    let within = self.c52.confirmed_at.get(&run.latest).is_some_and(|at| now - at <= CONFIRMED_CHAIN_MS);
                    (within, within)
                }
            }
            // C50: behind another press of this device still open, in order. (Core also asks
            // that the view be what the device last heard unless that press is a start; the
            // model does not know what the device heard and lets it be.)
            Some(run) if painted && !run.painted && still_open(&run.latest) => (true, false),
            _ => (false, false),
        };
        let next = match previous.clone() {
            Some(mut run) if painted && eligible && run.painted => {
                run.latest = nonce;
                run.members.insert(nonce);
                run
            }
            _ => ModelRun { latest: nonce, painted, open: painted,
                members: if painted { [nonce].into() } else { Default::default() },
                views: if painted { quoted.into_iter().collect() } else { Default::default() } },
        };
        let runs = &mut self.devs[i].runs;
        match runs.iter_mut().find(|(peer, _)| *peer == to) {
            Some((_, run)) => *run = next,
            None => runs.push((to, next)),
        }
        let clean = open == 0 && before.as_ref().is_some_and(|before| self.devs[i].other_act_at < before.pressed_at);
        self.c52.presses.insert(nonce, ViewPress {
            device: i, painted, host, peer: view.map(|view| view.peer), selected: to,
            quoted, song: view.and_then(|view| view.player.full.now.as_ref()).map(|entry| entry.id.clone()),
            pressed_at: now, earlier, earlier_confirmed_at: earlier.and_then(|earlier| self.c52.confirmed_at.get(&earlier).copied()),
            host_version: host.map(|h| self.host_version(h)), clean, resolved: false, eligible, by_confirmation,
        });
        previous
    }

    /// Core's own run with the selected peer: its latest press and whether it is open.
    fn core_run(&self, i: usize) -> Option<(Nonce, bool)> {
        let device = &self.devs[i].device;
        device.selected_peer().and_then(|peer| device.peer(peer)).and_then(|peer| peer.run.as_ref()).map(|run| (run.latest, run.open))
    }

    /// Whether core took the press in (a painted press by core's own record of its run): any
    /// press refused as it came in ends the model's run on the device it was aimed at (the rule).
    fn c52_taken(&mut self, i: usize, nonce: Nonce, previous: Option<ModelRun>) {
        let core_after = self.core_run(i);
        let Some(press) = self.c52.presses.get(&nonce) else { return };
        // A painted press joins core's run or starts one; another press counts once it was
        // not refused at once.
        let taken = if press.painted { core_after.is_some_and(|(latest, _)| latest == nonce) } else { !press.resolved };
        if taken {
            return;
        }
        let to = self.devs[i].device.selected_peer();
        let runs = &mut self.devs[i].runs;
        let at = runs.iter().position(|(peer, _)| *peer == to);
        match (previous, at) {
            // Any press refused as it came in ends the run on the device it was aimed at.
            (Some(mut previous), Some(at)) => {
                previous.open = false;
                runs[at].1 = previous;
            }
            (None, Some(at)) => {
                runs.remove(at);
            }
            _ => {}
        }
    }

    /// A take ends this device's run with its selected peer.
    fn c52_take(&mut self, i: usize) {
        let to = self.devs[i].device.selected_peer();
        if let Some((_, run)) = self.devs[i].runs.iter_mut().find(|(peer, _)| *peer == to) {
            run.open = false;
        }
    }

    /// A press of a run, confirmed here: the version it produced is the run's own.
    fn c52_confirmed(&mut self, i: usize, nonce: Nonce) {
        // Exactly one past the host's own version, or already so: what core can prove.
        let Some((was, after, _)) = self.c52.produced.get(&nonce).cloned() else { return };
        if after.1 != was.1 || after.0 != was.0 + 1 && after != was {
            return;
        }
        for (_, run) in &mut self.devs[i].runs {
            if run.members.contains(&nonce) {
                run.views.insert(after);
            }
        }
    }

    /// C52's safety, judged by the host's own player: a painted press is carried out on the
    /// song the person saw, or on exactly what its earlier press (the person's previous press
    /// to that peer) produced, when the model's run let it continue that press. An earlier
    /// press continued must itself have been carried out on the song it showed, or on its
    /// own chain (rule 1), or be a start (C50).
    fn c52_finished(&mut self, h: usize, nonce: Nonce, version: (u64, u64), song: String, carried: u64) {
        let Some(press) = self.c52.presses.get(&nonce).cloned() else { return };
        self.c52.produced.insert(nonce, (version, self.host_version(h), self.devs[h].player.song_id()));
        // Whether the player carried it out or the host found it already so, a press on its
        // own song or on its chain can be continued; only what the player carried out is judged.
        let player = &self.devs[h].player;
        let changed = player.carried != carried;
        if changed && player.last_carried == Some(Carried::Refused) {
            return;
        }
        if press.song.as_deref() == Some(song.as_str()) {
            self.c52.on_view.insert(nonce);
            return;
        }
        let made_it = |earlier: &Nonce| self.c52.produced.get(earlier)
            .is_some_and(|(_, after, made)| *made == song && after.1 == version.1 && after.0 <= version.0);
        let chained = press.eligible && press.earlier.is_some_and(|earlier| made_it(&earlier)
            && (self.c52.on_view.contains(&earlier) || self.c52.presses.get(&earlier).is_some_and(|before| !before.painted)));
        if chained {
            self.c52.on_view.insert(nonce);
        }
        if changed && press.painted && !chained {
            self.press_fault.get_or_insert_with(|| format!(
                "C52: device {} pressed {nonce:?} on {:?} and device {h} carried it out on {song}, a song nobody saw there",
                press.device, press.song));
        }
    }

    /// C52's liveness: a painted press refused as aimed at an old view, although the model's
    /// run let it continue its earlier press by (c): that press quoted the same view, was
    /// carried out exactly on it and confirmed at most `CONFIRMED_CHAIN_MS` before, and
    /// nothing has changed the host since.
    fn c52_refused(&mut self, i: usize, nonce: Nonce) {
        let Some(press) = self.c52.presses.get(&nonce).filter(|press| press.painted && press.clean && press.by_confirmation) else { return };
        let Some(earlier) = press.earlier else { return };
        let (Some(before), Some(at), Some((was, after, _)), Some((_, quoted)), Some(h)) = (self.c52.presses.get(&earlier),
            press.earlier_confirmed_at, self.c52.produced.get(&earlier), self.c52.sent.get(&earlier), press.host)
        else { return };
        let exact = after.1 == quoted.1 && (after.0 == quoted.0 + 1 || after == quoted && after == was);
        if exact && press.pressed_at - at <= CONFIRMED_CHAIN_MS && before.quoted == Some(*quoted)
            && before.quoted.is_some() && before.quoted == press.quoted && before.host == Some(h)
            && press.peer.is_some() && before.peer == press.peer && press.selected == press.peer
            && press.host_version == Some(*after) && self.host_version(h) == *after
        {
            self.press_fault.get_or_insert_with(|| format!(
                "C52: device {i} refused {nonce:?}, which continues its press {earlier:?} confirmed {} ms before on the same view",
                press.pressed_at - at));
        }
    }

    /// What the app tells the device about its own player after anything that changed it, and
    /// the state the device hands the line client.
    fn sync(&mut self, i: usize) {
        self.told_of_press();
        let now = self.now;
        let clock = self.clock(i);
        let dev = &mut self.devs[i];
        let now_told = (dev.player.intends, dev.player.sounding);
        let act = dev.device.host_rule().and_then(|rule| rule.act());
        // As the Windows app has it: a paused move loaded here holds; it was not paused.
        let core_made = act.is_some() && act != dev.told_act;
        if now_told != dev.told {
            if now_told.1 != dev.told.1 {
                dev.device.host_sounding(now_told.1);
            }
            if !now_told.0 && dev.told.0 && !core_made {
                dev.device.host_paused();
            }
            dev.told = now_told;
        }
        dev.told_act = dev.device.host_rule().and_then(|rule| rule.act());
        // (Device 0 hands its report over late, by its own action.)
        if i == 0 && !self.handing {
            return;
        }
        if let Some(state) = dev.device.host_report(clock) {
            dev.policy = state;
            dev.rival_retirements.activation(state.act);
            if let Some(sock) = dev.sock.as_mut() {
                sock.owed = true;
                sock.taken_back.set(None);
                sock.withheld = false;
                if sock.judging {
                    sock.owed_since.get_or_insert(now);
                    sock.note_claim(now, state.held_claim());
                }
            }
        }
    }

    fn judge(&mut self, happened: Happened) -> judge::Told {
        let kept = std::mem::take(&mut self.kept);
        let (kept, told) = judge::judge(kept, happened, self.now as i64);
        self.kept = kept;
        for (line, word) in &told.words {
            if let Some(sock) = self.devs.iter_mut().filter_map(|dev| dev.sock.as_mut()).find(|sock| sock.judge == *line) {
                sock.slot = Some(word.clone());
            }
        }
        told
    }

    fn ready_places(&self, i: usize) -> line::Ready {
        line::Ready {
            place: self.devs[i].sock.as_ref().unwrap().place,
            places: PlaceList::new(self.roster()).unwrap(),
            revisions: line::Revisions { record: 0, queue: 0, recent: 0 },
        }
    }

    fn open(&mut self, i: usize) {
        self.lines += 1;
        let id = LineId { account_generation: 1, line_generation: self.lines };
        let judge = JudgeLine(self.lines);
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&self.lines.to_le_bytes());
        bytes[15] = 0xA0 + i as u8;
        self.devs[i].sock = Some(Sock {
            id, place: PlaceId::from_bytes(bytes), judge, ready: false, judging: false, owed: true, owed_since: None, first_recovery_due: None, granted: None, seq: 0, claims: Vec::new(), up: VecDeque::new(), slot: None, down: None,
            hold_from: None, stuck: false, taken_back: Rc::default(), elsewhere: None, withheld: false,
        });
        let device = self.devs[i].place.device;
        self.judge(Happened::Opened { line: judge, device, session: SessionId::new(100 + i as u64).unwrap() });
    }

    fn close(&mut self, i: usize, cause: Cause) {
        if let Some(sock) = self.devs[i].sock.take() {
            let now = self.now;
            let clock = self.clock(i);
            let dev = &mut self.devs[i];
            dev.rival_retirements.retire(dev.policy.sounding && !dev.policy.leaving);
            self.judge(Happened::Closed { line: sock.judge, cause, heard_at: now as i64 });
            if sock.ready {
                self.call(i, |device, _| device.close(sock.id, clock));
            }
            self.tell_roster(i);
        }
    }

    fn route(&self, i: usize, pressed: Pressed) -> Option<Route> {
        self.devs[i].device.host_route(pressed)
    }

    fn rule(&self, i: usize) -> Option<&crate::link::host::Rule> {
        self.devs[i].device.host_rule()
    }

    fn trouble(&self, i: usize) -> bool {
        let authorized = self.authorized(i);
        self.devs[i].device.host_view(self.clock(i), &authorized).is_some_and(|view| !view.trouble.is_empty())
    }

    fn expect(&mut self, device: usize, moving: bool) {
        if !moving {
            self.paused_since_start = None;
        }
        self.expected = Some(Expect { device, moving, cancelled: false, press: None, on: None, lost_to: None, winner_ended: false, plain: false, take: false, loaded: false, give: None });
    }

    fn told_of_press(&mut self) {
        if let Some(expect) = self.expected.as_mut().filter(|expect| expect.press.is_some())
            && self.devs[expect.device].device.host_trouble_press() == expect.press
        {
            expect.cancelled = true;
        }
    }

    /// The expected press's own identity.
    fn expect_press(&mut self, press: Nonce) {
        if let Some(expect) = self.expected.as_mut() {
            expect.press = Some(press);
        }
    }

    /// The expected press's own request failed (refused, not delivered, unanswered).
    fn press_failed(&mut self, i: usize, press: Nonce) {
        if let Some(expect) = self.expected.as_mut().filter(|expect| expect.device == i && expect.press == Some(press)) {
            expect.cancelled = true;
        }
    }

    /// A move that was not sent at all (another still outstanding, nothing heard of the row):
    /// the words said then are its resolution.
    fn unsent_move(&mut self, i: usize, press: Nonce) {
        let sent = self.devs[i].device.host.as_ref().and_then(|side| side.moving_to.get()).is_some_and(|(_, moving, _)| moving == press);
        if !sent {
            self.press_failed(i, press);
        }
    }

    /// A Give is exempted only when its own loaded activation times out and the
    /// source's latest local transport press was a Pause after this Give.
    fn gave_up_give(&mut self, target: usize, act: Act, source: DeviceId) {
        let Some(expect) = self.expected.as_mut().filter(|expect| !expect.cancelled && expect.on == Some(target)) else {
            return;
        };
        let source_device = &self.devs[expect.device];
        if source_device.place.device == source
            && let Some(give) = expect.give.filter(|give| give.loaded == Some(act))
            && source_device.local_pause_at.is_some_and(|at| at > give.pressed_at)
        {
            expect.cancelled = true;
            self.cancelled_paused_give = true;
        }
    }

    /// The music on device `d` was paused by the person: what was expected there is cancelled,
    /// and a winner there is ended.
    fn paused_on(&mut self, d: usize) {
        let seat = self.kept.seat().map(|seat| seat.device.get() as usize - 1);
        if let Some(expect) = self.expected.as_mut() {
            if expect.on == Some(d) || (expect.plain && seat == Some(d)) {
                expect.cancelled = true;
            }
            // The music that won, paused where it now is (the winner's own device, or the host
            // its music moved to).
            if expect.lost_to == Some(d) || (expect.lost_to.is_some() && seat == Some(d)) {
                expect.winner_ended = true;
            }
        }
    }

    /// The word stopped the player on device `d` (its stop finished): if the expected music was
    /// there, it lost to `winner`.
    fn stopped_by_word(&mut self, d: usize, winner: Option<usize>, was_stalled: bool) {
        if was_stalled {
            self.stalled_out = Some(d);
        }
        // The music that beat the expected press was itself beaten: the press's winner is now
        // what beat it (C30, 3 devices, seed 500119: a give that lost to a second give).
        if let Some(w) = winner.filter(|w| *w != d) {
            let ended = !self.devs[w].player.intends || self.devs[w].player.stalled;
            if let Some(expect) = self.expected.as_mut().filter(|expect| expect.lost_to == Some(d) && expect.on != Some(d)) {
                expect.lost_to = Some(w);
                expect.winner_ended |= ended;
            }
        }
        if let Some(expect) = self.expected.as_mut().filter(|expect| expect.on == Some(d)) {
            if was_stalled {
                // A stall that never recovered, stopped by the word: none is expected (as the
                // judge's model has it).
                expect.cancelled = true;
            } else if expect.lost_to.is_none() {
                // A word naming nobody: the seat was cleared by a contender whose player stalled
                // (it means to play, and will claim when it recovers).
                let stalled_contender = (0..self.devs.len())
                    .find(|w| *w != d && self.devs[*w].player.intends && self.devs[*w].player.stalled)
                    .or(self.stalled_out.filter(|w| *w != d));
                expect.lost_to = winner.filter(|winner| *winner != d).or(self.devs[d].beaten_by).or(stalled_contender);
                // A winner the person or its player had already ended, out of the judge's sight
                // when it won.
                if let Some(w) = expect.lost_to
                    && (!self.devs[w].player.intends || self.devs[w].player.stalled || self.stalled_out == Some(w))
                {
                    expect.winner_ended = true;
                }
            }
        }
    }

    fn word_host(&self, i: usize) -> Option<usize> {
        match self.rule(i).map(|rule| rule.authority()) {
            Some(crate::link::host::Authority::Host { device, .. }) => Some(device.get() as usize - 1),
            _ => None,
        }
    }

    /// The claim record of device `i`'s current socket, as `line_claim_for_stop` reads it.
    fn latest_claims(&self, i: usize) -> impl Fn(LineId, Act, ClaimHold) -> Option<u64> + use<> {
        let pending = self.devs[i].policy.held_claim();
        let rival_retirements = self.devs[i].rival_retirements;
        let now = self.now;
        let record = self.devs[i].sock.as_ref().map(|sock| {
            (sock.id, sock.claims.clone(), sock.owed && sock.judging, sock.hold_from, sock.seq, sock.granted.clone(), sock.taken_back.clone(),
                sock.withheld)
        });
        move |line, act, hold| record.as_ref()
            .filter(|(id, ..)| *id == line)
            .and_then(|(_, claims, owed, from, seq, granted, taken_back, withheld)| {
                if hold == ClaimHold::GiveWay {
                    return rival_retirements.give_way(act);
                }
                let waiting = *owed && pending == Some(act);
                if hold == ClaimHold::TakeBack {
                    let out = granted.as_ref()
                        .filter(|grant| grant.sound.act == Some(act) && (grant.sound.sounding || grant.sound.holding))
                        .map(|grant| grant.sound.seq)
                        .or_else(|| claims.iter().find(|(known, _)| *known == act).map(|(_, seq)| *seq));
                    let waiting = waiting || *withheld && pending == Some(act);
                    return match out {
                        Some(_) if waiting => Some(seq + 1),
                        None if waiting || taken_back.get() == Some(act) => {
                            taken_back.set(Some(act));
                            Some(0)
                        }
                        out => out,
                    };
                }
                let anchor = from.iter().copied().chain(granted.as_ref().and_then(|grant| grant.hold_from)).min();
                let held = hold == ClaimHold::UntilWritten
                    || anchor.is_some_and(|from| now < from + crate::link::host::OWED_HOLD_MS);
                if held {
                    if waiting && taken_back.get() != Some(act) {
                        return Some(seq + 1);
                    }
                    if let Some(grant) = granted.as_ref().filter(|grant| grant.sound.act == Some(act)
                        && (grant.sound.sounding || grant.sound.holding))
                    {
                        return Some(grant.sound.seq);
                    }
                }
                claims.iter().find(|(known, _)| *known == act).map(|(_, seq)| *seq)
            })
    }

    /// Where the expected music plays.
    fn expect_on(&mut self, on: Option<usize>) {
        if let Some(expect) = self.expected.as_mut().filter(|expect| !expect.cancelled) {
            expect.on = on;
        }
    }

    fn cancel(&mut self) {
        if let Some(expect) = self.expected.as_mut() {
            expect.cancelled = true;
        }
    }

    fn start_here(&mut self, i: usize, deliberate: bool) {
        let now = self.clock(i);
        let dev = &mut self.devs[i];
        dev.local_pause_at = None;
        // A choice made on the player here: the order of choices moves on, as the app's Ways
        // tell the device.
        dev.device.counted(crate::ways::Owed { count: true, claim: true });
        dev.beaten_by = None;
        dev.player.overtake_stop();
        dev.player.queue += 1;
        dev.player.intends = true;
        dev.player.sounding = false;
        dev.player.stalled = false;
        dev.player.holding = false;
        dev.device.activated(deliberate, false, now);
        self.sync(i);
        self.expect(i, false);
        self.expect_on(Some(i));
    }

    pub(super) fn enabled(&self) -> Vec<Action> {
        use Action::*;
        let mut actions = Vec::new();
        let count = self.devs.len();
        for (i, dev) in self.devs.iter().enumerate() {
            let p = &dev.player;
            match &dev.sock {
                None => actions.push(Open(i)),
                Some(sock) => {
                    if !sock.ready {
                        actions.push(DeliverReady(i));
                    }
                    actions.push(Close(i));
                    // F16 M3: a line closing while a take waits, more often than by chance.
                    if dev.device.take_waiting() {
                        actions.push(Close(i));
                    }
                    actions.push(Flap(i));
                    if sock.judging && !sock.stuck {
                        if sock.owed && sock.granted.is_none() {
                            actions.push(GrantReport(i));
                        }
                        if sock.owed || sock.granted.is_some() {
                            actions.push(WriteReport(i));
                        }
                    }
                    if !sock.up.is_empty() {
                        actions.push(DeliverReport(i));
                    }
                    if sock.slot.is_some() && sock.down.is_none() {
                        actions.push(WriteWord(i));
                    }
                    if sock.down.is_some() && sock.ready {
                        actions.push(DeliverWord(i));
                    }
                    actions.push(LifeMove(i));
                    if !sock.stuck {
                        actions.push(StallWrites(i));
                    }
                }
            }
            let here = self.route(i, Pressed::Song).is_none_or(|route| route == Route::Here);
            if here {
                actions.push(Press(i));
            }
            if self.trouble(i) {
                actions.push(Offer(i));
            }
            if p.intends {
                actions.push(Pause(i));
            }
            if p.intends && !p.sounding && !p.stalled {
                actions.push(Sound(i));
                actions.push(Fail(i));
            }
            if p.stopping {
                actions.push(FinishStop(i));
            }
            if p.sounding {
                actions.push(Stall(i));
            }
            if p.stalled {
                actions.push(Recover(i));
            }
            if !p.refuse_stop {
                actions.push(RefuseStop(i));
            }
            if matches!(self.route(i, Pressed::Transport), Some(Route::Host(_))) {
                actions.extend([FPlay(i), FPause(i), FNext(i), FVolume(i), FJump(i), Paint(i)]);
                if dev.painted.is_some() {
                    for gap in PRESS_GAPS {
                        actions.extend([PNext(i, gap), PPlay(i, gap), PPause(i, gap)]);
                    }
                }
            }
            if matches!(self.route(i, Pressed::Song), Some(Route::Host(_))) {
                actions.push(FPlayThis(i));
            }
            if let Some(rule) = self.rule(i) {
                // Only rows the device lists, as the list shows them (3.1).
                let authorized = self.authorized(i);
                // PH1: a host to take from, or music left here (nobody the host).
                if dev.device.may_take_here(self.clock(i), &authorized).is_some() {
                    actions.push(Take(i));
                }
                let rows = dev.device.host_view(self.clock(i), &authorized).map(|view| view.play_on).unwrap_or_default();
                for j in (0..count).filter(|j| *j != i) {
                    let listed = self.peer_of(i, j).is_some_and(|peer| rows.iter().any(|row| row.peer == peer && row.tappable));
                    if rule.may_give() && p.sounding && listed {
                        actions.push(Give(i, j));
                    }
                    if rule.may_pick() && listed {
                        actions.push(Pick(i, j));
                    }
                }
            }
            if dev.place.kind == DeviceKind::Phone {
                actions.push(if self.rule(i).is_some_and(|rule| rule.in_car()) { CarOff(i) } else { CarOn(i) });
            }
            for j in (0..count).filter(|j| *j != i) {
                if self.peers.get(&(i, j)).is_some_and(|queue| !queue.is_empty()) {
                    actions.push(DeliverPeer(i, j));
                }
            }
            if !(dev.works.is_empty() && dev.pulls.is_empty() && dev.marks.is_empty() && dev.pauses.is_empty()) {
                actions.push(Finish(i));
            }
            actions.push(Turn(i));
            actions.push(Housekeep(i));
        }
        actions.extend([Advance(20), Advance(60), Advance(100), Advance(1_000), Advance(5_000), Advance(13_000)]);
        if masked("refuse") {
            actions.retain(|action| !matches!(action, RefuseStop(_)));
        }
        if masked("unready") {
            // No start on a device before its first Ready.
            actions.retain(|action| !matches!(action, Press(i) | Offer(i) if self.rule(*i).is_none()));
        }
        // Last, so that a run without sleep makes the same choices as it did before there was any.
        match self.asleep {
            Some((asleep, since)) => {
                actions.retain(|action| self.now - since < MOST_ASLEEP_MS && self.goes_on(asleep, action));
                actions.push(Wake(asleep));
            }
            None => actions.extend((0..count).filter(|i| self.may_sleep(*i)).map(Sleep)),
        }
        actions
    }

    /// (A stop or a write under way is finished first.)
    fn may_sleep(&self, i: usize) -> bool {
        !self.devs[i].player.stopping && self.devs[i].sock.as_ref().is_some_and(|sock| sock.ready && sock.granted.is_none())
    }

    /// Whether an action goes on while a device sleeps: whatever that device has no part in,
    /// and what is already on its way from it or to its line.
    fn goes_on(&self, asleep: usize, action: &Action) -> bool {
        use Action::*;
        match *action {
            DeliverReport(_) | WriteWord(_) | Advance(_) | Rest | TryStart(_) => true,
            // Its own frame, if it can be handed over: "not there" would be its to hear.
            DeliverPeer(i, j) if i == asleep => self.peers.get(&(i, j)).and_then(|queue| queue.front()).is_some_and(|(_, _, frame)|
                self.devs[j].sock.as_ref().is_some_and(|sock| sock.ready && sock.place == frame.to)),
            DeliverPeer(_, j) => j != asleep,
            Open(i) | DeliverReady(i) | Close(i) | Flap(i) | Press(i) | Offer(i) | Pause(i) | Sound(i) | Stall(i) | Recover(i)
            | Fail(i) | FinishStop(i) | RefuseStop(i) | FPlay(i) | FPause(i) | FNext(i) | FVolume(i) | FPlayThis(i) | FJump(i)
            | Paint(i) | PNext(i, _) | PPlay(i, _) | PPause(i, _) | Take(i) | Give(i, _) | Pick(i, _) | CarOn(i) | CarOff(i)
            | GrantReport(i) | WriteReport(i) | DeliverWord(i) | Finish(i) | Turn(i) | Housekeep(i) | LifeMove(i) | HandOver(i)
            | StallWrites(i) | Sleep(i) | Wake(i) => i != asleep,
        }
    }

    pub(super) fn apply(&mut self, action: Action) -> Result<(), String> {
        self.apply_one(action)?;
        if let Some(fault) = &self.press_fault {
            return Err(fault.clone());
        }
        self.note_rule_owed();
        for (i, dev) in self.devs.iter().enumerate() {
            if let Some(at) = dev.player.stop_requested_at
                && dev.player.sounding && self.now > at + PLAYER_STOP_MS
            {
                return Err(format!("H7: player {i} still sounds {} ms after its stop request", self.now - at));
            }
        }
        Ok(())
    }

    /// Deliver due stop completions before crossing their deadline. At the deadline itself
    /// a verdict or a reconnect can be applied before the completion, at the same time.
    fn advance_clock(&mut self, step: u64) -> Result<(), String> {
        let to = self.now + step;
        loop {
            let completions = self.devs.iter().enumerate().filter(|(i, _)| !self.sleeps(*i))
                .filter_map(|(i, dev)| dev.player.stop_requested_at.map(|at| (at + PLAYER_STOP_MS, false, i)))
                .filter(|(at, _, _)| *at < to);
            // (A device that sleeps finds its line's time over as it wakes.)
            let closes = self.devs.iter().enumerate().filter(|(i, _)| !self.sleeps(*i))
                .filter_map(|(i, dev)| {
                    let write_by = dev.sock.as_ref().and_then(|sock| sock.granted.as_ref()).map(|grant| grant.write_by);
                    Self::report_watchdog_due(dev).into_iter().chain(write_by).min().map(|at| (at, true, i))
                })
                .filter(|(at, _, _)| *at <= to);
            let Some((at, close, i)) = completions.chain(closes).min() else { break };
            self.now = self.now.max(at);
            if close {
                if trace() {
                    eprintln!("  report deadline closes {i} at {}", self.now);
                }
                self.close(i, Cause::Transport);
            } else {
                self.apply(Action::FinishStop(i))?;
            }
        }
        self.now = to;
        Ok(())
    }

    /// The line client's unwritten-report watchdog starts when a judging socket owes
    /// a report. A later change to the report or a new word leaves that deadline alone.
    fn report_watchdog_due(dev: &Dev) -> Option<u64> {
        let sock = dev.sock.as_ref().filter(|sock| sock.judging)?;
        sock.owed_since.into_iter().chain(sock.granted.as_ref().map(|grant| grant.owed_since))
            .map(|owed| owed.saturating_add(REPORT_WATCHDOG_MS))
            .chain(sock.first_recovery_due).min()
    }

    /// H7's record (C32): after every action, the claim each rule owes, unhanded, and when it
    /// was first seen owed. (Device 0 hands its report late; the others hand it at once.)
    fn note_rule_owed(&mut self) {
        let now = self.now;
        for dev in &mut self.devs {
            // The first claim seen owed in the rule's owed stretch (C34): kept through newer
            // claims and pauses until the state is handed over.
            let owed = dev.device.host_rule().is_some_and(|rule| rule.owed());
            let claims = dev.device.host_rule().filter(|rule| rule.owed()).and_then(|rule| rule.state().held_claim()).is_some();
            dev.rule_owed = match (owed, dev.rule_owed) {
                (false, _) => None,
                (true, Some(from)) => Some(from),
                (true, None) => claims.then_some(now),
            };
        }
    }

    fn apply_one(&mut self, action: Action) -> Result<(), String> {
        use Action::*;
        if trace() && !matches!(action, Housekeep(_) | Turn(_)) {
            eprintln!("  {action:?} at {}", self.now);
        }
        // A person's acts are a moment apart.
        if matches!(action, Press(_) | Offer(_) | Pause(_) | FPlay(_) | FPause(_) | FNext(_) | FVolume(_) | FPlayThis(_)
            | FJump(_) | Take(_) | Give(..) | Pick(..) | CarOn(_) | CarOff(_))
        {
            self.advance_clock(100)?;
        }
        if let PNext(_, gap) | PPlay(_, gap) | PPause(_, gap) = action && gap > 0 {
            self.advance_clock(gap)?;
        }
        let now = self.now;
        match action {
            Offer(i) | FPlay(i) | FPause(i) | FNext(i) | FPlayThis(i) | FJump(i) | PNext(i, _) | PPlay(i, _) | PPause(i, _)
            | Take(i) | Give(i, _) | Pick(i, _) => self.devs[i].local_pause_at = None,
            Pause(i) => self.devs[i].local_pause_at = Some(now),
            _ => {}
        }
        if let Press(i) | Offer(i) | Pause(i) | Take(i) | Give(i, _) | Pick(i, _) | CarOn(i) | CarOff(i) = action {
            self.devs[i].other_act_at = now;
        }
        match action {
            Open(i) => self.open(i),
            DeliverReady(i) => {
                let Some(id) = self.devs[i].sock.as_ref().map(|sock| sock.id) else { return Ok(()) };
                let ready = self.ready_places(i);
                if let Some(sock) = self.devs[i].sock.as_mut() {
                    sock.ready = true;
                }
                let clock = self.clock(i);
                self.call(i, |device, _| device.ready(id, ready, clock));
                self.tell_roster(i);
            }
            Close(i) => self.close(i, Cause::Transport),
            Flap(i) => {
                let Some(old) = self.devs[i].sock.as_ref().map(|sock| (sock.judge, sock.ready, sock.id)) else { return Ok(()) };
                self.judge(Happened::Closed { line: old.0, cause: Cause::Replaced, heard_at: now as i64 });
                self.devs[i].sock = None;
                self.open(i);
                let Some(new) = self.devs[i].sock.take() else { return Ok(()) };
                self.judge(Happened::Closed { line: new.judge, cause: Cause::Transport, heard_at: now as i64 });
                // The replacement's close reaches the device; its Ready never does.
                let clock = self.clock(i);
                self.call(i, |device, _| device.close(new.id, clock));
                let _ = old;
                self.tell_roster(i);
            }
            Press(i) => self.start_here(i, false),
            Offer(i) => {
                // Taken through core, as the apps take it: a plain Play on a player already
                // sounding goes on sounding.
                let clock = self.clock(i);
                let Some(taken) = self.devs[i].device.host_take_offer(clock) else { return Ok(()) };
                let dev = &mut self.devs[i];
                dev.device.counted(crate::ways::Owed { count: true, claim: true });
                let keeps = taken.play.is_none() && dev.player.intends && dev.player.sounding;
                if !keeps {
                    dev.player.overtake_stop();
                    dev.player.queue += 1;
                    dev.player.intends = true;
                    dev.player.sounding = false;
                    dev.player.stalled = false;
                    dev.player.holding = false;
                }
                self.sync(i);
                self.expect(i, false);
                self.expect_on(Some(i));
            }
            Pause(i) => {
                let dev = &mut self.devs[i];
                dev.device.counted(crate::ways::Owed { count: true, claim: true });
                dev.player.intends = false;
                dev.player.sounding = false;
                dev.player.stalled = false;
                dev.player.holding = false;
                self.sync(i);
                self.paused_on(i);
            }
            Sound(i) => {
                self.devs[i].player.sounding = true;
                self.sync(i);
            }
            Stall(i) => {
                self.devs[i].player.sounding = false;
                self.devs[i].player.stalled = true;
                self.sync(i);
                // A winner whose player stalls is ended outside the judge's sight, unless it recovers.
                if let Some(expect) = self.expected.as_mut().filter(|expect| expect.lost_to == Some(i)) {
                    expect.winner_ended = true;
                }
            }
            Recover(i) => {
                self.devs[i].player.sounding = true;
                self.devs[i].player.stalled = false;
                self.sync(i);
                if let Some(expect) = self.expected.as_mut().filter(|expect| expect.lost_to == Some(i)) {
                    expect.winner_ended = false;
                }
            }
            Fail(i) => {
                let dev = &mut self.devs[i];
                dev.player.intends = false;
                dev.player.sounding = false;
                dev.player.holding = false;
                dev.device.host_ended();
                dev.told = (false, false);
                self.sync(i);
                // A taker that never sounds ends what it expected; a winner that fails is ended.
                if let Some(expect) = self.expected.as_mut() {
                    if expect.on == Some(i) || (expect.moving && expect.device == i) {
                        expect.cancelled = true;
                    }
                    if expect.lost_to == Some(i) {
                        expect.winner_ended = true;
                    }
                }
            }
            FinishStop(i) => {
                let winner = self.devs[i].player.stop_winner.take().or(self.word_host(i));
                let was_stalled = self.devs[i].player.stalled || std::mem::take(&mut self.devs[i].player.stop_stalled);
                let dev = &mut self.devs[i];
                dev.player.stopping = false;
                dev.player.stop_requested_at = None;
                dev.player.intends = false;
                dev.player.sounding = false;
                dev.player.stalled = false;
                dev.player.holding = false;
                self.sync(i);
                if let Some(act) = self.devs[i].player.stop_act.take() {
                    let latest = self.latest_claims(i);
                    let mut told = None;
                    self.call(i, |device, _| {
                        let stopped = device.host_stopped(act, true, &latest);
                        told = stopped.as_ref().map(|(stop, effects)| (stop.act, stop.lost,
                            effects.iter().any(|effect| matches!(effect, LiveEffect::Say(said) if said == crate::link::words::MOVED_ELSEWHERE))));
                        stopped.map(|(_, effects)| effects).unwrap_or_default()
                    });
                    // C62: "Playback has moved to another device." is said exactly for a stop
                    // core judged lost, and never for music this device gave away itself.
                    if let Some((stopped, lost, said)) = told {
                        if lost != said {
                            self.press_fault.get_or_insert_with(|| format!("C62: device {i}'s stop of {stopped:?}: lost {lost}, said {said}"));
                        } else if said && self.devs[i].gave == Some(stopped) {
                            self.press_fault.get_or_insert_with(|| format!("C62: device {i} said its music moved after giving {stopped:?} away itself"));
                        }
                    }
                }
                self.stopped_by_word(i, winner, was_stalled);
            }
            RefuseStop(i) => self.devs[i].player.refuse_stop = true,
            Paint(i) => {
                let authorized = self.authorized(i);
                self.devs[i].painted = self.devs[i].device.view(self.clock(i), &authorized);
            }
            FPlay(i) | FPause(i) | FNext(i) | FVolume(i) | FJump(i) | PNext(i, _) | PPlay(i, _) | PPause(i, _) => {
                let painted = matches!(action, PNext(..) | PPlay(..) | PPause(..));
                let press = match action {
                    FPlay(_) | PPlay(..) => Key::Play(true),
                    FPause(_) | PPause(..) => Key::Play(false),
                    FNext(_) | PNext(..) => Key::Next,
                    FVolume(_) => Key::Volume(0.3),
                    _ => Key::Jump(0),
                };
                let nonce = self.nonce();
                let host = match self.route(i, Pressed::Transport) {
                    Some(Route::Host(device)) => Some(device.get() as usize - 1),
                    _ => None,
                };
                if matches!(action, FPause(_) | PPause(..)) {
                    // Pausing the music there.
                    if let Some(host) = host {
                        self.paused_on(host);
                    }
                    self.paused_since_start = host;
                } else if matches!(action, FPlay(_) | PPlay(..) | FJump(_)) && !self.devs[i].device.take_under_way() {
                    // (While this device's own take is under way the take is what it expects.)
                    self.expect(i, false);
                    self.expect_press(nonce);
                    self.expect_on(host);
                    // A Play or a Jump to a song in the host's queue is about the named host's music.
                    if let Some(expect) = self.expected.as_mut() {
                        expect.plain = true;
                    }
                }
                let authorized = self.authorized(i);
                let view = if painted { self.devs[i].painted.clone() } else { self.devs[i].device.view(self.clock(i), &authorized) };
                self.observe_follower_press(i, nonce, matches!(press, Key::Play(_) | Key::Next | Key::Previous | Key::Toggle),
                    matches!(press, Key::Volume(_)));
                let earlier = self.c52_pressed(i, nonce, view.as_ref(), host, painted);
                if painted {
                    self.call(i, |device, turn| device.press_on_host_player(view.as_ref(), None, press, nonce, turn));
                } else {
                    self.call(i, |device, turn| device.press(view.as_ref(), press, nonce, turn));
                }
                self.c52_taken(i, nonce, earlier);
            }
            FPlayThis(i) => {
                let nonce = self.nonce();
                let taking = self.devs[i].device.take_under_way();
                if !taking {
                    self.expect(i, false);
                    self.expect_press(nonce);
                }
                let host = match self.route(i, Pressed::Song) {
                    Some(Route::Host(device)) => Some(device.get() as usize - 1),
                    _ => None,
                };
                if !taking {
                    self.expect_on(host);
                }
                let ids = ["t1".to_string(), "t2".to_string()];
                // A tapped song is a start a relative press may follow (C50); it quotes no view.
                let earlier = self.c52_pressed(i, nonce, None, host, false);
                // None: the app plays it here, as a start of its own.
                if self.call(i, |device, turn| device.play(&ids, 0, "Tapped", nonce, turn)).is_none() {
                    self.start_here(i, false);
                }
                self.c52_taken(i, nonce, earlier);
            }
            Take(i) => {
                let nonce = self.nonce();
                // A take of a paused host's music holds it: nothing is expected to sound.
                let host = self.rule(i).and_then(|rule| rule.may_take_from()).map(|device| device.get() as usize - 1);
                if host.is_some_and(|host| self.devs[host].player.intends && self.paused_since_start != Some(host)) {
                    self.expect(i, true);
                    self.expect_press(nonce);
                    // Its music comes from that host: if the word stops it there first, the
                    // take finds it paused.
                    self.expect_on(host);
                    if let Some(expect) = self.expected.as_mut() {
                        expect.take = true;
                    }
                } else {
                    // A later act of the person's: what an earlier press expected is replaced.
                    self.cancel();
                }
                self.c52_take(i);
                // The PC takes as the Windows app does, with one bounded wait (F16); music left
                // here is taken so by either app (PH1).
                let left = host.is_none();
                if self.devs[i].place.kind == DeviceKind::Pc || left {
                    self.bounded_takes.insert(nonce);
                    self.call(i, |device, turn| device.play_here_with_bounded_wait(nonce, turn));
                } else {
                    self.call(i, |device, turn| device.play_here(nonce, turn));
                }
                // A take not made at all ("Not here just now") is resolved by those words.
                if !self.devs[i].device.take_under_way() {
                    self.press_failed(i, nonce);
                }
            }
            Give(i, j) => {
                let Some(target) = self.peer_of(i, j) else { return Ok(()) };
                let nonce = self.nonce();
                self.expect(i, true);
                self.expect_press(nonce);
                self.expect_on(Some(j));
                if let Some(expect) = self.expected.as_mut() {
                    expect.give = Some(ExpectedGive { pressed_at: now, loaded: None });
                }
                // The public steering entry point, as an app could still call it.
                self.call(i, |device, turn| device.give(target, nonce, turn).into_iter().collect::<Vec<_>>());
                self.unsent_move(i, nonce);
            }
            Pick(i, j) => {
                let Some(target) = self.peer_of(i, j) else { return Ok(()) };
                let nonce = self.nonce();
                // A start there, or a give of music that is playing; a paused give holds.
                let giving = self.rule(i).is_some_and(|rule| rule.may_give());
                if !giving || (self.devs[i].player.intends && self.paused_since_start != Some(i)) {
                    self.expect(i, true);
                    self.expect_press(nonce);
                    self.expect_on(Some(j));
                    if giving && let Some(expect) = self.expected.as_mut() {
                        expect.give = Some(ExpectedGive { pressed_at: now, loaded: None });
                    }
                } else {
                    self.cancel();
                }
                let playing = self.rule(i).and_then(|rule| rule.act());
                let mut sent = false;
                self.call(i, |device, turn| {
                    let effects = device.choose(target, false, nonce, turn);
                    sent = effects.iter().any(|effect| matches!(effect, LiveEffect::Send { .. }));
                    effects
                });
                if giving && sent {
                    self.devs[i].gave = playing;
                }
                self.unsent_move(i, nonce);
            }
            CarOn(i) | CarOff(i) => {
                let on = matches!(action, CarOn(_));
                let clock = self.clock(i);
                self.devs[i].device.host_car(on, clock);
                self.sync(i);
            }
            GrantReport(i) => {
                let clock = self.clock(i);
                let dev = &mut self.devs[i];
                let Some(sock) = dev.sock.as_mut().filter(|sock| sock.judging && !sock.stuck && sock.granted.is_none()) else { return Ok(()) };
                let Some(owed_since) = sock.owed_since.take() else { return Ok(()) };
                sock.owed = false;
                sock.seq += 1;
                let mut sound = dev.policy.frame(sock.seq, clock);
                let taken_back = sound.act.is_some() && sound.act == sock.taken_back.get();
                sock.withheld = !taken_back && !sound.leaving && sock.start_gives_way(&dev.policy);
                if taken_back || sock.withheld {
                    (sound.sounding, sound.holding) = (false, false);
                }
                sock.granted = Some(GrantedReport {
                    sound,
                    owed_since,
                    hold_from: sock.hold_from.take(),
                    write_by: (now + REPORT_WRITE_MS).min(owed_since + REPORT_WATCHDOG_MS).min(sock.first_recovery_due.unwrap_or(u64::MAX)),
                });
            }
            WriteReport(i) => {
                if self.devs[i].sock.as_ref().is_some_and(|sock| sock.granted.is_none()) {
                    self.apply_one(GrantReport(i))?;
                }
                let Some(sock) = self.devs[i].sock.as_mut().filter(|sock| !sock.stuck) else { return Ok(()) };
                let Some(grant) = sock.granted.take() else { return Ok(()) };
                let sound = grant.sound;
                if let Some(act) = sound.act.filter(|_| sound.sounding || sound.holding) {
                    sock.claims.retain(|(known, _)| *known != act);
                    sock.claims.push((act, sound.seq));
                }
                sock.up.push_back(sound);
            }
            DeliverReport(i) => self.deliver_report(i)?,
            WriteWord(i) => {
                if let Some(sock) = self.devs[i].sock.as_mut().filter(|sock| sock.down.is_none()) {
                    sock.down = sock.slot.take();
                }
            }
            DeliverWord(i) => {
                let clock = self.clock(i);
                let dev = &mut self.devs[i];
                let policy = dev.policy;
                let held = policy.held_claim();
                let sounding = dev.player.sounding;
                let me = dev.place.device;
                let Some(sock) = dev.sock.as_mut().filter(|sock| sock.ready) else { return Ok(()) };
                let Some(word) = sock.down.take() else { return Ok(()) };
                if !sock.judging && sock.owed {
                    sock.owed_since = Some(now);
                    sock.note_claim(now, held);
                    if held.is_some() && sounding
                        && word.device.is_some_and(|host| host != me)
                    {
                        sock.first_recovery_due = Some(now + REPORT_WATCHDOG_MS);
                    }
                }
                if word.seen > 0 {
                    sock.first_recovery_due = None;
                }
                sock.judging = true;
                let line = sock.id;
                let seen_claim = sock.claims.iter().any(|(_, seq)| word.seen >= *seq);
                let other = word.device.map(|device| device.get() as usize - 1).filter(|host| *host != i);
                let covers = held.is_some_and(|act| !sock.owed
                    && sock.granted.as_ref().is_none_or(|grant| {
                        grant.sound.act != Some(act) || !(grant.sound.sounding || grant.sound.holding) || word.seen >= grant.sound.seq
                    })
                    && sock.claims.iter().any(|(known, seq)| *known == act && word.seen >= *seq));
                sock.elsewhere = (other.is_some() && !word.away).then_some((word.n, word.seen));
                if sock.withheld && !sock.start_gives_way(&policy) {
                    (sock.withheld, sock.owed) = (false, true);
                    sock.owed_since.get_or_insert(now);
                    sock.note_claim(now, held);
                }
                dev.rival_retirements.word(other.is_some(), covers);
                if let Some(host) = other.filter(|_| seen_claim) {
                    self.devs[i].beaten_by = Some(host);
                }
                self.devs[i].device.host_heard(Heard::Word { line, word }, clock);
                self.sync(i);
            }
            DeliverPeer(i, j) => {
                let Some((line, from, message)) = self.peers.get_mut(&(i, j)).and_then(|queue| queue.pop_front()) else { return Ok(()) };
                let sender_here = self.devs[i].sock.as_ref().is_some_and(|sock| sock.id == line);
                let to = self.devs[j].sock.as_ref().filter(|sock| sock.ready && sock.place == message.to).map(|sock| sock.id);
                match (sender_here, to) {
                    (true, Some(to)) => {
                        self.age.reading = (message.kind == PeerKind::Ask).then_some(message.nonce);
                        let marked = MarkedPeer::at_ingress(to, message.forward(&from));
                        self.call(j, |device, turn| device.receive(marked, turn));
                        self.age.reading = None;
                    }
                    (true, None) => {
                        let reply = line::Reply { to: message.to, nonce: message.nonce, delivery: line::Delivery::NotThere };
                        self.call(i, |device, _| device.delivery(line, reply));
                    }
                    _ => {}
                }
            }
            Finish(i) => {
                let version = self.host_version(i);
                let dev = &mut self.devs[i];
                if let Some(id) = dev.works.pop_front() {
                    let before = dev.device.host.as_ref().and_then(|side| side.arriving);
                    let (song, carried) = (dev.player.song_id(), dev.player.carried);
                    self.call(i, |device, turn| device.finish(id, &Everything, &[], turn));
                    self.c52_finished(i, id.nonce, version, song, carried);
                    let arriving = self.devs[i].device.host.as_ref().and_then(|side| side.arriving);
                    if arriving != before
                        && let Some((act, Some(source), _)) = arriving
                        && let Some(expect) = self.expected.as_mut()
                        && expect.press == Some(id.nonce) && expect.on == Some(i)
                        && self.devs[expect.device].place.device == source
                        && let Some(give) = expect.give.as_mut()
                    {
                        give.loaded = Some(act);
                    }
                } else if let Some(id) = dev.pulls.pop_front() {
                    self.call(i, |device, turn| device.finish_pull(id, &Everything, turn));
                } else if let Some(request) = dev.marks.pop_front() {
                    self.call(i, |device, turn| device.mark_finished(request, MarkResult::Written, turn));
                } else if let Some(key) = dev.pauses.pop_front() {
                    self.call(i, |device, turn| device.pause_marked(key, turn));
                }
            }
            Turn(i) => {
                // As the Windows app does: the rule's time first, then the turn (C31 round 2).
                let clock = self.clock(i);
                self.devs[i].device.host_tick(clock);
                let refusing = self.devs[i].player.refuse_stop;
                let winner = self.word_host(i);
                let was_stalled = self.devs[i].player.stalled;
                let was_playing = self.devs[i].player.intends;
                let was_stopping = self.devs[i].player.stopping;
                let latest = self.latest_claims(i);
                match self.devs[i].player.style {
                    StopStyle::Split => {
                        // The stop is handed to the player; it finishes later (`FinishStop`).
                        if !self.devs[i].player.stopping
                            && let Some(stop) = self.devs[i].device.host_stop_due(&latest)
                        {
                            let player = &mut self.devs[i].player;
                            player.stop_requests += 1;
                            if player.refuse_stop {
                                // Declined: the app says so.
                                player.refuse_stop = false;
                                self.call(i, |device, _| device.host_stopped(stop.act, false, &latest).map(|(_, effects)| effects).unwrap_or_default());
                            } else {
                                player.stopping = true;
                                player.stop_act = Some(stop.act);
                                player.stop_winner = winner;
                                player.stop_stalled = player.stalled;
                            }
                        }
                    }
                    StopStyle::Sync | StopStyle::Async => {
                        self.call(i, |device, turn| device.host_turn(turn, &latest).map(|(_, effects)| effects).unwrap_or_default());
                        if self.devs[i].player.stopping && self.devs[i].player.stop_winner.is_none() {
                            self.devs[i].player.stop_winner = winner;
                        }
                        if was_playing && !self.devs[i].player.intends {
                            self.stopped_by_word(i, winner, was_stalled);
                        }
                    }
                }
                let player = &mut self.devs[i].player;
                if player.stopping && !was_stopping {
                    player.stop_requested_at = Some(now);
                }
                self.bounded_hold(i, refusing)?;
            }
            Housekeep(i) => {
                let clock = self.clock(i);
                let due = self.devs[i].device.looks_due(clock);
                for (peer, want) in due {
                    let nonce = self.nonce();
                    self.call(i, |device, turn| device.ask(peer, LiveAsk::Look(want), nonce, turn).into_iter().collect::<Vec<_>>());
                }
                let nonce = self.nonce();
                let expired = self.devs[i].device.host.as_ref().and_then(|side| side.arriving)
                    .filter(|(act, _, deadline)| clock >= *deadline && self.rule(i).and_then(|rule| rule.act()) == Some(*act));
                self.call(i, |device, turn| device.poll(Some(nonce), turn));
                if let Some((act, Some(source), _)) = expired
                    && self.rule(i).is_some_and(|rule| rule.act().is_none())
                    && self.devs[i].device.host.as_ref().is_some_and(|side| side.arriving.is_none())
                {
                    self.gave_up_give(i, act, source);
                }
                self.devs[i].device.host_tick(clock);
                self.sync(i);
            }
            LifeMove(i) => self.life_move(i)?,
            HandOver(i) => {
                self.handing = true;
                self.sync(i);
                self.handing = false;
            }
            StallWrites(i) => {
                if let Some(sock) = self.devs[i].sock.as_mut() {
                    sock.stuck = true;
                }
            }
            Advance(step) => {
                self.advance_clock(step)?;
                self.judge(Happened::Tick);
                for i in (0..self.devs.len()).filter(|i| !self.sleeps(*i)).collect::<Vec<_>>() {
                    self.tick(i);
                }
            }
            Sleep(i) => self.asleep = Some((i, now)),
            Wake(i) => {
                if self.asleep.take_if(|(asleep, _)| *asleep == i).is_none() {
                    return Ok(());
                }
                // The roster comes before anything sent by a place that is new in it.
                if std::mem::take(&mut self.roster_owed) {
                    self.tell_places(i);
                }
                self.advance_clock(0)?;
                self.tick(i);
            }
            Rest => self.rest()?,
            TryStart(i) => {
                // Tried at rest: everything delivered, no press of anyone's still waiting or in
                // flight (a late command may take the seat, b5), and more than three seconds
                // after any other start.
                self.heal();
                self.settle()?;
                for _ in 0..120 {
                    if self.quiet() {
                        break;
                    }
                    self.advance_clock(1_000)?;
                    self.judge(Happened::Tick);
                    self.settle()?;
                }
                self.advance_clock(4_000)?;
                self.judge(Happened::Tick);
                self.settle()?;
                self.start_here(i, true);
                self.settle()?;
                self.advance_clock(1_000)?;
                self.judge(Happened::Tick);
                self.settle()?;
                let seat = self.kept.seat().map(|seat| seat.device);
                if seat != Some(self.devs[i].place.device) || !self.devs[i].player.sounding {
                    return Err(format!("H3: a deliberate start on device {i} at rest did not take the seat ({seat:?}, sounding {})",
                        self.devs[i].player.sounding));
                }
            }
        }
        self.own_shown()
    }

    fn tick(&mut self, i: usize) {
        let clock = self.clock(i);
        self.devs[i].device.host_tick(clock);
        self.sync(i);
    }

    /// H5 (C26), after every action: a device that intends to sound (or holds) its own
    /// activation, not handed a stop, shows no other device as host (the car shows nobody).
    fn own_shown(&self) -> Result<(), String> {
        use crate::link::host::Shown;
        for (i, dev) in self.devs.iter().enumerate() {
            // W31 review, MUST 1: core's next deadline is absent or ahead after every action.
            if !self.sleeps(i) {
                dev.device.deadline_kept(self.clock(i)).map_err(|fault| format!("core's next deadline on device {i}: {fault}"))?;
            }
            // AGE: whatever is known of another device told its clock too, so that no press for
            // it is refused for want of that.
            if dev.device.session.iter().flat_map(|session| session.peers.values())
                .any(|peer| (peer.state.is_some() || peer.display.is_some()) && peer.clock.is_none())
            {
                return Err(format!("AGE: device {i} heard a device and does not know its clock"));
            }
            let Some(rule) = dev.device.host_rule() else { continue };
            let own = (dev.player.intends || dev.player.holding) && !dev.player.stopping
                && rule.act().is_some() && rule.stopping().is_none();
            let shown = rule.shown();
            if own && matches!(shown, Shown::There { .. } | Shown::Held { .. }) {
                return Err(format!("H5: device {i} intends to sound its own activation {:?} and shows {shown:?}", rule.act()));
            }
            if own && rule.in_car() && shown != Shown::Nobody {
                return Err(format!("H5: device {i} in the car shows {shown:?}"));
            }
        }
        Ok(())
    }

    /// Every line's writes go on (at rest the lines are healthy).
    fn heal(&mut self) {
        for dev in &mut self.devs {
            if let Some(sock) = dev.sock.as_mut() {
                sock.stuck = false;
            }
        }
    }

    /// H7 (C31 round 2; C32's anchor), after a turn: once `OWED_HOLD_MS` has passed since the
    /// device's claim became owed (in its rule, not yet handed; or in its line client, handed
    /// and not yet written), the device is stopped or stopping if the word would stop it,
    /// unless its player declined. Under Nobody the current unwritten claim can wait for its
    /// write (S29).
    fn bounded_hold(&self, i: usize, refusing: bool) -> Result<(), String> {
        let dev = &self.devs[i];
        let (Some(sock), Some(rule)) = (dev.sock.as_ref(), dev.device.host_rule()) else { return Ok(()) };
        // (A declined stop is tried again after a short wait.)
        let retrying = dev.device.host.as_ref().and_then(|side| side.stop_retry_at.get()).is_some_and(|at| at > self.clock(i));
        if refusing || retrying || dev.player.stopping || !dev.player.intends || rule.stopping().is_some() {
            return Ok(());
        }
        let playing = rule.act();
        if dev.player.sounding && playing.and_then(|act| dev.rival_retirements.give_way(act)).is_some()
            && matches!(rule.authority(), Authority::Host { device, .. } if device != dev.place.device)
        {
            return Err(format!("C6: device {i} took a player turn after a third uncovered rival line without stopping"));
        }
        let rule_claims = rule.owed() && rule.state().held_claim().is_some() && rule.state().held_claim() == playing;
        let in_rule = dev.rule_owed.filter(|_| rule_claims);
        let in_line = sock.hold_from.filter(|_| sock.owed && sock.judging && dev.policy.held_claim().is_some() && dev.policy.held_claim() == playing);
        let in_write = sock.granted.as_ref().filter(|grant| grant.sound.act == playing
            && (grant.sound.sounding || grant.sound.holding)).and_then(|grant| grant.hold_from);
        let in_line = in_line.into_iter().chain(in_write).min();
        let owed_from = in_rule.into_iter().chain(in_line).max();
        if rule.authority() == Authority::Nobody && (rule_claims || in_line.is_some()) {
            if in_line.is_some() {
                let deadline = Self::report_watchdog_due(dev)
                    .ok_or_else(|| format!("H7: device {i}'s unwritten Nobody claim has no watchdog"))?;
                if self.now >= deadline {
                    return Err(format!("H7: device {i}'s Nobody hold survived its line watchdog"));
                }
            }
            let latest = self.latest_claims(i);
            return if rule.due(&latest).is_none() {
                Ok(())
            } else {
                Err(format!("H7: device {i}'s Nobody word stops a current unwritten claim"))
            };
        }
        if owed_from.is_some_and(|from| self.now < from + crate::link::host::OWED_HOLD_MS) {
            return Ok(());
        }
        let written = sock.claims.clone();
        let line = sock.id;
        let latest = move |at: LineId, act: Act, _| (at == line).then(|| written.iter().find(|(known, _)| *known == act).map(|(_, seq)| *seq)).flatten();
        if rule.due_unheld(&latest).is_some() {
            return Err(match owed_from {
                Some(from) => format!("H7: device {i} plays {} ms after its claim became owed, and a word stops it", self.now - from),
                None => format!("H7: device {i} plays with no claim owed, and a word stops it"),
            });
        }
        Ok(())
    }

    /// H6 (C30): a life move of the same account changes nothing about who sounds, and the
    /// device's line is handed no report it would not otherwise have. Settled before and after;
    /// what sounds, the seat and every device's activation are the same. With `life-quiet`
    /// masked in, the app hands the line a quiet report instead (the phone's fault of 1 Dec).
    fn life_move(&mut self, i: usize) -> Result<(), String> {
        self.settle()?;
        let before = self.who_sounds();
        let owed = self.devs[i].sock.as_ref().map(|sock| sock.owed);
        if masked("life-quiet") {
            let dev = &mut self.devs[i];
            dev.policy = State::default();
            if let Some(sock) = dev.sock.as_mut() {
                sock.owed = true;
                if sock.judging {
                    sock.owed_since.get_or_insert(self.now);
                }
            }
        }
        if !masked("life-unreported") && self.devs[i].sock.as_ref().map(|sock| sock.owed) != owed {
            return Err(format!("H6: a life move on device {i} handed its line a report"));
        }
        self.settle()?;
        let after = self.who_sounds();
        if after != before {
            return Err(format!("H6: a life move on device {i} changed who sounds: {before:?} -> {after:?}"));
        }
        Ok(())
    }

    /// What sounds, the seat, and each device's activation.
    fn who_sounds(&self) -> (Vec<bool>, Option<DeviceId>, Vec<Option<Act>>) {
        (self.devs.iter().map(|dev| dev.player.sounding).collect(),
         self.kept.seat().map(|seat| seat.device),
         self.devs.iter().map(|dev| dev.device.host_rule().and_then(|rule| rule.act())).collect())
    }

    fn deliver_report(&mut self, i: usize) -> Result<(), String> {
        let Some(sock) = self.devs[i].sock.as_mut() else { return Ok(()) };
        let Some(sound) = sock.up.pop_front() else { return Ok(()) };
        let line = sock.judge;
        let now = self.now as i64;
        let before = self.kept.seat();
        let lease = before.is_some_and(|seat| seat.lease_until.is_some_and(|until| now < until));
        let start = sound.age_ms.map(|age| now - age as i64);
        let me = self.devs[i].place.device;
        let must_win = sound.sounding && !sound.leaving
            && before.is_some_and(|seat| seat.device != me && seat.away_until.is_none())
            && start.is_some_and(|start| before.unwrap().start.is_none_or(|host| start > host + NEAR_MS as i64))
            && (!lease || sound.deliberate || sound.car);
        let told = self.judge(Happened::Reported { line, sound: sound.clone() });
        // Told to stop: the device that holds the seat is what beat it (the word saying so may
        // be replaced in the line's one slot before it is delivered).
        if told.decision.is_some_and(|decision| decision.outcome == judge::Outcome::Stop)
            && let Some(seat) = self.kept.seat()
        {
            self.devs[i].beaten_by = Some(seat.device.get() as usize - 1);
        }
        // Displaced from the seat by another's claim.
        if before.is_some_and(|seat| seat.device != me)
            && let Some(old) = before.filter(|seat| self.kept.seat().is_some_and(|now| now.device == me && seat.device != me))
        {
            self.devs[old.device.get() as usize - 1].beaten_by = Some(i);
        }
        if must_win && self.kept.seat().map(|seat| seat.device) != Some(me) {
            return Err(format!("H4: a start more than three seconds later did not win: device {i} {sound:?} against {before:?}"));
        }
        Ok(())
    }

    /// Deliver everything on healthy lines, let every buffering player sound, carry out every
    /// lookup, take every player turn, until nothing moves.
    fn settle(&mut self) -> Result<(), String> {
        use Action::*;
        // Nobody sleeps at rest.
        if let Some((asleep, _)) = self.asleep {
            self.apply(Wake(asleep))?;
        }
        for _ in 0..200 {
            let before = self.fingerprint();
            for i in 0..self.devs.len() {
                if self.devs[i].sock.is_none() {
                    self.apply(Open(i))?;
                }
                if self.devs[i].sock.as_ref().is_some_and(|sock| !sock.ready) {
                    self.apply(DeliverReady(i))?;
                }
                let p = &self.devs[i].player;
                if p.intends && !p.sounding && !p.stalled {
                    self.apply(Sound(i))?;
                }
                if i == 0 && self.devs[0].device.host_rule().is_some_and(|rule| rule.owed()) {
                    self.apply(HandOver(0))?;
                }
                for _ in 0..8 {
                    if self.devs[i].sock.as_ref().is_some_and(|sock| sock.judging && (sock.owed || sock.granted.is_some())) {
                        self.apply(WriteReport(i))?;
                    }
                    while self.devs[i].sock.as_ref().is_some_and(|sock| !sock.up.is_empty()) {
                        self.apply(DeliverReport(i))?;
                    }
                }
                for j in 0..self.devs.len() {
                    while self.peers.get(&(i, j)).is_some_and(|queue| !queue.is_empty()) {
                        self.apply(DeliverPeer(i, j))?;
                    }
                }
                while !(self.devs[i].works.is_empty() && self.devs[i].pulls.is_empty() && self.devs[i].marks.is_empty() && self.devs[i].pauses.is_empty()) {
                    self.apply(Finish(i))?;
                }
                if self.devs[i].sock.as_ref().is_some_and(|sock| sock.slot.is_some() && sock.down.is_none()) {
                    self.apply(WriteWord(i))?;
                }
                if self.devs[i].sock.as_ref().is_some_and(|sock| sock.down.is_some()) {
                    self.apply(DeliverWord(i))?;
                }
                self.apply(Turn(i))?;
                if self.devs[i].player.stopping {
                    self.apply(FinishStop(i))?;
                }
                self.apply(Housekeep(i))?;
            }
            if self.fingerprint() == before && !self.in_flight() {
                return Ok(());
            }
        }
        Err("the harness did not come to rest".into())
    }

    /// Anything on the wire or waiting to be delivered or carried out.
    fn in_flight(&self) -> bool {
        self.peers.values().any(|queue| !queue.is_empty())
            || self.devs.iter().any(|dev| !(dev.works.is_empty() && dev.pulls.is_empty() && dev.marks.is_empty() && dev.pauses.is_empty())
                || dev.sock.as_ref().is_some_and(|sock| !sock.ready || !sock.up.is_empty() || sock.slot.is_some() || sock.down.is_some()
                    || (sock.judging && (sock.owed || sock.granted.is_some()) && !sock.stuck))
                || (dev.player.intends && !dev.player.sounding && !dev.player.stalled)
                || dev.player.stopping)
    }

    /// No press waiting or in flight anywhere, and nothing waiting to be carried out.
    fn quiet(&self) -> bool {
        self.devs.iter().enumerate().all(|(i, dev)| {
            // (A declined stop is tried again after a short wait.)
            dev.device.host.as_ref().is_none_or(|side| side.stop_retry_at.get().is_none_or(|at| at <= self.clock(i))) &&
            dev.works.is_empty() && dev.pulls.is_empty() && dev.device.pending.is_none() && dev.device.pull.is_none()
                && dev.device.session.as_ref().is_none_or(|session| session.peers.values()
                    .all(|peer| peer.pressed.is_empty() && peer.outgoing.is_none()))
        }) && self.peers.values().all(VecDeque::is_empty)
    }

    fn fingerprint(&self) -> String {
        let devs: Vec<String> = self.devs.iter().map(|dev| {
            let peers = dev.device.session.as_ref().map(|session| session.peers.values()
                .map(|peer| (peer.last_sent, peer.last_read, peer.pressed.len(), peer.outgoing.is_some(), peer.look.is_some()))
                .collect::<Vec<_>>());
            format!("{:?}|{:?}|{:?}|{:?}|{peers:?}|{}|{}|{}|{}", dev.player, dev.sock, dev.policy, dev.device.host_rule(),
                dev.works.len(), dev.pulls.len(), dev.marks.len(), dev.pauses.len())
        }).collect();
        let peers: usize = self.peers.values().map(VecDeque::len).sum();
        format!("{devs:?}|{:?}|{peers}", self.kept)
    }

    /// Rest with healthy lines and check the properties of the judge's model there.
    fn rest(&mut self) -> Result<(), String> {
        // At rest the lines are healthy: stuck writes go on (a stuck line is closed by its
        // watchdog and reopened; here it is let write).
        self.heal();
        self.settle()?;
        // At rest no press is waiting: time passes (a follower's periodic look) until none is.
        for _ in 0..60 {
            if self.quiet() {
                break;
            }
            self.advance_clock(1_000)?;
            self.judge(Happened::Tick);
            self.settle()?;
        }
        self.advance_clock(1_000)?;
        self.judge(Happened::Tick);
        self.settle()?;
        self.bounded_takes_resolved()?;
        // 1: at most one device intends to sound.
        let intending = self.devs.iter().filter(|dev| dev.player.intends && !dev.player.stalled).count();
        if intending > 1 {
            return Err(format!("H1: {intending} devices intend to sound"));
        }
        // 3: every host the server names holds its activation and its own word lets it play.
        if let Some(seat) = self.kept.seat().filter(|seat| seat.away_until.is_none()) {
            let i = seat.device.get() as usize - 1;
            let rule = self.rule(i);
            if rule.and_then(|rule| rule.act()) != Some(seat.act) {
                return Err(format!("the host {i} does not hold the activation named: {seat:?}, it holds {:?}", rule.and_then(|rule| rule.act())));
            }
            let named = rule.map(|rule| rule.authority());
            if !matches!(named, Some(crate::link::host::Authority::Host { device, act, .. }) if device == seat.device && act == seat.act) {
                return Err(format!("the host {i}'s own word does not let it play: {named:?}"));
            }
        }
        // 2: after a press that can play, not cancelled, exactly one device sounds. A press
        // answered with words and the offer is the person's to take; a stall suspends it.
        let sounding = self.devs.iter().filter(|dev| dev.player.sounding).count();
        // Each excuse belongs to the expected press: a stall where its music is, its own
        // notice, its winner ended outside the judge's sight.
        let expect = self.expected;
        // (A take's music is on the taker.)
        // (A take's music is on the taker; and, as the judge's model has it, a stall of the host
        // the server names suspends the check.)
        let host_stalled = self.kept.seat().is_some_and(|seat| {
            let host = &self.devs[seat.device.get() as usize - 1];
            host.player.stalled && host.device.host_rule().and_then(|rule| rule.act()) == Some(seat.act)
        });
        let stalled = host_stalled || expect.is_some_and(|expect| expect.on.is_some_and(|d| self.devs[d].player.stalled)
            || (expect.moving && self.devs[expect.device].player.stalled));
        let troubled = expect.is_some_and(|expect| expect.press.is_some()
            && self.devs[expect.device].device.host_trouble_press() == expect.press);
        // The accepted family: the expected music lost to a winner the person or the player
        // then ended outside the judge's sight.
        // A take dropped before it was asked for (behind another), with its words.
        let take_dropped = expect.is_some_and(|expect| expect.take && !expect.loaded && expect.press.is_some_and(|press| {
            let dev = &self.devs[expect.device];
            dev.device.pull.as_ref().is_none_or(|pull| pull.id.nonce != press)
                && dev.device.session.as_ref().is_none_or(|session| session.peers.values().all(|peer|
                    peer.pressed.iter().all(|pressed| pressed.nonce != press)
                        && peer.look.as_ref().is_none_or(|sent| sent.id.nonce != press)))
        }));
        let winner_ended = take_dropped || expect.is_some_and(|expect| expect.winner_ended
            || expect.lost_to.is_some_and(|winner| self.devs[winner].player.stalled));
        if self.expected.is_some_and(|expect| !expect.cancelled) && !stalled && !troubled && !winner_ended && sounding != 1 {
            return Err(format!("H2: a press that can play, not cancelled, and {sounding} devices sound"));
        }
        Ok(())
    }
}

/// What a device call returns, with any effects taken out for the harness to handle.
trait Effects {
    fn take(&mut self) -> Vec<LiveEffect>;
}

impl Effects for Vec<LiveEffect> {
    fn take(&mut self) -> Vec<LiveEffect> {
        std::mem::take(self)
    }
}

impl Effects for Option<Vec<LiveEffect>> {
    fn take(&mut self) -> Vec<LiveEffect> {
        self.as_mut().map(std::mem::take).unwrap_or_default()
    }
}

impl Effects for () {
    fn take(&mut self) -> Vec<LiveEffect> {
        Vec::new()
    }
}

/// A small fixed generator, so a seed always gives the same run.
struct Seeded(u64);

impl Seeded {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn is_delivery(action: &Action) -> bool {
    matches!(action, Action::DeliverReady(_) | Action::GrantReport(_) | Action::WriteReport(_) | Action::DeliverReport(_) | Action::WriteWord(_)
        | Action::DeliverWord(_) | Action::DeliverPeer(..) | Action::Finish(_) | Action::Sound(_) | Action::Turn(_) | Action::Housekeep(_))
}

/// One seeded run: stretches of random actions, each followed by a rest and, now and then, a
/// deliberate start tried at rest.
fn generate(count: usize, seed: u64, steps: usize) -> (Vec<Action>, Result<bool, String>) {
    generate_in(&mut World::new(count), count, seed, steps)
}

fn generate_in(world: &mut World, count: usize, seed: u64, steps: usize) -> (Vec<Action>, Result<bool, String>) {
    run_in(world, count, seed, steps, false)
}

/// The same, with devices that fall asleep: often enough, and long enough, that presses wait
/// in their lines until past their time.
fn generate_sleepy(count: usize, seed: u64, steps: usize) -> (Vec<Action>, Result<bool, String>) {
    run_in(&mut World::new(count), count, seed, steps, true)
}

/// What a sleepy run does next about sleep; nothing, and it goes on as any other run does.
fn sleepy_choice(world: &World, actions: &[Action], chance: &mut Seeded) -> Option<Action> {
    let wanted: fn(&Action) -> bool = match (world.asleep, chance.below(24)) {
        (None, 0) => |action| matches!(action, Action::Sleep(_)),
        (Some(_), 0..=1) => |action| matches!(action, Action::Wake(_)),
        (Some(_), 2..=4) => |action| matches!(action, Action::Advance(5_000 | 13_000)),
        _ => return None,
    };
    let wanted: Vec<Action> = actions.iter().copied().filter(wanted).collect();
    (!wanted.is_empty()).then(|| wanted[chance.below(wanted.len())])
}

fn run_in(world: &mut World, count: usize, seed: u64, steps: usize, sleepy: bool) -> (Vec<Action>, Result<bool, String>) {
    let mut chance = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut path = Vec::new();
    let mut stretch = 5 + chance.below(30);
    for _ in 0..steps {
        let action = if stretch == 0 {
            stretch = 5 + chance.below(30);
            let tried = chance.below(count);
            let unready = masked("unready") && world.rule(tried).is_none();
            if chance.below(4) == 0 && !unready { Action::TryStart(tried) } else { Action::Rest }
        } else {
            stretch -= 1;
            let mut actions = world.enabled();
            let slept = if sleepy { sleepy_choice(world, &actions, &mut chance) } else { None };
            actions.retain(|action| !matches!(action, Action::Sleep(_)));
            let deliveries: Vec<Action> = actions.iter().copied().filter(is_delivery).collect();
            if let Some(action) = slept {
                action
            } else if chance.below(3) == 0 || deliveries.is_empty() {
                actions[chance.below(actions.len())]
            } else {
                deliveries[chance.below(deliveries.len())]
            }
        };
        path.push(action);
        if let Err(why) = world.apply(action) {
            return (path, Err(why));
        }
    }
    path.push(Action::Rest);
    let result = world.apply(Action::Rest).map(|()| world.cancelled_paused_give);
    (path, result)
}

/// Replay a sequence, skipping actions that are not enabled (a rest always is).
fn replay(count: usize, actions: &[Action]) -> Result<(), String> {
    let mut world = World::new(count);
    for action in actions {
        let unready = matches!(action, Action::TryStart(i) if masked("unready") && world.rule(*i).is_none());
        let always = matches!(action, Action::Rest | Action::TryStart(_)) && !unready;
        if always || world.enabled().contains(action) {
            world.apply(*action)?;
        }
    }
    Ok(())
}

/// Shorten a failing sequence while it still fails, and with the same kind of failure.
fn shorten(count: usize, mut actions: Vec<Action>, why: String) -> (Vec<Action>, String) {
    let kind = |why: &str| why.split(':').next().unwrap_or_default().to_string();
    let wanted = kind(&why);
    let mut why = why;
    let mut i = 0;
    while i < actions.len() {
        let mut shorter = actions.clone();
        shorter.remove(i);
        match replay(count, &shorter) {
            Err(reason) if kind(&reason) == wanted => {
                actions = shorter;
                why = reason;
            }
            _ => i += 1,
        }
    }
    (actions, why)
}

fn shortened(count: usize, seed: u64, path: Vec<Action>, why: String) -> String {
    let (actions, why) = shorten(count, path, why);
    format!("{why}\n  {count} devices, seed {seed}\n  the shortest failing sequence found ({} actions):\n    {}",
        actions.len(), actions.iter().map(|a| format!("{a:?}")).collect::<Vec<_>>().join("\n    "))
}

/// The runs for these seeds; the first failure, shortened, with its seed.
pub(super) fn search(count: usize, seeds: std::ops::Range<u64>, steps: usize) -> Result<usize, String> {
    let mut runs = 0;
    for seed in seeds {
        let (path, result) = generate(count, seed, steps);
        result.map_err(|why| shortened(count, seed, path, why))?;
        runs += 1;
    }
    Ok(runs)
}

fn runs(default: u64) -> u64 {
    std::env::var("NEXUS_HARNESS_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[test]
fn c50_third_harness_rejects_an_orphan_after_volume_replacement() {
    use Action::*;
    let mut world = World::new(2);
    for action in [Press(1), Rest, FPause(0), FVolume(0), FPlay(0), FVolume(0),
        DeliverPeer(0, 1), Finish(1), DeliverPeer(1, 0)]
    {
        world.apply(action).unwrap_or_else(|failure| panic!("{action:?}: {failure}"));
    }
    // The Pause has landed. The later Play must still sound once the
    // follower's queue and the host's output have settled.
    assert!(!world.devs[1].player.sounding);
    world.apply(Rest).unwrap();
    assert!(world.devs[1].player.sounding);
}

/// F16 closing round (gate seed 100295): a take sent, a second "This computer" waiting behind
/// it, and the host closes: both end, and "can't be reached" is said once for them.
#[test]
fn f16_two_takes_ended_by_the_host_leaving_say_it_once() {
    use Action::*;
    let mut world = World::new(2);
    for action in [TryStart(1), Take(0), FNext(0), Take(0), Close(1), Rest] {
        world.apply(action).unwrap_or_else(|failure| panic!("{action:?}: {failure}"));
    }
}

/// F16 second closing round (M3): the PC's own line closes while its take waits behind its own
/// press: the take ends in that batch, refused and announced, with one notice with its reason,
/// kept to the account.
#[test]
fn f16_a_take_waiting_as_the_line_closes_ends_with_its_notice() {
    use Action::*;
    let mut world = World::new(2);
    // (Gate seed 36, two devices, as the harness shortened it when this path was broken on
    // purpose: the take waits behind the PC's own Play, on a line that is ready.)
    for action in [Press(1), TryStart(1), FPlay(0), Take(0), DeliverPeer(0, 1), DeliverPeer(1, 0)] {
        world.apply(action).unwrap_or_else(|failure| panic!("{action:?}: {failure}"));
    }
    assert!(world.devs[0].device.take_waiting() && world.devs[0].sock.as_ref().is_some_and(|sock| sock.ready), "the take waits");
    for action in [Close(0), Rest] {
        world.apply(action).unwrap_or_else(|failure| panic!("{action:?}: {failure}"));
    }
    assert!(!world.devs[0].device.take_waiting());
}

/// F16 closing round (gate seed 111519): the same with both takes' time running out together.
#[test]
fn f16_two_takes_ended_by_time_together_say_it_once() {
    use Action::*;
    let mut world = World::new(2);
    for action in [CarOn(1), Press(1), Rest, Take(0), FPlay(0), Take(0), Advance(13_000), Housekeep(0), Rest] {
        world.apply(action).unwrap_or_else(|failure| panic!("{action:?}: {failure}"));
    }
}

/// F16 closing round (gate seed 510607, 3 devices): the same, the sent take's queue arrived
/// and loading when both run out.
#[test]
fn f16_two_takes_ended_by_time_while_one_loads_say_it_once() {
    use Action::*;
    let mut world = World::new(3);
    for action in [RefuseStop(2), TryStart(2), Take(1), TryStart(1), Take(0), DeliverPeer(0, 1), DeliverPeer(1, 0),
        Take(0), Advance(13_000), Housekeep(0), Rest]
    {
        world.apply(action).unwrap_or_else(|failure| panic!("{action:?}: {failure}"));
    }
}

/// The gate: fixed seeds, two and three devices.
#[test]
fn the_live_device_in_one_host_mode_at_random() {
    let steps = 300;
    for (count, seeds) in [(2, 0..200), (3, 1_000..1_150)] {
        if let Err(failure) = search(count, seeds, steps) {
            panic!("{failure}");
        }
    }
}

/// AGE: the same, with devices that fall asleep and wake. Presses wait in their lines for up to
/// a minute; the runs must have refused some for it, and carried out others that were slow and
/// still in time.
#[test]
fn devices_that_sleep_at_random() {
    let (mut late, mut long_way) = (0, 0);
    for (count, seeds) in [(2, 0..200), (3, 1_000..1_150)] {
        for seed in seeds {
            let mut world = World::new(count);
            let (path, result) = run_in(&mut world, count, seed, 300, true);
            if let Err(why) = result {
                panic!("{}", shortened(count, seed, path, why));
            }
            late += world.age.late;
            long_way += world.age.long_way;
        }
    }
    eprintln!("AGE: {late} presses refused as late, {long_way} carried out after {LONG_WAY_MS} ms or more");
    assert!(late > 0 && long_way > 0, "{late} refused, {long_way} slow and in time");
}

/// AGE: a hand-over held back by the pace of asking has its thirty seconds from when it took
/// its slot. Leaving five seconds later is no fault, and it is still in time as it is read.
#[test]
fn a_hand_over_held_back_by_the_pace_is_counted_from_its_slot() {
    use Action::*;
    let mut world = World::new(2);
    for action in [TryStart(0), Rest, Advance(5_000), Rest] {
        world.apply(action).unwrap();
    }
    let clock = world.clock(0);
    for _ in 0..5 {
        world.devs[0].device.note_ask_sent(clock, AskPace::Ordinary);
    }
    // (A person's act comes a moment after what was before it: the time is read after it.)
    world.apply(Give(0, 1)).unwrap();
    let pressed = world.now;
    let held: Vec<Nonce> = world.age.held.keys().copied().collect();
    let [press] = held[..] else { panic!("one press is held back: {held:?}") };
    assert!(!world.age.sent.contains_key(&press), "it has not left");
    world.apply(Advance(5_000)).unwrap();
    world.apply(Housekeep(0)).unwrap();
    let sent = world.age.sent.get(&press).copied().expect("it left");
    assert_eq!(sent.at, pressed);
    assert!((30_000..=42_000).contains(&sent.good_for), "{sent:?}");
    world.apply(Rest).unwrap();
    assert_eq!(world.age.late, 0);
}

/// The walk's trace of 26 December (L28f), with the judge. The PC is paused and sleeps, a song
/// of its queue is tapped on the phone, and the PC wakes 26 seconds later: it stays quiet.
#[test]
fn a_press_read_after_a_long_sleep_starts_nothing() {
    use Action::*;
    let mut world = World::new(2);
    for action in WOKEN_TO_AN_OLD_PRESS {
        world.apply(*action).unwrap();
    }
    assert_eq!(world.age.late, 1, "the press was read, and refused");
    world.apply(Rest).unwrap();
    assert_eq!(world.who_sounds().0, [false, false]);
    // Asleep for a moment only, the PC still carries it out.
    let mut world = World::new(2);
    for action in [TryStart(0), Pause(0), Rest, Advance(5_000), Rest, Sleep(0), FJump(1), Advance(5_000), Wake(0), DeliverPeer(1, 0), Rest] {
        world.apply(action).unwrap();
    }
    assert_eq!((world.age.late, world.age.long_way), (0, 1));
    assert_eq!(world.who_sounds().0, [true, false]);
}

/// (The phone looks at the PC again after the pause, as it does every five seconds: a song
/// tapped on what it saw before would be refused as "changed", however old.)
const WOKEN_TO_AN_OLD_PRESS: &[Action] = &[Action::TryStart(0), Action::Pause(0), Action::Rest, Action::Advance(5_000), Action::Rest,
    Action::Sleep(0), Action::FJump(1), Action::Advance(13_000), Action::Advance(13_000), Action::Wake(0), Action::DeliverPeer(1, 0)];

/// AGE: the harness notices the rule broken on purpose, each way; with the rule whole the same
/// sequences pass.
#[test]
fn age_harness_catches_the_rule_broken_on_purpose() {
    use Action::*;
    use super::press_age::{AGE_BROKEN, AgeBroken};
    let run = |broken: AgeBroken, actions: &[Action]| {
        AGE_BROKEN.with(|cell| cell.set(broken));
        let mut world = World::new(2);
        let result = actions.iter().try_for_each(|action| world.apply(*action));
        AGE_BROKEN.with(|cell| cell.set(AgeBroken::No));
        result
    };
    // The phone's look is answered at once, and the answer waits ten seconds in the phone's line.
    let old_answer: &[Action] = &[TryStart(0), Advance(5_000), Housekeep(1), DeliverPeer(1, 0), Advance(5_000), Advance(5_000),
        DeliverPeer(0, 1), FJump(1), Advance(5_000), DeliverPeer(1, 0), Rest];
    // The same, and it is the first answer the phone has on a new line.
    let slow_first: &[Action] = &[TryStart(0), Close(1), Open(1), DeliverReady(1), WriteWord(1), DeliverWord(1), WriteReport(1),
        DeliverReport(1), WriteWord(1), DeliverWord(1), WriteReport(1), DeliverReport(1), Housekeep(1), DeliverPeer(1, 0),
        Advance(5_000), Advance(5_000), DeliverPeer(0, 1), FJump(1), Advance(5_000), DeliverPeer(1, 0), Rest];
    for (broken, actions) in [
        (AgeBroken::NotJudged, WOKEN_TO_AN_OLD_PRESS),
        (AgeBroken::NewestAnswer, old_answer),
        (AgeBroken::LeastAlone, slow_first),
    ] {
        assert_eq!(run(AgeBroken::No, actions), Ok(()), "{broken:?}'s sequence, with the rule whole");
        let failure = run(broken, actions).expect_err(&format!("{broken:?} went unnoticed"));
        eprintln!("{broken:?}: {failure}");
        assert!(failure.starts_with("AGE:"), "{broken:?}: {failure}");
    }
}

#[derive(Debug)]
enum RunFailure {
    Violation(Vec<Action>, String),
    Panic(Box<dyn std::any::Any + Send>),
}

#[derive(Debug)]
struct FailedSeed {
    count: usize,
    seed: u64,
    failure: RunFailure,
}

impl FailedSeed {
    /// Only the serial winner is replayed. A panic hook may already have printed a
    /// losing seed, so give the gate reader an explicit result after all joins.
    fn report(self) -> ! {
        let Self { count, seed, failure } = self;
        let payload = match failure {
            RunFailure::Violation(path, why) => {
                match std::panic::catch_unwind(|| shortened(count, seed, path, why)) {
                    Ok(message) => {
                        eprintln!("\nlong search failure: {count} devices, seed {seed} (violation)");
                        panic!("{message}");
                    }
                    Err(payload) => payload,
                }
            }
            RunFailure::Panic(payload) => payload,
        };
        let message = payload.downcast_ref::<String>().map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied()).unwrap_or("non-string panic payload");
        eprintln!("\nlong search failure: {count} devices, seed {seed} (panic): {message}");
        std::panic::resume_unwind(payload)
    }
}

struct LongSearch<I> {
    pending: I,
    total: usize,
    paused_gives: usize,
    failure: Option<FailedSeed>,
}

impl<I: Iterator> LongSearch<I> {
    fn new(pending: I) -> Self {
        Self { pending, total: 0, paused_gives: 0, failure: None }
    }

    fn claim(&mut self, deadline: Option<std::time::Instant>) -> Option<I::Item> {
        if self.failure.is_some() || deadline.is_some_and(|end| std::time::Instant::now() >= end) {
            return None;
        }
        self.pending.next()
    }

    /// Batches are claimed in serial order. Every earlier seed is already
    /// finished or in flight, even if the deadline expires before it returns.
    fn failed(&mut self, failed: FailedSeed) {
        if self.failure.as_ref().is_none_or(|first| (failed.count, failed.seed) < (first.count, first.seed)) {
            self.failure = Some(failed);
        }
    }
}

fn long_batches(n: u64) -> impl Iterator<Item = (usize, std::ops::Range<u64>)> {
    [(2, 100_000u64), (3, 500_000)].into_iter().flat_map(move |(count, base)| {
        (base..base + n).step_by(100).map(move |start| (count, start..(start + 100).min(base + n)))
    })
}

fn long_search(
    n: u64,
    workers: usize,
    deadline: Option<std::time::Instant>,
    generate: impl Fn(usize, u64, usize) -> (Vec<Action>, Result<bool, String>) + Sync + std::panic::RefUnwindSafe,
) -> Result<(usize, usize), FailedSeed> {
    let search = std::sync::Mutex::new(LongSearch::new(long_batches(n)));
    let worker = || loop {
        let batch = search.lock().unwrap().claim(deadline);
        let Some((count, seeds)) = batch else { break };
        let mut runs = 0;
        let mut paused_gives = 0;
        for seed in seeds {
            let failure = match std::panic::catch_unwind(|| generate(count, seed, 300)) {
                Ok((_, Ok(amended))) => {
                    runs += 1;
                    paused_gives += usize::from(amended);
                    continue;
                }
                Ok((path, Err(why))) => RunFailure::Violation(path, why),
                Err(payload) => RunFailure::Panic(payload),
            };
            search.lock().unwrap().failed(FailedSeed { count, seed, failure });
            return;
        }
        let mut state = search.lock().unwrap();
        state.total += runs;
        state.paused_gives += paused_gives;
    };
    std::thread::scope(|scope| {
        // Hold the first claim until the log can say how many workers actually started.
        let start = search.lock().unwrap();
        let mut started = 1;
        for _ in 1..workers {
            if let Err(error) = std::thread::Builder::new().spawn_scoped(scope, worker) {
                eprintln!("long search: could not start another worker: {error}");
                break;
            }
            started += 1;
        }
        eprintln!("long search workers: {started}");
        drop(start);
        worker();
    });
    let state = search.into_inner().unwrap();
    match state.failure {
        Some(failure) => Err(failure),
        None => Ok((state.total, state.paused_gives)),
    }
}

#[test]
fn long_search_covers_each_seed_once_and_sums_both_counts() {
    for n in [0, 1, 251, 20_000] {
        let expected: Vec<_> = (100_000..100_000 + n).map(|seed| (2, seed))
            .chain((500_000..500_000 + n).map(|seed| (3, seed))).collect();
        for (_, seeds) in long_batches(n) {
            assert!((1..=100).contains(&(seeds.end - seeds.start)));
        }
        for workers in [1, 4] {
            let seen = std::sync::Mutex::new(Vec::new());
            let totals = long_search(n, workers, None, |count, seed, steps| {
                assert_eq!(steps, 300);
                seen.lock().unwrap().push((count, seed));
                (Vec::new(), Ok(seed % 7 == 0))
            }).unwrap();
            let mut seen = seen.into_inner().unwrap();
            seen.sort_unstable();
            assert_eq!(seen, expected);
            assert_eq!(totals, (expected.len(), expected.iter().filter(|(_, seed)| seed % 7 == 0).count()));
        }
    }
}

#[test]
fn long_search_keeps_the_first_failure_in_seed_order() {
    let mut state = LongSearch::new(long_batches(200));
    let (low, first) = state.claim(None).unwrap();
    let (high, second) = state.claim(None).unwrap();
    let (third, last) = state.claim(None).unwrap();
    assert_eq!((first.start, second.start, last.start), (100_000, 100_100, 500_000));
    state.failed(FailedSeed { count: third, seed: last.start, failure: RunFailure::Violation(Vec::new(), "third".into()) });
    assert!(state.claim(None).is_none());
    state.failed(FailedSeed { count: high, seed: second.start, failure: RunFailure::Panic(Box::new("later")) });
    assert!(state.claim(None).is_none());
    assert_eq!(state.failure.as_ref().unwrap().seed, 100_100);
    state.failed(FailedSeed {
        count: low, seed: first.end - 1, failure: RunFailure::Violation(vec![Action::Rest], "earlier".into()),
    });
    assert!(state.claim(None).is_none());
    let winner = state.failure.unwrap();
    assert_eq!((winner.count, winner.seed), (2, 100_099));
    assert!(matches!(winner.failure, RunFailure::Violation(_, _)));
}

#[test]
fn long_search_starts_no_batch_after_the_deadline() {
    let result = long_search(20_000, 4, Some(std::time::Instant::now()), |_, _, _| panic!("started a batch"));
    assert_eq!(result.unwrap(), (0, 0));

    let mut state = LongSearch::new(long_batches(100));
    let (count, seeds) = state.claim(None).unwrap();
    assert!(state.claim(Some(std::time::Instant::now())).is_none());
    state.failed(FailedSeed { count, seed: seeds.start, failure: RunFailure::Panic(Box::new("outstanding")) });
    assert_eq!(state.failure.unwrap().seed, 100_000);
}

#[test]
fn long_search_stops_at_the_first_bad_seed_in_the_last_batch() {
    for workers in [1, 4] {
        let winner = long_search(102, workers, None, |_, seed, _| {
            let result = if matches!(seed, 500_100 | 500_101) { Err("bad seed".into()) } else { Ok(false) };
            (vec![Action::Rest], result)
        }).unwrap_err();
        assert_eq!((winner.count, winner.seed), (3, 500_100));
    }
}

#[test]
fn long_search_propagates_the_winning_panic() {
    for workers in [1, 4] {
        let winner = long_search(200, workers, None, |_, seed, _| {
            if seed == 100_099 {
                panic!("generation failed");
            }
            (Vec::new(), if seed == 100_100 { Err("later".into()) } else { Ok(false) })
        }).unwrap_err();
        assert_eq!((winner.count, winner.seed), (2, 100_099));
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| winner.report())).unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"generation failed"));
    }
}

/// By hand, in a release build: `NEXUS_HARNESS_RUNS` runs for each of two and three devices
/// (default 5,000), then half as many with devices that sleep, stopping at
/// `NEXUS_HARNESS_SECONDS` (default 900). Set `NEXUS_HARNESS_SERIAL=1` to run on the calling
/// thread alone.
#[test]
#[ignore]
fn the_live_device_in_one_host_mode_at_random_long() {
    let n = runs(5_000);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(
        std::env::var("NEXUS_HARNESS_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(900));
    let serial = match std::env::var("NEXUS_HARNESS_SERIAL").as_deref() {
        Ok("1") => true,
        Ok("0") | Err(std::env::VarError::NotPresent) => false,
        _ => panic!("NEXUS_HARNESS_SERIAL must be 0 or 1"),
    };
    let workers = if serial || trace() {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |cpus| (cpus.get() / 2).clamp(1, 4))
    };
    let (total, paused_gives) = long_search(n, workers, Some(deadline), generate)
        .unwrap_or_else(|failure| failure.report());
    let (sleepy, _) = long_search(n.div_ceil(2), workers, Some(deadline), generate_sleepy).unwrap_or_else(|failure| {
        eprintln!("\nwith devices that sleep:");
        failure.report()
    });
    // Share libtest's stdout lock. When two streams are merged, its result can
    // otherwise split the run count from the rest of the gate's evidence.
    use std::io::Write as _;
    let report = format!(
        "the live device at random: {total} runs of 300 steps, no failure\n\
         H2 source Pause after a timed-out Give: {paused_gives} runs\n\
         with devices that sleep: {sleepy} more, no failure\n"
    );
    std::io::stdout().lock().write_all(report.as_bytes()).expect("write the long search report");
}

/// By hand: every distinct failure (by its first words) over `NEXUS_HARNESS_RUNS` seeds for
/// each of two and three devices, each shortened; for listing what the harness finds.
#[test]
#[ignore]
fn the_live_device_survey() {
    let n = runs(400);
    // `NEXUS_HARNESS_MASK`: names of actions to leave out ("refuse", "unready").
    let mask: Vec<&'static str> = std::env::var("NEXUS_HARNESS_MASK").unwrap_or_default().split(',')
        .filter_map(|name| ["refuse", "unready"].into_iter().find(|known| *known == name)).collect();
    MASK.with(|m| *m.borrow_mut() = mask.clone());
    eprintln!("survey, leaving out {mask:?}");
    let mut found: BTreeMap<String, (usize, u64, Vec<Action>, String)> = BTreeMap::new();
    let mut total = 0;
    for (count, base) in [(2, 0u64), (3, 1_000)] {
        for seed in base..base + n {
            total += 1;
            let (path, result) = generate(count, seed, 300);
            if let Err(why) = result {
                let key = format!("{count}: {}", why.split([':', '(']).take(2).collect::<Vec<_>>().join(":"));
                if !found.contains_key(&key) {
                    let (actions, why) = shorten(count, path, why);
                    found.insert(key, (count, seed, actions, why));
                }
            }
        }
    }
    eprintln!("survey: {total} runs, {} distinct failures", found.len());
    for (key, (count, seed, actions, why)) in &found {
        eprintln!("--- {key}\n  {why}\n  {count} devices, seed {seed}, {} actions:\n    {}", actions.len(),
            actions.iter().map(|a| format!("{a:?}")).collect::<Vec<_>>().join("\n    "));
    }
}

/// C31 (the lead's ruling on C30's question 3): a host that stalled 13 s in the car, whose
/// seat the judge cleared from the stall, recovers a moment before its turn. Its recovery is a
/// claim owed and not yet written, which no word has seen: it is not stopped, its recovery is
/// reported, and the judge seats it again (nobody else took the seat). Found by the long run
/// as 3 devices, seed 506832; before C31 the turn stopped it and nobody played.
#[test]
fn a_host_that_recovers_from_a_stall_it_was_never_replaced_during_goes_on_playing() {
    use Action::*;
    let mut world = World::new(3);
    // (`LifeMove(0)` here is a settle with no time passing: the long run's sequence.)
    // (C32: its turn comes seconds after the word, as before C31 round 2, and its recovery a
    // second and a half after the word: the claim has its own two seconds from when it became
    // owed, which a hold measured from the word would cut to half a second.)
    for action in [RefuseStop(1), CarOn(1), CarOff(1), Press(1), Rest, Stall(1), Advance(13_000), LifeMove(0), Advance(1_500), Recover(1),
        Advance(1_000), Turn(1)]
    {
        world.apply(action).unwrap();
    }
    assert!(world.devs[1].player.sounding && !world.devs[1].player.stopping, "not stopped at its turn");
    world.apply(Rest).unwrap();
    let sounding: Vec<usize> = (0..3).filter(|i| world.devs[*i].player.sounding).collect();
    let seat = world.kept.seat().map(|seat| seat.device);
    eprintln!("after the recovery: seat {seat:?}, sounding {sounding:?}");
    assert_eq!(sounding, vec![1]);
    assert_eq!(seat, Some(world.devs[1].place.device));
}

/// S29, H2: car release with a recovered claim still unwritten (seed 15,013).
#[test]
fn a_recovered_claim_survives_a_stalled_write_under_nobody() {
    use Action::*;
    let mut world = World::new(2);
    for action in [CarOn(1), Press(1), Rest, Stall(1), CarOff(1), Advance(5_000), WriteReport(1),
        Recover(1), DeliverReport(1), WriteWord(1), DeliverWord(1)]
    {
        world.apply(action).unwrap();
    }
    let requests = world.devs[1].player.stop_requests;
    world.apply(Advance(13_000)).unwrap();
    assert!(world.devs[1].sock.is_none(), "the watchdog retired the unwritten claim's line");
    world.apply(Turn(1)).unwrap();
    world.apply(Rest).unwrap();
    assert_eq!(world.devs[1].player.stop_requests, requests);
    assert_eq!(player_of(&world, 1), (true, true, false));
    assert_eq!(world.kept.seat().map(|seat| seat.device), Some(world.devs[1].place.device));
    assert_eq!(search(2, 15_013..15_014, 300), Ok(1));

    // Also reproduce the live-line car release when the pre-debounce report
    // was written in time and the recovery is the write that stalls.
    let mut live = World::new(2);
    release_the_car(&mut live);
    for action in [Recover(1), StallWrites(1), Advance(13_000), Turn(1), Rest] {
        live.apply(action).unwrap();
    }
    assert_eq!(player_of(&live, 1), (true, true, false));
    assert_eq!(live.devs[1].player.stop_requests, 0);
}

/// A quiet report starts the watchdog before it can be coalesced with a sounding claim.
#[test]
fn a_quiet_owed_report_cannot_keep_an_expired_line_for_a_later_claim() {
    use Action::*;
    let mut world = World::new(2);
    for action in [CarOn(1), Rest, Pick(0, 1), CarOff(1), Advance(5_000), StallWrites(1)] {
        world.apply(action).unwrap();
    }
    assert!(!world.devs[1].player.sounding);
    world.apply(Advance(5_000)).unwrap();
    assert!(world.devs[1].sock.is_none());
    world.apply(LifeMove(0)).unwrap();
    assert_eq!(search(2, 100_358..100_359, 300), Ok(1));
}

fn give_from_the_pc_to_the_third_device() -> World {
    use Action::*;
    let mut world = World::new(3);
    for action in [CarOn(1), Press(1), Rest, Take(0), Rest, Pick(0, 2)] {
        world.apply(action).unwrap();
    }
    world
}

/// Seed 504,848 also reproduces on f408a01. The arrival timeout leaves the source
/// as it was, and the person's later local Pause means that source is silent.
#[test]
fn a_give_that_times_out_leaves_its_locally_paused_source_silent() {
    use Action::*;
    let mut world = give_from_the_pc_to_the_third_device();
    let stop_requests = |world: &World| world.devs.iter().map(|d| d.player.stop_requests).collect::<Vec<_>>();
    let before = stop_requests(&world);
    for action in [Pause(0), DeliverPeer(0, 2), Finish(2), Advance(13_000), Advance(13_000)] {
        world.apply(action).unwrap();
    }
    let give = world.expected.unwrap().give.unwrap();
    assert!(world.devs[0].local_pause_at.is_some_and(|at| at > give.pressed_at));
    assert!(!world.devs[0].player.paused_by_command);
    assert!(!world.expected.unwrap().cancelled);
    assert_eq!(stop_requests(&world), before);

    world.apply(Housekeep(2)).unwrap();
    assert!(world.expected.unwrap().cancelled && world.cancelled_paused_give);
    let after = stop_requests(&world);
    assert_eq!(after, vec![before[0], before[1], before[2] + 1], "only the arrival timeout stopped a player");
    world.apply(Rest).unwrap();
    assert_eq!(world.who_sounds().0, [false, false, false]);
    assert_eq!(player_of(&world, 0), (false, false, false));
    assert_eq!(world.kept.seat().map(|seat| seat.device), Some(world.devs[0].place.device));
    assert_eq!(stop_requests(&world), after, "no judge word requested a stop");
}

#[test]
fn the_source_pause_amendment_only_applies_to_a_give_that_times_out() {
    use Action::*;
    let mut world = give_from_the_pc_to_the_third_device();
    for action in [DeliverPeer(0, 2), Finish(2), Advance(26_000), Housekeep(2), Rest] {
        world.apply(action).unwrap();
    }
    assert_eq!(world.who_sounds().0, [true, false, false]);
    assert!(!world.cancelled_paused_give);

    let mut world = give_from_the_pc_to_the_third_device();
    for action in [Pause(0), DeliverPeer(0, 2), Finish(2), Sound(2), Rest] {
        world.apply(action).unwrap();
    }
    assert_eq!(world.who_sounds().0, [false, false, true]);
    assert!(!world.cancelled_paused_give);
}

/// The device's state after a sequence: (intends, sounding, stopping).
fn player_of(world: &World, i: usize) -> (bool, bool, bool) {
    let player = &world.devs[i].player;
    (player.intends, player.sounding, player.stopping)
}

/// C32, the C31 round 2 review's LATER 3 (a): the hold is measured from when the claim became
/// owed, and a second word does not restart it. Device 1 is host; its writes stick; its stream
/// stalls and recovers, so its claim is owed (t0) and never written. Device 0 starts music: a
/// word naming device 0 reaches device 1 half a second later, a second word (device 0's line
/// going away) a second after that; at device 1's turn two and a half seconds after t0 it is stopped. (Measured from the
/// newest word, C31 round 2's hold ran to t0 + 3.5 s, and words every two seconds would hold
/// it for ever.)
#[test]
fn a_second_word_does_not_restart_the_owed_claim_s_hold() {
    use Action::*;
    let mut world = World::new(2);
    for action in [Press(1), Rest, StallWrites(1), Stall(1), Recover(1), Advance(500), Press(0), Sound(0), HandOver(0), WriteReport(0),
        DeliverReport(0), WriteWord(1), DeliverWord(1), Turn(1)]
    {
        world.apply(action).unwrap();
    }
    eprintln!("seat {:?}", world.kept.seat().map(|seat| seat.device));
    assert_eq!(player_of(&world, 1), (true, true, false), "held: its claim owed half a second");
    // Device 0's line goes away: every line is told.
    for action in [Advance(1_000), Close(0), WriteWord(1), DeliverWord(1), Turn(1)] {
        world.apply(action).unwrap();
    }
    assert_eq!(player_of(&world, 1), (true, true, false), "held: its claim owed a second and a half");
    for action in [Advance(1_000), Turn(1)] {
        world.apply(action).unwrap();
    }
    assert!(!player_of(&world, 1).1 || player_of(&world, 1).2, "stopped two and a half seconds after its claim became owed: {:?}", player_of(&world, 1));
}

/// C32, the review's LATER 3 (b): a word that comes more than three seconds after the claim
/// became owed, with the line's writes stuck, stops the device at once. (Measured from that
/// word, C31 round 2's hold outlasted the line's five-second report watchdog, which closes the
/// line; with no claim written on the next line, the device was never stopped.)
#[test]
fn a_word_long_after_the_claim_became_owed_stops_at_once() {
    use Action::*;
    let mut world = World::new(2);
    for action in [Press(1), Rest, StallWrites(1), Stall(1), Recover(1), Advance(3_500), Press(0), Sound(0), HandOver(0), WriteReport(0),
        DeliverReport(0), WriteWord(1), DeliverWord(1), Turn(1)]
    {
        world.apply(action).unwrap();
    }
    assert!(!player_of(&world, 1).1 || player_of(&world, 1).2, "stopped at the word's turn: {:?}", player_of(&world, 1));
}

/// C34 (the C32 review's finding 6): against one stopping word the hold ends two seconds after
/// the FIRST claim owed in the unwritten stretch, whatever newer claims follow. Device 1's
/// writes stick; its claim is owed at t0; a word naming device 0 arrives; device 1's stream
/// stalls and recovers (a newer claim at t0 + 1.6 s). At its turn at t0 + 2.6 s it is stopped.
/// (Anchored afresh at each new claim, C32's hold ran to t0 + 3.6 s; up to the five-second
/// report watchdog for a claim that keeps changing.)
#[test]
fn a_newer_claim_while_writes_are_stuck_does_not_restart_the_hold() {
    use Action::*;
    let mut world = World::new(2);
    for action in [Press(1), Rest, StallWrites(1), Stall(1), Recover(1), Advance(500), Press(0), Sound(0), HandOver(0), WriteReport(0),
        DeliverReport(0), WriteWord(1), DeliverWord(1), Turn(1)]
    {
        world.apply(action).unwrap();
    }
    assert_eq!(player_of(&world, 1), (true, true, false), "held: its claim owed half a second");
    for action in [Advance(900), Stall(1), Recover(1), Advance(1_000), Turn(1)] {
        world.apply(action).unwrap();
    }
    assert!(!player_of(&world, 1).1 || player_of(&world, 1).2, "stopped 2.6 s after its first claim became owed: {:?}", player_of(&world, 1));
}

/// C30: H6 bites. With the app handing its line a quiet report on a life move (the phone's
/// fault of 1 Dec), the gate's seeds find a change of who sounds.
#[test]
fn a_life_move_that_hands_a_quiet_report_is_found() {
    // Both halves of H6: the report handed, and (with that half left out) who sounds.
    for mask in [vec!["life-quiet"], vec!["life-quiet", "life-unreported"]] {
        MASK.with(|m| *m.borrow_mut() = mask.clone());
        let found = search(2, 0..200, 300);
        MASK.with(|m| m.borrow_mut().clear());
        let failure = found.expect_err("the quiet report on a life move is found");
        eprintln!("{mask:?}: {failure}");
        assert!(failure.starts_with("H6"), "{failure}");
    }
}

/// By hand: one sequence, traced (`NEXUS_HARNESS_TRACE=1`).
/// C26, found by H5's first long run (seed 106219): a follower's Play waits for the paused
/// host while that host gives its music here paused; the paused move lands (this device shows
/// itself) and the old host's line closes. The press is resolved under its own words and
/// offer, which stay: they were cleared at once when the selection lagged the rule.
#[test]
fn a_press_out_when_a_paused_move_lands_here_keeps_its_words() {
    use Action::*;
    let mut world = World::new(2);
    for action in [Press(1), Rest, Pause(1), Pick(1, 0), FPause(0), DeliverPeer(1, 0), FPlay(0), Finish(0)] {
        world.apply(action).unwrap();
    }
    let press = world.expected.and_then(|expect| expect.press);
    world.apply(Close(1)).unwrap();
    assert_eq!(world.devs[0].device.host_trouble_press(), press, "the words are the press's");
    world.apply(Rest).unwrap();
}

#[test]
#[ignore]
fn the_live_device_traced() {
    use Action::*;
    MASK.with(|m| *m.borrow_mut() = vec!["refuse", "unready"]);
    let mut world = World::new(2);
    for action in [CarOn(1), CarOff(1), Press(0), Rest, Flap(0), Advance(5000), FPlayThis(1), Sound(1), Stall(1), TryStart(0), Pick(0, 1),
        Recover(1), WriteReport(1), DeliverPeer(0, 1), Finish(1), Advance(5000), Take(1), WriteReport(1), Pause(1), Take(1), DeliverReport(1), DeliverReport(1)] {
        world.apply(action).unwrap();
    }
    let result = world.apply(Rest);
    eprintln!("expected {:?}\nseat {:?}\nplayers {:?}", world.expected, world.kept.seat(),
        world.devs.iter().map(|dev| (dev.player.intends, dev.player.sounding, dev.player.stalled, dev.device.host_rule().and_then(|r| r.act()))).collect::<Vec<_>>());
    eprintln!("{result:?}");
}

/// C25 (X6 fault 1), the library's side: the device that was following has its line go away;
/// a start is made there (a press, the car's Play) while it is away; the line reopens. The
/// first report after the next Ready claims the start as sounding, the judge seats it, and the
/// old host is stopped: exactly one device sounds.
#[test]
fn a_start_made_while_the_line_is_away_is_claimed_on_the_next_line() {
    use Action::*;
    for (name, actions) in [
        ("a press", vec![TryStart(0), Rest, Close(1), Press(1), Sound(1), Advance(1_000), Rest]),
        ("the car's Play", vec![TryStart(0), Rest, Close(1), CarOn(1), Press(1), Sound(1), Advance(1_000), Rest]),
        ("a press during a close that overtook its replacement", vec![TryStart(0), Rest, Flap(1), Press(1), Sound(1), Advance(1_000), Rest]),
        ("a press long after the drop", vec![TryStart(0), Rest, Close(1), Advance(13_000), Press(1), Sound(1), Rest]),
        ("a press while both lines are down (the server restarted)", vec![TryStart(0), Rest, Close(0), Close(1), Press(1), Sound(1), Advance(1_000), Rest]),
    ] {
        let mut world = World::new(2);
        for action in &actions {
            if let Err(why) = world.apply(*action) {
                panic!("{name}: {why}");
            }
        }
        let seat = world.kept.seat().map(|seat| seat.device);
        let sounding: Vec<usize> = (0..2).filter(|i| world.devs[*i].player.sounding).collect();
        eprintln!("{name}: seat {seat:?}, sounding {sounding:?}");
        assert_eq!(sounding, vec![1], "{name}: only the start made while away plays");
        assert_eq!(seat, Some(world.devs[1].place.device), "{name}: and it is the host");
    }
}

/// L28, with the judge: the phone's Play waits at the paused PC, which sleeps. The phone then
/// starts the music itself and is the host. The PC wakes, carries the Play out, and reads the
/// news right behind it: it stops, and the phone plays on. (The phone looks at the PC again
/// after the pause, as it does every five seconds: a Play that quotes the PC from before it
/// would be refused as "changed".)
#[test]
fn an_old_press_read_before_the_news_does_not_take_the_music_back() {
    use Action::*;
    let mut world = World::new(2);
    for action in [Press(0), Rest, Pause(0), Rest, Advance(5_000), Rest, FPlay(1), Advance(1_000), Press(1), Sound(1), WriteReport(1), DeliverReport(1),
        Advance(5_000)]
    {
        world.apply(action).unwrap();
    }
    assert_eq!(world.kept.seat().map(|seat| seat.device), Some(world.devs[1].place.device), "the phone is the host");
    assert!(!world.devs[0].player.intends, "the PC sleeps");
    for action in [DeliverPeer(1, 0), Finish(0)] {
        world.apply(action).unwrap();
    }
    assert!(world.devs[0].player.intends, "the old Play is carried out");
    for action in [WriteWord(0), DeliverWord(0), Turn(0), Rest] {
        world.apply(action).unwrap();
    }
    assert_eq!(player_of(&world, 1), (true, true, false), "the phone plays on");
    assert!(!world.devs[0].player.intends && !world.devs[0].player.sounding);
    assert_eq!(world.kept.seat().map(|seat| seat.device), Some(world.devs[1].place.device));
}

/// The same as A1 walked it (26 Dec): the PC's player sounds before the PC has read the news
/// that waited. While its claim is not written the phone plays on, also where the line's writer
/// comes between the stop and the PC's next report. Once it is written, the judge has the last
/// word, and the later start wins, as ever.
#[test]
fn an_old_press_that_sounds_before_the_news_is_read_does_not_take_the_music_back() {
    use Action::*;
    for (name, then, host) in [
        ("not written", &[WriteWord(0), DeliverWord(0), Turn(0), HandOver(0), Rest][..], 1),
        ("the writer comes between", &[WriteWord(0), DeliverWord(0), Turn(0), WriteReport(0), DeliverReport(0), HandOver(0), Rest][..], 1),
        ("written", &[WriteReport(0), WriteWord(0), DeliverWord(0), Turn(0), HandOver(0), Rest][..], 0),
    ] {
        let mut world = World::new(2);
        for action in [Press(0), Rest, Pause(0), Rest, Advance(5_000), Rest, FPlay(1), Advance(1_000), Press(1), Sound(1), WriteReport(1), DeliverReport(1),
            Advance(5_000), DeliverPeer(1, 0), Finish(0), HandOver(0), WriteReport(0), Sound(0), HandOver(0)]
        {
            world.apply(action).unwrap();
        }
        assert!(world.devs[0].player.intends && world.devs[0].player.sounding, "{name}: the old Play sounds");
        for action in then {
            world.apply(*action).unwrap_or_else(|why| panic!("{name}: {why}"));
        }
        assert_eq!(world.kept.seat().map(|seat| seat.device), Some(world.devs[host].place.device), "{name}");
        assert_eq!(world.who_sounds().0, [host == 0, host == 1], "{name}");
    }
}

/// O10's case (26 Dec): the player sounds in the very turn the press is carried out, so the
/// first the PC tells of its start is the claim. While that waits for the line's 100 ms the PC
/// still gives way. On a line that has been quiet it is written at once, before the news is
/// read, and the PC takes the music: what is left of the fault. Never silence on both.
#[test]
fn an_old_press_that_sounds_at_once_gives_way_only_while_its_claim_waits() {
    use Action::*;
    for (name, then, host) in [
        ("it waits", &[WriteWord(0), DeliverWord(0), Turn(0), HandOver(0), Rest][..], 1),
        ("the writer comes between", &[WriteWord(0), DeliverWord(0), Turn(0), WriteReport(0), DeliverReport(0), HandOver(0), Rest][..], 1),
        ("the writer has it", &[GrantReport(0), WriteWord(0), DeliverWord(0), Turn(0), WriteReport(0), DeliverReport(0), HandOver(0), Rest][..], 0),
        ("written at once", &[WriteReport(0), WriteWord(0), DeliverWord(0), Turn(0), HandOver(0), Rest][..], 0),
    ] {
        let mut world = World::new(2);
        for action in [Press(0), Rest, Pause(0), Rest, Advance(5_000), Rest, FPlay(1), Advance(1_000), Press(1), Sound(1), WriteReport(1), DeliverReport(1),
            Advance(5_000), DeliverPeer(1, 0), Finish(0), Sound(0), HandOver(0)]
        {
            world.apply(action).unwrap();
        }
        assert!(world.devs[0].policy.sounding, "{name}: the first it tells of the start is the claim");
        for action in then {
            world.apply(*action).unwrap_or_else(|why| panic!("{name}: {why}"));
        }
        assert_eq!(world.kept.seat().map(|seat| seat.device), Some(world.devs[host].place.device), "{name}");
        assert_eq!(world.who_sounds().0, [host == 0, host == 1], "{name}");
    }
}

/// The second reader's M1 (26 Dec): the line has read the news, the player's turn has not come,
/// and the line's writer comes in between with the claim. Either the permit was asked for the
/// quiet start and is collected after the player has sounded, or the quiet start was written and
/// the player's turn is slower than the line's 100 ms. The phone plays on.
#[test]
fn an_old_press_does_not_claim_past_a_word_the_player_has_yet_to_see() {
    use Action::*;
    for (name, before) in [
        ("the permit was asked for the quiet start", &[HandOver(0), WriteWord(0), DeliverWord(0), Sound(0), HandOver(0)][..]),
        ("the quiet start was written", &[HandOver(0), WriteReport(0), WriteWord(0), DeliverWord(0), Sound(0), HandOver(0)][..]),
        ("and answered", &[HandOver(0), WriteReport(0), DeliverReport(0), WriteWord(0), DeliverWord(0), Sound(0), HandOver(0)][..]),
    ] {
        let mut world = World::new(2);
        for action in [Press(0), Rest, Pause(0), Rest, Advance(5_000), Rest, FPlay(1), Advance(1_000), Press(1), Sound(1), WriteReport(1), DeliverReport(1),
            Advance(5_000), DeliverPeer(1, 0), Finish(0)].iter().chain(before)
        {
            world.apply(*action).unwrap_or_else(|why| panic!("{name}: {why}"));
        }
        assert!(world.devs[0].policy.sounding, "{name}: the claim is handed over");
        for action in [WriteReport(0), DeliverReport(0), Turn(0), HandOver(0), Rest] {
            world.apply(action).unwrap_or_else(|why| panic!("{name}: {why}"));
        }
        assert_eq!(world.kept.seat().map(|seat| seat.device), Some(world.devs[1].place.device), "{name}");
        assert_eq!(world.who_sounds().0, [false, true], "{name}");
    }
}

fn release_the_car(world: &mut World) {
    use Action::*;
    // Deliver the initial stall report before the five-second disconnect debounce.
    // Otherwise the report watchdog closes this socket before the car release can use it.
    for action in [CarOn(1), Press(1), Rest, Stall(1), WriteReport(1), DeliverReport(1),
        CarOff(1), Advance(5_000), WriteReport(1), DeliverReport(1), WriteWord(1), DeliverWord(1)]
    {
        world.apply(action).unwrap();
    }
    assert!(world.kept.seat().is_none());
    assert_eq!(world.rule(1).unwrap().authority(), Authority::Nobody);
}

fn seat_the_rival(world: &mut World) {
    use Action::*;
    for action in [Press(0), Sound(0), HandOver(0), WriteReport(0), DeliverReport(0), WriteWord(1)] {
        world.apply(action).unwrap();
    }
    assert_eq!(world.kept.seat().unwrap().device, world.devs[0].place.device);
}

#[test]
fn a_rival_verdict_bounds_the_owed_recovery_in_both_orders() {
    use Action::*;
    for recovery_first in [true, false] {
        let mut world = World::new(2);
        release_the_car(&mut world);
        if recovery_first {
            world.apply(Recover(1)).unwrap();
        }
        seat_the_rival(&mut world);
        world.apply(DeliverWord(1)).unwrap();
        if !recovery_first {
            world.apply(Recover(1)).unwrap();
        }
        world.apply(StallWrites(1)).unwrap();
        world.apply(Turn(1)).unwrap();
        assert!(world.devs[1].player.sounding && !world.devs[1].player.stopping);
        world.apply(Advance(crate::link::host::OWED_HOLD_MS)).unwrap();
        world.apply(Turn(1)).unwrap();
        assert!(world.devs[1].player.stopping);
        world.apply(FinishStop(1)).unwrap();
        world.apply(Rest).unwrap();
        assert_eq!(world.who_sounds().0, [true, false]);
    }
}

fn open_recovery_line(world: &mut World) {
    use Action::*;
    for action in [Open(1), DeliverReady(1), WriteWord(1), DeliverWord(1), Turn(1)] {
        world.apply(action).unwrap();
    }
    assert_eq!(world.word_host(1), Some(0));
    let sock = world.devs[1].sock.as_ref().unwrap();
    assert!(sock.claims.is_empty());
    assert_eq!(sock.first_recovery_due, Some(world.now + REPORT_WATCHDOG_MS));
}

fn recover_after_nobody(recovery_first: bool) -> (World, u64) {
    use Action::*;
    let mut world = World::new(2);
    release_the_car(&mut world);
    let retired_line = world.rule(1).unwrap().line().unwrap();
    if recovery_first {
        world.apply(Recover(1)).unwrap();
    }
    seat_the_rival(&mut world);
    if !recovery_first {
        world.apply(Recover(1)).unwrap();
    }
    world.apply(StallWrites(1)).unwrap();
    let act = world.rule(1).unwrap().act().unwrap();
    let requests = world.devs[1].player.stop_requests;
    let deadline = World::report_watchdog_due(&world.devs[1]).unwrap();
    let owed_since = world.devs[1].sock.as_ref().unwrap().owed_since.unwrap();
    assert_eq!(deadline - owed_since, REPORT_WATCHDOG_MS);
    world.apply(Advance(deadline - world.now - 1)).unwrap();
    world.apply(Turn(1)).unwrap();
    assert_eq!(world.rule(1).unwrap().authority(), Authority::Nobody);
    assert_eq!(world.devs[1].player.stop_requests, requests);

    world.apply(Advance(1)).unwrap();
    assert!(world.devs[1].sock.is_none());
    assert_eq!(world.rule(1).unwrap().authority(), Authority::Unknown);
    assert!(world.latest_claims(1)(retired_line, act, ClaimHold::UntilWritten).is_none());
    world.apply(Turn(1)).unwrap();
    assert_eq!(world.who_sounds().0, [true, true]);
    assert_eq!(world.devs[1].player.stop_requests, requests);

    world.apply(Advance(line::REOPEN_FIRST_MS)).unwrap();
    open_recovery_line(&mut world);
    assert_ne!(world.rule(1).unwrap().line(), Some(retired_line));
    assert!(world.latest_claims(1)(retired_line, act, ClaimHold::UntilWritten).is_none());
    assert_eq!(world.devs[1].player.stop_requests, requests);
    (world, owed_since)
}

fn finish_recovered_claim(world: &mut World, delay_since_grant: u64, judge_delay: u64) {
    use Action::*;
    let act = world.rule(1).unwrap().act().unwrap();
    let requests = world.devs[1].player.stop_requests;
    for action in [Advance(delay_since_grant), Turn(1)] {
        world.apply(action).unwrap();
    }
    assert_eq!(world.devs[1].player.stop_requests, requests);
    for action in [WriteReport(1), Advance(judge_delay), DeliverReport(1), WriteWord(1), DeliverWord(1), Turn(1)] {
        world.apply(action).unwrap();
    }
    assert_eq!(world.devs[1].player.stop_requested_at, Some(world.now));
    assert_eq!(world.devs[1].player.stop_requests, requests + 1);
    world.apply(Advance(PLAYER_STOP_MS)).unwrap();
    world.apply(FinishStop(1)).unwrap();
    world.apply(Turn(1)).unwrap();
    assert_eq!(world.who_sounds().0, [true, false]);
    assert!(world.rule(1).unwrap().retired(act));
    assert_eq!(world.devs[1].player.stop_requests, requests + 1);
}

#[test]
fn watchdog_closes_nobody_hold_and_reopened_line_judges_the_recovery() {
    use Action::*;
    for recovery_first in [true, false] {
        let (mut world, began) = recover_after_nobody(recovery_first);
        for action in [Advance(REVIEW_GRANT_MS), GrantReport(1), Advance(1_300), Turn(1)] {
            world.apply(action).unwrap();
        }
        assert_eq!(world.who_sounds().0, [true, true], "the reader's 3,100 ms turn");
        assert!(world.now - began > OLD_OVERLAP_MS);
        finish_recovered_claim(&mut world, 500, 0);
        assert_eq!(world.now - began, 10_600);
        assert!(world.now - began <= FIRST_REOPEN_OVERLAP_MS);
    }
}

#[test]
fn first_reopen_overlap_search_sweeps_write_and_covering_word_boundaries() {
    use Action::*;
    let mut count = 0;
    let mut longest = 0;
    for (grant, written, seen) in successful_writes() {
        let (mut world, began) = recover_after_nobody(false);
        world.apply(Advance(grant)).unwrap();
        world.apply(GrantReport(1)).unwrap();
        finish_recovered_claim(&mut world, written - grant, seen - written);
        let elapsed = world.now - began;
        assert!(elapsed <= FIRST_REOPEN_OVERLAP_MS, "{:?} took {elapsed} ms", (grant, written, seen));
        longest = longest.max(elapsed);
        count += 1;
    }
    assert_eq!(longest, FIRST_REOPEN_OVERLAP_MS - 1);
    eprintln!("S32 harness recovery timing: {count} schedules, longest {longest} ms");
}

#[test]
fn repeated_missed_writes_give_way_after_two_retirements() {
    for grant in [REVIEW_GRANT_MS, REPORT_WATCHDOG_MS - REPORT_WRITE_MS - 1] {
        let elapsed = replay_repeated_missed_writes(grant);
        assert_eq!(elapsed, 5_000 + 4_000 + 2 * (grant + REPORT_WRITE_MS) + PLAYER_STOP_MS);
        assert!(elapsed <= TWO_RETIRED_OVERLAP_MS);
        eprintln!("S33 missed writes: grant at {grant} ms, both players overlap for {elapsed} ms");
    }
}

fn replay_repeated_missed_writes(grant: u64) -> u64 {
    use Action::*;
    let (mut world, began) = recover_after_nobody(false);
    let a = world.devs[1].place.device;
    let b = world.devs[0].place.device;
    let requests = world.devs[1].player.stop_requests;
    let mut previous = world.rule(1).unwrap().line().unwrap();
    for retry in 0..2 {
        for action in [Advance(grant), GrantReport(1), Advance(REPORT_WRITE_MS - 1), Turn(1)] {
            world.apply(action).unwrap();
        }
        assert_eq!(world.who_sounds().0, [true, true]);
        assert_eq!(world.rule(1).unwrap().shown(), Shown::Here);
        assert_eq!(world.rule(0).unwrap().shown(), Shown::Here);
        assert_eq!(world.rule(1).unwrap().me(), Some(a));

        world.apply(Advance(1)).unwrap();
        assert!(world.devs[1].sock.is_none());
        assert_eq!(world.rule(1).unwrap().authority(), Authority::Unknown);
        assert_eq!(world.devs[1].player.stop_requests, requests);
        assert_eq!(world.kept.seat().unwrap().device, b);
        assert_eq!(world.who_sounds().0, [true, true]);
        assert_eq!(world.route(1, Pressed::Transport), Some(Route::Here));
        assert_eq!(world.route(0, Pressed::Transport), Some(Route::Here));

        let backoff = (line::REOPEN_FIRST_MS << retry).min(line::REOPEN_MAX_MS);
        world.apply(Advance(backoff)).unwrap();
        open_recovery_line(&mut world);
        let line = world.rule(1).unwrap().line().unwrap();
        assert_ne!(line, previous);
        previous = line;
    }
    assert_eq!(world.devs[1].player.stop_requested_at, Some(world.now));
    assert_eq!(world.devs[1].player.stop_requests, requests + 1);
    world.apply(Advance(PLAYER_STOP_MS)).unwrap();
    world.apply(FinishStop(1)).unwrap();
    assert_eq!(world.who_sounds().0, [true, false]);
    assert_eq!(world.rule(1).unwrap().shown(), Shown::There { device: b, car: false });
    world.now - began
}

#[test]
fn a_handed_rival_stop_survives_close_reopen_and_a_later_word() {
    use Action::*;
    let mut world = World::new(2);
    release_the_car(&mut world);
    world.apply(Recover(1)).unwrap();
    let act = world.rule(1).unwrap().act().unwrap();
    seat_the_rival(&mut world);
    world.apply(DeliverWord(1)).unwrap();
    world.apply(Advance(crate::link::host::OWED_HOLD_MS)).unwrap();
    world.apply(Turn(1)).unwrap();
    let requested = world.devs[1].player.stop_requested_at.unwrap();
    let requests = world.devs[1].player.stop_requests;

    for action in [Close(1), Advance(PLAYER_STOP_MS), Open(1), DeliverReady(1), WriteWord(1),
        DeliverWord(1), Turn(1)]
    {
        world.apply(action).unwrap();
    }
    assert_eq!(world.word_host(1), Some(0));
    assert_eq!(world.rule(1).unwrap().stopping().unwrap().act, act);
    assert_eq!(world.devs[1].player.stop_requested_at, Some(requested));
    assert_eq!(world.devs[1].player.stop_requests, requests);
    world.apply(FinishStop(1)).unwrap();
    world.apply(Turn(1)).unwrap();
    assert_eq!(world.who_sounds().0, [true, false]);
    assert!(world.rule(1).unwrap().retired(act));
    assert_eq!(world.devs[1].player.stop_requests, requests);
    assert_eq!(world.now - requested, PLAYER_STOP_MS);
}

/// S31: the claimant is still blocked in the socket write when the rival hold ends.
#[test]
fn a_granted_report_cannot_keep_a_rival_s_old_verdict_held() {
    use Action::*;
    let mut world = World::new(2);
    release_the_car(&mut world);
    seat_the_rival(&mut world);
    for action in [Recover(1), DeliverWord(1), Advance(1_800), GrantReport(1), Advance(200), Turn(1)] {
        world.apply(action).unwrap();
    }
    assert!(world.devs[1].sock.as_ref().unwrap().granted.is_some());
    assert!(world.devs[1].player.stopping);
    world.apply(Advance(1_100)).unwrap();
    assert_eq!(world.who_sounds().0, [true, false]);
    assert!(world.devs[1].sock.is_some());
}

/// The early bar Brief changes what the PC can paint. The Toggle still waits for
/// exactly the same Full and stages the same command with the same evidence.
#[test]
fn early_brief_does_not_change_the_command_bytes_for_a_waiting_toggle() {
    fn outgoing(brief_first: bool) -> (LivePeer, Vec<u8>) {
        let pc = place(0);
        let host = place(1);
        let line = LineId { account_generation: 1, line_generation: 1 };
        let target = LivePeer { line, place: host.place, device: host.device };
        let mut follower = LiveDevice::one_host(Here::Pc, 1);
        let host_device = LiveDevice::one_host(Here::Phone, 2);
        let mut host_player = Player { queue: 4, intends: true, sounding: true, ..Default::default() };
        let full = host_device.state(Want::Full, &mut LiveTurn {
            now_ms: 120, authorized: &|_, _| true, player: &mut host_player,
        });
        follower.ready(line, line::Ready {
            place: pc.place,
            places: PlaceList::new(vec![pc, host]).unwrap(),
            revisions: line::Revisions { record: 0, queue: 0, recent: 0 },
        }, 110);
        follower.host_heard(Heard::Word { line, word: Word {
            n: 1, seen: 1, device: Some(target.device), act: Act::new(1), away: false, car: false,
        } }, 111);
        let mut player = Player::default();
        let mut turn = LiveTurn { now_ms: 112, authorized: &|peer, _| peer == target, player: &mut player };
        let look = follower.ask(target, LiveAsk::Look(Want::Full), Nonce::from_bytes([1; 16]), &mut turn).unwrap();
        let LiveEffect::Send { peer: look, .. } = look else { panic!("expected a Full look"); };

        if brief_first {
            let paused = LiveState { playing: false, full: None, ..full.clone() };
            let notice = line::FromPeer {
                from: target.place, device: target.device, nonce: Nonce::from_bytes([2; 16]),
                kind: PeerKind::State, number: None, payload: paused.payload().unwrap(),
            };
            follower.receive(MarkedPeer::at_ingress(line, notice), &mut turn);
            assert!(!follower.host_summary(turn.now_ms, turn.authorized).unwrap().playing);
        }

        turn.now_ms = 113;
        assert!(follower.press_on_player(None, Key::Toggle, Nonce::from_bytes([3; 16]), &mut turn).is_empty());
        turn.now_ms = 120;
        let answer = line::FromPeer {
            from: target.place, device: target.device, nonce: look.nonce,
            kind: PeerKind::Answer, number: look.number, payload: full.payload().unwrap(),
        };
        let effects = follower.receive(MarkedPeer::at_ingress(line, answer), &mut turn);
        let (line, sent) = effects.into_iter().find_map(|effect| match effect {
            LiveEffect::Send { line, peer, .. } if peer.kind == PeerKind::Ask => Some((line, peer)),
            _ => None,
        }).expect("the Full releases the queued Toggle");
        let (ask, _) = LiveAsk::read(&sent.payload).unwrap();
        assert_eq!(ask, LiveAsk::Do { command: Command::Pause, against: full.against });
        (LivePeer { line, place: sent.to, device: target.device }, sent.payload.bytes().to_vec())
    }
    assert_eq!(outgoing(true), outgoing(false));
}

/// C52: the gate's seeds generate two presses at every spacing against every state of the
/// first (still waiting here, in its look or behind the slot; sent; confirmed; ended).
#[test]
fn c52_harness_reaches_every_first_press_state_at_every_spacing() {
    let mut cells: BTreeMap<(&'static str, &'static str), usize> = BTreeMap::new();
    for (count, seeds) in [(2, 0..400), (3, 1_000..1_300)] {
        for seed in seeds {
            let mut world = World::new(count);
            let (_, result) = generate_in(&mut world, count, seed, 300);
            result.unwrap_or_else(|failure| panic!("seed {seed}: {failure}"));
            for (cell, n) in &world.c52.cells {
                *cells.entry(*cell).or_default() += n;
            }
        }
    }
    for (cell, n) in &cells {
        eprintln!("C52 cell {cell:?}: {n}");
    }
    for state in ["waiting here", "sent", "confirmed", "ended"] {
        for spacing in ["0 ms", "1-59 ms", "60-99 ms", "100-999 ms", "1-2 s", "over 2 s"] {
            assert!(cells.get(&(state, spacing)).is_some_and(|n| *n > 0), "no second press {spacing} after a first one {state}");
        }
    }
}

/// C52: the harness notices the rule broken on purpose, each way, at a named seed.
#[test]
fn c52_harness_catches_the_rule_broken_on_purpose() {
    for (broken, count, seeds) in [
        (C52Broken::NoConfirmedChain, 2, 0..2_000),
        (C52Broken::NoBound, 2, 0..2_000),
        (C52Broken::AnyView, 2, 0..2_000),
        (C52Broken::AnyEarlier, 2, 0..2_000),
    ] {
        C52_BROKEN.with(|cell| cell.set(broken));
        let caught = search(count, seeds.clone(), 300);
        C52_BROKEN.with(|cell| cell.set(C52Broken::No));
        let failure = caught.expect_err(&format!("{broken:?} went unnoticed over seeds {seeds:?}"));
        eprintln!("{broken:?}: {failure}");
        assert!(failure.starts_with("C52:"), "{broken:?}: {failure}");
    }
}

/// C52: only the person's latest press continues. Device 0's Next goes to device 1 and is on
/// its way; a Pause on the painted view follows it (C50) and waits; device 0 adopts the music
/// given to it, which drops the Pause but not the Next; then a Play on the same old view must
/// not follow the Next, as the Pause, not the Next, was the latest press. (Found by the long
/// run: 3 devices, seed 505534; the rig of `chain_start_tests` cannot drop a waiting press and
/// keep the one on its way.)
#[test]
fn c52_only_the_latest_press_continues_after_a_drop() {
    use Action::*;
    let mut world = World::new(3);
    for action in [TryStart(2), Take(1), Rest, Give(1, 0), FNext(0), DeliverPeer(1, 0), Paint(0), PPause(0, 30), Finish(0), Pause(0),
        PPlay(0, 60), Rest]
    {
        if let Err(fault) = world.apply(action) {
            panic!("{action:?}: {fault}");
        }
    }
}
