//! One-host mode of the live device (design D2 4.4 to 4.9, 4.12, and section 6's list for
//! C22), two devices talking through their own frames. Steer mode's tests are `tests.rs`,
//! untouched.

use super::*;

#[path = "legacy_wire_cases.rs"]
mod legacy_wire_cases;

#[path = "ask_rate_tests.rs"]
mod ask_rate_tests;

#[path = "chain_start_tests.rs"]
mod chain_start_tests;

#[path = "left_music_tests.rs"]
mod left_music_tests;

#[path = "end_look_tests.rs"]
mod end_look_tests;

#[path = "old_press_tests.rs"]
mod old_press_tests;

#[path = "press_age_tests.rs"]
mod press_age_tests;
use crate::{
    link::{
        host::{Heard, Judging, Shown},
        message::Entry,
    },
    nexus::{account::{DeviceKind, Name}, proto::Speaks},
    holdings::{AlbumRef, SongRef},
};

const LINE: LineId = LineId { account_generation: 7, line_generation: 12 };
const NOW: u64 = 721_000;

fn place(id: u8, name: &str) -> line::Place {
    line::Place {
        place: PlaceId::from_bytes([id; 16]),
        device: DeviceId::new(u64::from(id)).unwrap(),
        name: Name::new(name).unwrap(),
        kind: if id == 1 { DeviceKind::Pc } else { DeviceKind::Phone },
        speaks: Speaks::new(1, 1).unwrap(),
    }
}

fn nonce(id: u8) -> Nonce {
    Nonce::from_bytes([id; 16])
}

fn ready(own: &line::Place, peers: Vec<line::Place>) -> line::Ready {
    line::Ready {
        place: own.place,
        places: PlaceList::new(std::iter::once(own.clone()).chain(peers).collect()).unwrap(),
        revisions: line::Revisions { record: 0, queue: 0, recent: 0 },
    }
}

const TRANSPORT_SONGS: [&str; 5] = ["hill", "bay", "delta", "cedar", "river"];

fn song(id: &str) -> Entry {
    Entry { id: id.into(), title: "North Arcade".into(), artist: "Pine Atlas".into(), duration: 230, ..Entry::default() }
}

#[derive(Debug)]
struct Player {
    facts: LiveFacts,
    holding: bool,
    /// Declines the next stop, as the player interface allows.
    refuse_stop: bool,
    /// Next starts a paused player (the exclusion of review MUST 4 is tested with it).
    next_starts: bool,
    /// Nothing in the player.
    empty: bool,
    /// The title its brief state says (PH1: an empty queue says none).
    title: &'static str,
    /// The player finishes a stop later (`Moved` hands it over and returns).
    async_stop: bool,
    /// A remote Play could start it now (the phone in the background: no).
    can_start: bool,
    current_id: &'static str,
    transport_cursor: Option<usize>,
    next_id: &'static str,
    queue_revision: u64,
    volume: f64,
    quantize_volume: bool,
    applied_source: Option<SourceList>,
    applies: Vec<(Command, Who)>,
    /// Said in place of the full state and the sound made up below.
    full: Option<Full>,
    sample: Option<SoundSample>,
}

impl Player {
    fn new() -> Self {
        Self {
            facts: LiveFacts { queue_number: 42, playing: false, sounding_queue: None, can_set_volume: true, accepts_control: true },
            holding: false,
            refuse_stop: false,
            next_starts: false,
            empty: false,
            title: "North Arcade",
            async_stop: false,
            can_start: true,
            current_id: "hill",
            transport_cursor: None,
            next_id: "bay",
            queue_revision: 0,
            volume: 0.75,
            quantize_volume: false,
            applied_source: None,
            applies: Vec::new(),
            full: None,
            sample: None,
        }
    }

    fn sound(&mut self) {
        self.facts.sounding_queue = Some(self.facts.queue_number);
        self.facts.playing = true;
    }
}

impl LivePlayer for Player {
    fn catch_up(&mut self) -> bool { false }
    fn facts(&self) -> LiveFacts { self.facts }
    fn brief(&self) -> Brief {
        Brief { playing: self.facts.playing, title: self.title.into(), artist: "Pine Atlas".into() }
    }
    fn full(&self) -> Full {
        if let Some(full) = &self.full {
            return full.clone();
        }
        if let Some(at) = self.transport_cursor {
            let ahead = &TRANSPORT_SONGS[at + 1..];
            return Full::fitted(0.0, Some(song(self.current_id)), ahead.iter().map(|id| song(id)), ahead.len(),
                "Evening", false, 0, self.volume);
        }
        Full::fitted(12.0, Some(song(self.current_id)), [song(self.next_id)].into_iter(), 1, "Evening", false, 0, self.volume)
    }
    fn applied_volume(&self) -> Option<f64> { Some(self.volume) }
    fn apply_volume_step(&mut self, count: i8) -> Carried {
        let to = (self.volume + f64::from(count) * 0.05).clamp(0.0, 1.0);
        self.carry_out(&Command::Volume { to }, &Ready::Nothing, Who::Elsewhere)
    }
    fn applied_muted(&self) -> Option<bool> { Some(false) }
    fn applied_song(&self) -> Option<String> { Some(self.current_id.into()) }
    fn applied_sound(&self) -> Option<SoundSample> {
        if self.sample.is_some() {
            return self.sample;
        }
        let status = if self.facts.sounding_queue == Some(self.facts.queue_number) {
            SoundStatus::Playing
        } else if self.facts.playing {
            SoundStatus::Starting
        } else {
            SoundStatus::Paused
        };
        Some(SoundSample { status, position_ms: None })
    }
    fn applied_list(&self) -> Option<SourceList> { self.applied_source.clone() }
    fn queue_revision(&self) -> Option<u64> { Some(self.queue_revision) }
    fn handed(&self) -> Handed {
        Handed::fitted(&["hill".into(), "bay".into()], 1, 12.0, "Evening")
    }
    fn has_song(&self) -> bool { !self.empty }
    fn can_start(&self) -> bool { self.can_start }
    fn entry_at(&self, at: usize) -> Option<String> {
        TRANSPORT_SONGS.get(self.transport_cursor? + 1 + at).map(|id| (*id).into())
    }
    fn ahead(&self) -> Vec<String> {
        self.transport_cursor.map_or_else(|| vec!["bay".into()], |at|
            TRANSPORT_SONGS[at + 1..].iter().map(|id| (*id).into()).collect())
    }
    fn to_come(&self) -> usize { 1 }
    fn carry_out(&mut self, command: &Command, ready: &Ready, who: Who) -> Carried {
        self.applies.push((command.clone(), who));
        if let Some(at) = self.transport_cursor {
            let next = match (command, ready) {
                (Command::Next, _) => Some(at + 1),
                (Command::Previous, _) => at.checked_sub(1),
                (Command::Jump { .. }, Ready::Entry(ahead)) => {
                    self.sound();
                    Some(at + 1 + ahead)
                }
                _ => None,
            };
            if let Some((next, id)) = next.and_then(|next| TRANSPORT_SONGS.get(next).map(|id| (next, id))) {
                self.transport_cursor = Some(next);
                self.current_id = id;
                self.queue_revision += 1;
                return Carried::Changed;
            }
        }
        match command {
            Command::Volume { to } => {
                let applied = if self.quantize_volume { (to * 4.0).round() / 4.0 } else { *to };
                if std::mem::replace(&mut self.volume, applied) == applied { Carried::AlreadySo } else { Carried::Changed }
            }
            Command::Play if self.facts.playing => Carried::AlreadySo,
            Command::Play => {
                self.facts.playing = true;
                Carried::Changed
            }
            Command::Pause | Command::Moved if self.refuse_stop => {
                self.refuse_stop = false;
                Carried::Refused
            }
            Command::Pause | Command::Moved if !self.facts.playing => Carried::AlreadySo,
            Command::Moved if self.async_stop => Carried::Changed,
            Command::Pause | Command::Moved => {
                self.facts.playing = false;
                self.facts.sounding_queue = None;
                Carried::Changed
            }
            Command::Adopt(adopt) => {
                self.applied_source = adopt.list.clone();
                self.facts.queue_number += 1;
                self.facts.playing = true;
                self.facts.sounding_queue = None;
                Carried::Changed
            }
            // A Jump on a sounding player goes on sounding, with no gap.
            Command::Jump { .. } if self.facts.playing && self.facts.sounding_queue == Some(self.facts.queue_number) => Carried::Changed,
            Command::Jump { .. } | Command::Next if !self.facts.playing && (self.next_starts || matches!(command, Command::Jump { .. })) => {
                self.facts.playing = true;
                self.facts.sounding_queue = None;
                Carried::Changed
            }
            Command::AdoptPaused(_) => {
                self.facts.queue_number += 1;
                self.facts.playing = false;
                self.facts.sounding_queue = None;
                self.holding = true;
                Carried::Changed
            }
            _ => Carried::Changed,
        }
    }
}

struct LibraryHere;
impl Library for LibraryHere {
    fn albums(&self) -> Box<dyn Iterator<Item = AlbumRef<'_>> + '_> { Box::new(std::iter::empty()) }
    fn songs(&self) -> Box<dyn Iterator<Item = SongRef<'_>> + '_> { Box::new(std::iter::empty()) }
    fn artists(&self) -> Box<dyn Iterator<Item = &str> + '_> { Box::new(std::iter::empty()) }
    fn has_songs(&self, ids: &[String]) -> Vec<bool> { ids.iter().map(|_| true).collect() }
}

struct Node {
    device: LiveDevice,
    player: Player,
    own: line::Place,
    /// The line's claim record and report numbers, as C21's line client keeps them.
    claims: Vec<(Act, u64)>,
    seq: u64,
    word: u64,
}

impl Node {
    fn new(own: &line::Place, peers: Vec<line::Place>, mode: Mode) -> Self {
        let here = if own.kind == DeviceKind::Pc { Here::Pc } else { Here::Phone };
        let mut device = match mode {
            Mode::Steer => LiveDevice::new(here),
            Mode::OneHost => LiveDevice::one_host(here, 0x5eed + own.device.get()),
        };
        assert!(device.ready(LINE, ready(own, peers), NOW).is_empty());
        Self { device, player: Player::new(), own: own.clone(), claims: Vec::new(), seq: 0, word: 0 }
    }

    fn turn<T>(&mut self, now_ms: u64, f: impl FnOnce(&mut LiveDevice, &mut LiveTurn<'_>) -> T) -> T {
        let out = f(&mut self.device, &mut LiveTurn { now_ms, player: &mut self.player, authorized: &|peer, _| peer.line == LINE });
        // After every step (W31 review, MUST 1): core's next deadline is absent or ahead.
        if let Err(fault) = self.device.deadline_kept(now_ms) {
            panic!("core's next deadline: {fault}");
        }
        out
    }

    fn me(&self) -> DeviceId {
        self.own.device
    }

    /// The server's word reaches this device: `host` (device, activation) or nobody, having
    /// seen this device's reports up to `seen`.
    fn word(&mut self, host: Option<(DeviceId, Act)>, seen: u64) {
        self.word_away(host, seen, false);
    }

    fn word_away(&mut self, host: Option<(DeviceId, Act)>, seen: u64, away: bool) {
        self.word_at(host, seen, away, NOW);
    }

    fn word_at(&mut self, host: Option<(DeviceId, Act)>, seen: u64, away: bool, at: u64) {
        self.word += 1;
        let word = line::Word { n: self.word, device: host.map(|(d, _)| d), act: host.map(|(_, a)| a), away, car: false, seen };
        self.turn(at, |device, _| device.host_heard(Heard::Word { line: LINE, word }, at));
    }

    /// The device hands its state over and the line writes it at once; returns its number.
    fn report(&mut self) -> Option<u64> {
        let state = self.device.host_report(NOW)?;
        self.seq += 1;
        if let Some(act) = state.act.filter(|_| state.claims()) {
            self.claims.retain(|(known, _)| *known != act);
            self.claims.push((act, self.seq));
        }
        Some(self.seq)
    }

    /// The player's turn, with the line's record as `line_latest_claim` reads it.
    fn host_turn(&mut self) -> Option<crate::link::host::Stop> {
        let claims = self.claims.clone();
        let latest = move |line: LineId, act: Act, _| (line == LINE).then(|| claims.iter().find(|(known, _)| *known == act).map(|(_, seq)| *seq)).flatten();
        self.turn(NOW, |device, turn| device.host_turn(turn, &latest)).map(|(stop, _)| stop)
    }

    fn act(&self) -> Option<Act> {
        self.device.host_rule().and_then(|rule| rule.act())
    }

    /// A press here that starts music, sounding at once, reported; then the word names it.
    fn host_here(&mut self) -> Act {
        let act = self.device.activated(false, false, NOW).unwrap();
        self.player.sound();
        self.device.host_sounding(true);
        let seq = self.report().unwrap();
        self.word(Some((self.me(), act)), seq);
        act
    }

    fn against(&self) -> Against {
        Against { at: At { generation: self.device.rule().generation(), minute: minute(NOW) }, queue_number: self.player.facts.queue_number }
    }

    fn receive(&mut self, from: &line::Place, effect: LiveEffect) -> Vec<LiveEffect> {
        self.receive_at(from, effect, NOW)
    }

    fn receive_at(&mut self, from: &line::Place, effect: LiveEffect, at: u64) -> Vec<LiveEffect> {
        let LiveEffect::Send { peer: message, .. } = effect else { panic!("expected a send, got {effect:?}") };
        assert_eq!(message.to, self.own.place);
        let marked = MarkedPeer::at_ingress(LINE, message.forward(from));
        self.turn(at, |device, turn| device.receive(marked, turn))
    }

    /// A command from `from`, said as a device speaking `speaks` says it.
    fn ask(&mut self, from: &line::Place, number: u64, command: Command, speaks: u64) -> Vec<LiveEffect> {
        let payload = by_hand(command, self.against(), speaks, NOW);
        let message = ToPeer { to: self.own.place, nonce: nonce(number as u8), kind: PeerKind::Ask, number: Some(RequestId::new(number).unwrap()), payload };
        let marked = MarkedPeer::at_ingress(LINE, message.forward(from));
        self.turn(NOW, |device, turn| device.receive(marked, turn))
    }

    fn finish(&mut self, id: AskId) -> Vec<LiveEffect> {
        self.turn(NOW, |device, turn| device.finish(id, &LibraryHere, &[], turn))
    }
}

/// A command written by hand, as a device speaking `speaks` says it when the clock of the
/// device it is for shows `now`: in one-host mode it says until when it is good.
fn by_hand(command: Command, against: Against, speaks: u64, now: u64) -> line::Payload {
    let until = (speaks == Mode::OneHost.speaks()).then_some(now + WAIT_MS);
    LiveAsk::Do { command, against }.payload_until(speaks, 0, false, until).unwrap()
}

fn answer(effects: &[LiveEffect]) -> Option<LiveAnswer> {
    effects.iter().find_map(|effect| match effect {
        LiveEffect::Send { peer, .. } if peer.kind == PeerKind::Answer => LiveAnswer::read(&peer.payload),
        _ => None,
    })
}

fn work(effects: &[LiveEffect]) -> (AskId, Command) {
    match effects {
        [LiveEffect::Work { id, command }] => (*id, command.clone()),
        _ => panic!("expected one work effect, got {effects:?}"),
    }
}

fn sends(effects: &[LiveEffect]) -> Vec<&ToPeer> {
    effects.iter().filter_map(|effect| match effect {
        LiveEffect::Send { peer, .. } => Some(peer),
        _ => None,
    }).collect()
}

fn pc() -> line::Place {
    place(1, "Den")
}

fn phone() -> line::Place {
    place(2, "Pocket")
}

fn second_pc() -> line::Place {
    line::Place { kind: DeviceKind::Pc, ..place(2, "Desk") }
}

fn tablet() -> line::Place {
    place(3, "Slate")
}

/// A one-host device (the PC) with the phone and the tablet as peers.
fn host_node() -> Node {
    Node::new(&pc(), vec![phone(), tablet()], Mode::OneHost)
}

/// 4.12 `steer_mode_is_unchanged`, the parts the existing tests cannot see: a steering device
/// still speaks 2 and says nothing new; it refuses a speaks-3 command and cannot read one of
/// the one-host commands from a device speaking 2.
#[test]
fn steer_mode_is_unchanged() {
    let mut node = Node::new(&pc(), vec![phone()], Mode::Steer);
    assert_eq!(node.device.mode(), Mode::Steer);
    assert_eq!(node.device.speaks_now(), 2);
    assert!(node.device.host_rule().is_none() && node.device.host_view(NOW, &|_, _| true).is_none());
    // Its state, as a look is answered: no `can_start`.
    let state = node.turn(NOW, |device, turn| device.state(Want::Brief, turn));
    assert_eq!((state.speaks, state.can_start), (2, None));
    assert!(!String::from_utf8_lossy(state.payload().unwrap().bytes()).contains("can_start"));
    // A one-host command from a device speaking 3: refused, as any other number is today.
    assert_eq!(answer(&node.ask(&phone(), 1, Command::Start, 3)), Some(LiveAnswer::Refused(Why::Invalid)));
    // The same names said by a device speaking 2 are not commands at all.
    let start = r#"{"t":"do","do":"start","speaks":2,"at":[0,12],"queue_number":42}"#;
    assert_eq!(LiveAsk::read(&line::Payload::read(start.as_bytes()).unwrap()), None);
    let paused = LiveAsk::Do { command: Command::AdoptPaused(Adopt::fitted(&["a".into()], 0, 0, 0.0, "").unwrap().0), against: node.against() };
    let said = paused.payload_speaking(2).unwrap();
    assert!(matches!(LiveAsk::read(&said), Some((LiveAsk::Do { command: Command::Adopt(_), .. }, 2))), "paused is not read from 2");
    // The fence is not asked in steer mode: Play is carried out as today.
    let (id, _) = work(&node.ask(&phone(), 2, Command::Play, 2));
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Changed));
}

/// A one-host device speaks 3; its state keeps every key an old reader requires (steering
/// always empty), stays inside the old brief limit, and adds `can_start`.
#[test]
fn a_one_host_state_is_read_by_an_old_reader() {
    let mut node = host_node();
    assert_eq!(node.device.speaks_now(), 3);
    let state = node.turn(NOW, |device, turn| device.state(Want::Brief, turn));
    assert_eq!((state.speaks, state.steering.as_str(), state.can_start), (3, "", Some(true)));
    let payload = state.payload().unwrap();
    assert!(payload.bytes().len() <= crate::link::message::MOST_BRIEF);
    let read = LiveState::read(&payload).unwrap();
    assert_eq!(read.speaks, 3);
}

/// 4.12: the fence, at admission and again at the final apply.
#[test]
fn a_command_is_carried_out_only_by_the_host_checked_at_admission_and_at_apply() {
    let mut node = host_node();
    // No word yet: refused.
    assert_eq!(answer(&node.ask(&phone(), 1, Command::Next, 3)), Some(LiveAnswer::Refused(Why::NotHost)));
    let act = node.host_here();
    let (id, _) = work(&node.ask(&phone(), 2, Command::Next, 3));
    // The word changes before the apply: another device is the host.
    node.word(Some((tablet().device, Act::new(99).unwrap())), 0);
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Refused(Why::NotHost)));
    assert!(node.player.applies.is_empty(), "nothing carried out");
    // Named again: carried out, and `done` is the answer.
    node.word(Some((node.me(), act)), node.seq);
    let (id, _) = work(&node.ask(&phone(), 3, Command::Next, 3));
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Done));
}

#[test]
fn start_only_when_the_word_says_nobody() {
    let mut node = host_node();
    node.word(Some((tablet().device, Act::new(99).unwrap())), 0);
    assert_eq!(answer(&node.ask(&phone(), 1, Command::Start, 3)), Some(LiveAnswer::Refused(Why::NotHost)));
    node.word(None, 0);
    let (id, lookup) = work(&node.ask(&phone(), 2, Command::Start, 3));
    assert_eq!(lookup, Command::Play, "the app's lookup sees a Play");
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Done));
    assert_eq!(node.player.applies.last().map(|(command, _)| command), Some(&Command::Play));
    // It made a deliberate activation, reported once it sounds.
    assert!(node.act().is_some());
    assert_eq!(node.device.host_report(NOW), None, "not before it sounds");
    node.player.sound();
    node.device.host_sounding(true);
    let state = node.device.host_report(NOW).unwrap();
    assert!(state.sounding && state.deliberate && state.started_at_ms == Some(NOW));
}

#[test]
fn adopt_only_from_the_host() {
    let mut phone_node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    let adopt = Adopt::fitted(&["hill".into(), "bay".into()], 0, 1, 12.0, "Evening").unwrap().0;
    phone_node.word(Some((pc().device, Act::new(7).unwrap())), 0);
    assert_eq!(answer(&phone_node.ask(&tablet(), 1, Command::Adopt(adopt.clone()), 3)), Some(LiveAnswer::Refused(Why::NotHost)));
    // From the host, paused: loaded and held, reported at once as holding.
    let (id, lookup) = work(&phone_node.ask(&pc(), 2, Command::AdoptPaused(adopt.clone()), 3));
    assert_eq!(lookup, Command::Adopt(adopt.clone()), "the lookup is an adopt's");
    assert_eq!(answer(&phone_node.finish(id)), Some(LiveAnswer::Done));
    assert!(phone_node.player.holding && !phone_node.player.facts.playing);
    let state = phone_node.device.host_report(NOW).unwrap();
    assert!(state.holding && state.deliberate && !state.sounding);
}

/// Section 6: `play_this` delivered to a device that has stopped being host.
#[test]
fn play_this_delivered_to_a_device_that_has_stopped_being_host() {
    let mut node = host_node();
    node.host_here();
    let tapped = Adopt::fitted(&["hill".into(), "bay".into()], 1, 0, 0.0, "Evening").unwrap().0;
    node.word(Some((tablet().device, Act::new(99).unwrap())), node.seq);
    assert_eq!(answer(&node.ask(&phone(), 1, Command::PlayThis(tapped.clone()), 3)), Some(LiveAnswer::Refused(Why::NotHost)));
    // Admitted while host, and the word moves on before the apply.
    let act = Act::new(5).unwrap();
    node.word(Some((node.me(), act)), node.seq);
    let (id, lookup) = work(&node.ask(&phone(), 2, Command::PlayThis(tapped.clone()), 3));
    assert_eq!(lookup, Command::Adopt(tapped));
    node.word(Some((tablet().device, Act::new(99).unwrap())), node.seq);
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Refused(Why::NotHost)));
}

/// Section 6: a `moved` and a `done` arriving late, twice, and from a device that is not the
/// taker, stop nobody: in one-host mode only the word stops a device.
#[test]
fn moved_and_done_late_twice_and_from_another_device_stop_nobody() {
    let mut node = host_node();
    let act = node.host_here();
    for (from, number) in [(phone(), 1), (phone(), 2), (tablet(), 3)] {
        assert_eq!(answer(&node.ask(&from, number, Command::Moved, 3)), Some(LiveAnswer::Done));
    }
    assert!(node.player.applies.is_empty() && node.player.facts.playing, "nothing paused");
    assert_eq!(node.act(), Some(act));
    assert_eq!(node.host_turn(), None);
}

/// A follower's presses go to the host the word shows; a tapped song is `play_this`; no tap
/// chooses the host; with nobody the host, a press is local.
#[test]
fn a_follower_s_presses_go_to_the_host_shown() {
    let mut phone_node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    let pc_peer = LivePeer { line: LINE, place: pc().place, device: pc().device };
    assert!(!phone_node.turn(NOW, |device, turn| device.steer(pc_peer, turn)), "no tap sets what is shown");
    assert_eq!(phone_node.device.selected_peer(), None);
    phone_node.word(Some((pc().device, Act::new(7).unwrap())), 0);
    assert_eq!(phone_node.device.selected_peer(), Some(pc_peer));
    assert_eq!(phone_node.device.steering(), Some("Den"));
    // A look at the host says speaks 3.
    let look = phone_node.turn(NOW, |device, turn| device.ask(pc_peer, LiveAsk::Look(Want::Full), nonce(40), turn)).unwrap();
    let LiveEffect::Send { peer: look, .. } = look else { unreachable!() };
    assert_eq!(LiveAsk::read(&look.payload).map(|(_, speaks)| speaks), Some(3));
    // A tapped song is `play_this` (queued until the host's state is heard).
    let played = phone_node.turn(NOW, |device, turn| device.play(&["hill".into()], 0, "Evening", nonce(41), turn));
    assert!(played.is_some(), "routed to the host, not started here");
    // Nobody the host: a tapped song plays here.
    phone_node.word(None, 0);
    assert_eq!(phone_node.device.selected_peer(), None);
    assert!(phone_node.turn(NOW, |device, turn| device.play(&["hill".into()], 0, "Evening", nonce(42), turn)).is_none());
}

/// 4.6: while the host is away the transport is not pressable; a tapped song starts here.
#[test]
fn a_held_view_disables_the_transport() {
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    phone_node.word_away(Some((pc().device, Act::new(7).unwrap())), 0, true);
    let view = phone_node.device.host_view(NOW, &|_, _| true).unwrap();
    assert!(view.dim && matches!(view.shown, Shown::Held { .. }));
    assert!(phone_node.turn(NOW, |device, turn| device.press(None, Press::Next, nonce(1), turn)).is_empty());
    assert!(phone_node.turn(NOW, |device, turn| device.play(&["hill".into()], 0, "", nonce(2), turn)).is_none());
}

/// 4.12: in the car, shown is nobody and authority is the word.
#[test]
fn in_the_car_shown_is_nobody_and_authority_is_the_word() {
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    phone_node.word(Some((pc().device, Act::new(7).unwrap())), 0);
    assert!(phone_node.device.selected_peer().is_some());
    phone_node.device.host_car(true, NOW);
    assert_eq!(phone_node.device.selected_peer(), None, "its own player everywhere");
    assert!(phone_node.turn(NOW, |device, turn| device.play(&["hill".into()], 0, "", nonce(2), turn)).is_none());
    assert_eq!(answer(&phone_node.ask(&pc(), 1, Command::Next, 3)), Some(LiveAnswer::Refused(Why::NotHost)), "not the host");
    let view = phone_node.device.host_view(NOW, &|_, _| true).unwrap();
    assert_eq!((view.shown, view.line.as_str(), view.dim), (Shown::Nobody, "", false));
}

/// Section 6: a take begun while following. The phone asks the paused host for its queue,
/// loads it paused, holds, and reports holding with the age from the press; it sends nothing
/// to stop the PC.
#[test]
fn a_take_begun_while_following() {
    let mut pc_node = host_node();
    let mut phone_node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    let pc_act = pc_node.host_here();
    pc_node.player.facts.playing = false;
    phone_node.word(Some((pc().device, pc_act)), 0);
    let pressed = NOW;
    let mut effects = phone_node.turn(NOW, |device, turn| device.play_here(nonce(50), turn));
    // The press waits for the host's state: a look first.
    if sends(&effects).is_empty() {
        let pc_peer = LivePeer { line: LINE, place: pc().place, device: pc().device };
        let look = phone_node.turn(NOW, |device, turn| device.ask(pc_peer, LiveAsk::Look(Want::Full), nonce(51), turn)).unwrap();
        let mut reply = pc_node.receive(&phone(), look);
        effects = phone_node.receive(&pc(), reply.remove(0));
    }
    let ask = effects.into_iter().find(|effect| matches!(effect, LiveEffect::Send { .. })).expect("the queue is asked for");
    let mut reply = pc_node.receive(&phone(), ask);
    let loaded = phone_node.receive(&pc(), reply.remove(0));
    let id = loaded.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).expect("a paused host's queue is taken too");
    let after = phone_node.turn(NOW, |device, turn| device.finish_pull(id, &LibraryHere, turn));
    assert!(sends(&after).is_empty(), "nothing is sent to stop the giver");
    assert!(matches!(phone_node.player.applies.last(), Some((Command::AdoptPaused(_), Who::Here))));
    let state = phone_node.device.host_report(NOW).unwrap();
    assert!(state.holding && state.deliberate && state.started_at_ms == Some(pressed));
    // C26: holding its own take, the phone shows itself (section 6 had the PC until the word
    // names the phone).
    assert_eq!(phone_node.device.steering(), None);
    assert_eq!(phone_node.device.host_view(NOW, &|_, _| true).unwrap().shown, Shown::Here);
}

/// Section 6: a give whose taker's word arrives before its answer. The PC gives; the judge's
/// word naming the phone, having seen the PC's claim, stops the PC on its turn, before the
/// phone's `done`; the late `done` changes nothing.
#[test]
fn a_give_whose_taker_s_word_arrives_before_its_answer() {
    let mut pc_node = host_node();
    let mut phone_node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    let pc_act = pc_node.host_here();
    phone_node.word(Some((pc().device, pc_act)), 0);
    let phone_peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    // The PC needs the phone's state to address it.
    let look = pc_node.turn(NOW, |device, turn| device.ask(phone_peer, LiveAsk::Look(Want::Brief), nonce(60), turn)).unwrap();
    let mut reply = phone_node.receive(&pc(), look);
    pc_node.receive(&phone(), reply.remove(0));
    let mut gave = pc_node.turn(NOW, |device, turn| device.choose(phone_peer, false, nonce(61), turn));
    let give = gave.remove(0);
    let (id, _) = work(&phone_node.receive(&pc(), give));
    let mut done = phone_node.finish(id);
    // The phone sounds and the judge names it; the PC's word arrives first.
    let phone_act = phone_node.act().unwrap();
    pc_node.word(Some((phone().device, phone_act)), pc_node.seq);
    let stop = pc_node.host_turn().expect("stopped by the word");
    assert_eq!(stop.act, pc_act);
    assert!(pc_node.device.host_retired(pc_act));
    assert_eq!(pc_node.player.applies.last(), Some(&(Command::Moved, Who::Nobody)), "as nobody's choice");
    let applied = pc_node.player.applies.len();
    // Then `done`, late, and again.
    let late = take_send(&mut done);
    assert!(pc_node.receive(&phone(), late).iter().all(|effect| !matches!(effect, LiveEffect::Send { .. })));
    assert_eq!(pc_node.player.applies.len(), applied, "the late answer stops nothing");
    assert_eq!(pc_node.host_turn(), None);
}

fn take_send(effects: &mut Vec<LiveEffect>) -> LiveEffect {
    let at = effects.iter().position(|effect| matches!(effect, LiveEffect::Send { .. })).unwrap();
    effects.remove(at)
}

/// a39: older transport work is refused by today's rule, in one-host mode too.
#[test]
fn older_transport_work_is_refused_by_today_s_rule() {
    let mut node = host_node();
    node.host_here();
    let old = node.against();
    // A tapped song from another follower is carried out first.
    let tapped = Adopt::fitted(&["hill".into()], 0, 0, 0.0, "").unwrap().0;
    let (id, _) = work(&node.ask(&tablet(), 1, Command::PlayThis(tapped), 3));
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Done));
    // A Pause made against the earlier state.
    let payload = by_hand(Command::Pause, old, 3, NOW);
    let message = ToPeer { to: node.own.place, nonce: nonce(9), kind: PeerKind::Ask, number: Some(RequestId::new(2).unwrap()), payload };
    let marked = MarkedPeer::at_ingress(LINE, message.forward(&phone()));
    let effects = node.turn(NOW, |device, turn| device.receive(marked, turn));
    assert_eq!(answer(&effects), Some(LiveAnswer::Refused(Why::Changed)));
}

/// A tapped song carried out by the host makes a new activation there, not deliberate, timed
/// from when it began to carry it out (4.5, b7).
#[test]
fn a_follower_s_tapped_song_makes_an_activation_on_the_host() {
    let mut node = host_node();
    let first = node.host_here();
    let tapped = Adopt::fitted(&["hill".into()], 0, 0, 0.0, "").unwrap().0;
    let (id, _) = work(&node.ask(&phone(), 1, Command::PlayThis(tapped), 3));
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Done));
    let second = node.act().unwrap();
    assert_ne!(first, second);
    let state = node.device.host_report(NOW).unwrap();
    assert_eq!((state.act, state.sounding, state.deliberate), (Some(second), false, false), "the old sound has stopped (M1)");
}

/// 4.6, on the follower: a refused Play, a press not delivered, and no answer in five seconds
/// each give their words and the offer; a late answer removes the words.
#[test]
fn a_refused_play_gets_the_offer() {
    let mut pc_node = host_node();
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let pc_act = pc_node.host_here();
    phone_node.word(Some((pc().device, pc_act)), 0);
    let pc_peer = LivePeer { line: LINE, place: pc().place, device: pc().device };
    let look = phone_node.turn(NOW, |device, turn| device.ask(pc_peer, LiveAsk::Look(Want::Full), nonce(70), turn)).unwrap();
    let mut reply = pc_node.receive(&phone(), look);
    phone_node.receive(&pc(), reply.remove(0));
    // The PC stops being the host before the press arrives.
    pc_node.word(Some((tablet().device, Act::new(99).unwrap())), 0);
    let mut pressed = phone_node.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(71), turn));
    let send = take_send(&mut pressed);
    let mut refused = pc_node.receive(&phone(), send);
    assert_eq!(answer(&refused), Some(LiveAnswer::Refused(Why::NotHost)));
    phone_node.receive(&pc(), take_send(&mut refused));
    let view = phone_node.device.host_view(NOW, &|_, _| true).unwrap();
    assert_eq!((view.trouble.as_str(), view.offer.as_str()), ("Den couldn't do that.", "Play on this phone"));
    // Taking the offer is a deliberate start here; the words go.
    phone_node.device.activated(true, false, NOW);
    assert_eq!(phone_node.device.host_view(NOW, &|_, _| true).unwrap().trouble, "");
}

#[test]
fn a_press_not_delivered_gets_the_offer() {
    let mut pc_node = host_node();
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let pc_act = pc_node.host_here();
    phone_node.word(Some((pc().device, pc_act)), 0);
    let pc_peer = LivePeer { line: LINE, place: pc().place, device: pc().device };
    let look = phone_node.turn(NOW, |device, turn| device.ask(pc_peer, LiveAsk::Look(Want::Full), nonce(80), turn)).unwrap();
    let mut reply = pc_node.receive(&phone(), look);
    phone_node.receive(&pc(), reply.remove(0));
    let mut pressed = phone_node.turn(NOW, |device, turn| device.press(None, Press::Next, nonce(81), turn));
    let LiveEffect::Send { peer: sent, .. } = take_send(&mut pressed) else { unreachable!() };
    phone_node.device.delivery(LINE, line::Reply { to: pc().place, nonce: sent.nonce, delivery: line::Delivery::NotThere });
    let view = phone_node.device.host_view(NOW, &|_, _| true).unwrap();
    assert_eq!((view.trouble.as_str(), view.offer.as_str()), ("Den didn't get that.", "Play on this phone"));
    // No answer in five seconds, for a Play: "isn't answering", and the press stays out.
    let mut pressed = phone_node.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(82), turn));
    take_send(&mut pressed);
    phone_node.device.host_clear_trouble();
    phone_node.turn(NOW + 4_999, |device, turn| device.poll(None, turn));
    assert_eq!(phone_node.device.host_view(NOW, &|_, _| true).unwrap().trouble, "");
    phone_node.turn(NOW + 5_000, |device, turn| device.poll(None, turn));
    assert_eq!(phone_node.device.host_view(NOW, &|_, _| true).unwrap().trouble, "Den isn't answering.");
}

/// Nothing starts by itself: words, verdicts, answers and the poll never start the player.
#[test]
fn nothing_starts_by_itself() {
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    phone_node.word(Some((pc().device, Act::new(7).unwrap())), 0);
    phone_node.word(None, 0);
    phone_node.word_away(Some((pc().device, Act::new(7).unwrap())), 0, true);
    phone_node.device.host_heard(Heard::NotJudging(LINE), NOW);
    phone_node.device.host_tick(NOW + 60_000);
    phone_node.turn(NOW + 60_000, |device, turn| device.poll(None, turn));
    assert!(phone_node.player.applies.is_empty() && !phone_node.player.facts.playing);
    assert_eq!(phone_node.act(), None);
}

/// What the apps read: the three groups, the line, the Settings words.
#[test]
fn the_view_the_apps_read() {
    let mut node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    let view = node.device.host_view(NOW, &|peer, _| peer.device != tablet().device).unwrap();
    assert_eq!(view.judging, Judging::Waiting);
    assert_eq!((view.nothing_playing.as_str(), view.plays_here.as_str()), ("Nothing is playing", "Music you start plays on this phone."));
    node.word(Some((pc().device, Act::new(7).unwrap())), 0);
    let view = node.device.host_view(NOW, &|peer, _| peer.device != tablet().device).unwrap();
    assert_eq!(view.line, "Playing on Den");
    assert_eq!(view.playing_on.as_ref().map(|row| row.name.as_str()), Some("Den"));
    assert!(view.play_on.is_empty());
    assert_eq!(view.not_here.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(), ["Slate"]);
    // A server that does not judge, on a new socket.
    let next = LineId { line_generation: 13, ..LINE };
    node.device.ready(next, ready(&phone(), vec![pc()]), NOW);
    node.device.host_heard(Heard::NotJudging(next), NOW + 5_000);
    let view = node.device.host_view(NOW, &|_, _| true).unwrap();
    assert_eq!(view.judging, Judging::No);
    assert!(view.settings.starts_with("Your Nexus server needs an update"));
    // The JSON the apps read.
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["judging"], "no");
}

/// 4.7: a stale take is an old start; stopped by the word, it says the music moved elsewhere.
#[test]
fn a_stale_take_says_the_music_moved_elsewhere() {
    let mut phone_node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    phone_node.word(Some((pc().device, Act::new(7).unwrap())), 0);
    let act = phone_node.device.activated(true, false, NOW).unwrap();
    phone_node.player.sound();
    phone_node.device.host_sounding(true);
    let seq = phone_node.report().unwrap();
    phone_node.word(Some((tablet().device, Act::new(99).unwrap())), seq);
    let claims = phone_node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    let (stop, said) = phone_node.turn(NOW, |device, turn| device.host_turn(turn, &latest)).unwrap();
    assert_eq!((stop.act, stop.lost), (act, true));
    assert!(matches!(&said[..], [LiveEffect::Say(words)] if words == "Playback has moved to another device."));
}

/// C56: the music stopped here by a later start elsewhere, on a device that had started it
/// itself, as `took` does for "This computer" (a, b) or as a deliberate press does (c).
/// `named`: a word named this device the host under that start before it was stopped, and that
/// naming stood this long before the word naming the phone (C62).
fn stopped_by_a_start_elsewhere(start: impl FnOnce(&mut LiveDevice) -> Act, named: Option<u64>) -> (crate::link::host::Stop, Vec<LiveEffect>) {
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    pc_node.word(Some((phone().device, Act::new(7).unwrap())), 0);
    let act = start(&mut pc_node.device);
    pc_node.player.sound();
    pc_node.device.host_sounding(true);
    let seq = pc_node.report().unwrap();
    let mut at = NOW;
    if let Some(stood) = named {
        pc_node.word(Some((pc().device, act)), seq);
        assert_eq!(pc_node.device.host_rule().unwrap().shown(), Shown::Here);
        at = NOW + stood;
    }
    // The phone starts (its own "This phone", or this PC's Connect gave it the music): the
    // judge, having seen this device's claim, names the phone.
    pc_node.word_at(Some((phone().device, Act::new(99).unwrap())), seq, false, at);
    let claims = pc_node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    let (stop, said) = pc_node.turn(NOW, |device, turn| device.host_turn(turn, &latest)).expect("stopped by the word");
    assert_eq!(stop.act, act);
    (stop, said)
}

/// C56 (the owner's case, 0.41.22): "This computer" took the music, this PC became the host
/// and played; later the music went to the phone, by the phone's "This phone" or by this PC's
/// own Connect. The person sent it there: nothing is said ("moved to another device" was noise).
#[test]
fn c56_a_take_that_became_the_host_and_was_moved_on_says_nothing() {
    let (stop, said) = stopped_by_a_start_elsewhere(|device| {
        device.took(false, NOW, phone().device, NOW);
        device.host_rule().unwrap().act().unwrap()
    }, Some(60_000));
    assert!(!stop.lost && said.is_empty(), "{stop:?} {said:?}");
    // The same for the offer's start ("Play on this computer") or any deliberate press here.
    let (stop, said) = stopped_by_a_start_elsewhere(|device| device.activated(true, false, NOW).unwrap(), Some(60_000));
    assert!(!stop.lost && said.is_empty(), "{stop:?} {said:?}");
}

/// C56: a `start` the phone asked for, carried out here, sounding and reported, stopped before
/// the judge named this PC, because the phone started again. Nobody pressed anything on this
/// PC: nothing is said here.
#[test]
fn c56_a_start_carried_here_that_sounded_and_lost_says_nothing() {
    let (stop, said) = stopped_by_a_start_elsewhere(|device| {
        device.carried_activation(&Command::Start, false, true, NOW, phone().device, NOW);
        device.host_rule().unwrap().act().unwrap()
    }, None);
    assert!(!stop.lost && said.is_empty(), "{stop:?} {said:?}");
}

/// C56 K6: the phone's Connect sent the music here (an `adopt` carried out), and the phone took
/// it back while this PC was still loading it: never claimed, so the word naming the phone stops
/// nothing yet and nothing is said; when the load lands and is claimed, the judge's next word
/// stops it, and still nothing is said here.
#[test]
fn c56_an_adopt_taken_back_while_loading_says_nothing() {
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    pc_node.word(Some((phone().device, Act::new(7).unwrap())), 0);
    let adopt = Adopt::fitted(&["hill".into()], 0, 0, 0.0, "").unwrap().0;
    pc_node.device.carried_activation(&Command::Adopt(adopt), false, false, NOW, phone().device, NOW);
    let act = pc_node.act().expect("loading the adopt");
    assert_eq!(pc_node.report(), None, "not claimed while loading");
    // The phone's "This phone": the judge names the phone under a new start.
    pc_node.word(Some((phone().device, Act::new(99).unwrap())), 0);
    let claims = pc_node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    assert!(pc_node.turn(NOW, |device, turn| device.host_turn(turn, &latest)).is_none(), "no claim: nothing stops yet");
    // The load lands and is claimed; the judge's next word (it has seen the claim) names the phone.
    pc_node.player.sound();
    pc_node.device.host_sounding(true);
    let seq = pc_node.report().expect("claimed once it sounds");
    pc_node.word(Some((phone().device, Act::new(99).unwrap())), seq);
    let claims = pc_node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    let (stop, said) = pc_node.turn(NOW, |device, turn| device.host_turn(turn, &latest)).expect("stopped by the word");
    assert_eq!(stop.act, act);
    assert!(!stop.lost && said.is_empty(), "{stop:?} {said:?}");
}

/// C56: a deliberate start pressed here that never became the host (it lost the race to a start
/// on the phone) is still told, in the new words (a timed notice: K2).
#[test]
fn c56_a_start_pressed_here_that_lost_says_playback_has_moved() {
    let (stop, said) = stopped_by_a_start_elsewhere(|device| {
        device.took(false, NOW, phone().device, NOW);
        device.host_rule().unwrap().act().unwrap()
    }, None);
    assert!(stop.lost, "{stop:?}");
    assert!(matches!(&said[..], [LiveEffect::Say(words)] if words == "Playback has moved to another device."), "{said:?}");
}

/// C56 K2: "Playback has moved to another device." is a plain notice: no reason, not kept (a
/// timed toast with no OK: where the music is now is on screen already). Waiting behind a kept
/// notice, it goes once this device plays (no longer true then).
#[test]
fn c56_playback_has_moved_is_a_timed_notice_and_goes_when_this_device_plays() {
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let LiveEffect::Say(words) = pc_node.device.say_moved_elsewhere() else { panic!("a Say") };
    let said = pc_node.device.said(&words);
    assert!(said.reason.is_none() && !said.kept_until_read() && said.take_end, "{said:?}");
    let mut kept = crate::link::notice::KeptNotice::default();
    assert_eq!(kept.arrive(&said, NOW).map(|show| show.words), Some(words.clone()), "shown at once");
    assert!(kept.kept().is_none(), "not kept: its timer ends it");
    let mut refusal = crate::link::notice::Said::plain("Pocket was busy, so nothing was moved.");
    refusal.reason = Some(crate::link::notice::Reason::device(crate::link::message::Why::Busy));
    assert!(kept.arrive(&refusal, NOW).is_some() && kept.arrive(&said, NOW).is_none(), "it waits behind a kept one");
    assert_eq!(kept.plays_here(NOW + 1_000), None, "the refusal stays (not a take's end)");
    assert_eq!(kept.read(NOW + 2_000), None, "this device played meanwhile: the moved sentence went");
}

/// Steer mode reads the one-host answers as it always has: as answers it cannot read.
#[test]
fn steer_mode_does_not_read_one_host_answers() {
    let mut node = Node::new(&pc(), vec![phone()], Mode::Steer);
    let phone_peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    // A look is outstanding; `done` and `not_host` answers to it are not read.
    for (number, body) in [(1u8, r#"{"done":true}"#), (2, r#"{"refused":"not_host"}"#)] {
        let look = node.turn(NOW, |device, turn| device.ask(phone_peer, LiveAsk::Look(Want::Brief), nonce(100 + number), turn)).unwrap();
        let LiveEffect::Send { peer: asked, .. } = look else { unreachable!() };
        let reply = ToPeer { to: node.own.place, nonce: asked.nonce, kind: PeerKind::Answer, number: asked.number, payload: line::Payload::read(body.as_bytes()).unwrap() };
        let effects = node.turn(NOW, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, reply.forward(&phone())), turn));
        assert!(effects.is_empty(), "{body}: {effects:?}");
        node.turn(NOW + 60_000, |device, turn| device.poll(None, turn));
    }
}

/// Review MUST 1, the reviewer's trace: a steering device asks for a Full; a speaking-2 peer
/// answers with an otherwise valid Full that carries `"can_start": null` and a member nobody
/// knows. The steering device reads it and its view is updated, as before.
#[test]
fn a_speaking_2_full_with_unknown_members_is_read_in_steer_mode() {
    let mut node = Node::new(&pc(), vec![phone()], Mode::Steer);
    let mut other = Node::new(&phone(), vec![pc()], Mode::Steer);
    let phone_peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    let look = node.turn(NOW, |device, turn| device.ask(phone_peer, LiveAsk::Look(Want::Full), nonce(90), turn)).unwrap();
    let LiveEffect::Send { peer: asked, .. } = look else { unreachable!() };
    let state = other.turn(NOW, |device, turn| device.state(Want::Full, turn));
    let mut body: serde_json::Value = serde_json::from_slice(state.payload().unwrap().bytes()).unwrap();
    body["can_start"] = serde_json::Value::Null;
    body["elsewhere"] = serde_json::json!({"x": 1});
    let reply = ToPeer { to: node.own.place, nonce: asked.nonce, kind: PeerKind::Answer, number: asked.number,
        payload: line::Payload::read(body.to_string().as_bytes()).unwrap() };
    let effects = node.turn(NOW, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, reply.forward(&phone())), turn));
    assert!(matches!(&effects[..], [LiveEffect::Answered { answer: None, .. }]), "{effects:?}");
    let heard = node.device.peer(phone_peer).and_then(|peer| peer.state.as_ref()).expect("the Full was read");
    assert!(heard.view.is_some() && heard.state.can_start.is_none());
}

/// Steer mode does not keep one-host mode's members, even when a peer says them.
#[test]
fn steer_mode_drops_one_host_members_it_is_sent() {
    let mut node = Node::new(&pc(), vec![phone()], Mode::Steer);
    let mut other = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let phone_peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    let look = node.turn(NOW, |device, turn| device.ask(phone_peer, LiveAsk::Look(Want::Brief), nonce(91), turn)).unwrap();
    let LiveEffect::Send { peer: asked, .. } = look else { unreachable!() };
    let state = other.turn(NOW, |device, turn| device.state(Want::Brief, turn));
    assert_eq!(state.can_start, Some(true));
    let reply = ToPeer { to: node.own.place, nonce: asked.nonce, kind: PeerKind::Answer, number: asked.number, payload: state.payload().unwrap() };
    node.turn(NOW, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, reply.forward(&phone())), turn));
    let heard = node.device.peer(phone_peer).and_then(|peer| peer.state.as_ref()).expect("read, with the update row's number");
    assert_eq!((heard.state.speaks, heard.state.can_start), (3, None));
}

/// Review MUST 2, first Ready: A starts and its sound is confirmed before its first Ready, in
/// the car. The facts are kept and seed the first report; when B becomes the host with A's
/// claim seen, A stops.
#[test]
fn a_start_before_the_first_ready_is_kept_and_seeds_the_first_report() {
    let mut device = LiveDevice::one_host(Here::Phone, 7);
    let act = device.activated(false, false, NOW - 500).expect("kept before the line");
    device.host_car(true, NOW - 400);
    device.host_sounding(true);
    let state = device.host_report(NOW).expect("handed to the line client, which holds it");
    assert_eq!((state.act, state.sounding, state.car, state.started_at_ms), (Some(act), true, true, Some(NOW - 500)));
    // The first Ready names the device; the facts are still there.
    let mut node = Node { device, player: Player::new(), own: phone(), claims: Vec::new(), seq: 0, word: 0 };
    node.player.sound();
    node.device.ready(LINE, ready(&phone(), vec![pc()]), NOW);
    assert_eq!(node.act(), Some(act));
    // The line writes the held state first thing after the first word: report 1 claims it.
    node.word(None, 0);
    node.seq = 1;
    node.claims.push((act, 1));
    // B becomes the host, having seen A's claim: A stops on its turn.
    node.word(Some((pc().device, Act::new(99).unwrap())), 1);
    assert_eq!(node.host_turn().map(|stop| stop.act), Some(act));
}

/// Review MUST 2, replacement Close: B follows A on L1; the close of the replacement L2
/// overtakes L2's Ready. The rule's line (L1) is retired: the view is held ten seconds, then
/// nobody, and B's own Play is not swallowed by a peer that has gone.
#[test]
fn a_close_that_overtakes_its_replacement_s_ready_retires_the_line_the_rule_holds() {
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    phone_node.word(Some((pc().device, Act::new(7).unwrap())), 0);
    assert!(matches!(phone_node.device.host_route(crate::link::host::Pressed::Transport), Some(crate::link::host::Route::Host(_))));
    let replacement = LineId { line_generation: LINE.line_generation + 1, ..LINE };
    phone_node.device.close(replacement, NOW);
    assert_eq!(phone_node.device.host_rule().and_then(|rule| rule.line()), None, "L1 is retired");
    assert_eq!(phone_node.device.host_route(crate::link::host::Pressed::Transport), Some(crate::link::host::Route::Disabled), "held");
    phone_node.device.host_tick(NOW + 10_000);
    assert_eq!(phone_node.device.host_route(crate::link::host::Pressed::Transport), Some(crate::link::host::Route::Here), "then nobody: Play is local");
    // A later Ready on a newer socket is taken.
    let next = LineId { line_generation: LINE.line_generation + 2, ..LINE };
    phone_node.device.ready(next, ready(&phone(), vec![pc()]), NOW + 10_000);
    assert_eq!(phone_node.device.host_rule().and_then(|rule| rule.line()), Some(next));
}

/// Review MUST 3, the reviewer's trace: A and B sound; B wins and A's word has seen A's claim.
/// A's player declines the stop: nothing is retired or reported, and the stop is tried again
/// on the next turn, which ends it.
#[test]
fn a_stop_is_committed_only_when_the_player_has_stopped() {
    let mut node = host_node();
    let act = node.host_here();
    node.word(Some((tablet().device, Act::new(99).unwrap())), node.seq);
    node.player.refuse_stop = true;
    assert_eq!(node.host_turn(), None, "declined");
    assert!(node.player.facts.playing);
    assert_eq!(node.act(), Some(act), "not retired");
    assert!(!node.device.host_retired(act));
    // (Round 3: the claim resumes, and the stop is tried again after a short wait.)
    assert!(node.device.host_report(NOW).is_none_or(|state| state.act == Some(act) && state.claims()), "still claimed");
    let claims = node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    let again = node.turn(NOW + super::one_host::STOP_RETRY_MS, |device, turn| device.host_turn(turn, &latest)).map(|(stop, _)| stop.act);
    assert_eq!(again, Some(act), "tried again on a later turn");
    assert!(!node.player.facts.playing && node.device.host_retired(act));
    assert!(node.device.host_report(NOW).is_some_and(|state| state.act.is_none()));
}

/// Review MUST 4, the reviewer's trace on the host: A's activation sounded, then A paused; a
/// follower's Jump to an upcoming song is admitted at t and starts A's player. A new
/// activation is made, timed from t, so a take begun earlier elsewhere does not look later.
/// Next, Previous and a seek that start a paused player make none.
#[test]
fn a_jump_that_starts_a_paused_host_makes_a_new_activation() {
    let mut node = host_node();
    let old = node.host_here();
    node.player.facts.playing = false;
    node.player.facts.sounding_queue = None;
    node.device.host_paused();
    node.device.host_report(NOW);
    let (id, _) = work(&node.ask(&phone(), 1, Command::Jump { at: 0, id: "bay".into() }, 3));
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Done));
    let new = node.act().expect("an activation");
    assert_ne!(new, old);
    let state = node.device.host_report(NOW).expect("handed over at once: the old one was reported");
    assert_eq!((state.act, state.started_at_ms, state.deliberate), (Some(new), Some(NOW), false));
    // Next from paused is not a start.
    node.player.facts.playing = false;
    node.device.host_paused();
    node.device.host_report(NOW);
    node.player.next_starts = true;
    let (id, _) = work(&node.ask(&phone(), 2, Command::Next, 3));
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Done));
    assert!(node.player.facts.playing);
    assert_eq!(node.act(), Some(new), "no activation for Next");
}

/// Brings `follower` a fresh Full of `host`; what the follower then does.
fn look(follower: &mut Node, host: &mut Node, number: u8) -> Vec<LiveEffect> {
    look_at(follower, host, number, NOW)
}

fn look_at(follower: &mut Node, host: &mut Node, number: u8, at: u64) -> Vec<LiveEffect> {
    let host_peer = LivePeer { line: LINE, place: host.own.place, device: host.own.device };
    let asked = follower.turn(at, |device, turn| device.ask(host_peer, LiveAsk::Look(Want::Full), nonce(number), turn)).unwrap();
    let mut reply = host.receive_at(&follower.own, asked, at);
    follower.receive_at(&host.own, reply.remove(0), at)
}

#[test]
fn pc_transport_checks_the_shown_song_with_a_new_full_and_sends_only_once() {
    for (press, expected, same_song) in [
        (Press::Next, Command::Next, true),
        (Press::Next, Command::Next, false),
        (Press::Play(false), Command::Pause, true),
        (Press::Play(true), Command::Play, true),
    ] {
        let mut host = Node::new(&second_pc(), vec![pc()], Mode::OneHost);
        let mut follower = Node::new(&pc(), vec![second_pc()], Mode::OneHost);
        let act = host.host_here();
        follower.word(Some((host.me(), act)), 0);
        look(&mut follower, &mut host, 165);
        let shown = follower.device.view(NOW, &|_, _| true).unwrap();

        // Local Pause and Play have moved the generation, but have not replaced the queue.
        host.device.rule.moved();
        host.device.rule.moved();
        if !same_song {
            // Same queue and even the same title as the one still shown on the follower.
            host.player.current_id = "other-track";
        }
        let next = NOW + 500;
        let mut effects = follower.turn(next, |device, turn| {
            let mut effects = device.press_on_host_player(Some(&shown), None, press, nonce(166), turn);
            assert!(sends(&effects).is_empty());
            for (peer, want) in device.looks_due(turn.now_ms) {
                effects.extend(device.ask(peer, LiveAsk::Look(want), nonce(167), turn));
            }
            effects
        });
        let LiveEffect::Send { peer: fresh_look, .. } = take_send(&mut effects) else { unreachable!() };
        assert!(matches!(LiveAsk::read(&fresh_look.payload), Some((LiveAsk::Look(Want::Full), 3))));
        let mut response = host.turn(next + 1, |device, turn|
            device.receive(MarkedPeer::at_ingress(LINE, fresh_look.forward(&pc())), turn));
        let LiveEffect::Send { peer: full, .. } = take_send(&mut response) else { unreachable!() };
        let mut result = follower.turn(next + 2, |device, turn|
            device.receive(MarkedPeer::at_ingress(LINE, full.clone().forward(&second_pc())), turn));
        if same_song {
            let LiveEffect::Send { peer: command, .. } = take_send(&mut result) else { unreachable!() };
            assert!(matches!(LiveAsk::read(&command.payload),
                Some((LiveAsk::Do { command, against }, 3)) if command == expected && against == shown.against));
            let request = MarkedPeer::at_ingress(LINE, command.clone().forward(&pc()));
            let (id, _) = work(&host.turn(next + 3, |device, turn| device.receive(request, turn)));
            let settled = host.turn(next + 4, |device, turn| device.finish(id, &LibraryHere, &[], turn));
            assert!(matches!(answer(&settled), Some(LiveAnswer::Done | LiveAnswer::AlreadySo)));
            let repeated = host.turn(next + 5, |device, turn|
                device.receive(MarkedPeer::at_ingress(LINE, command.forward(&pc())), turn));
            assert_eq!(answer(&repeated), answer(&settled));
            assert_eq!(host.player.applies.len(), 1);
        } else {
            assert!(sends(&result).is_empty());
            assert!(result.iter().any(|effect| matches!(effect, LiveEffect::Say(words)
                if words == &words::press_song_changed("Desk"))), "{result:?}");
        }
        let duplicate = follower.turn(next + 4, |device, turn|
            device.receive(MarkedPeer::at_ingress(LINE, full.forward(&second_pc())), turn));
        assert!(sends(&duplicate).is_empty());
    }
}

#[test]
fn pc_one_host_phone_play_refusal_keeps_the_offer_and_names_the_action() {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = host.host_here();
    host.device.host_paused();
    host.player.facts.playing = false;
    host.player.facts.sounding_queue = None;
    follower.word(Some((host.me(), act)), 0);
    look(&mut follower, &mut host, 168);
    // The phone could start when its Full was sent. Its state changed before final apply.
    let mut play = follower.turn(NOW + 1, |device, turn| device.press(None, Press::Play(true), nonce(169), turn));
    let (id, _) = work(&host.receive(&pc(), take_send(&mut play)));
    host.player.can_start = false;
    let mut refused = host.finish(id);
    assert_eq!(answer(&refused), Some(LiveAnswer::Refused(Why::Cannot)));
    let result = follower.receive(&phone(), take_send(&mut refused));
    let expected = words::phone_play_refused("Pocket");
    let said = result.iter().find_map(|effect| match effect {
        LiveEffect::PressNotice(said) => Some(said),
        _ => None,
    }).expect("correlated refusal");
    assert_eq!(said.words, expected);
    assert_eq!(said.reason, Some(crate::link::notice::Reason::device(Why::Cannot)));
    assert!(said.in_host_view);
    let shown = follower.device.host_view(NOW + 2, &|_, _| true).unwrap();
    assert_eq!(shown.trouble, expected);
    assert_eq!(shown.offer, "Play on this computer");
    assert!(host.player.applies.is_empty());
}

#[test]
fn a_followed_brief_paints_before_full_without_becoming_command_evidence() {
    let mut a = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let act = a.host_here();
    b.word(Some((a.me(), act)), 0);
    let peer = b.device.selected_peer().unwrap();
    let full = a.turn(NOW, |device, turn| device.state(Want::Full, turn));
    let playing = a.turn(NOW, |device, turn| device.state(Want::Brief, turn));
    assert!(playing.playing);
    let mut paused = playing;
    paused.playing = false;

    let first = NOW + 10;
    b.turn(first, |device, turn| {
        device.notice_state(peer, &paused, first);
        let display = device.host_summary(first, turn.authorized).unwrap();
        assert_eq!((display.title.as_str(), display.artist.as_str(), display.playing), ("North Arcade", "Pine Atlas", false));
        assert!(device.fresh_selected(first, turn.authorized).is_none());
    });

    // An old Full of the same version can finish the read without repainting the notice.
    b.turn(first + 10, |device, turn| {
        assert!(device.hear_state(peer, full.clone(), NOW, turn.now_ms, None));
        assert!(device.host_summary(turn.now_ms, turn.authorized).is_none());
        assert!(!device.host_view(turn.now_ms, turn.authorized).unwrap().host_player.unwrap().player.playing);
        assert!(device.view(turn.now_ms, turn.authorized).unwrap().player.playing);
    });
    b.turn(first + 20, |device, turn| {
        let full = LiveState { playing: false, ..full };
        assert!(device.hear_state(peer, full, first + 11, turn.now_ms, None));
        assert!(device.host_summary(turn.now_ms, turn.authorized).is_none());
        assert!(!device.view(turn.now_ms, turn.authorized).unwrap().player.playing);
    });

    b.word_at(None, 0, false, first + 30);
    assert!(b.device.host_summary(first + 30, &|_, _| true).is_none());
}

/// Review MUST 5, the reviewer's trace: B follows quiet host A and sends Volume. A carries
/// out C's Add first. B taps a song while Volume is outstanding; it waits. A refuses the
/// stale Volume (`changed`). The song is not thrown away: it is sent on fresh state and A
/// plays it.
#[test]
fn a_queued_start_survives_an_earlier_unrelated_refusal() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    let a_act = a.host_here();
    a.player.facts.playing = false;
    a.player.facts.sounding_queue = None;
    a.device.host_paused();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 100);
    let mut volume = b.turn(NOW, |device, turn| device.press(None, Press::Volume(0.2), nonce(101), turn));
    let volume = take_send(&mut volume);
    // C's Add is carried out first: A's generation moves on.
    let (id, _) = work(&a.ask(&tablet(), 1, Command::Add { ids: vec!["bay".into()], next: false }, 3));
    a.finish(id);
    // B taps a song: it waits behind the Volume.
    let tapped = b.turn(NOW, |device, turn| device.play(&["hill".into(), "bay".into()], 0, "Evening", nonce(102), turn)).unwrap();
    assert!(sends(&tapped).is_empty(), "waiting behind the outstanding Volume");
    let mut refused = a.receive(&phone(), volume);
    assert_eq!(answer(&refused), Some(LiveAnswer::Refused(Why::Changed)));
    let mut after = b.receive(&pc(), take_send(&mut refused));
    // The song is kept: a look for fresh state goes first, then the song.
    let mut sent_song = None;
    for round in 0..3 {
        if let Some(at) = after.iter().position(|effect| matches!(effect, LiveEffect::Send { peer, .. } if String::from_utf8_lossy(peer.payload.bytes()).contains("play_this"))) {
            sent_song = Some(after.remove(at));
            break;
        }
        after = look(&mut b, &mut a, 110 + round);
    }
    let song = sent_song.expect("the tapped song is sent");
    let (id, _) = work(&a.receive(&phone(), song));
    assert_eq!(answer(&a.finish(id)), Some(LiveAnswer::Done));
    assert!(a.player.facts.playing, "A plays it");
    assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().trouble, "", "nothing to say");
}

/// MUST 5, the other half: a start that cannot be sent is resolved under its own press with
/// the words and the offer, which carries what was tapped.
#[test]
fn a_start_that_cannot_be_sent_gets_the_words_and_the_offer_of_what_was_tapped() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 100);
    let mut volume = b.turn(NOW, |device, turn| device.press(None, Press::Volume(0.2), nonce(101), turn));
    take_send(&mut volume);
    b.turn(NOW, |device, turn| device.play(&["hill".into(), "bay".into()], 1, "Evening", nonce(102), turn)).unwrap();
    // A's place goes from the roster before anything is answered.
    b.device.places(LINE, PlaceList::new(vec![phone()]).unwrap(), NOW);
    let view = b.device.host_view(NOW, &|_, _| true).unwrap();
    assert_eq!((view.trouble.as_str(), view.offer.as_str()), ("Den didn't get that.", "Play on this phone"));
    let offer = view.offer_play.expect("what was tapped");
    assert_eq!((offer.songs, offer.index), (vec!["hill".to_string(), "bay".to_string()], 1));
}

/// Part 3: the notice belongs to its press. A late answer to an older press does not replace
/// it; the offer follows the newest word's lease.
#[test]
fn the_notice_is_keyed_to_its_press_and_the_offer_follows_the_lease() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 100);
    let mut next = b.turn(NOW, |device, turn| device.press(None, Press::Next, nonce(101), turn));
    let next = take_send(&mut next);
    // A newer press, a Play, which A refuses (A is no longer the host).
    let (id, _) = work(&a.receive(&phone(), next));
    let mut answered = a.finish(id);
    let next_answer = take_send(&mut answered);
    a.word(Some((tablet().device, Act::new(99).unwrap())), a.seq);
    let mut play = b.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(102), turn));
    // The Next's answer arrives late, then the Play goes and is refused. Once it is out, the
    // device has a wake-up for its five seconds.
    play.extend(b.receive(&pc(), next_answer));
    let at = play.iter().position(|effect| matches!(effect, LiveEffect::Send { .. })).expect("the Play is sent");
    assert!(b.device.next_deadline_ms().is_some_and(|at| at <= NOW + crate::link::host::NO_ANSWER_MS));
    let mut refused = a.receive(&phone(), play.remove(at));
    assert_eq!(answer(&refused), Some(LiveAnswer::Refused(Why::NotHost)));
    b.receive(&pc(), take_send(&mut refused));
    assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().trouble, "Den couldn't do that.");
    // The host holds a car lease: no offer; the lease lapses: the offer is back.
    b.device.host_heard(Heard::Word { line: LINE, word: line::Word { n: 50, device: Some(pc().device), act: Some(a_act), away: false, car: true, seen: 0 } }, NOW);
    assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().offer, "");
    b.device.host_heard(Heard::Word { line: LINE, word: line::Word { n: 51, device: Some(pc().device), act: Some(a_act), away: false, car: false, seen: 0 } }, NOW);
    assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().offer, "Play on this phone");
}

/// Review MUST 6, the reviewer's trace: B presses "This phone" at t=0 and waits for the
/// host's Full; A starts different music at t=4; B gets the Full and asks for the queue at
/// t=5. B's activation is timed from its press at t=0, not from t=5.
#[test]
fn a_take_is_timed_from_its_press_through_the_wait_for_a_full() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    let waiting = b.turn(NOW, |device, turn| device.play_here(nonce(120), turn));
    assert!(sends(&waiting).is_empty(), "waits for the host's Full");
    // A starts different music at t=4 (its own press); B's look reaches it at t=5.
    let later = NOW + 5_000;
    let host_peer = LivePeer { line: LINE, place: pc().place, device: pc().device };
    let asked = b.turn(later, |device, turn| device.ask(host_peer, LiveAsk::Look(Want::Full), nonce(121), turn)).unwrap();
    let LiveEffect::Send { peer: asked, .. } = asked else { unreachable!() };
    let reply = a.turn(later, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, asked.forward(&phone())), turn));
    let LiveEffect::Send { peer: full, .. } = reply.into_iter().next().unwrap() else { unreachable!() };
    let effects = b.turn(later, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, full.forward(&pc())), turn));
    let queue_look = effects.into_iter().find(|effect| matches!(effect, LiveEffect::Send { .. })).expect("the queue is asked for");
    let LiveEffect::Send { peer: queue_look, .. } = queue_look else { unreachable!() };
    let reply = a.turn(later, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, queue_look.forward(&phone())), turn));
    let LiveEffect::Send { peer: queue, .. } = reply.into_iter().next().unwrap() else { unreachable!() };
    let loaded = b.turn(later, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, queue.forward(&pc())), turn));
    let id = loaded.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).expect("loaded");
    b.turn(later, |device, turn| device.finish_pull(id, &LibraryHere, turn));
    b.player.sound();
    b.device.host_sounding(true);
    let state = b.device.host_report(later).unwrap();
    assert!(state.deliberate && state.sounding);
    assert_eq!(state.started_at_ms, Some(NOW), "timed from the press");
}

#[test]
fn a_pc_take_that_waits_has_one_deadline_through_queue_delivery_and_loading() {
    let deadline = NOW + crate::link::host::HELD_MS;
    for phase in ["waiting", "sent", "loading"] {
        let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
        let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
        let act = host.host_here();
        pc_node.word(Some((host.me(), act)), 0);
        let take = nonce(170);
        let queued = pc_node.turn(NOW, |device, turn| device.play_here_with_bounded_wait(take, turn));
        assert!(queued.is_empty());
        assert!(pc_node.device.play_here_pending());
        assert_eq!(pc_node.device.bounded_take_deadline(), Some(deadline));
        if phase == "waiting" {
            pc_node.turn(deadline - 1, |device, turn| device.poll(None, turn));
            assert!(pc_node.device.take_press_outcomes().is_empty());
            pc_node.turn(deadline, |device, turn| device.poll(None, turn));
            assert!(matches!(&pc_node.device.take_press_outcomes()[..],
                [LiveEffect::PressRefused { nonce, reason: PressRefusalReason::Expired, .. }]
                    if *nonce == take));
        } else {
            let at = deadline - 1;
            let peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
            let LiveEffect::Send { peer: look, .. } = pc_node.turn(at, |device, turn|
                device.ask(peer, LiveAsk::Look(Want::Full), nonce(171), turn)).unwrap() else { unreachable!() };
            let mut full = host.turn(at, |device, turn|
                device.receive(MarkedPeer::at_ingress(LINE, look.forward(&pc())), turn));
            let LiveEffect::Send { peer: full, .. } = take_send(&mut full) else { unreachable!() };
            let mut effects = pc_node.turn(at, |device, turn|
                device.receive(MarkedPeer::at_ingress(LINE, full.forward(&phone())), turn));
            let LiveEffect::Send { peer: ask, .. } = take_send(&mut effects) else { unreachable!() };
            let mut answer = host.turn(at, |device, turn|
                device.receive(MarkedPeer::at_ingress(LINE, ask.forward(&pc())), turn));
            let LiveEffect::Send { peer: answer, .. } = take_send(&mut answer) else { unreachable!() };
            assert!(!pc_node.device.play_here_pending());
            assert_eq!(pc_node.device.bounded_take_deadline(), Some(deadline));
            let answer = MarkedPeer::at_ingress(LINE, answer.forward(&phone()));
            if phase == "sent" {
                let expired = pc_node.turn(deadline, |device, turn| device.receive(answer, turn));
                assert!(expired.iter().any(|effect| matches!(effect, LiveEffect::Unknown(id) if id.nonce == take)));
                assert!(!expired.iter().any(|effect| matches!(effect, LiveEffect::LoadPull { .. })));
            } else {
                let loading = pc_node.turn(at, |device, turn| device.receive(answer, turn));
                let id = loading.iter().find_map(|effect| match effect {
                    LiveEffect::LoadPull { id, .. } => Some(*id),
                    _ => None,
                }).expect("queue is loading");
                assert_eq!(pc_node.device.bounded_take_deadline(), Some(deadline));
                let expired = pc_node.turn(deadline, |device, turn| device.finish_pull(id, &LibraryHere, turn));
                assert!(expired.iter().any(|effect| matches!(effect, LiveEffect::Say(_))));
            }
        }
        assert_eq!(pc_node.device.bounded_take_deadline(), None, "{phase}");
        assert!(!pc_node.device.take_under_way(), "{phase}");
        assert!(pc_node.player.applies.is_empty(), "{phase}");
        assert!(!pc_node.turn(deadline + 1, |device, turn| device.poll(None, turn))
            .iter().any(|effect| matches!(effect, LiveEffect::Say(_))), "{phase}");
    }
}

/// Review MUST 7, the reviewer's trace: A sounds and an app calls the public `give`. B loads
/// the queue and answers `done` before it sounds; A still has its own host word. Nothing
/// marks or pauses A; if B never sounds, A plays on.
#[test]
fn the_legacy_give_cannot_pause_the_host() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut a, &mut b, 130);
    let b_peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    let give = a.turn(NOW, |device, turn| device.give(b_peer, nonce(131), turn)).expect("an adopt is sent");
    let LiveEffect::Send { peer: asked, .. } = &give else { unreachable!() };
    assert!(String::from_utf8_lossy(asked.payload.bytes()).contains(r#""adopt""#));
    let (id, _) = work(&b.receive(&pc(), give));
    let mut done = b.finish(id);
    assert_eq!(answer(&done), Some(LiveAnswer::Done));
    let after = a.receive(&phone(), take_send(&mut done));
    assert!(after.iter().all(|effect| !matches!(effect, LiveEffect::WriteMark(_) | LiveEffect::PauseMarked(_))), "{after:?}");
    assert!(a.player.facts.playing && a.player.applies.is_empty(), "A plays on");
    assert_eq!(a.host_turn(), None, "its own word still names it");
}

/// Part 3: `start` and `adopt` are fenced as their own cases, at admission and at the final
/// apply, ahead of "this device is the host".
#[test]
fn start_and_adopt_are_their_own_cases_at_admission_and_at_apply() {
    let mut node = host_node();
    let act = node.host_here();
    // The word names this device: a `start` is refused, and so is an `adopt` from another.
    assert_eq!(answer(&node.ask(&phone(), 1, Command::Start, 3)), Some(LiveAnswer::Refused(Why::NotHost)));
    let adopt = Adopt::fitted(&["hill".into()], 0, 0, 0.0, "").unwrap().0;
    assert_eq!(answer(&node.ask(&phone(), 2, Command::Adopt(adopt.clone()), 3)), Some(LiveAnswer::Refused(Why::NotHost)));
    // Admitted with nobody the host; this device becomes the host before the apply: refused.
    node.word(None, node.seq);
    let (id, _) = work(&node.ask(&phone(), 3, Command::Start, 3));
    node.word(Some((node.me(), act)), node.seq);
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Refused(Why::NotHost)));
    // Admitted from the host named; the sender loses the seat to this device before the apply.
    node.word(Some((phone().device, Act::new(5).unwrap())), node.seq);
    let (id, _) = work(&node.ask(&phone(), 4, Command::Adopt(adopt), 3));
    node.word(Some((node.me(), act)), node.seq);
    assert_eq!(answer(&node.finish(id)), Some(LiveAnswer::Refused(Why::NotHost)));
}

/// Part 3: a `start` at an empty player has its own answer, and the device that sent it says
/// "Nothing to play on …".
#[test]
fn a_start_at_an_empty_player_says_there_is_nothing_to_play() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    a.player.empty = true;
    a.word(None, 0);
    b.word(None, 0);
    look(&mut b, &mut a, 140);
    let a_peer = LivePeer { line: LINE, place: pc().place, device: pc().device };
    let mut picked = b.turn(NOW, |device, turn| device.choose(a_peer, false, nonce(141), turn));
    let (id, _) = work(&a.receive(&phone(), take_send(&mut picked)));
    let mut refused = a.finish(id);
    assert_eq!(answer(&refused), Some(LiveAnswer::Refused(Why::Empty)));
    let said = b.receive(&pc(), take_send(&mut refused));
    assert!(said.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words == "Nothing to play on Den.")), "{said:?}");
}

/// Part 3: while the view is held after this device's own line closed, the host's name and
/// its last player view are kept; while the server does not judge, no rows are offered.
#[test]
fn a_held_view_keeps_the_host_s_name_and_view_and_an_unjudging_server_offers_no_rows() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 150);
    assert!(b.device.view(NOW, &|_, _| true).is_some());
    b.device.close(LINE, NOW);
    let view = b.device.host_view(NOW, &|_, _| true).unwrap();
    assert!(view.dim && view.host_name.as_deref() == Some("Den") && view.line == "Playing on Den", "{view:?}");
    assert!(b.device.view(NOW, &|_, _| true).is_some(), "the last player view is kept");
    let next = LineId { line_generation: LINE.line_generation + 1, ..LINE };
    b.device.ready(next, ready(&phone(), vec![pc()]), NOW + 1_000);
    b.device.host_heard(Heard::NotJudging(next), NOW + 6_000);
    let view = b.device.host_view(NOW + 6_000, &|_, _| true).unwrap();
    assert!(view.playing_on.is_none() && view.play_on.is_empty() && view.not_here.is_empty());
}

/// The harness's S8: a take from a host that means to play but is buffering is a move of
/// playing music, not a paused one.
#[test]
fn a_take_from_a_buffering_host_is_a_take_of_playing_music() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    a.player.facts.sounding_queue = None;
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 160);
    let mut asked = b.turn(NOW, |device, turn| device.play_here(nonce(161), turn));
    let mut reply = a.receive(&phone(), take_send(&mut asked));
    let loaded = b.receive(&pc(), take_send(&mut reply));
    let id = loaded.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).expect("loaded");
    b.turn(NOW, |device, turn| device.finish_pull(id, &LibraryHere, turn));
    assert!(matches!(b.player.applies.last(), Some((Command::Adopt(_), _))), "{:?}", b.player.applies.last());
}

/// The lead's ask 1: the app says whether its player stopped; only then is the stop committed.
#[test]
fn the_stop_waits_for_the_app_s_word_that_the_player_stopped() {
    let mut node = host_node();
    let act = node.host_here();
    node.word(Some((tablet().device, Act::new(99).unwrap())), node.seq);
    let claims = node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    assert_eq!(node.device.host_stop_due(&latest).map(|stop| stop.act), Some(act));
    assert!(node.device.host_stopped(act, false, &latest).is_none(), "not stopped: nothing committed");
    assert!(!node.device.host_retired(act));
    assert!(node.device.host_stopped(Act::new(12345).unwrap(), true, &latest).is_none(), "not the activation due");
    // C31: declined, the claim resumes and is owed: no stop is due until a word has seen it.
    assert!(node.device.host_stopped(act, true, &latest).is_none(), "the resumed claim is owed");
    let seq = node.report().expect("the resumed claim");
    node.word(Some((tablet().device, Act::new(99).unwrap())), seq);
    let claims = node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    assert_eq!(node.device.host_stopped(act, true, &latest).map(|(stop, _)| stop.act), Some(act));
    assert!(node.device.host_retired(act));
}

/// The lead's ask 3: taking the offer is one call; it hands back what was tapped.
#[test]
fn taking_the_offer_starts_here_with_what_was_tapped() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 170);
    assert!(b.device.host_take_offer(NOW).is_none(), "no offer shown");
    let mut volume = b.turn(NOW, |device, turn| device.press(None, Press::Volume(0.2), nonce(171), turn));
    take_send(&mut volume);
    b.turn(NOW, |device, turn| device.play(&["hill".into(), "bay".into()], 1, "Evening", nonce(172), turn)).unwrap();
    b.device.places(LINE, PlaceList::new(vec![phone()]).unwrap(), NOW);
    let taken = b.device.host_take_offer(NOW + 10).expect("the offer");
    assert_eq!(taken.play.map(|play| (play.songs, play.index)), Some((vec!["hill".to_string(), "bay".to_string()], 1)));
    assert_eq!(b.act(), Some(taken.act));
    assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().trouble, "", "the words go");
    b.device.host_sounding(true);
    let state = b.device.host_report(NOW + 10).unwrap();
    assert!(state.deliberate && state.sounding);
}

/// The lead's ask 4: a move taken here that never sounds gives up at core's deadline.
#[test]
fn a_move_that_never_sounds_gives_up_at_its_deadline() {
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    b.word(Some((pc().device, Act::new(7).unwrap())), 0);
    let adopt = Adopt::fitted(&["hill".into(), "bay".into()], 0, 1, 12.0, "Evening").unwrap().0;
    let (id, _) = work(&b.ask(&pc(), 1, Command::Adopt(adopt), 3));
    assert_eq!(answer(&b.finish(id)), Some(LiveAnswer::Done));
    let act = b.act().expect("a move taken");
    assert!(b.device.next_deadline_ms().is_some_and(|at| at <= NOW + crate::link::moving::START_MS));
    let early = b.turn(NOW + 19_999, |device, turn| device.poll(None, turn));
    assert!(early.is_empty() && b.player.facts.playing);
    let late = b.turn(NOW + 20_000, |device, turn| device.poll(None, turn));
    assert!(late.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words.contains("didn't start in time"))), "{late:?}");
    assert!(!b.player.facts.playing, "the player's intent ended");
    assert_eq!(b.act(), None);
    assert_ne!(b.device.host_report(NOW + 20_000).and_then(|state| state.act), Some(act));
    // Sound in time clears the deadline.
    let adopt = Adopt::fitted(&["hill".into()], 0, 0, 0.0, "").unwrap().0;
    let (id, _) = work(&b.ask(&pc(), 2, Command::Adopt(adopt), 3));
    b.finish(id);
    b.player.sound();
    b.device.host_sounding(true);
    assert!(b.turn(NOW + 40_000, |device, turn| device.poll(None, turn)).is_empty());
    assert!(b.player.facts.playing);
}

/// The lead's ask 5: a row shows a move under way until the word names it, or the move fails.
#[test]
fn a_row_shows_a_move_under_way() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut a, &mut b, 180);
    let b_peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    let moving = |a: &Node| a.device.host_view(NOW, &|_, _| true).unwrap().play_on.iter().any(|row| row.peer == b_peer && row.moving);
    assert!(!moving(&a));
    a.turn(NOW, |device, turn| device.choose(b_peer, false, nonce(181), turn));
    assert!(moving(&a), "a spinner on the row");
    a.word(Some((phone().device, Act::new(42).unwrap())), a.seq);
    assert!(!a.device.host_view(NOW, &|_, _| true).unwrap().play_on.iter().any(|row| row.moving), "arrived");
}

/// WIN-LINK-CORE-2 B: music that plays on the PC is moved to the phone, which refuses it. The PC
/// says that it plays on here. Where nothing plays here (paused as it was moved, or since), the
/// words are a refused press's, as before: "Still playing here" would be untrue.
#[test]
fn a_move_the_phone_refuses_says_the_music_stays_here() {
    const STAYS: &str = "Pocket couldn't play that. Still playing here.";
    for (paused_before, paused_since) in [(false, false), (true, false), (false, true)] {
        let how = format!("paused before: {paused_before}, since: {paused_since}");
        let mut a = host_node();
        let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
        let a_act = a.host_here();
        let pause = |a: &mut Node| {
            a.device.host_paused();
            a.player.facts.playing = false;
            a.player.facts.sounding_queue = None;
        };
        if paused_before {
            pause(&mut a);
        }
        b.word(Some((pc().device, a_act)), 0);
        look(&mut a, &mut b, 180);
        let b_peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
        let mut moved = a.turn(NOW, |device, turn| device.choose(b_peer, false, nonce(181), turn));
        let (id, command) = work(&b.receive(&pc(), take_send(&mut moved)));
        assert!(matches!(command, Command::Adopt(_)), "{how}: {command:?}");
        // Its player takes nothing by the time the songs are found.
        b.player.facts.accepts_control = false;
        let mut refused = b.finish(id);
        assert_eq!(answer(&refused), Some(LiveAnswer::Refused(Why::Cannot)), "{how}");
        if paused_since {
            pause(&mut a);
        }
        let result = a.receive(&phone(), take_send(&mut refused));
        let said = result.iter().find_map(|effect| match effect {
            LiveEffect::PressNotice(said) => Some(said),
            _ => None,
        }).unwrap_or_else(|| panic!("{how}: nothing said: {result:?}"));
        let plays = !paused_before && !paused_since;
        let wanted = if plays { STAYS.to_owned() } else { words::pc_press_refused(Why::Cannot, "Pocket", false) };
        assert_eq!(said.words, wanted, "{how}");
        assert_eq!(said.reason, Some(crate::link::notice::Reason::device(Why::Cannot)), "{how}");
        assert_eq!((a.player.facts.playing, a.player.applies.len()), (plays, 0), "{how}: nothing is done here");
    }
}

/// Another press the phone refuses is no move: its words are as they were, though the PC's own
/// player happens to play.
#[test]
fn a_refused_press_that_moves_nothing_keeps_its_words() {
    let mut a = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let b_act = b.host_here();
    a.word(Some((phone().device, b_act)), 0);
    look(&mut a, &mut b, 182);
    a.player.facts.playing = true;
    let mut pressed = a.turn(NOW + 1, |device, turn| device.press(None, Press::Play(false), nonce(183), turn));
    let (id, _) = work(&b.receive(&pc(), take_send(&mut pressed)));
    b.player.facts.accepts_control = false;
    let mut refused = b.finish(id);
    let result = a.receive(&phone(), take_send(&mut refused));
    assert!(result.iter().any(|effect| matches!(effect, LiveEffect::PressNotice(said)
        if said.words == words::pc_press_refused(Why::Cannot, "Pocket", false))), "{result:?}");
}

/// The lead's ruling on quit and sign-out: one call, safe twice; it sticks until the next socket.
#[test]
fn leaving_is_one_call_safe_twice() {
    let mut node = host_node();
    node.host_here();
    let first = node.device.host_leave().unwrap();
    let second = node.device.host_leave().unwrap();
    assert!(first.leaving && first == second);
    node.device.host_sounding(false);
    assert!(node.device.host_report(NOW).is_some_and(|state| state.leaving), "a later change still says leaving");
    let next = LineId { line_generation: LINE.line_generation + 1, ..LINE };
    node.device.ready(next, ready(&pc(), vec![phone(), tablet()]), NOW);
    node.device.host_sounding(true);
    assert!(node.device.host_report(NOW).is_some_and(|state| !state.leaving), "a new socket");
}

/// Round 3, MUST 1, the reviewer's sequence, through the split calls: P is the sounding host
/// under Z1; the tablet wins and the word reaches P; the app starts its stop; the car connects
/// before it completes; the player stops. The stop commits, and the car's report did not claim
/// Z1, so the judge cannot seat a silent P.
#[test]
fn a_stop_handed_to_the_player_commits_whatever_arrives_meanwhile() {
    let mut node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    let z1 = node.host_here();
    node.word(Some((tablet().device, Act::new(99).unwrap())), node.seq);
    let claims = node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    let stop = node.device.host_stop_due(&latest).expect("due");
    assert_eq!(stop.act, z1);
    assert_eq!(node.device.host_stop_due(&latest).map(|stop| stop.act), Some(z1), "asked again: the same stop");
    // The car connects before the stop completes: its report does not claim Z1.
    node.device.host_car(true, NOW + 10);
    let state = node.device.host_report(NOW + 10).expect("the car is reported");
    assert!(state.car && !state.claims(), "{state:?}");
    // The player stops: committed.
    node.player.facts.playing = false;
    node.player.facts.sounding_queue = None;
    node.device.host_sounding(false);
    node.device.host_paused();
    let (stopped, _) = node.device.host_stopped(z1, true, &latest).expect("committed");
    assert_eq!(stopped.act, z1);
    assert!(node.device.host_retired(z1) && node.act().is_none());
}

/// The same window through `host_turn` with a player that stops a step later: the stop is
/// sent once, not again on the next turn; a claim written meanwhile does not keep Z1 alive;
/// the next turn after the player stopped commits it.
#[test]
fn an_asynchronous_stop_through_host_turn_is_sent_once_and_commits() {
    let mut node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    node.player.async_stop = true;
    let z1 = node.host_here();
    node.word(Some((tablet().device, Act::new(99).unwrap())), node.seq);
    assert_eq!(node.host_turn(), None, "handed over, not finished");
    assert_eq!(node.host_turn(), None);
    assert_eq!(node.player.applies.iter().filter(|(command, _)| *command == Command::Moved).count(), 1, "sent once");
    node.device.host_car(true, NOW + 10);
    assert!(node.device.host_report(NOW + 10).is_some_and(|state| !state.claims()));
    node.player.facts.playing = false;
    node.player.facts.sounding_queue = None;
    assert_eq!(node.host_turn().map(|stop| stop.act), Some(z1));
    assert!(node.device.host_retired(z1));
}

/// A new activation made while a stop is being carried out commits that stop first: the new
/// music is not stopped by it.
#[test]
fn music_started_during_a_stop_is_a_new_activation_after_it() {
    let mut node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    let z1 = node.host_here();
    node.word(Some((tablet().device, Act::new(99).unwrap())), node.seq);
    let claims = node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    node.device.host_stop_due(&latest).expect("due");
    let z2 = node.device.activated(false, false, NOW + 20).unwrap();
    assert!(node.device.host_retired(z1), "the stop committed first");
    assert_eq!(node.act(), Some(z2));
    assert!(node.device.host_stopped(z1, true, &latest).is_none(), "already committed");
    assert_eq!(node.act(), Some(z2), "the new music plays on");
}

/// A declined stop is withdrawn (the claim resumes) and tried again after a short wait, not
/// on every turn.
#[test]
fn a_declined_stop_is_tried_again_after_a_wait() {
    let mut node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    let z1 = node.host_here();
    node.word(Some((tablet().device, Act::new(99).unwrap())), node.seq);
    node.player.refuse_stop = true;
    assert_eq!(node.host_turn(), None);
    assert!(node.device.host_report(NOW).is_some_and(|state| state.claims()), "the claim resumes");
    assert_eq!(node.device.host_deadline(), Some(NOW + super::one_host::STOP_RETRY_MS));
    let applied = node.player.applies.len();
    assert_eq!(node.host_turn(), None, "not before the wait");
    assert_eq!(node.player.applies.len(), applied);
    let claims = node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    let stopped = node.turn(NOW + super::one_host::STOP_RETRY_MS, |device, turn| device.host_turn(turn, &latest)).map(|(stop, _)| stop.act);
    assert_eq!(stopped, Some(z1));
}

/// Round 3, MUST 2, the reviewer's trace: A is the sounding, named host under Z1; a follower's
/// Jump is carried out at A with no gap in sound. The new activation is sounding from the
/// start and claimed, so when the tablet is seated A is stopped by the word.
#[test]
fn a_jump_at_a_host_that_keeps_sounding_is_claimed_and_can_be_stopped() {
    let mut a = host_node();
    let z1 = a.host_here();
    let (id, _) = work(&a.ask(&phone(), 1, Command::Jump { at: 0, id: "bay".into() }, 3));
    assert_eq!(answer(&a.finish(id)), Some(LiveAnswer::Done));
    assert!(a.player.facts.playing, "no gap");
    let z2 = a.act().unwrap();
    assert_ne!(z2, z1);
    let seq = a.report().expect("reported at once");
    assert!(a.claims.iter().any(|(act, at)| *act == z2 && *at == seq), "Z2 is claimed: {:?}", a.claims);
    a.word(Some((tablet().device, Act::new(99).unwrap())), seq);
    assert_eq!(a.host_turn().map(|stop| stop.act), Some(z2), "stopped by the word");
    assert!(!a.player.facts.playing);
}

/// WIN-LINK-CORE-2 A: the app may hold a follower's Jump open while it asks the music server, for
/// 3 s at most, before it finishes it. Core allows that as it stands: meanwhile another command is
/// told "busy", and then the Jump is carried out; or, where the player here has moved on since,
/// it is refused as "changed" and nothing is touched.
#[test]
fn a_jump_the_app_holds_open_is_carried_out_or_dropped_when_the_player_moved_on() {
    for moved_on in [false, true] {
        let mut a = host_node();
        a.host_here();
        let (id, _) = work(&a.ask(&phone(), 1, Command::Jump { at: 0, id: "bay".into() }, 3));
        assert!(a.player.applies.is_empty(), "nothing is done before the app finishes it");
        assert_eq!(answer(&a.ask(&tablet(), 2, Command::Pause, 3)), Some(LiveAnswer::Refused(Why::Busy)));
        if moved_on {
            a.device.counted(crate::ways::Ways::default().touch(Who::Here, crate::ways::What::Playing));
        }
        assert_eq!(answer(&a.turn(NOW + 3_000, |device, turn| device.poll(None, turn))), None, "still open");
        let finished = a.turn(NOW + 3_000, |device, turn| device.finish(id, &LibraryHere, &[], turn));
        let (wanted, applied) = if moved_on { (LiveAnswer::Refused(Why::Changed), 0) } else { (LiveAnswer::Done, 1) };
        assert_eq!(answer(&finished), Some(wanted), "moved on: {moved_on}");
        assert_eq!(a.player.applies.len(), applied, "moved on: {moved_on}");
        assert!(a.player.facts.playing, "moved on: {moved_on}");
    }
}

/// The same for taking the offer on a device that is already sounding: the deliberate start is
/// sounding from the start.
#[test]
fn taking_the_offer_on_a_sounding_device_is_sounding_from_the_start() {
    let mut node = host_node();
    node.host_here();
    let act = node.device.activated(true, false, NOW + 5).unwrap();
    let state = node.device.host_report(NOW + 5).unwrap();
    assert_eq!((state.act, state.sounding), (Some(act), true));
}

/// Loads a take of A's music on B at `load_ms`, B's press at NOW; returns B's node after it.
fn take_loaded_at(load_ms: u64) -> (Node, Vec<LiveEffect>) {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 190);
    let mut asked = b.turn(NOW, |device, turn| device.play_here(nonce(191), turn));
    let mut reply = a.receive(&phone(), take_send(&mut asked));
    let loaded = b.receive(&pc(), take_send(&mut reply));
    let id = loaded.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).expect("loaded");
    let effects = b.turn(load_ms, |device, turn| device.finish_pull(id, &LibraryHere, turn));
    (b, effects)
}

/// LATER 4: a take's twenty seconds to sound run from the load, at both edges; the whole move
/// still has thirty seconds from the press to load.
#[test]
fn a_take_has_twenty_seconds_from_its_load_to_sound() {
    // Loaded at once: given up at twenty seconds, not before.
    let (mut b, _) = take_loaded_at(NOW);
    assert!(b.turn(NOW + 19_999, |device, turn| device.poll(None, turn)).is_empty());
    let late = b.turn(NOW + 20_000, |device, turn| device.poll(None, turn));
    assert!(late.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words.contains("didn't start in time"))), "{late:?}");
    // Loaded 21 s after the press: not given up 100 ms later, but twenty seconds after the load.
    let (mut b, _) = take_loaded_at(NOW + 21_000);
    assert!(b.act().is_some());
    assert!(b.turn(NOW + 21_100, |device, turn| device.poll(None, turn)).is_empty());
    assert!(b.player.facts.playing && b.act().is_some());
    assert!(b.turn(NOW + 41_000, |device, turn| device.poll(None, turn)).iter().any(|effect| matches!(effect, LiveEffect::Say(_))));
    // Loaded 30 s after the press: the whole move has run out, and nothing is loaded.
    let (b, effects) = take_loaded_at(NOW + 30_000);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words.contains("nothing was moved"))), "{effects:?}");
    assert_eq!(b.act(), None);
}

/// LATER 5: a give-up the player declines, or is still finishing, is not left past due: it is
/// looked at again after a short wait, and the stop is handed to the player once.
#[test]
fn a_declined_or_unfinished_give_up_is_scheduled_not_left_past_due() {
    let (mut b, _) = take_loaded_at(NOW);
    b.player.async_stop = true;
    b.turn(NOW + 20_000, |device, turn| device.poll(None, turn));
    assert!(b.player.facts.playing, "still finishing");
    assert_eq!(b.device.next_deadline_ms(), Some(NOW + 20_000 + super::one_host::STOP_RETRY_MS), "not the past deadline");
    b.turn(NOW + 21_000, |device, turn| device.poll(None, turn));
    assert_eq!(b.player.applies.iter().filter(|(command, _)| *command == Command::Moved).count(), 1, "handed once");
    b.player.facts.playing = false;
    let done = b.turn(NOW + 22_000, |device, turn| device.poll(None, turn));
    assert!(done.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words.contains("didn't start in time"))));
    assert_eq!(b.act(), None);
}

/// LATER 6: "isn't answering" counts five seconds from the press, also for a start still
/// waiting unsent behind a host that said it was busy.
#[test]
fn isn_t_answering_counts_from_the_press() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 200);
    // A Volume is out; a Play waits behind it.
    let mut volume = b.turn(NOW, |device, turn| device.press(None, Press::Volume(0.2), nonce(201), turn));
    take_send(&mut volume);
    let waiting = b.turn(NOW + 100, |device, turn| device.press(None, Press::Play(true), nonce(202), turn));
    assert!(sends(&waiting).is_empty(), "waits");
    assert!(b.device.next_deadline_ms().is_some_and(|at| at <= NOW + 100 + crate::link::host::NO_ANSWER_MS));
    b.turn(NOW + 5_099, |device, turn| device.poll(None, turn));
    assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().trouble, "");
    b.turn(NOW + 5_100, |device, turn| device.poll(None, turn));
    assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().trouble, "Den isn't answering.");
}

/// LATER 7: a start queued for the old host is not answered with words and an offer on a
/// device that has just begun to take the music (the take dominates; the offer would
/// duplicate it).
#[test]
fn a_queued_start_behind_a_take_gets_no_offer() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    // No state of A's yet: the take waits for the Full, and a tapped song waits behind it.
    assert!(sends(&b.turn(NOW, |device, turn| device.play_here(nonce(212), turn))).is_empty());
    assert!(b.device.take_under_way());
    b.turn(NOW, |device, turn| device.play(&["hill".into()], 0, "", nonce(213), turn)).unwrap();
    // The Full comes: the take asks for the queue, and the song behind it is dropped.
    let effects = look(&mut b, &mut a, 214);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Send { peer, .. } if String::from_utf8_lossy(peer.payload.bytes()).contains("queue"))), "{effects:?}");
    assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().trouble, "", "no words and no offer");
}

/// W20's walk 1: a press sent to a host whose place goes from the roster before the server's
/// "not there" is resolved as not delivered ("… didn't get that", with the offer); the late
/// reply changes nothing.
#[test]
fn a_press_to_a_place_that_has_gone_did_not_get_there() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 220);
    let mut pressed = b.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(221), turn));
    let LiveEffect::Send { peer: sent, .. } = take_send(&mut pressed) else { unreachable!() };
    b.device.places(LINE, PlaceList::new(vec![phone()]).unwrap(), NOW + 10);
    let view = b.device.host_view(NOW + 10, &|_, _| true).unwrap();
    assert_eq!((view.trouble.as_str(), view.offer.as_str()), ("Den didn't get that.", "Play on this phone"));
    assert!(b.device.delivery(LINE, line::Reply { to: pc().place, nonce: sent.nonce, delivery: line::Delivery::NotThere }).is_empty());
    assert_eq!(b.device.host_view(NOW + 20, &|_, _| true).unwrap().trouble, "Den didn't get that.");
}

/// W20's walk 2: while the view is held, the host's name and its last player view are kept,
/// whether the host's place leaves the roster or this device's own line closes.
#[test]
fn a_held_view_keeps_the_host_s_player() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 230);
    // The host's place leaves the roster; the word says it is away.
    b.device.places(LINE, PlaceList::new(vec![phone()]).unwrap(), NOW + 10);
    b.word_away(Some((pc().device, a_act)), 0, true);
    let view = b.device.host_view(NOW + 10, &|_, _| true).unwrap();
    assert!(view.dim && view.host_name.as_deref() == Some("Den"));
    let player = view.host_player.expect("the host's last player");
    assert_eq!(player.player.full.now.as_ref().map(|entry| entry.id.as_str()), Some("hill"));
}

/// W20's walk 3: trouble words and their offer go after fifteen seconds, when a later press
/// succeeds, and when the shown host changes.
#[test]
fn trouble_words_do_not_linger() {
    let setup = || {
        let mut a = host_node();
        let mut b = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
        let a_act = a.host_here();
        b.word(Some((pc().device, a_act)), 0);
        look(&mut b, &mut a, 240);
        let mut pressed = b.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(241), turn));
        let LiveEffect::Send { peer: sent, .. } = take_send(&mut pressed) else { unreachable!() };
        b.device.delivery(LINE, line::Reply { to: pc().place, nonce: sent.nonce, delivery: line::Delivery::NotThere });
        assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().trouble, "Den didn't get that.");
        (a, b, a_act)
    };
    let words = |b: &Node, at: u64| b.device.host_view(at, &|_, _| true).unwrap().trouble;
    // Fifteen seconds.
    let (_, mut b, _) = setup();
    b.turn(NOW + 1, |device, turn| device.poll(None, turn));
    assert!(b.device.next_deadline_ms().is_some_and(|at| at <= NOW + 1 + super::one_host::TROUBLE_MS));
    b.turn(NOW + 1 + super::one_host::TROUBLE_MS - 1, |device, turn| device.poll(None, turn));
    assert_eq!(words(&b, NOW), "Den didn't get that.");
    b.turn(NOW + 1 + super::one_host::TROUBLE_MS, |device, turn| device.poll(None, turn));
    assert_eq!(words(&b, NOW), "", "and the offer with them");
    assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().offer, "");
    // A later press that succeeds.
    let (mut a, mut b, _) = setup();
    look(&mut b, &mut a, 242);
    let mut next = b.turn(NOW + 100, |device, turn| device.press(None, Press::Next, nonce(243), turn));
    let (id, _) = work(&a.receive(&phone(), take_send(&mut next)));
    let mut done = a.finish(id);
    b.receive(&pc(), take_send(&mut done));
    assert_eq!(words(&b, NOW), "");
    // The shown host changes.
    let (_, mut b, _) = setup();
    b.word(Some((tablet().device, Act::new(77).unwrap())), 0);
    assert_eq!(words(&b, NOW), "");
}

/// P23's walk: "may be started from elsewhere" is its own fact. A paused phone in the
/// background that cannot be started says so; a follower's Play gets "can't be started from
/// here" at once and nothing is sent; its other commands (Next) still go and are carried out.
#[test]
fn can_start_is_its_own_fact() {
    let mut phone_host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut pc_follower = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = phone_host.host_here();
    phone_host.player.facts.playing = false;
    phone_host.player.facts.sounding_queue = None;
    phone_host.device.host_paused();
    phone_host.player.can_start = false;
    let state = phone_host.turn(NOW, |device, turn| device.state(Want::Brief, turn));
    assert_eq!((state.can_start, phone_host.player.facts.accepts_control), (Some(false), true));
    pc_follower.word(Some((phone().device, act)), 0);
    look(&mut pc_follower, &mut phone_host, 250);
    let play = pc_follower.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(251), turn));
    assert!(sends(&play).is_empty(), "no Play that cannot work is sent");
    let view = pc_follower.device.host_view(NOW, &|_, _| true).unwrap();
    assert_eq!((view.trouble.as_str(), view.offer.as_str()), ("Couldn't start playback on Pocket. Open Nexus Music there and try again.", "Play on this computer"));
    let mut next = pc_follower.turn(NOW, |device, turn| device.press(None, Press::Next, nonce(252), turn));
    let (id, _) = work(&phone_host.receive(&pc(), take_send(&mut next)));
    assert_eq!(answer(&phone_host.finish(id)), Some(LiveAnswer::Done), "other commands go");
    // A Play that reaches it anyway is refused at the host.
    let (id, _) = work(&phone_host.ask(&pc(), 9, Command::Play, 3));
    assert_eq!(answer(&phone_host.finish(id)), Some(LiveAnswer::Refused(Why::Cannot)));
}

/// P23's finding on the older head: a follower's Play while the host has never answered its
/// look resolves to words and the offer, not to nothing.
#[test]
fn a_play_to_a_host_that_never_answered_its_look_gets_words_and_the_offer() {
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    b.word(Some((pc().device, Act::new(7).unwrap())), 0);
    let pressed = b.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(254), turn));
    assert!(sends(&pressed).iter().all(|sent| String::from_utf8_lossy(sent.payload.bytes()).contains("look")), "waits for state");
    b.turn(NOW + crate::link::host::NO_ANSWER_MS, |device, turn| device.poll(None, turn));
    let view = b.device.host_view(NOW, &|_, _| true).unwrap();
    assert_eq!((view.trouble.as_str(), view.offer.as_str()), ("Den isn't answering.", "Play on this phone"));
}

/// C36 (item 3): "isn't answering" ends after its fifteen seconds like the other trouble
/// words, though its press is still out (a tapped song waits thirty): it is not said again for
/// the same press. A later answer still replaces it.
#[test]
fn isn_t_answering_is_said_once_for_its_press() {
    let words = |b: &Node| b.device.host_view(NOW, &|_, _| true).unwrap().trouble;
    // A Play waiting behind a look that was never answered (it waits up to MOVE_MS).
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    b.word(Some((pc().device, Act::new(7).unwrap())), 0);
    b.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(233), turn));
    let said = NOW + crate::link::host::NO_ANSWER_MS;
    b.turn(said, |device, turn| device.poll(None, turn));
    assert_eq!(words(&b), "Den isn't answering.");
    b.turn(said + 1, |device, turn| device.poll(None, turn));
    let gone = said + 1 + super::one_host::TROUBLE_MS;
    assert!(gone < NOW + crate::link::moving::MOVE_MS, "the press is still out when the words end");
    b.turn(gone, |device, turn| device.poll(None, turn));
    assert_eq!(words(&b), "", "ended, and not said again for the same press");
    b.turn(gone + 1, |device, turn| device.poll(None, turn));
    assert_eq!(words(&b), "");
    assert_eq!(b.device.host_view(NOW, &|_, _| true).unwrap().offer, "", "the offer with them");
    // A sent Play that is never answered (it waits WAIT_MS): the same.
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 234);
    let mut pressed = b.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(235), turn));
    take_send(&mut pressed);
    b.turn(said, |device, turn| device.poll(None, turn));
    assert_eq!(words(&b), "Den isn't answering.");
    b.turn(said + 1, |device, turn| device.poll(None, turn));
    for at in [gone, gone + 1, gone + 1_000] {
        b.turn(at, |device, turn| device.poll(None, turn));
        assert_eq!(words(&b), "", "at {at}");
    }
}

/// C36 review MUST 2: with two starts out (Play pressed again because nothing happened),
/// "isn't answering" is said once, for the newest, and ends after its fifteen seconds; it is not
/// said again while either press is still out. Step for step as the review gave it.
#[test]
fn isn_t_answering_with_two_presses_out_is_said_once() {
    let words = |b: &Node| b.device.host_view(NOW, &|_, _| true).unwrap().trouble;
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut b, &mut a, 236);
    // t=0: P1 is sent. t=3 s: P2 waits behind it and is the newest.
    let mut first = b.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(237), turn));
    take_send(&mut first);
    let second = b.turn(NOW + 3_000, |device, turn| device.press(None, Press::Play(true), nonce(238), turn));
    assert!(sends(&second).is_empty(), "P2 waits behind P1");
    let mut shown_from = None;
    let mut at = NOW + 3_000;
    while at <= NOW + 40_000 {
        b.turn(at, |device, turn| device.poll(None, turn));
        let now = words(&b);
        match shown_from {
            None if !now.is_empty() => {
                assert_eq!(now, "Den isn't answering.");
                assert!(at >= NOW + 8_000, "said for P2, the newest, at {at}");
                shown_from = Some(at);
            }
            Some(from) if at >= from + 250 + super::one_host::TROUBLE_MS => assert_eq!(now, "", "said again at {at}"),
            _ => {}
        }
        at += 250;
    }
    assert!(shown_from.is_some(), "said once");
}

/// C36 review MUST 2: a start resolved with no answer while a take is under way says nothing
/// then (LATER 7), and is not counted as told: it may still be told once the take is over.
#[test]
fn a_press_not_told_during_a_take_is_not_counted_as_told() {
    let words = |b: &Node| b.device.host_view(NOW, &|_, _| true).unwrap().trouble;
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    b.word(Some((pc().device, Act::new(7).unwrap())), 0);
    // A take waits for the host's state; a Play waits behind it.
    b.turn(NOW, |device, turn| device.play_here(nonce(239), turn));
    assert!(b.device.take_under_way());
    b.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(240), turn));
    b.turn(NOW + crate::link::host::NO_ANSWER_MS, |device, turn| device.poll(None, turn));
    assert!(b.device.take_under_way());
    assert_eq!(words(&b), "", "nothing said during the take");
    assert!(b.device.no_answer_due(nonce(240)), "not counted as told");
}

/// C25 (X6 fault 6): Settings' line for a server with linking switched off, and for one that
/// cannot judge, both carried by the view the apps read.
#[test]
fn settings_say_when_the_server_has_linking_off_or_cannot_judge() {
    use crate::nexus::client::LineStatus;
    let mut node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    assert_eq!(node.device.host_view(NOW, &|_, _| true).unwrap().settings, "");
    node.device.host_line_status(LineStatus::Unsupported);
    assert_eq!(node.device.host_view(NOW, &|_, _| true).unwrap().settings,
        "Your Nexus server has device linking switched off. Each device plays by itself.");
    node.device.host_line_status(LineStatus::Ready);
    node.device.host_heard(Heard::NotJudging(LINE), NOW + 5_000);
    assert_eq!(node.device.host_view(NOW, &|_, _| true).unwrap().settings,
        "Your Nexus server needs an update before your devices can be linked. Each device plays by itself.");
}

/// C26 (W24): a song tapped in a held view (the host away, or this device's own line down)
/// plays here, and the view shows this device from that moment: not dimmed, no "Playing on",
/// no held host's player, presses local. When the word names the PC and stops this device, it
/// follows.
#[test]
fn a_start_made_in_a_held_view_shows_this_device() {
    use crate::link::host::{Pressed, Route};
    for line_down in [false, true] {
        let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
        if line_down {
            phone_node.word(Some((pc().device, Act::new(7).unwrap())), 0);
            phone_node.device.close(LINE, NOW);
        } else {
            phone_node.word_away(Some((pc().device, Act::new(7).unwrap())), 0, true);
        }
        let view = phone_node.device.host_view(NOW, &|_, _| true).unwrap();
        assert!(view.dim && matches!(view.shown, Shown::Held { .. }), "held ({line_down})");
        assert!(phone_node.turn(NOW, |device, turn| device.play(&["hill".into()], 0, "", nonce(2), turn)).is_none(), "plays here");
        phone_node.device.activated(true, false, NOW).unwrap();
        let view = phone_node.device.host_view(NOW, &|_, _| true).unwrap();
        assert_eq!((view.shown, view.line.as_str(), view.dim, view.host_name.as_deref()), (Shown::Here, "", false, None), "line down {line_down}");
        assert!(view.host_player.is_none() && view.playing_on.is_none() && view.nothing_playing.is_empty());
        assert_eq!(phone_node.device.selected_peer(), None);
        assert_eq!(phone_node.device.host_route(Pressed::Transport), Some(Route::Here));
        phone_node.player.sound();
        phone_node.device.host_sounding(true);
        assert_eq!(phone_node.device.host_view(NOW, &|_, _| true).unwrap().shown, Shown::Here);
    }
    // The PC is back and the judge, having seen this claim, names it: this device follows.
    let mut phone_node = Node::new(&phone(), vec![pc()], Mode::OneHost);
    phone_node.word_away(Some((pc().device, Act::new(7).unwrap())), 0, true);
    let act = phone_node.device.activated(true, false, NOW).unwrap();
    phone_node.player.sound();
    phone_node.device.host_sounding(true);
    let seq = phone_node.report().unwrap();
    phone_node.word(Some((pc().device, Act::new(7).unwrap())), seq);
    assert_eq!(phone_node.host_turn().map(|stop| stop.act), Some(act));
    let view = phone_node.device.host_view(NOW, &|_, _| true).unwrap();
    assert_eq!((view.shown, view.line.as_str(), view.dim), (Shown::There { device: pc().device, car: false }, "Playing on Den", false));
    assert_eq!(phone_node.device.selected_peer().map(|peer| peer.device), Some(pc().device));
}

fn follower_with_host() -> (Node, Node, LivePeer, Option<(DeviceId, Act)>) {
    let mut host = host_node();
    let mut follower = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let named = Some((host.me(), host.host_here()));
    let peer = LivePeer { line: LINE, place: pc().place, device: pc().device };
    follower.word(named, 0);
    (host, follower, peer, named)
}

#[test]
fn flaps_coalesce_into_one_full_refresh_at_the_spacing_deadline() {
    let (mut host, mut follower, peer, named) = follower_with_host();
    let look = follower.turn(NOW, |device, turn| device.ask(peer, LiveAsk::Look(Want::Full), nonce(70), turn)).unwrap();
    let reply = host.receive(&phone(), look).remove(0);
    follower.receive(&pc(), reply);

    for (at, word) in [(10, None), (20, named), (40, None), (50, named)] {
        follower.word_at(word, 0, false, NOW + at);
        assert!(follower.device.looks_due(NOW + at).is_empty());
        assert_eq!(follower.device.next_deadline_ms(), word.map(|_| NOW + LOOK_SOON_MS));
    }
    let due = NOW + LOOK_SOON_MS;
    assert!(follower.device.looks_due(due - 1).is_empty());
    assert_eq!(follower.device.looks_due(due), vec![(peer, Want::Full)]);
    let refresh = follower.turn(due, |device, turn| device.ask(peer, LiveAsk::Look(Want::Full), nonce(71), turn)).unwrap();
    let reply = host.receive_at(&phone(), refresh, due).remove(0);
    follower.receive_at(&pc(), reply, due);
    assert!(follower.device.looks_due(NOW + 999).is_empty(), "two reselections add just one Full");
    assert!(follower.device.host_view(due, &|_, _| true).unwrap().host_player.is_some());
}

#[test]
fn a_reselected_host_waits_for_its_command_even_if_discovery_would_send_a_full() {
    let (mut host, mut follower, peer, named) = follower_with_host();
    // The previous look was Brief, which would make discovery's Full due immediately.
    let look = follower.turn(NOW, |device, turn| device.ask(peer, LiveAsk::Look(Want::Brief), nonce(72), turn)).unwrap();
    let reply = host.receive(&phone(), look).remove(0);
    follower.receive(&pc(), reply);
    let command = follower.turn(NOW + 10, |device, turn| device.press(None, Press::Play(false), nonce(73), turn)).remove(0);
    let received = host.receive_at(&phone(), command, NOW + 10);
    let (id, command) = work(&received);
    assert_eq!(command, Command::Pause);
    let reply = host.turn(NOW + 10, |device, turn| device.finish(id, &LibraryHere, &[], turn)).remove(0);

    follower.word_at(None, 0, false, NOW + 20);
    follower.word_at(named, 0, false, NOW + 30);
    let after_spacing = NOW + LOOK_SOON_MS + 1;
    assert!(follower.device.looks_due(after_spacing).is_empty());
    assert!(follower.device.next_deadline_ms().is_some_and(|at| at > after_spacing));
    follower.receive_at(&pc(), reply, after_spacing);
    assert_eq!(follower.device.looks_due(after_spacing), vec![(peer, Want::Full)]);
}

#[test]
fn a_full_already_in_flight_can_refresh_the_reselected_host() {
    let (mut host, mut follower, peer, named) = follower_with_host();
    let look = follower.turn(NOW, |device, turn| device.ask(peer, LiveAsk::Look(Want::Full), nonce(74), turn)).unwrap();
    let reply = host.receive(&phone(), look).remove(0);
    follower.word_at(None, 0, false, NOW + 20);
    follower.word_at(named, 0, false, NOW + 30);
    assert!(follower.device.looks_due(NOW + LOOK_SOON_MS).is_empty(), "the slot is occupied");
    follower.receive_at(&pc(), reply, NOW + LOOK_SOON_MS);
    assert!(follower.device.host_view(NOW + LOOK_SOON_MS, &|_, _| true).unwrap().host_player.is_some());
    assert!(follower.device.looks_due(NOW + LOOK_SOON_MS).is_empty(), "the reply satisfied the reselection");
    assert_eq!(follower.device.next_deadline_ms(), None);
}

#[test]
fn a_press_waiting_for_a_full_still_gets_its_evidence_before_refresh_spacing() {
    let (mut host, mut follower, peer, named) = follower_with_host();
    let look = follower.turn(NOW, |device, turn| device.ask(peer, LiveAsk::Look(Want::Brief), nonce(75), turn)).unwrap();
    let reply = host.receive(&phone(), look).remove(0);
    follower.receive(&pc(), reply);
    follower.word_at(None, 0, false, NOW + 20);
    follower.word_at(named, 0, false, NOW + 30);
    assert!(follower.device.looks_due(NOW + 30).is_empty());
    let effects = follower.turn(NOW + 40, |device, turn| device.press_on_player(None, Press::Next, nonce(76), turn));
    assert!(effects.is_empty(), "Next waits for a Full");
    assert_eq!(follower.device.looks_due(NOW + 40), vec![(peer, Want::Full)]);
    let look = follower.turn(NOW + 40, |device, turn| device.ask(peer, LiveAsk::Look(Want::Full), nonce(77), turn)).unwrap();
    let reply = host.receive_at(&phone(), look, NOW + 50).remove(0);
    let effects = follower.receive_at(&pc(), reply, NOW + 50);
    assert_eq!(sends(&effects).len(), 1, "the queued Next goes with the Full's evidence");
    assert!(follower.device.looks_due(NOW + LOOK_SOON_MS).is_empty(), "no duplicate refresh");
}

#[test]
fn a_one_host_refusal_resolves_each_dropped_press_and_keeps_the_start() {
    let (mut host, mut follower, target, _) = follower_with_host();
    let look = follower.turn(NOW, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(81), turn)).unwrap();
    let full = host.receive(&phone(), look).remove(0);
    follower.receive(&pc(), full);
    let pause = follower.turn(NOW + 1, |device, turn| device.press(None, Press::Play(false), nonce(82), turn)).remove(0);
    let volume = nonce(83);
    let next = nonce(84);
    let start = nonce(85);
    assert!(follower.turn(NOW + 2, |device, turn| device.press(None, Press::Volume(0.4), volume, turn)).is_empty());
    assert!(follower.turn(NOW + 3, |device, turn| device.press(None, Press::Next, next, turn)).is_empty());
    assert!(follower.turn(NOW + 4, |device, turn| device.play(&["hill".into()], 0, "Evening", start, turn)).unwrap().is_empty());

    host.player.refuse_stop = true;
    let (id, command) = work(&host.receive_at(&phone(), pause, NOW + 5));
    assert_eq!(command, Command::Pause);
    let reply = host.turn(NOW + 5, |device, turn| device.finish(id, &LibraryHere, &[], turn)).remove(0);
    let out = follower.receive_at(&pc(), reply, NOW + 6);
    assert!(out.iter().any(|effect| matches!(effect, LiveEffect::Answered { id, answer: Some(LiveAnswer::Refused(_)) } if id.nonce == nonce(82))));
    let dropped = follower.device.take_press_outcomes();
    assert_eq!(dropped.len(), 2, "{dropped:?}");
    for (effect, key) in dropped.iter().zip([volume, next]) {
        assert!(matches!(effect, LiveEffect::PressRefused { peer: Some(peer), nonce, reason: PressRefusalReason::EarlierRefused, .. }
            if *peer == target && *nonce == key), "{effect:?}");
    }
    let start_sent = sends(&out).iter().any(|frame| frame.nonce == start);
    let start_waiting = follower.device.peer(target).unwrap().pressed.iter().any(|press| press.nonce == start);
    assert!(start_sent ^ start_waiting, "the start is still pending under its own nonce");
    assert!(follower.device.take_press_outcomes().is_empty());
}

#[test]
fn a_host_word_change_resolves_an_unsent_press_without_saying_the_discard_notice() {
    let (_, mut follower, target, _) = follower_with_host();
    let key = nonce(86);
    assert!(follower.turn(NOW + 1, |device, turn| device.press(None, Press::Volume(0.4), key, turn)).is_empty());
    follower.word_at(None, 0, false, NOW + 2);
    assert!(matches!(&follower.device.take_press_outcomes()[..],
        [LiveEffect::PressRefused { peer: Some(peer), nonce, reason: PressRefusalReason::SelectionChanged, .. }]
        if *peer == target && *nonce == key));
    assert!(follower.device.take_press_outcomes().is_empty());
}

#[test]
fn c42_r3_let_go_discards_the_press_while_the_host_stays_selected() {
    let (_, mut follower, target, _) = follower_with_host();
    let key = nonce(124);
    assert!(follower.turn(NOW + 1, |device, turn| device.press(None, Press::Volume(0.4), key, turn)).is_empty());
    follower.device.let_go();
    assert_eq!(follower.device.selected_peer(), Some(target));
    let outcomes = follower.device.take_press_outcomes();
    assert!(matches!(&outcomes[..],
        [LiveEffect::PressRefused { peer: Some(peer), line: Some(line), nonce, reason: PressRefusalReason::LetGo, .. }]
        if *peer == target && *line == target.line && *nonce == key), "{outcomes:?}");
    assert!(follower.device.take_press_outcomes().is_empty());
}

#[test]
fn c42_r2_held_song_has_one_typed_local_end() {
    let mut follower = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let host = Some((pc().device, Act::new(7).unwrap()));
    follower.word(host, 0);
    follower.word_at(host, 0, true, NOW + 1);
    let view = follower.device.host_view(NOW + 1, &|_, _| true).unwrap();
    assert!(view.dim && matches!(view.shown, Shown::Held { .. }));
    let key = nonce(123);
    assert!(follower.turn(NOW + 2, |device, turn| device.play(&["hill".into()], 0, "", key, turn)).is_none());
    let outcomes = follower.device.take_press_outcomes();
    assert!(matches!(&outcomes[..], [LiveEffect::PressRoutedHere { nonce }] if *nonce == key), "{outcomes:?}");
    assert!(follower.device.take_press_outcomes().is_empty());
}

#[test]
fn s37_review_next_refuses_a_later_copy_in_an_edited_queue() {
    for revise_player_generation in [true, false] {
        let target = second_pc();
        let mut host = Node::new(&target, vec![pc()], Mode::OneHost);
        let mut follower = Node::new(&pc(), vec![target.clone()], Mode::OneHost);
        let act = host.host_here();
        follower.word(Some((host.me(), act)), 0);
        look(&mut follower, &mut host, 200);
        let shown = follower.device.view(NOW, &|_, _| true).unwrap();

        // B advances from X to a second X and inserts another entry. The Full
        // still has X and the same number of entries ahead at the same queue
        // number. An edit unaccompanied by a Ways event is fenced too.
        host.player.next_id = "inserted";
        host.player.queue_revision += 2;
        if revise_player_generation {
            host.device.rule.moved();
            host.device.rule.moved();
        }
        follower.turn(NOW + 500, |device, turn|
            device.press_on_host_player(Some(&shown), None, Press::Next, nonce(201), turn));
        let mut result = look_at(&mut follower, &mut host, 202, NOW + 500);
        let send = take_send(&mut result);
        let result = host.receive_at(&pc(), send, NOW + 501);
        assert_eq!(answer(&result), Some(LiveAnswer::Refused(Why::Changed)));
        assert!(host.player.applies.is_empty());
    }
}

#[test]
fn s37_review_pause_before_first_full_cannot_start_the_replacement_song() {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = host.host_here();
    follower.word(Some((host.me(), act)), 0);
    let peer = host.device.rows(NOW, &|_, _| true)[0].peer;
    let brief = host.turn(NOW, |device, turn| device.publish(peer, nonce(200), Want::Brief, turn)).unwrap();
    follower.receive(&phone(), brief);
    let shown = follower.device.host_summary(NOW, &|_, _| true).unwrap();
    assert!(shown.playing);

    assert!(sends(&follower.turn(NOW, |device, turn|
        device.press_on_host_player(None, Some(&shown.aim()), Press::Toggle, nonce(201), turn))).is_empty());
    host.player.current_id = "replacement";
    host.player.facts.playing = false;
    host.player.facts.sounding_queue = None;
    host.device.rule.moved();
    let result = look(&mut follower, &mut host, 202);
    assert!(sends(&result).is_empty(), "{result:?}");
}

#[test]
fn s37_review_applied_next_with_lost_answer_is_unknown() {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = host.host_here();
    follower.word(Some((host.me(), act)), 0);
    look(&mut follower, &mut host, 200);
    let mut result = follower.turn(NOW, |device, turn| device.press(None, Press::Next, nonce(201), turn));
    let (id, _) = work(&host.receive(&pc(), take_send(&mut result)));
    assert_eq!(answer(&host.finish(id)), Some(LiveAnswer::Done));
    let result = follower.device.close(LINE, NOW + 1);
    assert!(result.iter().any(|effect| matches!(effect, LiveEffect::Unknown(id) if id.nonce == nonce(201))), "{result:?}");
    assert!(!result.iter().any(|effect| matches!(effect, LiveEffect::NotDelivered(_))), "{result:?}");
    assert!(result.iter().any(|effect| matches!(effect, LiveEffect::PressNotice(said)
        if said.words.contains("It may have gone through."))), "{result:?}");
    assert_eq!(host.player.applies.len(), 1);
}

/// Two devices with `host` the host, silent from now on. The Full `follower` has painted.
fn silent_host(own: &line::Place, host: &line::Place) -> (Node, Node, RemoteView) {
    let mut there = Node::new(host, vec![own.clone()], Mode::OneHost);
    let mut follower = Node::new(own, vec![host.clone()], Mode::OneHost);
    let act = there.host_here();
    follower.word(Some((there.me(), act)), 0);
    look(&mut follower, &mut there, 200);
    let shown = follower.device.view(NOW, &|_, _| true).unwrap();
    (there, follower, shown)
}

/// The question that goes to `host` on its own time or for a press.
fn ask_full(follower: &mut Node, host: &Node, number: u8, at: u64) -> LiveEffect {
    let peer = LivePeer { line: LINE, place: host.own.place, device: host.own.device };
    follower.turn(at, |device, turn| device.ask(peer, LiveAsk::Look(Want::Full), nonce(number), turn)).unwrap()
}

/// 4.6 and 4.8 (L28h): Play on the painted player waits for the host's Full before it is sent.
/// A host that does not answer gets the same words and the same offer as for a tapped song:
/// five seconds after the press, or as soon as a question already out before it runs out. It
/// is the press's ONE notice: its end is already told, so the app adds no "wasn't sent" (S37's
/// one terminal notice, `1adaaa8d`, which had lost the offer).
#[test]
fn s37_review_queued_play_to_a_silent_host_has_one_notice_with_the_offer() {
    for (own, there, isnt, offer) in [
        (phone(), pc(), "Den isn't answering.", "Play on this phone"),
        (pc(), phone(), "Pocket isn't answering.", "Play on this computer"),
    ] {
        for asked_before in [0, 9_000] {
            let (host, mut follower, shown) = silent_host(&own, &there);
            let asked = NOW + 1;
            ask_full(&mut follower, &host, 201, asked);
            let pressed = asked + asked_before;
            let press = nonce(202);
            let waits = follower.turn(pressed, |device, turn|
                device.press_on_host_player(Some(&shown), None, Press::Play(true), press, turn));
            assert!(sends(&waits).is_empty(), "waits for the Full: {waits:?}");
            follower.device.take_press_outcomes();

            let due = (pressed + crate::link::host::NO_ANSWER_MS).min(asked + WAIT_MS);
            let (mut shown_from, mut gone, mut others, mut ends) = (None, false, Vec::new(), Vec::new());
            for at in (pressed..=pressed + 30_000).step_by(100) {
                let effects = follower.turn(at, |device, turn| device.poll(None, turn));
                others.extend(effects.into_iter().filter(|effect| matches!(effect, LiveEffect::Say(_) | LiveEffect::PressNotice(_))));
                ends.extend(follower.device.take_press_outcomes());
                let view = follower.device.host_view(at, &|_, _| true).unwrap();
                match (view.trouble.is_empty(), shown_from) {
                    (false, None) => {
                        assert!(at >= due && at < due + 100, "said at {at}, due at {due}");
                        shown_from = Some(at);
                    }
                    (true, Some(_)) => gone = true,
                    _ => {}
                }
                if !view.trouble.is_empty() {
                    assert!(!gone, "said again at {at}");
                    assert_eq!((view.trouble.as_str(), view.offer.as_str()), (isnt, offer));
                }
            }
            assert!(shown_from.is_some(), "said, with the offer");
            assert!(gone, "the words end");
            assert!(others.is_empty(), "one notice: {others:?}");
            assert!(matches!(&ends[..], [LiveEffect::PressRefused { nonce, reason: PressRefusalReason::Expired, announced: true, .. }]
                if *nonce == press), "ended once, already told: {ends:?}");
        }
    }
}

/// The offer taken while that Play still waits: it is never sent, and the app has nothing to
/// add about it. (So a host that wakes has no old Play to obey, as L28's had.)
#[test]
fn a_waiting_play_is_dropped_without_words_when_its_offer_is_taken() {
    let (mut host, mut follower, shown) = silent_host(&phone(), &pc());
    let asked = ask_full(&mut follower, &host, 201, NOW + 1);
    let press = nonce(202);
    follower.turn(NOW + 1, |device, turn| device.press_on_host_player(Some(&shown), None, Press::Play(true), press, turn));
    follower.turn(NOW + 5_001, |device, turn| device.poll(None, turn));
    let taken = follower.turn(NOW + 6_000, |device, turn| device.host_take_offer(turn.now_ms));
    assert!(taken.is_some(), "the offer stands");
    let ends = follower.device.take_press_outcomes();
    assert!(matches!(&ends[..], [LiveEffect::PressRefused { nonce, announced: true, .. }] if *nonce == press), "{ends:?}");
    let mut late = host.receive_at(&phone(), asked, NOW + 7_000);
    let after = follower.receive_at(&pc(), take_send(&mut late), NOW + 7_001);
    assert!(sends(&after).is_empty(), "no old Play: {after:?}");
    assert!(!after.iter().any(|effect| matches!(effect, LiveEffect::Say(_) | LiveEffect::PressNotice(_))), "{after:?}");
    assert!(host.player.applies.is_empty());
}

/// A late answer replaces the words: the Play goes and is done, or the host has another song
/// now and the press is refused with that reason. Neither leaves "isn't answering" standing.
#[test]
fn a_late_full_after_isn_t_answering_ends_the_words() {
    for same_song in [true, false] {
        let (mut host, mut follower, shown) = silent_host(&phone(), &pc());
        let asked = ask_full(&mut follower, &host, 201, NOW + 1);
        follower.turn(NOW + 1, |device, turn| device.press_on_host_player(Some(&shown), None, Press::Play(true), nonce(202), turn));
        follower.turn(NOW + 5_001, |device, turn| device.poll(None, turn));
        assert_eq!(follower.device.host_view(NOW + 5_001, &|_, _| true).unwrap().trouble, "Den isn't answering.");
        if !same_song {
            host.player.current_id = "replacement";
            host.device.rule.moved();
        }
        let mut late = host.receive_at(&phone(), asked, NOW + 8_000);
        let mut after = follower.receive_at(&pc(), take_send(&mut late), NOW + 8_001);
        if same_song {
            let (id, _) = work(&host.receive_at(&phone(), take_send(&mut after), NOW + 8_002));
            let mut done = host.turn(NOW + 8_003, |device, turn| device.finish(id, &LibraryHere, &[], turn));
            follower.receive_at(&pc(), take_send(&mut done), NOW + 8_004);
        } else {
            assert!(sends(&after).is_empty(), "{after:?}");
            assert!(after.iter().any(|effect| matches!(effect, LiveEffect::Say(said) if said == &words::press_song_changed("Den"))), "{after:?}");
        }
        assert_eq!(follower.device.host_view(NOW + 8_005, &|_, _| true).unwrap().trouble, "", "same song: {same_song}");
    }
}

/// 4.6: what is said when a SENT start's own time runs out ("changed, or didn't answer. Check
/// what is playing…") is for a person still waiting for that host. Once they took the offer
/// nothing more is said, whichever way that start then ends; untaken, it is said, once.
#[test]
fn a_sent_start_says_nothing_more_once_its_offer_is_taken() {
    for (own, there) in [(phone(), pc()), (pc(), phone())] {
        for kind in ["library", "queue", "play"] {
            for (taken, leaves) in [(true, false), (true, true), (false, false)] {
                let case = format!("{kind} on {:?}, taken {taken}, the host leaves {leaves}", own.kind);
                let (mut host, mut follower, _) = silent_host(&own, &there);
                host.player.full = Some(Full {
                    now: Some(song("hill")), queue: vec![song("bay"), song("delta")], volume: 0.75, ..Full::default()
                });
                host.device.rule.moved();
                look(&mut follower, &mut host, 203);
                let shown = follower.device.view(NOW, &|_, _| true).unwrap();
                let press = nonce(204);
                let sent = follower.turn(NOW, |device, turn| match kind {
                    "library" => device.play(&["lake".into(), "moor".into()], 0, "Evening", press, turn).unwrap(),
                    "queue" => device.press_on_player(Some(&shown), Press::Jump(1), press, turn),
                    _ => device.press(None, Press::Play(true), press, turn),
                });
                assert!(sends(&sent).iter().any(|frame| frame.nonce == press), "{case}: sent: {sent:?}");

                let mut after = Vec::new();
                for at in (NOW + 5_000..=NOW + 40_000).step_by(500) {
                    if at == NOW + 6_000 && taken {
                        assert!(follower.turn(at, |device, turn| device.host_take_offer(turn.now_ms)).is_some(), "{case}: the offer stands");
                    }
                    if at == NOW + 7_000 && leaves {
                        after.extend(follower.device.places(LINE, PlaceList::new(vec![own.clone()]).unwrap(), at));
                    }
                    after.extend(follower.turn(at, |device, turn| device.poll(None, turn)));
                    if at > NOW + 6_000 && taken {
                        assert_eq!(follower.device.host_view(at, &|_, _| true).unwrap().trouble, "", "{case}, at {at}");
                    }
                }
                let said = after.iter().filter(|effect| matches!(effect, LiveEffect::Say(_) | LiveEffect::PressNotice(_))).count();
                assert_eq!(said, usize::from(!taken), "{case}: {after:?}");
                let ends = after.iter().filter(|effect|
                    matches!(effect, LiveEffect::Unknown(id) | LiveEffect::NotDelivered(id) if id.nonce == press)).count();
                assert_eq!(ends, 1, "{case}: the app still hears that it ended: {after:?}");
            }
        }
    }
}

/// Pressed again because nothing happened: the words and the offer are the second's, which
/// waits behind the first and goes unsent as this device starts. Neither says anything, or
/// brings the offer back, once it is taken.
#[test]
fn two_starts_say_nothing_more_once_the_offer_is_taken() {
    for tapped in [false, true] {
        let (_, mut follower, _) = silent_host(&phone(), &pc());
        let start = |follower: &mut Node, at: u64, number: u8| follower.turn(at, |device, turn| if tapped {
            device.play(&["lake".into(), "moor".into()], 0, "Evening", nonce(number), turn).unwrap()
        } else {
            device.press(None, Press::Play(true), nonce(number), turn)
        });
        let first = start(&mut follower, NOW, 204);
        assert!(sends(&first).iter().any(|frame| frame.nonce == nonce(204)), "{first:?}");
        assert!(sends(&start(&mut follower, NOW + 3_000, 205)).is_empty(), "waits behind the first");
        follower.turn(NOW + 8_000, |device, turn| device.poll(None, turn));
        assert_eq!(follower.device.host_trouble_press(), Some(nonce(205)));
        assert!(follower.turn(NOW + 9_000, |device, turn| device.host_take_offer(turn.now_ms)).is_some(), "the offer stands");
        let mut after = Vec::new();
        for at in (NOW + 9_000..=NOW + 40_000).step_by(500) {
            assert_eq!(follower.device.host_view(at, &|_, _| true).unwrap().trouble, "", "tapped {tapped}, at {at}");
            after.extend(follower.turn(at, |device, turn| device.poll(None, turn)));
        }
        assert!(!after.iter().any(|effect| matches!(effect, LiveEffect::Say(_) | LiveEffect::PressNotice(_))), "tapped {tapped}: {after:?}");
        assert!(after.iter().any(|effect| matches!(effect, LiveEffect::Unknown(id) if id.nonce == nonce(204))), "tapped {tapped}: {after:?}");
    }
}

/// The same with the second tap made while the first's words are up, and the offer taken before
/// it has words of its own: it goes unsent, and its end counts as told.
#[test]
fn a_second_start_without_words_yet_says_nothing_once_the_offer_is_taken() {
    let (_, mut follower, _) = silent_host(&phone(), &pc());
    let tap = |follower: &mut Node, at: u64, number: u8| follower.turn(at, |device, turn|
        device.play(&["lake".into(), "moor".into()], 0, "Evening", nonce(number), turn)).unwrap();
    assert!(sends(&tap(&mut follower, NOW, 204)).iter().any(|frame| frame.nonce == nonce(204)));
    follower.turn(NOW + 5_000, |device, turn| device.poll(None, turn));
    assert!(sends(&tap(&mut follower, NOW + 6_000, 205)).is_empty(), "waits behind the first");
    follower.device.take_press_outcomes();
    assert_eq!(follower.device.host_trouble_press(), Some(nonce(204)), "the words are still the first's");
    assert!(follower.turn(NOW + 8_000, |device, turn| device.host_take_offer(turn.now_ms)).is_some(), "the offer stands");
    let ends = follower.device.take_press_outcomes();
    assert!(matches!(&ends[..], [LiveEffect::PressRefused { nonce: ended, announced: true, .. }] if *ended == nonce(205)), "{ends:?}");
    let mut after = Vec::new();
    for at in (NOW + 8_000..=NOW + 40_000).step_by(500) {
        assert_eq!(follower.device.host_view(at, &|_, _| true).unwrap().trouble, "", "at {at}");
        after.extend(follower.turn(at, |device, turn| device.poll(None, turn)));
    }
    assert!(!after.iter().any(|effect| matches!(effect, LiveEffect::Say(_) | LiveEffect::PressNotice(_))), "{after:?}");
}

/// Another song tapped while the offer stands: the offer is of the song tapped last, at once,
/// though the words are still the first's. A plain Play after it names no song and changes nothing.
#[test]
fn the_offer_plays_the_song_tapped_last() {
    for (own, there) in [(phone(), pc()), (pc(), phone())] {
        for then_play in [false, true] {
            let (_, mut follower, _) = silent_host(&own, &there);
            let tap = |follower: &mut Node, at: u64, songs: &[String], number: u8| follower.turn(at, |device, turn|
                device.play(songs, 0, "Evening", nonce(number), turn)).unwrap();
            let named = |follower: &Node, at: u64| {
                let view = follower.device.host_view(at, &|_, _| true).unwrap();
                assert!(!view.offer.is_empty(), "the offer stands");
                view.offer_play.map(|play| play.songs)
            };
            let (first, last) = (vec!["lake".to_string(), "moor".into()], vec!["bay".to_string()]);
            assert!(sends(&tap(&mut follower, NOW, &first, 204)).iter().any(|frame| frame.nonce == nonce(204)));
            follower.turn(NOW + 5_000, |device, turn| device.poll(None, turn));
            assert_eq!(named(&follower, NOW + 5_000), Some(first));
            tap(&mut follower, NOW + 6_000, &last, 205);
            assert_eq!(follower.device.host_trouble_press(), Some(nonce(204)));
            assert_eq!(named(&follower, NOW + 6_000), Some(last.clone()), "at once");
            if then_play {
                follower.turn(NOW + 7_000, |device, turn| device.press(None, Press::Play(true), nonce(206), turn));
            }
            let taken = follower.turn(NOW + 8_000, |device, turn| device.host_take_offer(turn.now_ms)).expect("the offer stands");
            assert_eq!(taken.play.map(|play| play.songs), Some(last), "then Play: {then_play}");
        }
    }
}

/// Tapped, nothing happened, Play pressed: the person still wants that song. The offer keeps it,
/// also once Play is five seconds old and the words are its own, and also where Play was pressed
/// before there were any words, or just before the first ones went.
#[test]
fn a_plain_play_keeps_the_song_tapped_before_it() {
    for (own, there) in [(phone(), pc()), (pc(), phone())] {
        for pressed in [3_000, 7_000, 19_500] {
            let (_, mut follower, _) = silent_host(&own, &there);
            let song = vec!["lake".to_string()];
            let tapped = follower.turn(NOW, |device, turn| device.play(&song, 0, "Evening", nonce(204), turn)).unwrap();
            assert!(sends(&tapped).iter().any(|frame| frame.nonce == nonce(204)));
            for at in (0..=pressed + 5_000).step_by(500) {
                if at == pressed {
                    follower.turn(NOW + at, |device, turn| device.press(None, Press::Play(true), nonce(205), turn));
                }
                follower.turn(NOW + at, |device, turn| device.poll(None, turn));
            }
            let at = NOW + pressed + 5_000;
            assert_eq!(follower.device.host_trouble_press(), Some(nonce(205)), "Play's own words, pressed at {pressed}");
            let view = follower.device.host_view(at, &|_, _| true).unwrap();
            assert_eq!(view.offer_play.map(|play| play.songs), Some(song.clone()), "pressed at {pressed}");
            let taken = follower.turn(at, |device, turn| device.host_take_offer(turn.now_ms)).expect("the offer stands");
            assert_eq!(taken.play.map(|play| play.songs), Some(song), "pressed at {pressed}");
        }
    }
}

/// The same where the host answers, but can't be started from here: a paused phone in the
/// background refuses the song. The refusal says nothing of the host's state, so it is looked
/// at anew. A Play pressed after that look is not sent at all; one pressed before it waits for
/// the look, goes, and is refused too. Either way Play's words are its own, and the offer still
/// plays the song.
#[test]
fn a_play_the_host_cannot_start_keeps_the_song_tapped_before_it() {
    for (own, there, looked) in [(pc(), phone(), true), (phone(), pc(), true), (pc(), phone(), false), (phone(), pc(), false)] {
        let case = format!("on {:?}, looked {looked}", own.kind);
        let mut host = Node::new(&there, vec![own.clone()], Mode::OneHost);
        let mut follower = Node::new(&own, vec![there.clone()], Mode::OneHost);
        let act = host.host_here();
        host.device.host_paused();
        host.player.facts.playing = false;
        host.player.facts.sounding_queue = None;
        host.player.can_start = false;
        follower.word(Some((host.me(), act)), 0);
        look(&mut follower, &mut host, 200);
        let song = vec!["lake".to_string()];
        let mut tapped = follower.turn(NOW, |device, turn| device.play(&song, 0, "Evening", nonce(204), turn)).unwrap();
        let (id, _) = work(&host.receive(&own, take_send(&mut tapped)));
        let mut refused = host.finish(id);
        assert_eq!(answer(&refused), Some(LiveAnswer::Refused(Why::Cannot)));
        follower.receive(&there, take_send(&mut refused));
        let named = |follower: &Node| follower.device.host_view(NOW, &|_, _| true).unwrap().offer_play.map(|play| play.songs);
        assert_eq!((follower.device.host_trouble_press(), named(&follower)), (Some(nonce(204)), Some(song.clone())), "{case}");
        assert!(!follower.device.looks_due(NOW).is_empty(), "{case}: the app looks at once");

        if looked {
            look(&mut follower, &mut host, 206);
        }
        let play = follower.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(205), turn));
        assert!(sends(&play).is_empty(), "{case}: {play:?}");
        if !looked {
            let mut waited = look(&mut follower, &mut host, 206);
            let (id, _) = work(&host.receive(&own, take_send(&mut waited)));
            let mut refused = host.finish(id);
            assert_eq!(answer(&refused), Some(LiveAnswer::Refused(Why::Cannot)), "{case}");
            follower.receive(&there, take_send(&mut refused));
        }
        assert_eq!(follower.device.host_trouble_press(), Some(nonce(205)), "{case}: Play's own words");
        assert_eq!(named(&follower), Some(song.clone()), "{case}");
        let taken = follower.turn(NOW, |device, turn| device.host_take_offer(turn.now_ms)).expect("the offer stands");
        assert_eq!(taken.play.map(|play| play.songs), Some(song), "{case}");
    }
}

#[test]
fn s37_review_not_host_does_not_claim_the_recipient_lost_the_seat() {
    let other = second_pc();
    let mut target = Node::new(&other, vec![pc()], Mode::OneHost);
    let mut requester = Node::new(&pc(), vec![other.clone()], Mode::OneHost);
    requester.word(None, 0);
    target.word(None, 0);
    look(&mut requester, &mut target, 200);
    let peer = requester.device.rows(NOW, &|_, _| true)[0].peer;
    let mut result = requester.turn(NOW + 1, |device, turn| device.pick(peer, nonce(201), turn));
    let request = take_send(&mut result);
    let act = target.host_here();
    requester.word_at(Some((target.me(), act)), 0, false, NOW + 2);
    let mut refused = target.receive_at(&pc(), request, NOW + 3);
    assert_eq!(answer(&refused), Some(LiveAnswer::Refused(Why::NotHost)));
    let result = requester.receive_at(&other, take_send(&mut refused), NOW + 4);
    assert!(result.iter().any(|effect| matches!(effect, LiveEffect::PressNotice(said)
        if said.reason == Some(crate::link::notice::Reason::device(Why::NotHost))
        && said.words == "Desk declined the playback request. Open Connect to see which device is playing."
    )), "{result:?}");
}

#[test]
fn s37_review_an_edit_after_admission_still_refuses_next_at_final_apply() {
    let target = second_pc();
    let mut host = Node::new(&target, vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![target.clone()], Mode::OneHost);
    let act = host.host_here();
    follower.word(Some((host.me(), act)), 0);
    look(&mut follower, &mut host, 200);
    let shown = follower.device.view(NOW, &|_, _| true).unwrap();
    host.device.rule.moved(); // Pause and Play can advance the generation without a queue edit.
    follower.turn(NOW + 500, |device, turn|
        device.press_on_host_player(Some(&shown), None, Press::Next, nonce(201), turn));
    let mut replay = look_at(&mut follower, &mut host, 202, NOW + 500);
    let (id, _) = work(&host.receive_at(&pc(), take_send(&mut replay), NOW + 501));

    // Edit and undo before applying the Next. The visible queue can be
    // identical again, but it is no longer the one shown at the press.
    host.player.queue_revision += 2;
    let result = host.turn(NOW + 502, |device, turn| device.finish(id, &LibraryHere, &[], turn));
    assert_eq!(answer(&result), Some(LiveAnswer::Refused(Why::Changed)));
    assert!(host.player.applies.is_empty());
}

#[test]
fn s37_review_next_waiting_for_a_full_names_the_changed_connection() {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = host.host_here();
    follower.word(Some((host.me(), act)), 0);
    look(&mut follower, &mut host, 200);
    let shown = follower.device.view(NOW, &|_, _| true).unwrap();
    let waiting = follower.turn(NOW + 500, |device, turn|
        device.press_on_host_player(Some(&shown), None, Press::Next, nonce(201), turn));
    assert!(sends(&waiting).is_empty());
    let result = follower.device.close(LINE, NOW + 501);
    assert!(!result.iter().any(|effect| matches!(effect, LiveEffect::Say(_) | LiveEffect::PressNotice(_))), "{result:?}");
    let outcomes = follower.device.take_press_outcomes();
    assert_eq!(outcomes.iter().filter(|effect| matches!(effect,
        LiveEffect::PressRefused { nonce: press, reason: PressRefusalReason::SelectionChanged, announced: false, .. }
        if *press == nonce(201))).count(), 1);
}

#[test]
fn c48_one_host_sound_notice_is_presentation_only() {
    let (mut host, mut follower, id, _) = follower_with_host();
    host.device.enable_applied_sound();
    follower.device.enable_applied_sound();
    follower.device.enable_applied_song();
    let look = follower.turn(NOW, |device, turn| device.ask(id, LiveAsk::Look(Want::Full), nonce(90), turn)).unwrap();
    assert_eq!(sends(std::slice::from_ref(&look))[0].payload.bytes(),
        br#"{"applied_v1":6,"speaks":3,"t":"look","want":"full"}"#);
    let replies = host.receive(&phone(), look);
    let state = LiveState::read(&sends(&replies)[0].payload).unwrap();
    assert_eq!(state.player_applied.unwrap().mask, Some(APPLIED_SOUND));
    follower.receive(&pc(), replies.into_iter().next().unwrap());
    let against = follower.device.view(NOW, &|_, _| true).unwrap().against;
    let before = follower.device.host_rule().unwrap().shown();
    let due = follower.device.looks_due(NOW + 2);
    host.player.facts.sounding_queue = None;
    let notice = host.turn(NOW + 1, |device, turn| device.publish_sound(|| Some(nonce(91)), &[], turn)).remove(0);
    follower.receive_at(&pc(), notice, NOW + 2);
    let facts = follower.device.remote_player_facts(id, against, NOW + 2, &|_, _| true);
    assert!(facts.song.is_none());
    assert_eq!(facts.sound.unwrap().status, SoundStatus::Starting);
    assert_eq!(follower.device.host_rule().unwrap().shown(), before);
    assert_eq!(follower.device.looks_due(NOW + 2), due);
    assert_eq!(follower.device.host_view(NOW + 2, &|_, _| true).unwrap().playing_on.unwrap().about, "Starting… · North Arcade");
}

#[test]
fn c48_one_host_play_this_installs_the_remote_source() {
    let (mut host, mut follower, id, _) = follower_with_host();
    host.device.enable_applied_list();
    follower.device.enable_applied_list();
    let look = follower.turn(NOW, |device, turn| device.ask(id, LiveAsk::Look(Want::Full), nonce(92), turn)).unwrap();
    let full = host.receive(&phone(), look).remove(0);
    follower.receive(&pc(), full);

    let list = SourceList::Album { id: "evening".into() };
    let start = follower.turn(NOW + 1, |device, turn|
        device.play_from(&["hill".into(), "bay".into()], 0, "Evening", Some(list.clone()), nonce(93), turn)).unwrap();
    let frame = sends(&start).remove(0);
    assert!(matches!(LiveAsk::read(&frame.payload), Some((LiveAsk::Do { command: Command::PlayThis(adopt), .. }, 3))
        if adopt.list == Some(list.clone())));
    let work_effects = host.receive_at(&phone(), start.into_iter().next().unwrap(), NOW + 2);
    let (ask, _) = work(&work_effects);
    let done = host.turn(NOW + 3, |device, turn| device.finish(ask, &LibraryHere, &[], turn));
    assert_eq!(answer(&done), Some(LiveAnswer::Done));
    let state = LiveAnswer::read_with_state(&sends(&done)[0].payload).unwrap().1.unwrap();
    assert_eq!(state.player_applied.unwrap().list, Some(Some(list.clone())));
    follower.receive_at(&pc(), done.into_iter().next().unwrap(), NOW + 4);
    assert_eq!(follower.device.remote_player_facts(id, state.against, NOW + 4, &|_, _| true).list, Some(list));
}

#[test]
fn c48_mixed_one_host_changes_only_the_first_probe() {
    fn exchange(new_host: bool, new_follower: bool) -> Vec<Vec<u8>> {
        let (mut host, mut follower, target, _) = follower_with_host();
        for (node, upgraded) in [(&mut host, new_host), (&mut follower, new_follower)] {
            if upgraded {
                node.device.enable_applied_song();
                node.device.enable_applied_sound();
                node.device.enable_applied_list();
                node.device.enable_applied_mute();
            }
        }
        let as_bytes = |effect: &LiveEffect| {
            let LiveEffect::Send { peer, .. } = effect else { panic!("expected a wire frame") };
            serde_json::to_vec(peer).unwrap()
        };
        let watcher = LivePeer { line: LINE, place: phone().place, device: phone().device };
        let mut frames = Vec::new();
        for (ms, n) in [(0, 100), (1_000, 101)] {
            let at = NOW + ms;
            let look = follower.turn(at, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(n), turn)).unwrap();
            frames.push(as_bytes(&look));
            let replies = host.receive_at(&phone(), look, at);
            assert_eq!(replies.len(), 1);
            let reply = replies.into_iter().next().unwrap();
            frames.push(as_bytes(&reply));
            follower.receive_at(&pc(), reply, at);
        }
        let at = NOW + 1_001;
        let pause = follower.turn(at, |device, turn| device.press(None, Press::Play(false), nonce(102), turn)).remove(0);
        frames.push(as_bytes(&pause));
        let effects = host.receive_at(&phone(), pause, at);
        let (id, command) = work(&effects);
        assert_eq!(command, Command::Pause);
        let reply = host.turn(at + 1, |device, turn| device.finish(id, &LibraryHere, &[], turn)).remove(0);
        frames.push(as_bytes(&reply));
        follower.receive_at(&pc(), reply, at + 2);
        let notice = host.turn(at + 3, |device, turn| device.publish(watcher, nonce(103), Want::Brief, turn)).unwrap();
        frames.push(as_bytes(&notice));
        follower.receive_at(&pc(), notice, at + 4);
        assert!(host.turn(at + 5, |device, turn| device.publish_sound(|| Some(nonce(104)), &[], turn)).is_empty());
        frames
    }
    let old = exchange(false, false);
    let upgraded_follower = exchange(false, true);
    assert_ne!(upgraded_follower[0], old[0]);
    assert_eq!(upgraded_follower[1..], old[1..]);
    assert_eq!(exchange(true, false), old);
}

#[test]
fn s39_explicit_pause_does_not_wait_for_the_first_full() {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = host.host_here();
    follower.word(Some((host.me(), act)), 0);
    let target = follower.device.selected_peer().unwrap();
    let peer = host.device.rows(NOW, &|_, _| true)[0].peer;
    let brief = host.turn(NOW, |device, turn| device.publish(peer, nonce(200), Want::Brief, turn)).unwrap();
    follower.receive(&phone(), brief);
    let shown = follower.device.host_summary(NOW, &|_, _| true).unwrap();
    assert!(shown.playing);
    let _withheld = follower.turn(NOW, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Full), nonce(201), turn)).unwrap();

    let mut sent = follower.turn(NOW + 250, |device, turn|
        device.press_on_host_player(None, Some(&shown.aim()), Press::Play(false), nonce(202), turn));
    assert_eq!(sends(&sent).len(), 1, "first Full must not block an explicit Pause: {sent:?}");
    let (id, command) = work(&host.receive_at(&pc(), take_send(&mut sent), NOW + 250));
    assert_eq!(command, Command::Pause);
    let reply = host.turn(NOW + 251, |device, turn| device.finish(id, &LibraryHere, &[], turn));
    assert_eq!(answer(&reply), Some(LiveAnswer::Done));
    assert_eq!(host.player.applies.len(), 1);
    assert_eq!(host.player.applies[0].0, Command::Pause);
}

#[test]
fn s39_same_version_sounding_brief_keeps_full_details_and_seek_evidence() {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = host.host_here();
    follower.word(Some((host.me(), act)), 0);
    let peer = follower.device.selected_peer().unwrap();
    let mut full = host.turn(NOW, |device, turn| device.state(Want::Full, turn));
    let brief = LiveState { full: None, ..full.clone() };
    full.playing = false; // The seek has been answered and the player is buffering.

    follower.turn(NOW + 10, |device, turn| {
        // As `receive` notes it, which these two calls pass by.
        device.peer_mut(peer).unwrap().clock = brief.clock.map(|theirs| press_age::ClockAhead::heard(None, theirs, NOW, turn.now_ms));
        assert!(device.hear_state(peer, full, NOW, turn.now_ms, None));
        device.notice_state(peer, &brief, turn.now_ms);
        assert!(device.host_summary(turn.now_ms, turn.authorized).is_none(),
            "the sounding Brief still has matching Full details for a new gesture");
        let painted = device.host_view(turn.now_ms, turn.authorized).unwrap().host_player.unwrap();
        let evidence = device.view(turn.now_ms, turn.authorized).unwrap();
        assert!(painted.player.playing);
        assert!(!evidence.player.playing);
        assert_eq!(painted.against, evidence.against);
        assert_eq!(painted.player.full.now, evidence.player.full.now);
        assert_eq!(painted.player.full.queue, evidence.player.full.queue);
    });

    let painted = follower.device.host_view(NOW + 280, &|_, _| true).unwrap().host_player.unwrap();
    let mut sent = follower.turn(NOW + 280, |device, turn|
        device.press_on_player(Some(&painted), Press::Seek(42.0), nonce(201), turn));
    let (id, command) = work(&host.receive_at(&pc(), take_send(&mut sent), NOW + 280));
    assert_eq!(command, Command::Seek { to: 42.0 });
    let reply = host.turn(NOW + 281, |device, turn| device.finish(id, &LibraryHere, &[], turn));
    assert_eq!(answer(&reply), Some(LiveAnswer::Done));
}

/// C58 V8: in one-host mode as in steer mode a seek carried out moves the player's version on
/// by one; the clock's seek stands until a version after its answer is painted, then not again.
#[test]
fn c58_a_seek_in_one_host_moves_the_version_by_one_and_stands_only_for_itself() {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = host.host_here();
    follower.word(Some((host.me(), act)), 0);
    look(&mut follower, &mut host, 200);
    let before = follower.device.view(NOW, &|_, _| true).unwrap();
    let mut clock = WindowClock::default();
    clock.drew(30.0, NOW);
    let mut sent = follower.turn(NOW + 150, |device, turn|
        device.press_on_player(Some(&before), Press::Seek(25.0), nonce(201), turn));
    clock.seek_asked(25.0, nonce(201), NOW + 150);
    let (id, command) = work(&host.receive_at(&pc(), take_send(&mut sent), NOW + 151));
    assert_eq!(command, Command::Seek { to: 25.0 });
    let mut reply = host.turn(NOW + 152, |device, turn| device.finish(id, &LibraryHere, &[], turn));
    assert_eq!(answer(&reply), Some(LiveAnswer::Done));
    let seeked = host.against();
    assert_eq!(seeked.at.generation, before.against.at.generation + 1, "the host's version");
    let summary = |against| SteeringSummary { peer: before.peer, against, title: String::new(), artist: String::new(), playing: false, entry: None };
    // The seek's own version comes in a summary before its answer does: the window opens on
    // it and the place asked stands there.
    clock.painted(seeked, None, 0);
    assert_eq!(clock.shown(SummaryOverFull::SameEntry, &summary(seeked), None, 0, 230.0, NOW + 152).position, 25.0);
    let effects = follower.receive_at(&host.own.clone(), take_send(&mut reply), NOW + 153);
    let results: Vec<_> = effects.iter().filter_map(PressResult::from_effect).collect();
    assert!(results.iter().any(|result| matches!(result, PressResult::CarriedOut { id, .. } if id.nonce == nonce(201))), "{effects:?}");
    for result in &results {
        clock.settled(result, Some(seeked));
    }
    // Until a later version is painted, the place asked stands in a window.
    clock.painted(seeked, None, 0);
    assert_eq!(clock.shown(SummaryOverFull::SameEntry, &summary(seeked), None, 0, 230.0, NOW + 160).position, 25.0);
    // The player pauses there, sending no place, before the seek's Full is in (the follower
    // asks for it with a look): the window stands where drawn, not at the place asked.
    let mut early = clock.clone();
    early.drew(26.0, NOW + 1_160);
    let mut paused_there = before.against;
    paused_there.at.generation += 2;
    early.painted(paused_there, None, 0);
    assert_eq!(early.shown(SummaryOverFull::SameEntry, &summary(paused_there), None, 0, 230.0, NOW + 1_200),
        ClockShown { position: 26.0, running: false });
    look_at(&mut follower, &mut host, 202, NOW + 200);
    let after = follower.device.view(NOW + 200, &|_, _| true).unwrap();
    assert_eq!(after.against.queue_number, before.against.queue_number);
    assert_eq!(after.against.at.generation, before.against.at.generation + 1, "the follower's Full");
    clock.painted(after.against, None, 0);
    clock.drew(27.0, NOW + 2_200);
    // A Pause there that sends no place, in a window within the seek's bound: where drawn.
    let mut paused = after.against;
    paused.at.generation += 1;
    clock.painted(paused, None, 0);
    assert_eq!(clock.shown(SummaryOverFull::SameEntry, &summary(paused), None, 0, 230.0, NOW + 2_300),
        ClockShown { position: 27.0, running: false });
}

/// C58c N17: the order the follower meets most: the seek's answer comes while its Full is
/// painted (no window yet), and the summary of the seek's version then opens the window. That
/// paint lets the seek go; the window stands where the clock was drawn after the press.
#[test]
fn c58c_a_seek_answered_before_its_window_opens_is_let_go_at_the_paint_that_opens_it() {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = host.host_here();
    follower.word(Some((host.me(), act)), 0);
    look(&mut follower, &mut host, 200);
    let before = follower.device.view(NOW, &|_, _| true).unwrap();
    let mut clock = WindowClock::default();
    clock.drew(30.0, NOW);
    let mut sent = follower.turn(NOW + 150, |device, turn|
        device.press_on_player(Some(&before), Press::Seek(25.0), nonce(201), turn));
    clock.seek_asked(25.0, nonce(201), NOW + 150);
    // The paint after the press draws the place asked.
    clock.painted(before.against, None, 0);
    clock.drew(25.0, NOW + 150);
    let (id, _) = work(&host.receive_at(&pc(), take_send(&mut sent), NOW + 151));
    let mut reply = host.turn(NOW + 152, |device, turn| device.finish(id, &LibraryHere, &[], turn));
    let seeked = host.against();
    assert_eq!(seeked.at.generation, before.against.at.generation + 1);
    // The answer comes with only the Full painted.
    let effects = follower.receive_at(&host.own.clone(), take_send(&mut reply), NOW + 153);
    let results: Vec<_> = effects.iter().filter_map(PressResult::from_effect).collect();
    assert!(results.iter().any(|result| matches!(result, PressResult::CarriedOut { id, .. } if id.nonce == nonce(201))), "{effects:?}");
    for result in &results {
        clock.settled(result, Some(before.against));
    }
    clock.painted(before.against, None, 0);
    clock.drew(25.0, NOW + 160);
    // The summary of the seek's version opens the window, paused there: the seek is let go
    // at that paint and the clock stands where it was drawn.
    let summary = SteeringSummary { peer: before.peer, against: seeked, title: String::new(), artist: String::new(), playing: false, entry: None };
    clock.painted(seeked, None, 0);
    assert_eq!(clock.shown(SummaryOverFull::SameEntry, &summary, None, 0, 230.0, NOW + 200),
        ClockShown { position: 25.0, running: false });
    // Let go, not standing: a place drawn later is shown, not the place asked.
    clock.drew(24.0, NOW + 300);
    assert_eq!(clock.shown(SummaryOverFull::SameEntry, &summary, None, 0, 230.0, NOW + 400),
        ClockShown { position: 24.0, running: false });
}

#[test]
fn s39_a_waiting_seek_uses_the_latest_gesture_on_that_same_view() {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = host.host_here();
    follower.word(Some((host.me(), act)), 0);
    look(&mut follower, &mut host, 200);
    let view = follower.device.view(NOW, &|_, _| true).unwrap();

    let mut first = follower.turn(NOW + 150, |device, turn|
        device.press_on_player(Some(&view), Press::Seek(25.0), nonce(201), turn));
    assert_eq!(sends(&first).len(), 1);
    for (at, aim, key) in [(NOW + 151, 42.0, 202), (NOW + 152, 57.0, 203)] {
        assert!(sends(&follower.turn(at, |device, turn|
            device.press_on_player(Some(&view), Press::Seek(aim), nonce(key), turn))).is_empty());
    }
    assert!(matches!(&follower.device.take_press_outcomes()[..],
        [LiveEffect::PressRefused { nonce: key, reason: PressRefusalReason::Superseded, .. }] if *key == nonce(202)));

    let (id, command) = work(&host.receive_at(&pc(), take_send(&mut first), NOW + 153));
    assert_eq!(command, Command::Seek { to: 25.0 });
    let reply = host.turn(NOW + 154, |device, turn| device.finish(id, &LibraryHere, &[], turn)).remove(0);
    let mut next = follower.receive_at(&phone(), reply, NOW + 320);
    let send = take_send(&mut next);
    let LiveEffect::Send { peer, .. } = &send else { unreachable!() };
    assert_eq!(peer.nonce, nonce(203));
    let (id, command) = work(&host.receive_at(&pc(), send, NOW + 321));
    assert_eq!(command, Command::Seek { to: 57.0 });
    let reply = host.turn(NOW + 322, |device, turn| device.finish(id, &LibraryHere, &[], turn));
    assert_eq!(answer(&reply), Some(LiveAnswer::Done));
}

fn s39_closing_brief_pair(host_place: line::Place) -> (Node, Node, SteeringSummary) {
    let mut host = Node::new(&host_place, vec![pc()], Mode::OneHost);
    let mut follower = Node::new(&pc(), vec![host_place], Mode::OneHost);
    let act = host.host_here();
    follower.word(Some((host.me(), act)), 0);
    let peer = host.device.rows(NOW, &|_, _| true)[0].peer;
    let brief = host.turn(NOW, |device, turn| device.publish(peer, nonce(200), Want::Brief, turn)).unwrap();
    follower.receive(&host.own, brief);
    let shown = follower.device.host_summary(NOW, &|_, _| true).unwrap();
    assert!(shown.playing);
    (host, follower, shown)
}

#[test]
fn s39_closing_a_pc_pause_requires_first_full_and_cannot_stop_a_later_start() {
    for restarted in [true, false] {
        let (mut host, mut follower, shown) = s39_closing_brief_pair(second_pc());
        if restarted {
            // Pause and resume the same entry. A Windows receiver can normalize
            // the earlier generation, so the follower must keep its own guard.
            host.device.rule.moved();
            host.device.rule.moved();
        }
        let at = NOW + 200;
        let press = nonce(201);
        let waiting = follower.turn(at, |device, turn|
            device.press_on_host_player(None, Some(&shown.aim()), Press::Play(false), press, turn));
        assert!(sends(&waiting).is_empty(), "Windows host must wait for a Full: {waiting:?}");

        let mut result = look_at(&mut follower, &mut host, 202, at + 1);
        if restarted {
            assert!(sends(&result).is_empty(), "{result:?}");
            assert!(result.iter().any(|effect| matches!(effect, LiveEffect::Say(_))), "{result:?}");
            assert!(follower.device.take_press_outcomes().iter().any(|effect|
                matches!(effect, LiveEffect::PressRefused { nonce, .. } if *nonce == press)));
            assert!(host.player.facts.playing && host.player.applies.is_empty());
        } else {
            let (id, command) = work(&host.receive_at(&pc(), take_send(&mut result), at + 2));
            assert_eq!(command, Command::Pause);
            let reply = host.turn(at + 3, |device, turn| device.finish(id, &LibraryHere, &[], turn));
            assert_eq!(answer(&reply), Some(LiveAnswer::Done));
        }
    }
}

#[test]
fn s39_closing_a_phone_brief_can_admit_pause_only_while_fresh() {
    for (age, sends_pause) in [(FRESH_MS - 1, true), (FRESH_MS, false), (FRESH_MS + 1, false)] {
        let (_, mut follower, _) = s39_closing_brief_pair(phone());
        let at = NOW + age;
        // Use the summary painted at the press, even when its playing bit has aged out.
        let shown = follower.device.host_summary(at, &|_, _| true).unwrap();
        let effects = follower.turn(at, |device, turn|
            device.press_on_host_player(None, Some(&shown.aim()), Press::Play(false), nonce(201), turn));
        assert_eq!(!sends(&effects).is_empty(), sends_pause, "Brief age {age}: {effects:?}");
    }
}

#[test]
fn s39_closing_an_early_pause_has_one_terminal_outcome() {
    for expected in [Some(LiveAnswer::Done), Some(LiveAnswer::Refused(Why::Cannot)), None] {
        let (mut host, mut follower, shown) = s39_closing_brief_pair(phone());
        let at = NOW + 200;
        let key = nonce(201);
        let mut sent = follower.turn(at, |device, turn|
            device.press_on_host_player(None, Some(&shown.aim()), Press::Play(false), key, turn));
        let (id, command) = work(&host.receive_at(&pc(), take_send(&mut sent), at + 1));
        assert_eq!(command, Command::Pause);
        host.player.refuse_stop = expected == Some(LiveAnswer::Refused(Why::Cannot));
        let mut reply = host.turn(at + 2, |device, turn| device.finish(id, &LibraryHere, &[], turn));
        let LiveEffect::Send { peer: reply, .. } = take_send(&mut reply) else { unreachable!() };
        let receive = |follower: &mut Node, at| follower.turn(at, |device, turn|
            device.receive(MarkedPeer::at_ingress(LINE, reply.clone().forward(&phone())), turn));

        let out = if expected.is_some() {
            receive(&mut follower, at + 3)
        } else {
            follower.turn(at + WAIT_MS, |device, turn| device.poll(None, turn))
        };
        let terminals: Vec<_> = out.iter().filter(|effect| matches!(effect,
            LiveEffect::Answered { id, .. } | LiveEffect::Unknown(id) | LiveEffect::NotDelivered(id) if id.nonce == key)).collect();
        assert_eq!(terminals.len(), 1, "{out:?}");
        match expected {
            Some(expected) => assert!(matches!(terminals[0], LiveEffect::Answered { answer: Some(got), .. } if *got == expected)),
            None => assert!(matches!(terminals[0], LiveEffect::Unknown(_))),
        }
        let notices: Vec<_> = out.iter().filter_map(|effect| match effect {
            LiveEffect::PressNotice(said) => Some(&said.words),
            _ => None,
        }).collect();
        let expected_notice = match expected {
            Some(LiveAnswer::Done) => None,
            Some(LiveAnswer::Refused(why)) => Some(Outcome::Refused(why)),
            None => Some(Outcome::Unknown),
            _ => unreachable!(),
        }.map(|outcome| words::pc_press_outcome(outcome, "Pocket", false));
        assert_eq!(notices, expected_notice.iter().collect::<Vec<_>>());
        assert!(receive(&mut follower, at + WAIT_MS + 1).is_empty(), "duplicate or late reply");
        assert!(follower.turn(at + WAIT_MS + 2, |device, turn| device.poll(None, turn)).iter().all(|effect|
            !matches!(effect, LiveEffect::Answered { .. } | LiveEffect::Unknown(_) | LiveEffect::PressNotice(_))));
        assert!(follower.device.take_press_outcomes().is_empty());
    }
}

#[test]
fn s39_closing_pause_releases_a_reserved_first_full_before_sending() {
    let (_, mut follower, shown) = s39_closing_brief_pair(phone());
    let target = shown.peer;
    for _ in 0..5 {
        follower.device.note_ask_sent(NOW, AskPace::Ordinary);
    }
    let look = nonce(201);
    assert!(follower.turn(NOW, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Full), look, turn)).is_none());
    let pause = nonce(202);
    let effects = follower.turn(NOW + 1, |device, turn|
        device.press_on_host_player(None, Some(&shown.aim()), Press::Play(false), pause, turn));
    assert_eq!(sends(&effects).iter().map(|peer| peer.nonce).collect::<Vec<_>>(), [look, pause]);
}

#[test]
fn s39_closing_incompatible_or_stale_full_keeps_the_rail_partial() {
    for mismatch in ["title", "song id", "queue", "generation", "stale"] {
        let (mut host, mut follower, shown) = s39_closing_brief_pair(phone());
        host.device.enable_applied_song();
        follower.device.enable_applied_song();
        host.player.facts.sounding_queue = None;
        look_at(&mut follower, &mut host, 201, NOW + 1);
        let view = follower.device.view(NOW + 1, &|_, _| true).unwrap();
        assert!(!view.stale && !view.player.playing);
        host.player.sound();
        let at = NOW + if mismatch == "stale" { FRESH_MS + 1 } else { 2 };
        let peer = host.device.rows(at, &|_, _| true)[0].peer;
        let mut brief = host.turn(at, |device, turn| device.state(Want::Brief, turn));
        // Hold the stamp fixed so the stale case can only fail on age.
        brief.against = view.against;
        match mismatch {
            "title" => brief.title = "Another song".into(),
            "song id" => host.player.current_id = "different-id",
            "queue" => brief.against.queue_number += 1,
            "generation" => brief.against.at.generation += 1,
            "stale" => {}
            _ => unreachable!(),
        }
        brief.player_applied = host.turn(at, |device, turn| device.serve_player_facts(peer, APPLIED_SONG, turn));
        let msg = ToPeer { to: pc().place, nonce: nonce(202), kind: PeerKind::State, number: None, payload: brief.payload().unwrap() };
        follower.turn(at, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, msg.forward(&phone())), turn));
        if mismatch == "song id" {
            assert_eq!(follower.device.remote_player_facts(shown.peer, brief.against, at, &|_, _| true).song.as_deref(),
                Some("different-id"), "the conflicting fact reached the presentation");
        }
        let summary = follower.device.host_summary(at, &|_, _| true).unwrap_or_else(|| panic!("{mismatch}: must remain partial"));
        assert!(summary.playing);
        assert_eq!(summary.against, brief.against);
        let old = follower.device.host_view(at, &|_, _| true).unwrap().host_player;
        assert!(old.is_none_or(|view| !view.player.playing), "{mismatch}: do not paint Brief sound on the old Full");
    }
}

#[test]
fn c50_full_and_summary_pause_stay_waiting_until_their_one_receipt() {
    for summary in [false, true] {
        let (mut host, mut follower, shown) = s39_closing_brief_pair(phone());
        let peer = follower.device.selected_peer().unwrap();
        let key = nonce(201);
        let at = NOW + 20;
        let mut effects = if summary {
            follower.turn(at, |device, turn| device.press_on_summary(&shown.aim(), Press::Play(false), key, turn))
        } else {
            look_at(&mut follower, &mut host, 202, at - 1);
            let view = follower.device.view(at, &|_, _| true).unwrap();
            assert!(sends(&follower.turn(at, |device, turn|
                device.press_on_host_player(Some(&view), None, Press::Play(false), key, turn))).is_empty());
            let waiting = follower.device.press_waiting(peer, at, &|_, _| true);
            assert_eq!(waiting, PressWaiting { pending: true, show_words: false, playing: Some(false) });
            look_at(&mut follower, &mut host, 203, at + 1)
        };
        let waiting = follower.device.press_waiting(peer, at + 2, &|_, _| true);
        assert_eq!(waiting, PressWaiting { pending: true, show_words: false, playing: Some(false) });
        let published = follower.device.host_view(at + 2, &|_, _| true).unwrap();
        assert_ne!(published.playing_on.unwrap().about, words::WAITING_FOR_DEVICE);
        let published = follower.device.host_view(at + 300, &|_, _| true).unwrap();
        assert_eq!(published.playing_on.unwrap().about, words::WAITING_FOR_DEVICE);
        let (id, command) = work(&host.receive_at(&pc(), take_send(&mut effects), at + 3));
        assert_eq!(command, Command::Pause);
        let reply = take_send(&mut host.turn(at + 4, |device, turn| device.finish(id, &LibraryHere, &[], turn)));
        let LiveEffect::Send { peer: reply, .. } = reply else { unreachable!() };
        let receive = |follower: &mut Node, at| follower.turn(at, |device, turn|
            device.receive(MarkedPeer::at_ingress(LINE, reply.clone().forward(&phone())), turn));
        let effects = receive(&mut follower, at + 5);
        assert_eq!(effects.iter().filter_map(PressResult::from_effect).collect::<Vec<_>>(),
            [PressResult::CarriedOut { id: AskId { peer, ..id }, answer: LiveAnswer::Done }]);
        assert_eq!(follower.device.press_waiting(peer, at + 5, &|_, _| true), PressWaiting::default());
        assert!(receive(&mut follower, at + 6).iter().all(|effect| PressResult::from_effect(effect).is_none()));
        assert!(follower.device.take_press_outcomes().is_empty());
    }
}

#[test]
fn c50_summary_next_without_its_full_completes_once_with_a_typed_cause() {
    let (mut host, mut follower, shown) = s39_closing_brief_pair(phone());
    let peer = shown.peer;
    let press = nonce(201);
    let look = nonce(202);
    let at = NOW + 20;
    follower.turn(at, |device, turn| {
        assert!(device.press_on_summary(&shown.aim(), Press::Next, press, turn).is_empty());
        device.ask(peer, LiveAsk::Look(Want::Full), look, turn).unwrap()
    });
    assert!(follower.device.press_waiting(peer, at + 1, &|_, _| true).pending);
    let check = |effects: Vec<LiveEffect>| effects.iter().filter_map(PressResult::from_effect)
        .filter(|result| matches!(result, PressResult::Refused { nonce, .. } if *nonce == press)).collect::<Vec<_>>();
    follower.turn(at + WAIT_MS, |device, turn| device.poll(None, turn));
    let outcomes = check(follower.device.take_press_outcomes());
    assert_eq!(outcomes, [PressResult::Refused { peer: Some(peer), line: Some(peer.line), nonce: press,
        reason: PressFailure::BeforeSend(PressRefusalReason::Expired), announced: false }]);
    assert_eq!(serde_json::to_value(outcomes[0]).unwrap()["announced"], false);
    assert!(!follower.device.press_waiting(peer, at + WAIT_MS, &|_, _| true).pending);
    let mut late = look_at(&mut follower, &mut host, 203, at + WAIT_MS + 1);
    late.extend(follower.device.take_press_outcomes());
    assert!(check(late).is_empty());
    assert!(host.player.applies.is_empty());
}

#[test]
fn c50_summary_next_uses_the_painted_aim_after_the_host_advances() {
    for mode in [Mode::OneHost, Mode::Steer] {
        let (mut host, mut follower, shown) = match mode {
            Mode::OneHost => s39_closing_brief_pair(phone()),
            Mode::Steer => {
                let mut host = Node::new(&phone(), vec![pc()], mode);
                let mut follower = Node::new(&pc(), vec![phone()], mode);
                host.player.sound();
                let peer = follower.device.rows(NOW, &|_, _| true)[0].peer;
                assert!(follower.turn(NOW, |device, turn| device.steer(peer, turn)));
                let other = host.device.rows(NOW, &|_, _| true)[0].peer;
                let brief = host.turn(NOW, |device, turn| device.publish(other, nonce(200), Want::Brief, turn)).unwrap();
                follower.receive(&phone(), brief);
                let shown = follower.device.steering_summary(NOW, &|_, _| true).unwrap();
                (host, follower, shown)
            }
        };
        let aim = shown.aim();
        host.player.current_id = "third";
        host.device.rule.moved();
        let other = host.device.rows(NOW, &|_, _| true)[0].peer;
        let brief = host.turn(NOW + 1, |device, turn| device.publish(other, nonce(200), Want::Brief, turn)).unwrap();
        follower.receive_at(&phone(), brief, NOW + 1);
        let presses = follower.turn(NOW + 2, |device, turn| device.press_on_summary(&aim, Press::Next, nonce(201), turn));
        assert!(sends(&presses).is_empty());
        assert!(presses.iter().any(|effect| matches!(effect, LiveEffect::Say(_))), "{mode:?} {presses:?}");
        assert!(matches!(follower.device.take_press_outcomes().iter().find_map(PressResult::from_effect),
            Some(PressResult::Refused { reason: PressFailure::BeforeSend(PressRefusalReason::ViewUnavailable), .. })));
        assert!(!follower.device.press_waiting(aim.peer, NOW + 2, &|_, _| true).pending);
        assert!(host.player.applies.is_empty());
    }
}

#[test]
fn c50_waiting_seek_cannot_inherit_a_successful_nexts_version() {
    let (mut host, mut follower, _) = s39_closing_brief_pair(phone());
    look_at(&mut follower, &mut host, 200, NOW + 1);
    let at = NOW + 20;
    let view = follower.device.view(at, &|_, _| true).unwrap();
    let mut first = follower.turn(at, |device, turn| device.press(Some(&view), Press::Next, nonce(201), turn));
    let (id, command) = work(&host.receive_at(&pc(), take_send(&mut first), at + 1));
    assert_eq!(command, Command::Next);
    assert!(follower.turn(at + 2, |device, turn|
        device.press_on_player(Some(&view), Press::Seek(75.0), nonce(202), turn)).is_empty());
    // Even when the next entry happens to have the old song's ID, Next did not
    // establish that the absolute position is still meant for this entry.
    let ack = take_send(&mut host.turn(at + 3, |device, turn| device.finish(id, &LibraryHere, &[], turn)));
    let effects = follower.receive_at(&phone(), ack, at + 4);
    assert!(sends(&effects).is_empty(), "{effects:?}");
    assert!(matches!(follower.device.take_press_outcomes().as_slice(),
        [LiveEffect::PressRefused { nonce: key, reason: PressRefusalReason::OlderView, .. }] if *key == nonce(202)));
    assert_eq!(host.player.applies.len(), 1);
}

fn closing_read(follower: &mut Node, host: &mut Node, want: Want, key: u8, at: u64) -> Vec<LiveEffect> {
    let peer = follower.device.selected_peer().unwrap();
    let ask = follower.turn(at, |device, turn| device.ask(peer, LiveAsk::Look(want), nonce(key), turn)).unwrap();
    let reply = take_send(&mut host.receive_at(&follower.own, ask, at + 1));
    follower.receive_at(&host.own, reply, at + 2)
}

fn closing_pair(mode: Mode, place: line::Place) -> (Node, Node, SteeringSummary) {
    if mode == Mode::OneHost {
        return s39_closing_brief_pair(place);
    }
    let mut host = Node::new(&place, vec![pc()], mode);
    let mut follower = Node::new(&pc(), vec![place], mode);
    host.player.sound();
    let peer = follower.device.rows(NOW, &|_, _| true)[0].peer;
    assert!(follower.turn(NOW, |device, turn| device.steer(peer, turn)));
    closing_read(&mut follower, &mut host, Want::Brief, 199, NOW);
    let summary = follower.device.steering_summary(NOW + 2, &|_, _| true).unwrap();
    (host, follower, summary)
}

fn closing_apply(host: &mut Node, follower: &mut Node, effects: &mut Vec<LiveEffect>, at: u64, command: Command) -> Vec<LiveEffect> {
    let (id, got) = work(&host.receive_at(&follower.own, take_send(effects), at));
    assert_eq!(got, command);
    let reply = take_send(&mut host.turn(at + 1, |device, turn| device.finish(id, &LibraryHere, &[], turn)));
    follower.receive_at(&host.own, reply, at + 2)
}

fn closing_queued_transport(mode: Mode, second: Press, command: Command) {
    let (mut host, mut follower, shown) = closing_pair(mode, phone());
    let aim = shown.aim();
    assert!(aim.entry.is_none(), "practice the proof from our own reply without song IDs");
    let at = NOW + 20;
    let mut first = follower.turn(at, |device, turn| device.press_on_summary(&aim, Press::Play(false), nonce(200), turn));
    assert!(follower.turn(at + 1, |device, turn| device.press_on_summary(&aim, second, nonce(201), turn)).is_empty());
    let mut next = closing_apply(&mut host, &mut follower, &mut first, at + 2, Command::Pause);
    assert_eq!(sends(&next).len(), 1, "{mode:?}: {next:?}");
    let end = closing_apply(&mut host, &mut follower, &mut next, at + 8, command.clone());
    assert!(end.iter().any(|effect| matches!(PressResult::from_effect(effect),
        Some(PressResult::CarriedOut { id, .. }) if id.nonce == nonce(201))));
    assert_eq!(host.player.applies.iter().map(|(command, _)| command).collect::<Vec<_>>(), [&Command::Pause, &command]);
    assert_eq!(host.player.facts.playing, command == Command::Play);
    assert!(follower.device.take_press_outcomes().is_empty());
}

#[test]
fn c50_closing_pause_then_play_ends_playing() {
    for mode in [Mode::Steer, Mode::OneHost] {
        closing_queued_transport(mode, Press::Play(true), Command::Play);
    }
}

#[test]
fn c50_closing_pause_then_next_skips_once_from_the_painted_song() {
    for mode in [Mode::Steer, Mode::OneHost] {
        closing_queued_transport(mode, Press::Next, Command::Next);
    }
}

#[test]
fn c50_closing_two_quick_pauses_both_receive_one_answer() {
    for mode in [Mode::Steer, Mode::OneHost] {
        closing_queued_transport(mode, Press::Play(false), Command::Pause);
    }
}

#[test]
fn c50_closing_same_id_survives_volume_and_a_different_id_does_not() {
    for mode in [Mode::Steer, Mode::OneHost] {
        for changed_song in [false, true] {
            let (mut host, mut follower, _) = closing_pair(mode, phone());
            host.device.enable_applied_song();
            follower.device.enable_applied_song();
            let peer = host.device.rows(NOW, &|_, _| true)[0].peer;
            closing_read(&mut follower, &mut host, Want::Full, 205, NOW + 10);
            host.device.rule.moved();
            let at = NOW + 20;
            let send_brief = |host: &mut Node, follower: &mut Node, now, key| {
                let brief = host.turn(now, |device, turn| device.publish(peer, nonce(key), Want::Brief, turn)).unwrap();
                follower.receive_at(&host.own, brief, now + 1);
            };
            send_brief(&mut host, &mut follower, at, 206);
            let shown = match mode {
                Mode::Steer => follower.device.steering_summary(at + 1, &|_, _| true),
                Mode::OneHost => follower.device.host_summary(at + 1, &|_, _| true),
            }.unwrap();
            let aim = shown.aim();
            assert_eq!(aim.entry.as_deref(), Some(host.player.current_id));
            if changed_song {
                host.player.current_id = "bay";
            } else {
                host.player.volume = 0.4;
            }
            host.device.rule.moved();
            send_brief(&mut host, &mut follower, at + 2, 207);
            let effects = follower.turn(at + 4, |device, turn|
                device.press_on_summary(&aim, Press::Next, nonce(208), turn));
            assert!(sends(&effects).is_empty());
            if changed_song {
                assert!(matches!(follower.device.take_press_outcomes().as_slice(),
                    [LiveEffect::PressRefused { reason: PressRefusalReason::OlderView, announced: true, .. }]));
                assert!(host.player.applies.is_empty());
            } else {
                let mut effects = closing_read(&mut follower, &mut host, Want::Full, 209, at + 5);
                assert_eq!(sends(&effects).len(), 1, "the same ID after volume must send Next: {effects:?}");
                closing_apply(&mut host, &mut follower, &mut effects, at + 8, Command::Next);
                assert_eq!(host.player.applies.len(), 1);
                assert!(follower.device.take_press_outcomes().is_empty());
            }
        }
    }
}

#[test]
fn c50_closing_steer_windows_next_waits_for_full_and_rejects_a_new_song() {
    for changed_song in [false, true] {
        let (mut host, mut follower, shown) = closing_pair(Mode::Steer, second_pc());
        let mut aim = shown.aim();
        // The display has the negotiated ID. The correlated Brief is enough
        // for the old branch to stage a Next before it sees the first Full.
        aim.entry = Some(host.player.current_id.into());
        let at = NOW + 20;
        let effects = follower.turn(at, |device, turn|
            device.press_on_summary(&aim, Press::Next, nonce(201), turn));
        assert!(sends(&effects).is_empty(), "a Windows target must wait for Full");
        assert!(follower.device.looks_due(at).contains(&(aim.peer, Want::Full)));
        if changed_song {
            host.player.current_id = "bay";
            host.device.rule.moved();
        }
        let mut effects = closing_read(&mut follower, &mut host, Want::Full, 202, at + 1);
        if changed_song {
            assert!(sends(&effects).is_empty());
            assert!(matches!(follower.device.take_press_outcomes().as_slice(),
                [LiveEffect::PressRefused { reason: PressRefusalReason::OlderView, .. }]));
            assert!(host.player.applies.is_empty());
        } else {
            closing_apply(&mut host, &mut follower, &mut effects, at + 4, Command::Next);
            assert_eq!(host.player.applies.len(), 1);
        }
    }
}

#[test]
fn c50_closing_a_gesture_uses_our_own_receipt_even_if_it_finished_before_dispatch() {
    let (mut host, mut follower, shown) = closing_pair(Mode::Steer, phone());
    let aim = shown.aim();
    let at = NOW + 20;
    let mut pause = follower.turn(at, |device, turn| device.press_on_summary(&aim, Press::Play(false), nonce(200), turn));
    closing_apply(&mut host, &mut follower, &mut pause, at + 1, Command::Pause);
    let mut play = follower.turn(at + 4, |device, turn| device.press_on_summary(&aim, Press::Play(true), nonce(201), turn));
    closing_apply(&mut host, &mut follower, &mut play, at + 5, Command::Play);
    assert!(host.player.facts.playing);
    assert!(follower.device.take_press_outcomes().is_empty());
}

#[test]
fn c50_closing_a_generation_refusal_without_song_evidence_does_not_claim_it_changed() {
    let (mut host, mut follower, shown) = closing_pair(Mode::Steer, phone());
    let at = NOW + 20;
    let mut pause = follower.turn(at, |device, turn| device.press_on_summary(&shown.aim(), Press::Play(false), nonce(200), turn));
    host.player.volume = 0.4;
    host.device.rule.moved();
    let reply = take_send(&mut host.receive_at(&pc(), take_send(&mut pause), at + 1));
    let effects = follower.receive_at(&phone(), reply, at + 2);
    assert!(effects.iter().any(|effect| matches!(PressResult::from_effect(effect),
        Some(PressResult::Refused { reason: PressFailure::Remote(Why::Changed), .. }))));
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Say(said)
        if said.contains("Couldn't confirm which song") && said.contains("Nothing was done"))));
    assert!(host.player.applies.is_empty());
}


#[test]
fn c50_closing_a_missing_steer_full_tells_the_person_next_was_not_sent() {
    let (_, mut follower, shown) = closing_pair(Mode::Steer, second_pc());
    let at = NOW + 20;
    let key = nonce(201);
    let queued = follower.turn(at, |device, turn|
        device.press_on_summary(&shown.aim(), Press::Next, key, turn));
    assert!(sends(&queued).is_empty());
    follower.turn(at, |device, turn| device.ask(shown.peer, LiveAsk::Look(Want::Full), nonce(202), turn).unwrap());
    let expired = follower.turn(at + WAIT_MS, |device, turn| device.poll(None, turn));
    assert!(expired.iter().any(|effect| matches!(effect, LiveEffect::Say(words)
        if words == &words::steering_presses_dropped("Desk", 1))), "{expired:?}");
    assert!(matches!(follower.device.take_press_outcomes().as_slice(),
        [LiveEffect::PressRefused { nonce, reason: PressRefusalReason::Expired, announced: true, .. }] if *nonce == key));
}

fn chain_pair(mode: Mode, at: usize) -> (Node, Node, SteeringSummary) {
    let mut host = Node::new(&phone(), vec![pc(), tablet()], mode);
    let mut follower = Node::new(&pc(), vec![phone()], mode);
    host.player.transport_cursor = Some(at);
    host.player.current_id = TRANSPORT_SONGS[at];
    if mode == Mode::OneHost {
        let act = host.host_here();
        follower.word(Some((host.me(), act)), 0);
    } else {
        host.player.sound();
        let peer = follower.device.rows(NOW, &|_, _| true)[0].peer;
        assert!(follower.turn(NOW, |device, turn| device.steer(peer, turn)));
    }
    closing_read(&mut follower, &mut host, Want::Brief, 198, NOW);
    let shown = match mode {
        Mode::OneHost => follower.device.host_summary(NOW + 2, &|_, _| true),
        Mode::Steer => follower.device.steering_summary(NOW + 2, &|_, _| true),
    }.unwrap();
    assert_eq!(shown.entry, None, "released phone offers no song IDs");
    (host, follower, shown)
}

fn chain_reply(host: &mut Node, follower: &Node, effects: &mut Vec<LiveEffect>, at: u64, command: &Command) -> LiveEffect {
    assert_eq!(sends(effects).len(), 1, "expected one chained command: {effects:?}");
    let (id, got) = work(&host.receive_at(&follower.own, take_send(effects), at));
    assert_eq!(&got, command);
    take_send(&mut host.turn(at + 1, |device, turn| device.finish(id, &LibraryHere, &[], turn)))
}

fn chain_sequence(mode: Mode, start: usize, presses: &[(Press, Command)], expected: usize, playing: bool, hold: bool) {
    let (mut host, mut follower, shown) = chain_pair(mode, start);
    let aim = shown.aim();
    let at = NOW + 20;
    let mut first = Vec::new();
    let initial = if hold { &presses[..2] } else { presses };
    for (i, (press, _)) in initial.iter().enumerate() {
        let effects = follower.turn(at + i as u64, |device, turn|
            device.press_on_summary(&aim, *press, nonce(200 + i as u8), turn));
        if i == 0 {
            first = effects;
        } else {
            assert!(sends(&effects).is_empty(), "both commands would be in flight: {effects:?}");
        }
    }
    let mut now = at + 20;
    let mut sent = first;
    for (i, (_, command)) in presses.iter().enumerate() {
        if i == 0 && sends(&sent).is_empty() || i > 0 && mode == Mode::OneHost && sends(&sent).is_empty() {
            sent = closing_read(&mut follower, &mut host, Want::Full, 210 + i as u8, now);
        }
        let reply = chain_reply(&mut host, &follower, &mut sent, now + 3, command);
        if hold && i == 1 {
            let effects = follower.turn(now + 5, |device, turn|
                device.press_on_summary(&aim, presses[2].0, nonce(202), turn));
            assert!(sends(&effects).is_empty(), "the third press must wait for the second reply");
            let released = follower.turn(now + 503, |device, turn| device.poll(None, turn));
            assert!(sends(&released).is_empty(), "while the second answer is held: {released:?}");
            assert!(follower.device.take_press_outcomes().is_empty());
            assert_eq!(host.player.transport_cursor, Some(start + 2));
            now += 500;
        }
        let effects = follower.receive_at(&phone(), reply, now + 6);
        let terminal = effects.iter().filter_map(PressResult::from_effect).filter(|result|
            matches!(result, PressResult::CarriedOut { id, .. } if id.nonce == nonce(200 + i as u8))).count();
        assert_eq!(terminal, 1, "{effects:?}");
        sent = effects;
        now += 20;
    }
    assert!(sends(&sent).is_empty());
    assert_eq!(host.player.transport_cursor, Some(expected), "{mode:?}");
    assert_eq!(host.player.facts.playing, playing);
    assert_eq!(host.player.applies.len(), presses.len());
    assert!(follower.device.take_press_outcomes().is_empty());
}

#[test]
fn c50_second_two_nexts_skip_two_without_ids() {
    for mode in [Mode::Steer, Mode::OneHost] {
        chain_sequence(mode, 0, &[(Press::Next, Command::Next), (Press::Next, Command::Next)], 2, true, false);
    }
}

#[test]
fn c50_second_next_then_pause_pauses_the_next_song() {
    for mode in [Mode::Steer, Mode::OneHost] {
        chain_sequence(mode, 0, &[(Press::Next, Command::Next), (Press::Play(false), Command::Pause)], 1, false, false);
    }
}

#[test]
fn c50_second_two_previous_presses_move_twice() {
    for mode in [Mode::Steer, Mode::OneHost] {
        chain_sequence(mode, 3, &[(Press::Previous, Command::Previous), (Press::Previous, Command::Previous)], 1, true, false);
    }
}

#[test]
fn c50_second_pause_next_play_leaves_the_next_song_playing() {
    for mode in [Mode::Steer, Mode::OneHost] {
        chain_sequence(mode, 0, &[(Press::Play(false), Command::Pause), (Press::Next, Command::Next),
            (Press::Play(true), Command::Play)], 1, true, false);
    }
}

#[test]
fn c50_second_third_next_waits_for_the_second_reply() {
    for mode in [Mode::Steer, Mode::OneHost] {
        chain_sequence(mode, 0, &[(Press::Next, Command::Next), (Press::Next, Command::Next), (Press::Next, Command::Next)], 3, true, true);
    }
}

#[test]
fn c50_second_another_controllers_next_breaks_the_chain() {
    for mode in [Mode::Steer, Mode::OneHost] {
        let (mut host, mut follower, shown) = chain_pair(mode, 0);
        let aim = shown.aim();
        let at = NOW + 20;
        let mut head = follower.turn(at, |device, turn| device.press_on_summary(&aim, Press::Next, nonce(200), turn));
        assert!(sends(&follower.turn(at + 1, |device, turn|
            device.press_on_summary(&aim, Press::Next, nonce(201), turn))).is_empty());
        if mode == Mode::OneHost {
            head = closing_read(&mut follower, &mut host, Want::Full, 202, at + 2);
        }
        let reply = chain_reply(&mut host, &follower, &mut head, at + 5, &Command::Next);
        let other = tablet();
        let stranger = LiveEffect::Send { line: LINE, until_ms: None, peer: ToPeer {
            to: host.own.place, nonce: nonce(203), kind: PeerKind::Ask, number: Some(RequestId::new(1).unwrap()),
            payload: by_hand(Command::Next, host.against(), mode.speaks(), at + 7),
        }};
        let (id, _) = work(&host.receive_at(&other, stranger, at + 7));
        assert!(answer(&host.turn(at + 8, |device, turn| device.finish(id, &LibraryHere, &[], turn))).is_some());
        let peer = host.device.rows(at + 8, &|_, _| true).into_iter().find(|row| row.peer.device == pc().device).unwrap().peer;
        let notice = host.turn(at + 9, |device, turn| device.publish(peer, nonce(204), Want::Brief, turn)).unwrap();
        follower.receive_at(&phone(), notice, at + 10);
        let effects = follower.receive_at(&phone(), reply, at + 11);
        assert!(sends(&effects).is_empty(), "{effects:?}");
        assert!(matches!(follower.device.take_press_outcomes().as_slice(),
            [LiveEffect::PressRefused { reason: PressRefusalReason::ViewUnavailable, nonce: key, .. }] if *key == nonce(201)));
        assert_eq!(host.player.transport_cursor, Some(2));
    }
}

#[test]
fn c50_second_refused_next_stops_the_queued_play() {
    for mode in [Mode::OneHost, Mode::Steer] {
        let (mut host, mut follower, shown) = chain_pair(mode, 0);
        let aim = shown.aim();
        let at = NOW + 20;
        let mut head = follower.turn(at, |device, turn| device.press_on_summary(&aim, Press::Next, nonce(200), turn));
        follower.turn(at + 1, |device, turn| device.press_on_summary(&aim, Press::Play(true), nonce(201), turn));
        if mode == Mode::OneHost {
            head = closing_read(&mut follower, &mut host, Want::Full, 202, at + 2);
        }
        host.player.empty = true;
        let reply = chain_reply(&mut host, &follower, &mut head, at + 5, &Command::Next);
        host.player.empty = false;
        let effects = follower.receive_at(&phone(), reply, at + 7);
        assert!(sends(&effects).is_empty(), "{effects:?}");
        let after_full = closing_read(&mut follower, &mut host, Want::Full, 203, at + 8);
        assert!(sends(&after_full).is_empty(), "the Full cannot release a refused chain: {after_full:?}");
        assert!(matches!(follower.device.take_press_outcomes().as_slice(),
            [LiveEffect::PressRefused { reason: PressRefusalReason::EarlierRefused, nonce: key, .. }] if *key == nonce(201)));
        assert!(host.player.applies.is_empty());
    }
}

#[test]
fn c50_second_seek_never_follows_next_in_either_mode() {
    for mode in [Mode::Steer, Mode::OneHost] {
        let (mut host, mut follower, _) = chain_pair(mode, 0);
        closing_read(&mut follower, &mut host, Want::Full, 199, NOW + 10);
        let at = NOW + 20;
        let view = follower.device.view(at, &|_, _| true).unwrap();
        let mut next = follower.turn(at, |device, turn| device.press(Some(&view), Press::Next, nonce(200), turn));
        follower.turn(at + 1, |device, turn| device.press_on_player(Some(&view), Press::Seek(75.0), nonce(201), turn));
        let effects = closing_apply(&mut host, &mut follower, &mut next, at + 2, Command::Next);
        assert!(sends(&effects).is_empty(), "{effects:?}");
        assert!(matches!(follower.device.take_press_outcomes().as_slice(),
            [LiveEffect::PressRefused { reason: PressRefusalReason::OlderView, nonce: key, .. }] if *key == nonce(201)));
        assert_eq!(host.player.applies.len(), 1);
        assert_eq!(host.player.transport_cursor, Some(1));
    }
}

#[test]
fn c50_second_queue_jump_uses_the_clicked_song_after_next() {
    for mode in [Mode::Steer, Mode::OneHost] {
        let (mut host, mut follower, _) = chain_pair(mode, 0);
        closing_read(&mut follower, &mut host, Want::Full, 199, NOW + 10);
        let at = NOW + 20;
        let view = follower.device.view(at, &|_, _| true).unwrap();
        let mut next = follower.turn(at, |device, turn| device.press(Some(&view), Press::Next, nonce(200), turn));
        follower.turn(at + 1, |device, turn| device.press_on_player(Some(&view), Press::Jump(1), nonce(201), turn));
        let effects = closing_apply(&mut host, &mut follower, &mut next, at + 2, Command::Next);
        assert!(sends(&effects).is_empty(), "read the queue on the version established by the Next reply");
        let mut effects = closing_read(&mut follower, &mut host, Want::Full, 202, at + 5);
        closing_apply(&mut host, &mut follower, &mut effects, at + 8, Command::Jump { at: 1, id: "delta".into() });
        assert_eq!(host.player.current_id, "delta");
        assert!(follower.device.take_press_outcomes().is_empty());
    }
}

#[test]
fn c50_second_next_follows_a_chosen_queue_row() {
    for mode in [Mode::Steer, Mode::OneHost] {
        let (mut host, mut follower, _) = chain_pair(mode, 0);
        closing_read(&mut follower, &mut host, Want::Full, 199, NOW + 10);
        let at = NOW + 20;
        let view = follower.device.view(at, &|_, _| true).unwrap();
        let mut jump = follower.turn(at, |device, turn| device.press_on_player(Some(&view), Press::Jump(1), nonce(200), turn));
        let queued = follower.turn(at + 1, |device, turn| {
            if mode == Mode::OneHost {
                device.press_on_host_player(Some(&view), None, Press::Next, nonce(201), turn)
            } else {
                device.press_on_player(Some(&view), Press::Next, nonce(201), turn)
            }
        });
        assert!(sends(&queued).is_empty());
        let mut next = closing_apply(&mut host, &mut follower, &mut jump, at + 2, Command::Jump { at: 1, id: "delta".into() });
        assert_eq!(host.player.current_id, "delta");
        closing_apply(&mut host, &mut follower, &mut next, at + 5, Command::Next);
        assert_eq!(host.player.current_id, "cedar");
        assert!(follower.device.take_press_outcomes().is_empty());
    }
}

#[test]
fn c50_third_volume_replacement_keeps_the_next_in_order() {
    for mode in [Mode::Steer, Mode::OneHost] {
        let (mut host, mut follower, shown) = chain_pair(mode, 0);
        closing_read(&mut follower, &mut host, Want::Full, 199, NOW + 10);
        let at = NOW + 20;
        let view = follower.device.view(at, &|_, _| true).unwrap();
        let mut pause = follower.turn(at, |device, turn|
            device.press(Some(&view), Press::Play(false), nonce(200), turn));
        follower.turn(at + 1, |device, turn| device.press(None, Press::Volume(0.2), nonce(201), turn));
        follower.turn(at + 2, |device, turn| device.press_on_summary(&shown.aim(), Press::Next, nonce(202), turn));
        follower.turn(at + 3, |device, turn| device.press(None, Press::Volume(0.4), nonce(203), turn));
        assert!(matches!(follower.device.take_press_outcomes().as_slice(),
            [LiveEffect::PressRefused { nonce: key, reason: PressRefusalReason::Superseded, announced: false, .. }]
                if *key == nonce(201)));
        let mut next = closing_apply(&mut host, &mut follower, &mut pause, at + 4, Command::Pause);
        assert_eq!(sends(&next).len(), 1, "{mode:?}: {next:?}");
        assert!(follower.device.take_press_outcomes().is_empty());
        let mut volume = closing_apply(&mut host, &mut follower, &mut next, at + 7, Command::Next);
        if sends(&volume).is_empty() {
            volume = closing_read(&mut follower, &mut host, Want::Full, 204, at + 10);
        }
        closing_apply(&mut host, &mut follower, &mut volume, at + 13, Command::Volume { to: 0.4 });
        assert_eq!(host.player.transport_cursor, Some(1));
        assert_eq!(host.player.volume, 0.4);
    }
}

#[test]
fn c50_third_natural_advance_stops_three_presses_with_one_message() {
    for mode in [Mode::Steer, Mode::OneHost] {
        let (mut host, mut follower, shown) = chain_pair(mode, 0);
        let at = NOW + 20;
        let aim = shown.aim();
        let mut first = follower.turn(at, |device, turn| device.press_on_summary(&aim, Press::Next, nonce(200), turn));
        for i in 1..=2 {
            follower.turn(at + u64::from(i), |device, turn|
                device.press_on_summary(&aim, Press::Next, nonce(200 + i), turn));
        }
        // The song ends before the first skip reaches the player.
        host.player.transport_cursor = Some(1);
        host.player.current_id = TRANSPORT_SONGS[1];
        host.player.queue_revision += 1;
        host.device.rule.moved();
        let effects = if mode == Mode::OneHost {
            closing_read(&mut follower, &mut host, Want::Full, 203, at + 5)
        } else {
            let refused = take_send(&mut host.receive_at(&follower.own, take_send(&mut first), at + 6));
            follower.receive_at(&host.own, refused, at + 7)
        };
        assert!(sends(&effects).is_empty(), "{effects:?}");
        let messages: Vec<_> = effects.iter().filter_map(|effect| match effect {
            LiveEffect::Say(words) => Some(words.as_str()),
            LiveEffect::PressNotice(said) => Some(said.words.as_str()),
            _ => None,
        }).collect();
        assert_eq!(messages.len(), 1, "{mode:?}: {messages:?}");
        assert!(messages[0].contains("changed") && messages[0].contains("3 presses"), "{messages:?}");
        let mut failed: Vec<_> = effects.iter().chain(&follower.device.take_press_outcomes())
            .filter_map(PressResult::from_effect)
            .filter_map(|result| match result {
                PressResult::Refused { nonce, announced: true, .. } => Some(nonce),
                _ => None,
            }).collect();
        failed.sort();
        assert_eq!(failed, [nonce(200), nonce(201), nonce(202)]);
        assert_eq!(host.player.transport_cursor, Some(1));
        assert!(host.player.applies.is_empty());
    }
}

#[test]
fn c50_third_queue_row_survives_refused_pause() {
    for mode in [Mode::OneHost, Mode::Steer] {
        let (mut host, mut follower, _) = chain_pair(mode, 0);
        closing_read(&mut follower, &mut host, Want::Full, 199, NOW + 10);
        let at = NOW + 20;
        let view = follower.device.view(at, &|_, _| true).unwrap();
        let mut pause = follower.turn(at, |device, turn|
            device.press(Some(&view), Press::Play(false), nonce(200), turn));
        follower.turn(at + 1, |device, turn| device.press(Some(&view), Press::Jump(1), nonce(201), turn));
        host.player.refuse_stop = true;
        let mut jump = closing_apply(&mut host, &mut follower, &mut pause, at + 4, Command::Pause);
        assert!(follower.device.take_press_outcomes().is_empty(), "{mode:?}: independent row tap refused");
        if sends(&jump).is_empty() {
            jump = closing_read(&mut follower, &mut host, Want::Full, 202, at + 8);
        }
        closing_apply(&mut host, &mut follower, &mut jump, at + 11, Command::Jump { at: 1, id: "delta".into() });
        assert_eq!(host.player.current_id, "delta");
        assert!(follower.device.take_press_outcomes().is_empty());
    }
}

#[test]
fn c50_third_unanswered_next_stops_its_followers_with_one_message() {
    for mode in [Mode::Steer, Mode::OneHost] {
        let (mut host, mut follower, shown) = chain_pair(mode, 0);
        let at = NOW + 20;
        let aim = shown.aim();
        let first = follower.turn(at, |device, turn| device.press_on_summary(&aim, Press::Next, nonce(200), turn));
        follower.turn(at + 1, |device, turn| device.press_on_summary(&aim, Press::Next, nonce(201), turn));
        if mode == Mode::OneHost {
            assert_eq!(sends(&closing_read(&mut follower, &mut host, Want::Full, 202, at + 2)).len(), 1);
        } else {
            assert_eq!(sends(&first).len(), 1);
        }
        let effects = follower.turn(at + 10 + WAIT_MS, |device, turn| device.poll(None, turn));
        let notices = effects.iter().filter(|effect| matches!(effect, LiveEffect::Say(_) | LiveEffect::PressNotice(_))).count();
        assert_eq!(notices, 1, "{effects:?}");
        assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Unknown(id) if id.nonce == nonce(200))));
        assert!(matches!(follower.device.take_press_outcomes().as_slice(),
            [LiveEffect::PressRefused { nonce: key, reason: PressRefusalReason::Expired, announced: true, .. }]
                if *key == nonce(201)));
    }
}

#[test]
fn c50_third_volume_replacement_keeps_an_acknowledged_predecessor() {
    for mode in [Mode::Steer, Mode::OneHost] {
        let (mut host, mut follower, _) = chain_pair(mode, 0);
        closing_read(&mut follower, &mut host, Want::Full, 199, NOW + 10);
        let at = NOW + 20;
        let mut volume = follower.turn(at, |device, turn| device.press(None, Press::Volume(0.2), nonce(200), turn));
        closing_apply(&mut host, &mut follower, &mut volume, at + 1, Command::Volume { to: 0.2 });
        let shown = follower.device.view(at + 4, &|_, _| true).unwrap();
        let aim = SummaryAim { peer: shown.peer, against: shown.against, entry: None, playing: shown.player.playing };
        let mut pause = follower.turn(at + 4, |device, turn| device.press(None, Press::Play(false), nonce(201), turn));
        follower.turn(at + 5, |device, turn| device.press(None, Press::Volume(0.4), nonce(202), turn));
        follower.turn(at + 6, |device, turn| device.press_on_summary(&aim, Press::Next, nonce(203), turn));
        let effects = closing_apply(&mut host, &mut follower, &mut pause, at + 7, Command::Pause);
        assert!(sends(&effects).is_empty(), "the volume still has to wait for its pacing slot");
        let mut next = follower.turn(at + 10, |device, turn| device.press(None, Press::Volume(0.7), nonce(204), turn));
        assert!(matches!(follower.device.take_press_outcomes().as_slice(),
            [LiveEffect::PressRefused { nonce: key, reason: PressRefusalReason::Superseded, .. }] if *key == nonce(202)));
        closing_apply(&mut host, &mut follower, &mut next, at + 11, Command::Next);
        assert_eq!(host.player.transport_cursor, Some(1));
    }
}

#[test]
fn c50_third_a_named_row_still_refuses_a_replaced_queue() {
    for mode in [Mode::Steer, Mode::OneHost] {
        let (mut host, mut follower, _) = chain_pair(mode, 0);
        closing_read(&mut follower, &mut host, Want::Full, 199, NOW + 10);
        let at = NOW + 20;
        let view = follower.device.view(at, &|_, _| true).unwrap();
        let mut pause = follower.turn(at, |device, turn| device.press(None, Press::Play(false), nonce(200), turn));
        follower.turn(at + 1, |device, turn| device.press(Some(&view), Press::Jump(1), nonce(201), turn));
        let (id, _) = work(&host.receive_at(&follower.own, take_send(&mut pause), at + 2));
        host.player.facts.queue_number += 1;
        let refused = take_send(&mut host.turn(at + 3, |device, turn| device.finish(id, &LibraryHere, &[], turn)));
        assert!(sends(&follower.receive_at(&phone(), refused, at + 4)).is_empty());
        let effects = closing_read(&mut follower, &mut host, Want::Full, 202, at + 5);
        assert!(sends(&effects).is_empty(), "{effects:?}");
        assert!(matches!(follower.device.take_press_outcomes().as_slice(),
            [LiveEffect::PressRefused { nonce: key, reason: PressRefusalReason::OlderView, .. }] if *key == nonce(201)));
        assert!(host.player.applies.is_empty());
    }
}

/// F16 (the walk kit's L16): the PC follows a phone host it has just handed the music to, and
/// its first Full of that host is out with no answer (under Wine the answer was held 12 s; on a
/// real network, a host slow to answer). "This computer" pressed then waits for a Full; when
/// that look ends unanswered, the take must not be swept away with "1 queued press wasn't
/// sent" (a plain notice the next repaint took away): it goes on the next Full, within its
/// own deadline.
#[test]
fn f16_a_take_behind_an_unanswered_full_goes_on_the_next_full() {
    let (mut host, mut pc_node, peer) = f16_following_a_new_host();
    let pressed = NOW + 6_600;
    let take = nonce(170);
    assert!(pc_node.turn(pressed, |device, turn| device.play_here_with_bounded_wait(take, turn)).is_empty());
    assert!(pc_node.device.play_here_pending(), "the take waits for the host's Full");

    let expired = NOW + crate::link::WAIT_MS;
    let effects = pc_node.turn(expired, |device, turn| device.poll(None, turn));
    assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words.contains("queued press"))),
        "the take is not swept away with the look: {effects:?}");
    assert!(pc_node.device.take_press_outcomes().iter().all(|effect| !matches!(effect,
        LiveEffect::PressRefused { nonce, .. } if *nonce == take)));
    assert!(pc_node.device.play_here_pending(), "still waiting, within its own deadline");
    assert_eq!(pc_node.device.bounded_take_deadline(), Some(pressed + crate::link::host::HELD_MS));

    // The next Full goes at once and is answered: the take asks for the queue.
    assert!(pc_node.device.looks_due(expired).contains(&(peer, Want::Full)));
    let LiveEffect::Send { peer: look, .. } = pc_node.turn(expired, |device, turn|
        device.ask(peer, LiveAsk::Look(Want::Full), nonce(172), turn)).unwrap() else { unreachable!() };
    let mut full = host.turn(expired, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, look.forward(&pc())), turn));
    let LiveEffect::Send { peer: full, .. } = take_send(&mut full) else { unreachable!() };
    let effects = pc_node.turn(expired + 50, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, full.forward(&phone())), turn));
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Send { peer, .. } if peer.nonce == take
        && matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Look(Want::Queue), _))))), "the queue is asked for: {effects:?}");
    assert!(!pc_node.device.play_here_pending());
}

/// F16: the same take, and the host never answers: at the take's own deadline core says why
/// (in words true also when the host answered busy or an earlier command was out),
/// with the reason recorded (so the notice stays until it is read), and nothing is left waiting.
#[test]
fn f16_a_take_whose_host_never_answers_says_why_with_its_reason() {
    let (_host, mut pc_node, peer) = f16_following_a_new_host();
    let pressed = NOW + 6_600;
    let take = nonce(170);
    pc_node.turn(pressed, |device, turn| device.play_here_with_bounded_wait(take, turn));
    let expired = NOW + crate::link::WAIT_MS;
    pc_node.turn(expired, |device, turn| device.poll(None, turn));
    assert!(pc_node.turn(expired, |device, turn| device.ask(peer, LiveAsk::Look(Want::Full), nonce(172), turn)).is_some());

    let deadline = pressed + crate::link::host::HELD_MS;
    assert!(pc_node.turn(deadline - 1, |device, turn| device.poll(None, turn)).is_empty());
    let effects = pc_node.turn(deadline, |device, turn| device.poll(None, turn));
    let words = words::take_timed_out("Pocket");
    assert_eq!(words, "Couldn't get the queue from Pocket in time, so nothing was moved. It may still be playing.");
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Say(said) if *said == words)), "{effects:?}");
    let said = pc_node.device.said(&words);
    assert_eq!(said.reason, Some(crate::link::notice::Reason::here("timed-out")));
    assert_eq!(said.about, Some(phone().device));
    assert!(matches!(&pc_node.device.take_press_outcomes()[..], [LiveEffect::PressRefused {
        nonce, reason: PressRefusalReason::Expired, announced: true, .. }] if *nonce == take));
    assert!(!pc_node.device.play_here_pending());
    assert_eq!(pc_node.device.bounded_take_deadline(), None);
    assert!(!pc_node.turn(deadline + 1, |device, turn| device.poll(None, turn))
        .iter().any(|effect| matches!(effect, LiveEffect::Say(_))), "said once");
}

/// F16 closing round (M1): while the host is live, nothing but the take's own deadline ends it.
/// The Full before it ends "not delivered" (the relay's word, a reconnect): the take is not
/// swept with the plain count, keeps waiting, and at its deadline says why once, with a reason.
#[test]
fn f16_a_take_behind_an_undelivered_full_keeps_to_its_own_deadline() {
    let (_host, mut pc_node, peer) = f16_following_a_new_host();
    let pressed = NOW + 6_600;
    let take = nonce(170);
    assert!(pc_node.turn(pressed, |device, turn| device.play_here_with_bounded_wait(take, turn)).is_empty());
    let effects = pc_node.turn(pressed + 100, |device, turn| device.delivery_on_turn(LINE, line::Reply {
        to: peer.place, nonce: nonce(171), delivery: line::Delivery::NotDelivered,
    }, turn));
    assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words.contains("queued press"))),
        "the take is not swept away with the look: {effects:?}");
    assert!(pc_node.device.take_press_outcomes().iter().all(|effect| !matches!(effect,
        LiveEffect::PressRefused { nonce, .. } if *nonce == take)), "the take is not refused");
    assert!(pc_node.device.play_here_pending(), "still waiting, within its own deadline");

    let deadline = pressed + crate::link::host::HELD_MS;
    let mut said = Vec::new();
    for at in [pressed + 200, NOW + crate::link::WAIT_MS, deadline - 1, deadline, deadline + 1, deadline + 5_000] {
        said.extend(pc_node.turn(at, |device, turn| device.poll(None, turn)).into_iter().filter_map(|effect| match effect {
            LiveEffect::Say(words) => Some(pc_node.device.said(&words)),
            LiveEffect::PressNotice(said) => Some(said),
            _ => None,
        }));
    }
    assert!(matches!(&said[..], [one] if one.reason.is_some() && one.about == Some(phone().device)),
        "one reasoned notice about the host: {said:?}");
    assert!(matches!(&pc_node.device.take_press_outcomes()[..], [LiveEffect::PressRefused {
        nonce, announced: true, .. }] if *nonce == take));
    assert!(!pc_node.device.play_here_pending());
}

/// F16 closing round (S3, S4): the same take once it has asked the host for the queue. Its own
/// ten seconds run out: "Couldn't get the queue from Pocket in time…", as before it was sent.
/// The host leaves the roster meanwhile: "Pocket can't be reached…", not "didn't answer".
#[test]
fn f16_a_sent_take_ends_in_words_for_what_ended_it() {
    for gone in [false, true] {
        let (mut host, mut pc_node, peer) = f16_following_a_new_host();
        let pressed = NOW + 6_600;
        let take = nonce(170);
        pc_node.turn(pressed, |device, turn| device.play_here_with_bounded_wait(take, turn));
        let expired = NOW + crate::link::WAIT_MS;
        pc_node.turn(expired, |device, turn| device.poll(None, turn));
        let LiveEffect::Send { peer: look, .. } = pc_node.turn(expired, |device, turn|
            device.ask(peer, LiveAsk::Look(Want::Full), nonce(172), turn)).unwrap() else { unreachable!() };
        let mut full = host.turn(expired, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, look.forward(&pc())), turn));
        let LiveEffect::Send { peer: full, .. } = take_send(&mut full) else { unreachable!() };
        let effects = pc_node.turn(expired + 50, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, full.forward(&phone())), turn));
        assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Send { peer, .. } if peer.nonce == take)), "sent: {effects:?}");
        let (effects, words) = if gone {
            (pc_node.device.places(LINE, PlaceList::new(vec![pc()]).unwrap(), expired + 100), words::cannot_be_reached_to_move("Pocket"))
        } else {
            let deadline = pressed + crate::link::host::HELD_MS;
            (pc_node.turn(deadline, |device, turn| device.poll(None, turn)), words::take_timed_out("Pocket"))
        };
        let said: Vec<_> = effects.iter().filter_map(|effect| match effect {
            LiveEffect::Say(words) => Some(pc_node.device.said(words)),
            _ => None,
        }).collect();
        assert!(matches!(&said[..], [one] if one.words == words && one.reason.is_some() && one.about == Some(phone().device)),
            "gone {gone}: {said:?}");
    }
}

/// F16 third closing round (M5): a take already sent, or loading, when its line closes ends
/// with ONE notice scoped to that line's account ("can't be reached", a reason that says so),
/// never a plain Say that a later account could be shown.
#[test]
fn f16_a_sent_or_loading_take_ends_scoped_when_its_line_closes() {
    for loading in [false, true] {
        let (mut host, mut pc_node, peer) = f16_following_a_new_host();
        let pressed = NOW + 6_600;
        let take = nonce(170);
        pc_node.turn(pressed, |device, turn| device.play_here_with_bounded_wait(take, turn));
        let expired = NOW + crate::link::WAIT_MS;
        pc_node.turn(expired, |device, turn| device.poll(None, turn));
        let LiveEffect::Send { peer: look, .. } = pc_node.turn(expired, |device, turn|
            device.ask(peer, LiveAsk::Look(Want::Full), nonce(172), turn)).unwrap() else { unreachable!() };
        let mut full = host.turn(expired, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, look.forward(&pc())), turn));
        let LiveEffect::Send { peer: full, .. } = take_send(&mut full) else { unreachable!() };
        let mut effects = pc_node.turn(expired + 50, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, full.forward(&phone())), turn));
        let LiveEffect::Send { peer: pull, .. } = take_send(&mut effects) else { panic!("sent: {effects:?}") };
        assert_eq!(pull.nonce, take);
        if loading {
            let mut answer = host.turn(expired + 60, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, pull.forward(&pc())), turn));
            let LiveEffect::Send { peer: answer, .. } = take_send(&mut answer) else { unreachable!() };
            let effects = pc_node.turn(expired + 70, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, answer.forward(&phone())), turn));
            assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::LoadPull { .. })), "loading: {effects:?}");
        }
        let effects = pc_node.device.close(LINE, expired + 100);
        let notices: Vec<_> = effects.iter().filter_map(|effect| match effect {
            LiveEffect::ScopedRefusal(refusal) => Some(refusal),
            _ => None,
        }).collect();
        assert!(matches!(&notices[..], [one] if one.said.words == words::cannot_be_reached_to_move("Pocket")
            && one.said.reason == Some(crate::link::notice::Reason::server("device-gone"))
            && one.said.take_end && one.account_generation == LINE.account_generation), "loading {loading}: {effects:?}");
        assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Say(_))), "loading {loading}: {effects:?}");
    }
}

/// F16 second closing round (rule 5): one take at a time. "This computer" pressed again while
/// the take is out to the host is that take: replaced by it, with no words of its own. And
/// (rule 4) a host that answers the take with no state is not said to have not answered.
#[test]
fn f16_a_second_take_while_one_is_out_is_that_take() {
    let (mut host, mut pc_node, peer) = f16_following_a_new_host();
    let pressed = NOW + 6_600;
    let take = nonce(170);
    pc_node.turn(pressed, |device, turn| device.play_here_with_bounded_wait(take, turn));
    let expired = NOW + crate::link::WAIT_MS;
    pc_node.turn(expired, |device, turn| device.poll(None, turn));
    let LiveEffect::Send { peer: look, .. } = pc_node.turn(expired, |device, turn|
        device.ask(peer, LiveAsk::Look(Want::Full), nonce(172), turn)).unwrap() else { unreachable!() };
    let mut full = host.turn(expired, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, look.forward(&pc())), turn));
    let LiveEffect::Send { peer: full, .. } = take_send(&mut full) else { unreachable!() };
    let effects = pc_node.turn(expired + 50, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, full.forward(&phone())), turn));
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Send { peer, .. } if peer.nonce == take)), "sent: {effects:?}");
    pc_node.device.take_press_outcomes();
    let again = nonce(173);
    let effects = pc_node.turn(expired + 60, |device, turn| device.play_here_with_bounded_wait(again, turn));
    assert!(effects.is_empty(), "{effects:?}");
    assert!(matches!(&pc_node.device.take_press_outcomes()[..], [LiveEffect::PressRefused {
        nonce, reason: PressRefusalReason::Superseded, announced: false, .. }] if *nonce == again));
    assert!(pc_node.device.bounded_take_under_way(peer), "the first take is still out");

    let sent = pc_node.device.peer_mut(peer).and_then(|peer| peer.look.take()).expect("the take's ask");
    let Purpose::Pull { player, name, continuing, took_ms, wait_until } = sent.purpose else { panic!("a pull") };
    let mut out = Vec::new();
    pc_node.turn(expired + 70, |device, turn| device.pull_reply(sent.id, sent.sent_ms, (took_ms, wait_until), player, name,
        continuing, None, turn, &mut out));
    let said: Vec<_> = out.iter().filter_map(|effect| match effect {
        LiveEffect::Say(words) => Some(pc_node.device.said(words)),
        _ => None,
    }).collect();
    assert!(matches!(&said[..], [one] if one.words == words::answered_without_queue("Pocket") && one.reason.is_some()), "{said:?}");
}

/// F16 second closing round (M3): the line closes while a take waits. The take ends in the
/// same batch, refused and announced, with its one notice scoped to the account (as a retired
/// refusal is: never shown to another account), and no deadline is owed without a session.
#[test]
fn f16_a_line_closing_while_a_take_waits_says_why_at_once() {
    let (_host, mut pc_node, _peer) = f16_following_a_new_host();
    let pressed = NOW + 6_600;
    let take = nonce(170);
    pc_node.turn(pressed, |device, turn| device.play_here_with_bounded_wait(take, turn));
    let effects = pc_node.device.close(LINE, pressed + 500);
    let notices: Vec<_> = effects.iter().filter_map(|effect| match effect {
        LiveEffect::ScopedRefusal(refusal) => Some(refusal),
        _ => None,
    }).collect();
    assert!(matches!(&notices[..], [one] if one.said.words == words::cannot_be_reached_to_move("Pocket")
        && one.said.reason.is_some() && one.said.about == Some(phone().device)
        && one.account_generation == LINE.account_generation), "{effects:?}");
    assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words.contains("queued press"))));
    assert!(pc_node.device.take_press_outcomes().iter().any(|effect| matches!(effect,
        LiveEffect::PressRefused { nonce, announced: true, .. } if *nonce == take)));
    assert_eq!(pc_node.device.bounded_take_deadline(), None, "no deadline without a session");

    // Offline, nothing comes back due at once: one turn at the close's time settles what the
    // host rule owes, and no deadline at or before now is armed again (Windows' 1 ms loop).
    let closed = pressed + 500;
    let again = pc_node.turn(closed, |device, turn| device.poll(Some(nonce(171)), turn));
    assert!(!again.iter().any(|effect| matches!(effect, LiveEffect::Say(_) | LiveEffect::ScopedRefusal(_))), "{again:?}");
    assert_eq!(pc_node.device.bounded_take_deadline(), None);
    assert!(pc_node.device.next_deadline_ms().is_none_or(|at| at > closed), "{:?}", pc_node.device.next_deadline_ms());
}

/// A PC following a phone host whose music it has just been given, with its first Full of that
/// host out at `NOW` and unanswered.
fn f16_following_a_new_host() -> (Node, Node, LivePeer) {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let act = host.host_here();
    pc_node.word(Some((host.me(), act)), 0);
    let peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    assert!(pc_node.turn(NOW, |device, turn| device.ask(peer, LiveAsk::Look(Want::Full), nonce(171), turn)).is_some());
    (host, pc_node, peer)
}

/// F16 fourth closing round (M7): a take refused at the press itself ends with nothing moved,
/// and its notice is typed a take's end like every other (so it goes when this computer plays).
fn f16_take_refused_at_the_press(node: &mut Node, effects: &[LiveEffect]) -> crate::link::notice::Said {
    let [LiveEffect::Say(words)] = effects else { panic!("one notice: {effects:?}") };
    node.device.said(words)
}

#[test]
fn f16_a_take_refused_at_the_press_for_its_host_not_live_is_a_take_end() {
    let (_host, mut pc_node, _peer) = f16_following_a_new_host();
    let effects = pc_node.device.play_here_with_bounded_wait(nonce(170),
        &mut LiveTurn { now_ms: NOW + 10, player: &mut pc_node.player, authorized: &|_, _| false });
    let said = f16_take_refused_at_the_press(&mut pc_node, &effects);
    assert_eq!(said.words, words::cannot_be_reached_to_move("Pocket"));
    assert!(said.take_end && said.reason.is_some(), "{said:?}");
}

#[test]
fn f16_a_take_refused_at_the_press_with_no_host_selected_is_a_take_end() {
    let (_host, mut pc_node, _peer) = f16_following_a_new_host();
    pc_node.device.places(LINE, PlaceList::new(vec![pc()]).unwrap(), NOW + 5);
    let effects = pc_node.turn(NOW + 10, |device, turn| device.play_here_with_bounded_wait(nonce(170), turn));
    let said = f16_take_refused_at_the_press(&mut pc_node, &effects);
    assert!(said.take_end && said.reason.is_some(), "{said:?}");
}

#[test]
fn f16_a_take_refused_at_the_press_for_a_full_queue_is_a_take_end() {
    let (_host, mut pc_node, peer) = f16_following_a_new_host();
    for n in 0..crate::link::steer::MOST_PRESSED {
        let out = pc_node.turn(NOW + 10, |device, turn| device.pause_row(peer, nonce(180 + n as u8), turn));
        assert!(out.is_empty(), "press {n} waits: {out:?}");
    }
    let effects = pc_node.turn(NOW + 20, |device, turn| device.play_here_with_bounded_wait(nonce(170), turn));
    let said = f16_take_refused_at_the_press(&mut pc_node, &effects);
    assert_eq!(said.words, words::steering_presses_full("Pocket"));
    assert!(said.take_end && said.reason.is_some(), "{said:?}");
}

/// F16 fourth closing round (M7, point 4): a take's end that comes while this computer already
/// plays what the take was for (its host moved the music here meanwhile) is not said: "nothing
/// was moved" would contradict what it plays. (Already so: the move makes this computer the
/// host, and the waiting take ends as replaced by that, without words.)
#[test]
fn f16_a_take_end_after_its_host_moved_the_music_here_is_not_said() {
    let (mut host, mut pc_node, peer) = f16_following_a_new_host();
    let pressed = NOW + 6_600;
    pc_node.turn(pressed, |device, turn| device.play_here_with_bounded_wait(nonce(170), turn));
    // The phone moves its music onto the PC (Play on the PC, one-host: PlayThis).
    let adopt = Adopt::fitted(&["t1".to_string(), "t2".to_string()], 0, 0, 0.0, "Tapped").unwrap().0;
    let payload = by_hand(Command::Adopt(adopt), pc_node.against(), 3, pressed + 150);
    let message = ToPeer { to: pc().place, nonce: nonce(175), kind: PeerKind::Ask, number: Some(RequestId::new(40).unwrap()), payload };
    let marked = MarkedPeer::at_ingress(LINE, message.forward(&phone()));
    let effects = pc_node.turn(pressed + 150, |device, turn| device.receive(marked, turn));
    let (id, _) = work(&effects);
    pc_node.turn(pressed + 160, |device, turn| device.finish(id, &LibraryHere, &[], turn));
    assert!(pc_node.player.facts.playing, "the PC plays what the phone moved");
    // The take reaches its deadline: nothing is said.
    let effects = pc_node.turn(pressed + crate::link::host::HELD_MS, |device, turn| device.poll(None, turn));
    assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words.contains("nothing was moved"))),
        "{effects:?}");
    // Replaced by this computer being the host (TakeEnd::HostHere), without words.
    let outcomes = pc_node.device.take_press_outcomes();
    assert!(outcomes.iter().any(|effect| matches!(effect, LiveEffect::PressRefused { nonce: key, reason: PressRefusalReason::Superseded, .. }
        if *key == nonce(170))), "{outcomes:?}");
    let _ = (peer, &mut host);
}

/// C62 (x18's plain race, A3-c4): a deliberate start pressed here that the server named the
/// host for a moment, then the phone, lost the race. Until a naming has stood `OWED_HOLD_MS`
/// (2 s) it is not "had the music": the PC says the music moved, instead of nothing (the
/// "Moving what's playing to this PC…" line used just to time out). For each start pressed
/// here: "This computer" and Play here (a take, through `took`), and "Play on this computer"
/// (the offer, `activated(true, …)`). (A start of the PC's own music, a double-click, is not a
/// deliberate start in core, `activated(false, …)`: outside this rule, as before.)
#[test]
fn c62_a_start_named_the_host_for_under_two_seconds_then_beaten_says_so() {
    let starts: [(&str, fn(&mut LiveDevice) -> Act); 2] = [
        ("a take", |device| {
            device.took(false, NOW, phone().device, NOW);
            device.host_rule().unwrap().act().unwrap()
        }),
        ("the offer", |device| device.activated(true, false, NOW).unwrap()),
    ];
    for (what, start) in starts {
        for stood in [0, 100, 500, 1_900] {
            let (stop, said) = stopped_by_a_start_elsewhere(start, Some(stood));
            assert!(stop.lost, "{what}, named for {stood} ms: {stop:?}");
            assert!(matches!(&said[..], [LiveEffect::Say(words)] if words == "Playback has moved to another device."), "{what}, {stood} ms: {said:?}");
        }
        // Named for 2 s or more, it had the music: a later start elsewhere is what someone
        // asked for, and nothing is said (C56).
        for stood in [crate::link::host::OWED_HOLD_MS, 2_100, 60_000] {
            let (stop, said) = stopped_by_a_start_elsewhere(start, Some(stood));
            assert!(!stop.lost && said.is_empty(), "{what}, named for {stood} ms: {stop:?} {said:?}");
        }
    }
}

/// C62: this PC gives its own music to the phone (Connect, "Play on Pocket") within 2 s of
/// being named the host: the stop the words bring is its own move, and nothing is said.
#[test]
fn c62_the_pcs_own_give_soon_after_being_named_says_nothing() {
    let mut pc_node = host_node();
    let mut phone_node = Node::new(&phone(), vec![pc(), tablet()], Mode::OneHost);
    pc_node.word(Some((phone().device, Act::new(7).unwrap())), 0);
    let pc_act = pc_node.device.activated(true, false, NOW).unwrap();
    pc_node.player.sound();
    pc_node.device.host_sounding(true);
    let seq = pc_node.report().unwrap();
    pc_node.word(Some((pc().device, pc_act)), seq);
    phone_node.word(Some((pc().device, pc_act)), 0);
    let phone_peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    let look = pc_node.turn(NOW, |device, turn| device.ask(phone_peer, LiveAsk::Look(Want::Brief), nonce(60), turn)).unwrap();
    let mut reply = phone_node.receive(&pc(), look);
    pc_node.receive(&phone(), reply.remove(0));
    // 300 ms after being named, the person gives the music to the phone.
    let gave = pc_node.turn(NOW + 300, |device, turn| device.choose(phone_peer, false, nonce(61), turn));
    assert!(gave.iter().any(|effect| matches!(effect, LiveEffect::Send { .. })), "{gave:?}");
    // The phone sounds and the judge names it, 500 ms after the PC was named.
    pc_node.word_at(Some((phone().device, Act::new(99).unwrap())), seq, false, NOW + 500);
    let claims = pc_node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    let (stop, said) = pc_node.turn(NOW + 500, |device, turn| device.host_turn(turn, &latest)).expect("stopped by the word");
    assert_eq!(stop.act, pc_act);
    assert!(!stop.lost && said.is_empty(), "{stop:?} {said:?}");
}

/// C62: the line drops while the naming is younger than 2 s: the naming did not stand, and a
/// later word naming the phone (on the new line) is a race lost, said. One that stood 2 s before
/// the line dropped had the music, and stays silent.
#[test]
fn c62_a_naming_cut_short_by_the_line_dropping_did_not_stand() {
    for (stood_before_drop, lost) in [(500, true), (1_900, true), (2_500, false)] {
        let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
        pc_node.word(Some((phone().device, Act::new(7).unwrap())), 0);
        pc_node.device.took(false, NOW, phone().device, NOW);
        let act = pc_node.act().unwrap();
        pc_node.player.sound();
        pc_node.device.host_sounding(true);
        let seq = pc_node.report().unwrap();
        pc_node.word(Some((pc().device, act)), seq);
        // The line closes, and a new one comes up.
        let at = NOW + stood_before_drop;
        pc_node.turn(at, |device, _| device.host_heard(Heard::Closed(LINE), at));
        pc_node.turn(at + 3_000, |device, _| device.host_heard(Heard::Ready(LINE), at + 3_000));
        pc_node.word_at(Some((phone().device, Act::new(99).unwrap())), seq, false, at + 3_000);
        let claims = pc_node.claims.clone();
        let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
        let stopped = pc_node.turn(at + 3_000, |device, turn| device.host_turn(turn, &latest));
        let (stop, said) = stopped.unwrap_or_else(|| panic!("stopped by the word after a drop at {stood_before_drop} ms"));
        assert_eq!(stop.lost, lost, "naming stood {stood_before_drop} ms before the line dropped: {stop:?}");
        assert_eq!(said.is_empty(), !lost, "{said:?}");
    }
}

/// C62: "This computer" pressed twice in quick succession is one take (the second press is that
/// take, F16 rule 5). The take loads, sounds, is named the host for 300 ms and loses to a start
/// on the phone: "Playback has moved to another device." is said once, and nothing else.
#[test]
fn c62_two_quick_presses_of_this_computer_then_beaten_say_it_once() {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let phone_act = host.host_here();
    pc_node.word(Some((host.me(), phone_act)), 0);
    assert!(pc_node.turn(NOW, |device, turn| device.play_here_with_bounded_wait(nonce(170), turn)).is_empty());
    assert!(pc_node.turn(NOW + 150, |device, turn| device.play_here_with_bounded_wait(nonce(172), turn)).is_empty());
    let at = NOW + 300;
    let peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    let LiveEffect::Send { peer: look, .. } = pc_node.turn(at, |device, turn|
        device.ask(peer, LiveAsk::Look(Want::Full), nonce(171), turn)).unwrap() else { unreachable!() };
    let mut full = host.turn(at, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, look.forward(&pc())), turn));
    let LiveEffect::Send { peer: full, .. } = take_send(&mut full) else { unreachable!() };
    let mut effects = pc_node.turn(at, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, full.forward(&phone())), turn));
    let LiveEffect::Send { peer: ask, .. } = take_send(&mut effects) else { unreachable!() };
    let mut answer = host.turn(at, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, ask.forward(&pc())), turn));
    let LiveEffect::Send { peer: answer, .. } = take_send(&mut answer) else { unreachable!() };
    let loading = pc_node.turn(at, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, answer.forward(&phone())), turn));
    let id = loading.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).expect("one take, loading");
    let took = pc_node.turn(at + 50, |device, turn| device.finish_pull(id, &LibraryHere, turn));
    assert!(!took.iter().any(|effect| matches!(effect, LiveEffect::Say(_))), "{took:?}");
    let act = pc_node.act().expect("the take is this PC's activation");
    pc_node.player.sound();
    pc_node.device.host_sounding(true);
    let seq = pc_node.report().unwrap();
    pc_node.word_at(Some((pc().device, act)), seq, false, at + 100);
    pc_node.word_at(Some((phone().device, Act::new(99).unwrap())), seq, false, at + 400);
    let claims = pc_node.claims.clone();
    let latest = move |_: LineId, a: Act, _| claims.iter().find(|(known, _)| *known == a).map(|(_, seq)| *seq);
    let (stop, said) = pc_node.turn(at + 400, |device, turn| device.host_turn(turn, &latest)).expect("stopped by the word");
    assert!(stop.lost, "{stop:?}");
    assert!(matches!(&said[..], [LiveEffect::Say(words)] if words == "Playback has moved to another device."), "{said:?}");
    let after = pc_node.turn(at + 6_000, |device, turn| device.poll(None, turn));
    assert!(!after.iter().any(|effect| matches!(effect, LiveEffect::Say(_))), "{after:?}");
}

/// MARK 2: "This computer" pressed with the phone the host, carried to the end (the Full look
/// the take waits for, the queue asked for and loaded), with the phone's player naming `list`.
/// What the phone sends is as before: no list in its queue. Returns the list the PC's take
/// carried out with.
fn mark2_taken_list(list: Option<SourceList>) -> Option<SourceList> {
    let mut host = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let mut pc_node = Node::new(&pc(), vec![phone()], Mode::OneHost);
    host.device.enable_applied_list();
    pc_node.device.enable_applied_list();
    host.player.applied_source = list;
    let act = host.host_here();
    pc_node.word(Some((host.me(), act)), 0);
    assert!(pc_node.turn(NOW, |device, turn| device.play_here_with_bounded_wait(nonce(170), turn)).is_empty());
    let peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    let LiveEffect::Send { peer: look, .. } = pc_node.turn(NOW, |device, turn|
        device.ask(peer, LiveAsk::Look(Want::Full), nonce(171), turn)).unwrap() else { unreachable!() };
    let mut full = host.turn(NOW, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, look.forward(&pc())), turn));
    let LiveEffect::Send { peer: full, .. } = take_send(&mut full) else { unreachable!() };
    let mut asked = pc_node.turn(NOW, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, full.forward(&phone())), turn));
    let LiveEffect::Send { peer: ask, .. } = take_send(&mut asked) else { unreachable!() };
    let mut answer = host.turn(NOW, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, ask.forward(&pc())), turn));
    let LiveEffect::Send { peer: answer, .. } = take_send(&mut answer) else { unreachable!() };
    let sent = String::from_utf8_lossy(answer.payload.bytes()).into_owned();
    assert!(sent.contains(r#""queue""#) && !sent.contains(r#""list""#), "the queue handed over is as before: {sent}");
    let loading = pc_node.turn(NOW, |device, turn| device.receive(MarkedPeer::at_ingress(LINE, answer.forward(&phone())), turn));
    let id = loading.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).expect("the queue is loading");
    pc_node.turn(NOW, |device, turn| device.finish_pull(id, &LibraryHere, turn));
    assert!(host.player.applies.is_empty(), "the phone carried nothing out");
    match pc_node.player.applies.last() {
        Some((Command::Adopt(adopt) | Command::AdoptPaused(adopt), Who::Here)) => adopt.list.clone(),
        other => panic!("the take did not load: {other:?}"),
    }
}

/// MARK 2: taken from a host whose state names a list (an album, a playlist, Songs,
/// Downloads), the queue here is that list's, as the list mark showed it while following.
#[test]
fn mark2_a_take_from_a_host_carries_the_list_its_state_names() {
    for list in [SourceList::Album { id: "evening".into() }, SourceList::Playlist { id: "twice".into() },
        SourceList::Songs, SourceList::Downloads]
    {
        assert_eq!(mark2_taken_list(Some(list.clone())), Some(list));
    }
}

/// MARK 2: a host whose state names no list gives none, as today.
#[test]
fn mark2_a_take_from_a_host_naming_no_list_carries_none() {
    assert_eq!(mark2_taken_list(None), None);
}

/// MARK 2: the hand-over the other way (the host gives its music with `give`) is unchanged:
/// the adopt it sends names no list, though its own player names one.
#[test]
fn mark2_a_give_still_names_no_list() {
    let mut a = host_node();
    let mut b = Node::new(&phone(), vec![pc()], Mode::OneHost);
    a.device.enable_applied_list();
    b.device.enable_applied_list();
    a.player.applied_source = Some(SourceList::Album { id: "evening".into() });
    let a_act = a.host_here();
    b.word(Some((pc().device, a_act)), 0);
    look(&mut a, &mut b, 130);
    let b_peer = LivePeer { line: LINE, place: phone().place, device: phone().device };
    let give = a.turn(NOW, |device, turn| device.give(b_peer, nonce(131), turn)).expect("an adopt is sent");
    let LiveEffect::Send { peer: asked, .. } = &give else { unreachable!() };
    let sent = String::from_utf8_lossy(asked.payload.bytes()).into_owned();
    assert!(sent.contains(r#""adopt""#) && !sent.contains(r#""list""#), "{sent}");
    let (id, _) = work(&b.receive(&pc(), give));
    b.finish(id);
    assert!(matches!(b.player.applies.last(), Some((Command::Adopt(adopt) | Command::AdoptPaused(adopt), _)) if adopt.list.is_none()),
        "{:?}", b.player.applies);
}

/// MARK-L: a host playing from Liked songs or an artist's "All songs" names that list to its
/// follower; a start from the follower names it to the host; a take carries it.
#[test]
fn markl_liked_and_artist_songs_go_between_devices() {
    for key in ["liked", "artist-songs:marrow"] {
        let list = SourceList::from_route_key(key).unwrap_or_else(|| panic!("{key} is named"));
        let (mut host, mut follower, id, _) = follower_with_host();
        host.device.enable_applied_list();
        follower.device.enable_applied_list();
        host.player.applied_source = Some(list.clone());
        let look = follower.turn(NOW, |device, turn| device.ask(id, LiveAsk::Look(Want::Full), nonce(92), turn)).unwrap();
        let full = host.receive(&phone(), look).remove(0);
        follower.receive(&pc(), full);
        let against = follower.device.view(NOW, &|_, _| true).unwrap().against;
        assert_eq!(follower.device.remote_player_facts(id, against, NOW, &|_, _| true).list, Some(list.clone()), "{key}: the host's list");
        let start = follower.turn(NOW + 1, |device, turn|
            device.play_from(&["hill".into(), "bay".into()], 0, "Evening", Some(list.clone()), nonce(93), turn)).unwrap();
        let work_effects = host.receive_at(&phone(), start.into_iter().next().unwrap(), NOW + 2);
        let (ask, _) = work(&work_effects);
        let done = host.turn(NOW + 3, |device, turn| device.finish(ask, &LibraryHere, &[], turn));
        assert_eq!(answer(&done), Some(LiveAnswer::Done));
        assert_eq!(host.player.applied_source, Some(list.clone()), "{key}: a start names it");
        assert_eq!(mark2_taken_list(Some(list.clone())), Some(list), "{key}: a take carries it");
    }
}

/// A phone that follows a PC playing "hill", with "bay" (queued by hand), "delta", "cedar" and
/// "river" to come and more beyond what a Full carries, 42 s in; the view it has painted.
fn followed_queue() -> (Node, Node, RemoteView) {
    let mut there = Node::new(&pc(), vec![phone()], Mode::OneHost);
    let mut own = Node::new(&phone(), vec![pc()], Mode::OneHost);
    let act = there.host_here();
    there.player.full = Some(Full {
        position: 42.0, now: Some(song("hill")),
        queue: vec![Entry { queued: true, ..song("bay") }, song("delta"), song("cedar"), song("river")],
        more: 300, context: "Evening".into(), volume: 0.75, ..Full::default()
    });
    own.word(Some((there.me(), act)), 0);
    look(&mut own, &mut there, 200);
    let shown = own.device.view(NOW, &|_, _| true).unwrap();
    (there, own, shown)
}

/// What the offer standing at `at` plays here: the view names it, and taking it gives the same.
fn offered(own: &mut Node, at: u64, words: &str) -> Option<(Vec<String>, usize, usize, f64, String)> {
    let view = own.device.host_view(at, &|_, _| true).unwrap();
    assert_eq!((view.trouble.as_str(), view.offer.as_str()), (words, "Play on this phone"));
    let plays = |play: super::one_host::OfferPlay| (play.songs, play.index, play.queued, play.position, play.context);
    let named = view.offer_play.map(plays);
    let taken = own.turn(at, |device, turn| device.host_take_offer(turn.now_ms)).expect("the offer stands").play.map(plays);
    assert_eq!(taken, named, "the view names what is played");
    taken
}

fn ids(songs: &[&str]) -> Vec<String> {
    songs.iter().map(|id| (*id).to_string()).collect()
}

/// L28b: a song of the host's QUEUE tapped here, and the host doesn't answer: "Play on this
/// phone" plays that song and those after it, from the queue on the screen, not this
/// device's own last queue. The one queued by hand that it jumps over stays next.
#[test]
fn the_offer_after_a_song_of_the_hosts_queue_plays_it_and_those_after_it() {
    let (_, mut own, shown) = followed_queue();
    let mut sent = own.turn(NOW, |device, turn| device.press_on_player(Some(&shown), Press::Jump(1), nonce(201), turn));
    let LiveEffect::Send { peer: jump, .. } = take_send(&mut sent) else { unreachable!() };
    assert!(matches!(LiveAsk::read(&jump.payload), Some((LiveAsk::Do { command: Command::Jump { at: 1, ref id }, .. }, _)) if id == "delta"));
    own.turn(NOW + 5_000, |device, turn| device.poll(None, turn));
    assert_eq!(offered(&mut own, NOW + 5_001, "Den isn't answering."),
        Some((ids(&["delta", "bay", "cedar", "river"]), 0, 1, 0.0, "Evening".into())));
}

/// L28s: songs queued by hand that haven't played yet stay next after the song tapped, as a tap
/// on the host itself leaves them: jumped over, or tapped among them. Those of the list that are
/// jumped over are passed by.
#[test]
fn the_offer_keeps_the_songs_queued_by_hand_next() {
    let rows: [(usize, &[&str], usize); 5] = [
        (0, &["copper", "lantern", "four", "two", "three"], 1),
        (1, &["lantern", "copper", "four", "two", "three"], 1),
        (2, &["four", "copper", "lantern", "two", "three"], 2),
        (3, &["two", "copper", "lantern", "three"], 2),
        (4, &["three", "copper", "lantern"], 2),
    ];
    for (at, songs, queued) in rows {
        let (mut there, mut own, _) = followed_queue();
        let by_hand = |id: &str| Entry { queued: true, ..song(id) };
        there.player.facts.queue_number += 1;
        there.player.full = Some(Full {
            now: Some(song("one")), queue: vec![by_hand("copper"), by_hand("lantern"), song("four"), song("two"), song("three")],
            context: "Evening".into(), volume: 0.75, ..Full::default()
        });
        look(&mut own, &mut there, 202);
        let shown = own.device.view(NOW, &|_, _| true).unwrap();
        let mut sent = own.turn(NOW, |device, turn| device.press_on_player(Some(&shown), Press::Jump(at), nonce(201), turn));
        take_send(&mut sent);
        own.turn(NOW + 5_000, |device, turn| device.poll(None, turn));
        assert_eq!(offered(&mut own, NOW + 5_001, "Den isn't answering."),
            Some((ids(songs), 0, queued, 0.0, "Evening".into())), "row {at} tapped");
    }
}

/// After a plain Play the offer plays what the screen shows: the host's song, from the place
/// last heard, and the queue after it, with those queued by hand still so.
#[test]
fn the_offer_after_a_plain_play_plays_the_song_shown_and_the_queue_after_it() {
    let (_, mut own, _) = followed_queue();
    let mut sent = own.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(201), turn));
    take_send(&mut sent);
    own.turn(NOW + 5_000, |device, turn| device.poll(None, turn));
    assert_eq!(offered(&mut own, NOW + 5_001, "Den isn't answering."),
        Some((ids(&["hill", "bay", "delta", "cedar", "river"]), 0, 1, 42.0, "Evening".into())));
}

/// The host silent so long that its queue is only shown as old: a song tapped there can't be
/// sent, and the offer is still of that song.
#[test]
fn a_song_tapped_in_an_old_view_of_the_queue_is_what_the_offer_plays() {
    let (_, mut own, _) = followed_queue();
    let at = NOW + FRESH_MS + 1;
    let old = own.device.view(at, &|_, _| true).unwrap();
    assert!(old.stale);
    let pressed = own.turn(at, |device, turn| device.press_on_player(Some(&old), Press::Jump(2), nonce(201), turn));
    assert!(sends(&pressed).is_empty(), "{pressed:?}");
    assert_eq!(offered(&mut own, at, "Den couldn't do that."), Some((ids(&["cedar", "bay", "river"]), 0, 1, 0.0, "Evening".into())));
}

/// The queue kept here no longer has the song that was tapped: that song alone, never another.
/// Nothing was ever heard of the host's queue: a plain Play's offer is this device's own player.
#[test]
fn the_offer_when_the_kept_queue_does_not_help() {
    let (mut there, mut own, shown) = followed_queue();
    there.player.facts.queue_number += 1;
    there.player.full = Some(Full { now: Some(song("lake")), queue: vec![song("moor")], volume: 0.75, ..Full::default() });
    look(&mut own, &mut there, 202);
    let pressed = own.turn(NOW, |device, turn| device.press_on_player(Some(&shown), Press::Jump(1), nonce(201), turn));
    assert!(sends(&pressed).is_empty(), "a row of a queue that has gone: {pressed:?}");
    assert_eq!(offered(&mut own, NOW, "Den couldn't do that."), Some((ids(&["delta"]), 0, 0, 0.0, String::new())));

    let mut own = Node::new(&phone(), vec![pc()], Mode::OneHost);
    own.word(Some((pc().device, Act::new(7).unwrap())), 0);
    own.turn(NOW, |device, turn| device.press(None, Press::Play(true), nonce(203), turn));
    own.turn(NOW + 5_000, |device, turn| device.poll(None, turn));
    assert_eq!(offered(&mut own, NOW + 5_001, "Den isn't answering."), None);
}

/// A paused host that can't be started from elsewhere, and a song of its queue tapped: the
/// words come at once, and the offer is of that song.
#[test]
fn the_offer_of_a_host_that_cannot_be_started_plays_the_song_tapped() {
    let (mut there, mut own, _) = followed_queue();
    there.player.can_start = false;
    there.player.facts.playing = false;
    there.player.facts.sounding_queue = None;
    there.device.rule.moved();
    look(&mut own, &mut there, 202);
    let shown = own.device.view(NOW, &|_, _| true).unwrap();
    let pressed = own.turn(NOW, |device, turn| device.press_on_player(Some(&shown), Press::Jump(3), nonce(201), turn));
    assert!(sends(&pressed).is_empty(), "{pressed:?}");
    let taken = own.turn(NOW, |device, turn| device.host_take_offer(turn.now_ms)).expect("the offer").play.expect("the song tapped");
    assert_eq!((taken.songs, taken.index, taken.queued), (ids(&["river", "bay"]), 0, 1));
}

/// PLAY-ANY-START: Play on an album, on the device that follows, tells the host that the list was
/// asked for, and the host's app hears it: in the look-up and when it is to play. A song tapped in
/// the same list doesn't say so, and nothing else about the two is different.
#[test]
fn a_pressed_list_says_so_and_a_tapped_song_does_not() {
    let pressed = |list: bool| {
        let (mut host, mut follower, id, _) = follower_with_host();
        let look = follower.turn(NOW, |device, turn| device.ask(id, LiveAsk::Look(Want::Full), nonce(92), turn)).unwrap();
        let full = host.receive(&phone(), look).remove(0);
        follower.receive(&pc(), full);
        let songs = ids(&["hill", "bay"]);
        let start = follower.turn(NOW + 1, |device, turn| if list {
            device.play_list(&songs, 0, "Evening", None, nonce(93), turn)
        } else {
            device.play_from(&songs, 0, "Evening", None, nonce(93), turn)
        }).unwrap();
        let said: serde_json::Value = serde_json::from_slice(sends(&start)[0].payload.bytes()).unwrap();
        let (ask, lookup) = work(&host.receive_at(&phone(), start.into_iter().next().unwrap(), NOW + 2));
        assert!(matches!(&lookup, Command::Adopt(adopt) if adopt.any_start == list), "the look-up, list: {list}: {lookup:?}");
        let done = host.turn(NOW + 3, |device, turn| device.finish(ask, &LibraryHere, &[], turn));
        assert_eq!(answer(&done), Some(LiveAnswer::Done));
        assert!(matches!(host.player.applies.last(), Some((Command::Adopt(adopt), Who::Elsewhere)) if adopt.any_start == list),
            "the player, list: {list}: {:?}", host.player.applies.last());
        said
    };
    let (song, mut list) = (pressed(false), pressed(true));
    assert_eq!(song["do"], "play_this");
    assert_eq!(song["with"].get("any_start"), None);
    assert_eq!(list["with"].as_object_mut().unwrap().remove("any_start"), Some(serde_json::json!(true)));
    assert_eq!(list, song);
}

/// Play on an album goes to a host that doesn't answer: the offer to play it here says too that
/// the list was asked for, in the view and as it is taken, also with a plain Play pressed after
/// it. For a song tapped in that list, or in the host's queue, it doesn't.
#[test]
fn the_offer_of_a_pressed_list_says_that_the_list_was_asked_for() {
    for (own, there) in [(phone(), pc()), (pc(), phone())] {
        for (press, says) in [("list", true), ("list, then Play", true), ("song", false), ("row", false)] {
            let (_, mut follower, _) = silent_host(&own, &there);
            let songs = ids(&["lake", "moor"]);
            let shown = follower.device.view(NOW, &|_, _| true).unwrap();
            follower.turn(NOW, |device, turn| match press {
                "song" => device.play_from(&songs, 0, "Evening", None, nonce(204), turn).unwrap(),
                "row" => device.press_on_player(Some(&shown), Press::Jump(0), nonce(204), turn),
                _ => device.play_list(&songs, 0, "Evening", None, nonce(204), turn).unwrap(),
            });
            if press == "list, then Play" {
                follower.turn(NOW + 1_000, |device, turn| device.press(None, Press::Play(true), nonce(205), turn));
            }
            follower.turn(NOW + 6_000, |device, turn| device.poll(None, turn));
            let case = format!("{press}, on {:?}", own.kind);
            let named = follower.device.host_view(NOW + 6_000, &|_, _| true).unwrap().offer_play.expect("what was pressed");
            let taken = follower.turn(NOW + 6_000, |device, turn| device.host_take_offer(turn.now_ms)).expect("the offer stands").play.unwrap();
            assert_eq!((named.any_start, taken.any_start), (says, says), "{case}");
            assert_eq!(taken.songs, named.songs, "{case}");
        }
    }
}

/// Which song it begins with here is chosen as for a list that comes from another device.
#[test]
fn an_offered_list_begins_with_the_next_song_that_can_play_else_the_first() {
    use super::one_host::OfferPlay;
    let offer = |index: usize, any_start: bool| OfferPlay {
        songs: ids(&["a", "b", "c", "d"]), index, queued: 0, position: 0.0, context: "Evening".into(), any_start,
    };
    let cases: [(usize, &[&str], Option<usize>); 5] = [(0, &["a", "b"], None), (0, &["c", "d"], Some(2)), (2, &["a", "b"], Some(0)), (3, &["b"], Some(1)), (1, &[], None)];
    for (index, here, begins) in cases {
        let can_play = |id: &str| here.contains(&id);
        let begun = offer(index, true).begun_where(can_play);
        assert_eq!(begun.as_ref().map(|play| play.index), begins, "at {index}, {here:?} here");
        if let Some(begun) = begun {
            assert_eq!((begun.songs, begun.context.as_str(), begun.any_start), (offer(index, true).songs, "Evening", true), "the list stays whole");
        }
        assert!(offer(index, false).begun_where(can_play).is_none(), "a song that was tapped begins, or nothing does");
    }
    let begun = OfferPlay { queued: 2, position: 41.0, ..offer(0, true) }.begun_where(|id| id == "d").expect("begins with d");
    assert_eq!((begun.index, begun.queued, begun.position), (3, 0, 0.0));
}
