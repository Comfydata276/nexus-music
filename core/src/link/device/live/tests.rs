use super::*;

#[path = "steer_tests.rs"]
mod steer_tests;

#[path = "player_facts_tests.rs"]
mod player_facts_tests;

#[path = "applied_tests.rs"]
mod applied_tests;
#[path = "volume_step_tests.rs"]
mod volume_step_tests;
#[path = "discovery_search.rs"]
mod discovery_search;
#[path = "press_tests.rs"]
mod press_tests;
#[path = "summary_over_full_tests.rs"]
mod summary_over_full_tests;
#[path = "window_tests.rs"]
mod window_tests;
use crate::{
    link::{
        message::Entry,
        moving::InstalledMark,
        view::{PhoneInput, PhoneOrigin, PhoneRouting, Press},
    },
    nexus::{account::{DeviceKind, Name}, proto::Speaks},
    holdings::{AlbumRef, SongRef},
    ways::{Ways, What},
};

const LINE: LineId = LineId { account_generation: 7, line_generation: 12 };
const NEW_LINE: LineId = LineId { account_generation: 7, line_generation: 13 };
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

fn request(number: u64) -> RequestId {
    RequestId::new(number).unwrap()
}

fn peer(line: LineId, place: &line::Place) -> LivePeer {
    LivePeer { line, place: place.place, device: place.device }
}

fn ready(own: &line::Place, peers: Vec<line::Place>) -> line::Ready {
    line::Ready {
        place: own.place,
        places: PlaceList::new(std::iter::once(own.clone()).chain(peers).collect()).unwrap(),
        revisions: line::Revisions { record: 0, queue: 0, recent: 0 },
    }
}

fn song(id: &str) -> Entry {
    let (title, artist) = if id == "new-track" { ("Harbour Road", "Cedar Mile") } else { ("North Arcade", "Pine Atlas") };
    Entry { id: id.into(), title: title.into(), artist: artist.into(), duration: 230, ..Entry::default() }
}

#[derive(Debug)]
struct Player {
    facts: LiveFacts,
    has_song: bool,
    current: &'static str,
    can_load: bool,
    can_pause: bool,
    moved_still_playing: bool,
    rolled: bool,
    ahead_reads: std::cell::Cell<usize>,
    last_prepared: Option<Ready>,
    repeat: u8,
    radio: bool,
    position: f64,
    volume: f64,
    muted: bool,
    quantize_volume: bool,
    applied_status: Option<SoundStatus>,
    applied_source: Option<SourceList>,
    queued: Vec<String>,
    applies: Vec<(Command, Who)>,
}

impl Player {
    fn new() -> Self {
        Self {
            facts: LiveFacts {
                queue_number: 42, playing: false, sounding_queue: None,
                can_set_volume: true, accepts_control: true,
            },
            has_song: true,
            current: "hill",
            can_load: true,
            can_pause: true,
            moved_still_playing: false,
            rolled: false,
            ahead_reads: std::cell::Cell::new(0),
            last_prepared: None,
            repeat: 0,
            radio: false,
            position: 12.0,
            volume: 0.75,
            muted: false,
            quantize_volume: false,
            applied_status: None,
            applied_source: None,
            queued: vec!["bay".into(), "glen".into(), "bay".into()],
            applies: Vec::new(),
        }
    }

    fn sound(&mut self) {
        self.facts.sounding_queue = Some(self.facts.queue_number);
        self.facts.playing = true;
    }
}

impl LivePlayer for Player {
    fn catch_up(&mut self) -> bool {
        if !std::mem::take(&mut self.rolled) { return false; }
        self.current = "new-track";
        self.position = 0.0;
        true
    }
    fn facts(&self) -> LiveFacts { self.facts }
    fn brief(&self) -> Brief {
        let entry = self.has_song.then(|| song(self.current)).unwrap_or_default();
        Brief {
            playing: self.facts.playing,
            title: entry.title,
            artist: entry.artist,
        }
    }
    fn full(&self) -> Full {
        Full::fitted(
            self.position, self.has_song.then(|| song(self.current)),
            self.queued.iter().map(|id| song(id)), self.queued.len(), "Evening",
            false, self.repeat, self.applied_volume().unwrap(),
        )
    }
    fn applied_song(&self) -> Option<String> { self.has_song.then(|| self.current.into()) }
    fn applied_sound(&self) -> Option<SoundSample> {
        self.applied_status.map(|status| SoundSample { status, position_ms: Some((self.position * 1000.0) as u32) })
    }
    fn applied_list(&self) -> Option<SourceList> { self.applied_source.clone() }
    fn applied_muted(&self) -> Option<bool> { Some(self.muted) }
    fn applied_volume(&self) -> Option<f64> { Some(if self.muted { 0.0 } else { self.volume }) }
    fn apply_volume_step(&mut self, count: i8) -> Carried {
        let to = (self.volume + f64::from(count) * 0.1).clamp(0.0, 1.0);
        self.carry_out(&Command::Volume { to }, &Ready::Nothing, Who::Elsewhere)
    }
    fn handed(&self) -> Handed {
        if self.radio {
            Handed::fitted(&[], 0, 0.0, "")
        } else {
            Handed::fitted(&["hill".into(), "bay".into()], 1, 12.0, "Evening")
        }
    }
    fn has_song(&self) -> bool { self.has_song }
    fn entry_at(&self, at: usize) -> Option<String> { self.queued.get(at).cloned() }
    fn ahead(&self) -> Vec<String> {
        self.ahead_reads.set(self.ahead_reads.get() + 1);
        self.queued.clone()
    }
    fn to_come(&self) -> usize { self.queued.len() }
    fn carry_out(&mut self, command: &Command, prepared: &Ready, who: Who) -> Carried {
        self.applies.push((command.clone(), who));
        self.last_prepared = Some(prepared.clone());
        match command {
            Command::Play if self.facts.playing => Carried::AlreadySo,
            Command::Play => {
                self.facts.playing = true;
                Carried::Changed
            }
            // A change was reported, but the same queue can still be heard.
            Command::Moved if self.moved_still_playing => Carried::Changed,
            Command::Moved | Command::Pause if !self.can_pause => Carried::Refused,
            Command::Pause | Command::Moved if !self.facts.playing => Carried::AlreadySo,
            Command::Pause | Command::Moved => {
                self.facts.playing = false;
                self.facts.sounding_queue = None;
                Carried::Changed
            }
            Command::Adopt(_) if !self.can_load => Carried::Refused,
            Command::Adopt(adopt) => {
                self.applied_source = adopt.list.clone();
                assert!(matches!(prepared, Ready::Queue(songs, 0) if songs == &[("hill".into(), false), ("bay".into(), adopt.queued > 0)]));
                self.facts.queue_number += 1;
                self.facts.playing = true;
                self.facts.sounding_queue = None;
                self.has_song = true;
                Carried::Changed
            }
            Command::Move { to, .. } => {
                let Ready::Entry(from) = prepared else { panic!("move without an entry") };
                let song = self.queued.remove(*from);
                self.queued.insert((*to as usize).min(self.queued.len()), song);
                Carried::Changed
            }
            Command::Remove { .. } => {
                let Ready::Entry(at) = prepared else { panic!("remove without an entry") };
                self.queued.remove(*at);
                Carried::Changed
            }
            // In this fixture all upcoming entries are queued by hand.
            Command::Clear { queued: true } => {
                self.queued.clear();
                Carried::Changed
            }
            Command::Repeat { mode } => {
                self.repeat = *mode;
                Carried::Changed
            }
            Command::Seek { to } => {
                self.position = to.min(229.0);
                Carried::Changed
            }
            Command::Volume { to } => {
                if self.quantize_volume {
                    let measured = (to * 4.0).round() / 4.0;
                    let previous = std::mem::replace(&mut self.volume, measured);
                    return if previous == measured { Carried::AlreadySo } else { Carried::Changed };
                }
                self.muted = false;
                self.volume = *to;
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
    fn has_songs(&self, ids: &[String]) -> Vec<bool> {
        ids.iter().map(|id| id != "outside").collect()
    }
}

struct Node {
    device: LiveDevice,
    player: Player,
    own: line::Place,
    line: LineId,
    revoked: Option<PlaceId>,
    connected: bool,
}

impl Node {
    fn new(own: &line::Place, peers: Vec<line::Place>) -> Self {
        let here = if own.kind == DeviceKind::Pc { Here::Pc } else { Here::Phone };
        let mut device = LiveDevice::new(here);
        assert!(device.ready(LINE, ready(own, peers), NOW).is_empty());
        Self { device, player: Player::new(), own: own.clone(), line: LINE, revoked: None, connected: true }
    }

    fn turn<T>(&mut self, now_ms: u64, f: impl FnOnce(&mut LiveDevice, &mut LiveTurn<'_>) -> T) -> T {
        let (active, connected, revoked) = (self.line, self.connected, self.revoked);
        let out = f(&mut self.device, &mut LiveTurn {
            now_ms,
            player: &mut self.player,
            authorized: &|peer, _| connected && peer.line == active && Some(peer.place) != revoked,
        });
        // After every step (W31 review, MUST 1): core's next deadline is absent or ahead.
        if let Err(fault) = self.device.deadline_kept(now_ms) {
            panic!("core's next deadline: {fault}");
        }
        out
    }

    fn authority(&self, peer: LivePeer, _: u64) -> bool {
        self.connected && peer.line == self.line && Some(peer.place) != self.revoked
    }

    fn view(&self, now_ms: u64) -> Option<RemoteView> {
        self.device.view(now_ms, &|peer, now| self.authority(peer, now))
    }

    fn rows(&self, now_ms: u64) -> Vec<LiveRow> {
        self.device.rows(now_ms, &|peer, now| self.authority(peer, now))
    }

    fn routing(&self, now_ms: u64) -> PhoneRouting {
        self.device.routing(now_ms, false, &|peer, now| self.authority(peer, now))
    }

    fn against(&self) -> Against {
        Against {
            at: At { generation: self.device.rule().generation(), minute: minute(NOW) },
            queue_number: self.player.facts.queue_number,
        }
    }

    fn receive(&mut self, from: &line::Place, effect: LiveEffect, now_ms: u64) -> Vec<LiveEffect> {
        let (_, message) = sent(effect);
        assert_eq!(message.to, self.own.place);
        self.receive_marked(MarkedPeer::at_ingress(self.line, message.forward(from)), now_ms)
    }

    fn receive_marked(&mut self, message: MarkedPeer, now_ms: u64) -> Vec<LiveEffect> {
        self.turn(now_ms, |device, turn| device.receive(message, turn))
    }

    fn do_from(&mut self, from: &line::Place, number: u64, nonce_id: u8, command: Command, against: Against) -> Vec<LiveEffect> {
        let payload = LiveAsk::Do { command, against }.payload().unwrap();
        let message = ToPeer { to: self.own.place, nonce: nonce(nonce_id), kind: PeerKind::Ask, number: Some(request(number)), payload };
        self.receive_marked(MarkedPeer::at_ingress(self.line, message.forward(from)), NOW)
    }

    fn finish(&mut self, work: AskId, now_ms: u64) -> Vec<LiveEffect> {
        self.turn(now_ms, |device, turn| device.finish(work, &LibraryHere, &[], turn))
    }

    fn poll(&mut self, now_ms: u64) -> Vec<LiveEffect> {
        self.turn(now_ms, |device, turn| device.poll(Some(nonce(90)), turn))
    }

    fn hear(&mut self, other: &mut Self, want: Want) {
        self.hear_at(other, want, NOW);
    }

    fn hear_at(&mut self, other: &mut Self, want: Want, now_ms: u64) {
        let remote = peer(self.line, &other.own);
        let next_nonce = 100 + self.device.peer(remote).unwrap().last_read as u8;
        let look = self.turn(now_ms, |device, turn| device.ask(remote, LiveAsk::Look(want), nonce(next_nonce), turn)).unwrap();
        let reply = take_send(&mut other.receive(&self.own, look, now_ms));
        assert!(matches!(&self.receive(&other.own, reply, now_ms)[..], [LiveEffect::Answered { .. }]));
    }

    fn install(&self, request: &MarkRequest) -> InstalledMark {
        request.install(self.device.player_version(self.player.facts.queue_number), Some("previous-owner".into())).unwrap()
    }
}

fn sent(effect: LiveEffect) -> (LineId, ToPeer) {
    match effect {
        LiveEffect::Send { line, peer, .. } => (line, peer),
        _ => panic!("expected send, got {effect:?}"),
    }
}

fn take_send(effects: &mut Vec<LiveEffect>) -> LiveEffect {
    let at = effects.iter().position(|effect| matches!(effect, LiveEffect::Send { .. })).unwrap();
    effects.remove(at)
}

fn received_answer(effects: &mut Vec<LiveEffect>) -> LiveAnswer {
    let (_, answer) = sent(take_send(effects));
    assert_eq!(answer.kind, PeerKind::Answer);
    LiveAnswer::read(&answer.payload).unwrap()
}

fn work(effects: &[LiveEffect]) -> AskId {
    match effects {
        [LiveEffect::Work { id, .. }] => *id,
        _ => panic!("expected one work effect, got {effects:?}"),
    }
}

fn mark_request(effects: &mut Vec<LiveEffect>) -> MarkRequest {
    let at = effects.iter().position(|effect| matches!(effect, LiveEffect::WriteMark(_))).unwrap();
    let LiveEffect::WriteMark(request) = effects.remove(at) else { unreachable!() };
    request
}

fn talk() -> (Node, line::Place) {
    let (here, there) = (place(1, "Den"), place(2, "Pocket"));
    (Node::new(&here, vec![there.clone()]), there)
}

fn pair() -> (Node, Node) {
    let (giver, taker) = (place(1, "Den"), place(2, "Pocket"));
    let mut left = Node::new(&giver, vec![taker.clone()]);
    let mut right = Node::new(&taker, vec![giver]);
    right.line = NEW_LINE;
    right.device.ready(NEW_LINE, ready(&taker, vec![left.own.clone()]), NOW);
    left.player.sound();
    (left, right)
}

#[test]
fn c43_item2_phone_play_refused_suggests_opening_the_app() {
    let (mut pc, mut phone) = pair();
    let target = peer(pc.line, &phone.own);
    pc.hear(&mut phone, Want::Full);
    pc.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
    phone.player.facts.accepts_control = false;
    let play = take_send(&mut pc.turn(NOW + 1, |device, turn| device.press(None, Press::Play(true), nonce(10), turn)));
    let refusal = take_send(&mut phone.receive(&pc.own, play, NOW + 2));
    assert!(matches!(&refusal, LiveEffect::Send { peer, .. } if
        LiveAnswer::read(&peer.payload) == Some(LiveAnswer::Refused(Why::Cannot))));
    let effects = pc.receive(&phone.own, refusal, NOW + 3);
    let note = "Couldn't start playback on Pocket. Open Nexus Music there and try again.";
    let notice = effects.iter().find(|effect| matches!(effect, LiveEffect::PressNotice(said)
        if said.words == note && said.reason == Some(crate::link::notice::Reason::device(Why::Cannot))))
        .expect("the refusal carries its words and reason together");
    assert_eq!(serde_json::to_value(notice).unwrap(), serde_json::json!({"say": note}));
    assert!(!phone.player.facts.playing);
}

#[test]
fn duplicate_no_op_and_refusal_replay_the_exact_answer() {
    let (mut node, from) = talk();
    node.player.sound();
    let against = node.against();
    let id = work(&node.do_from(&from, 1, 5, Command::Play, against));
    let first = sent(take_send(&mut node.finish(id, NOW))).1;
    assert_eq!(LiveAnswer::read(&first.payload), Some(LiveAnswer::AlreadySo));
    let duplicate = sent(take_send(&mut node.do_from(&from, 1, 5, Command::Play, against))).1;
    assert_eq!((duplicate.number, duplicate.nonce, duplicate.payload.bytes()), (first.number, first.nonce, first.payload.bytes()));
    assert_eq!(node.device.rule().generation(), against.at.generation);
    assert_eq!(node.player.applies.len(), 1);

    let invalid = Against { queue_number: 15, ..against };
    let mut first = node.do_from(&from, 2, 6, Command::Play, invalid);
    let mut same = node.do_from(&from, 2, 6, Command::Play, invalid);
    assert_eq!(received_answer(&mut first), LiveAnswer::Refused(Why::Changed));
    assert_eq!(received_answer(&mut same), LiveAnswer::Refused(Why::Changed));
    assert_eq!(node.player.applies.len(), 1);
}

#[test]
fn duplicate_next_in_flight_and_after_finish_has_one_effect() {
    let (mut node, from) = talk();
    let against = node.against();
    let id = work(&node.do_from(&from, 1, 5, Command::Next, against));
    assert!(node.do_from(&from, 1, 5, Command::Next, against).is_empty());
    for (other_nonce, other_content) in [(5, Command::Previous), (6, Command::Next)] {
        assert_eq!(received_answer(&mut node.do_from(&from, 1, other_nonce, other_content, against)), LiveAnswer::Refused(Why::Invalid));
    }
    assert_eq!(received_answer(&mut node.finish(id, NOW)), LiveAnswer::Changed);
    assert_eq!(received_answer(&mut node.do_from(&from, 1, 5, Command::Next, against)), LiveAnswer::Changed);
    assert!(node.finish(id, NOW).is_empty());
    assert_eq!(node.player.applies, [(Command::Next, Who::Elsewhere)]);
}

#[test]
fn higher_ask_retires_unapplied_lower_work_and_delayed_lower_never_acts() {
    let (mut node, from) = talk();
    let against = node.against();
    let late = work(&node.do_from(&from, 1, 5, Command::Next, against));
    let higher = work(&node.do_from(&from, 3, 7, Command::Previous, against));
    assert!(node.finish(late, NOW).is_empty());
    assert_eq!(received_answer(&mut node.do_from(&from, 2, 6, Command::Next, against)), LiveAnswer::Refused(Why::Invalid));
    assert_eq!(received_answer(&mut node.finish(higher, NOW)), LiveAnswer::Changed);
    assert_eq!(node.player.applies, [(Command::Previous, Who::Elsewhere)]);
}

#[test]
fn sender_uses_one_per_target_accepts_explicit_gap_and_never_resends() {
    let (mut node, from) = talk();
    let target = peer(LINE, &from);
    let look = |node: &mut Node, id, now| node.turn(now, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Brief), nonce(id), turn));
    let first = sent(look(&mut node, 1, NOW).unwrap()).1;
    assert_eq!(first.number, Some(request(1)));
    assert!(look(&mut node, 2, NOW).is_none());
    let refused = node.device.delivery(LINE, line::Reply { to: target.place, nonce: first.nonce, delivery: line::Delivery::NotDelivered });
    assert!(matches!(&refused[..], [LiveEffect::NotDelivered(id)] if id.number == request(1)));
    assert!(node.poll(NOW + 1).is_empty());
    let second = sent(look(&mut node, 2, NOW + 1).unwrap()).1;
    assert_eq!(second.number, Some(request(2)));
    assert!(node.device.delivery(LINE, line::Reply { to: target.place, nonce: first.nonce, delivery: line::Delivery::NotDelivered }).is_empty());
    assert!(matches!(&node.poll(NOW + WAIT_MS + 1)[..], [LiveEffect::Unknown(id)] if id.number == request(2)));
    assert_eq!(sent(look(&mut node, 3, NOW + WAIT_MS + 2).unwrap()).1.number, Some(request(3)));
}

#[test]
fn stale_or_departed_sender_is_dropped_before_judgment_and_at_finish() {
    let (mut node, from) = talk();
    let against = node.against();
    let stale = Against { at: At { minute: against.at.minute - 2, ..against.at }, ..against };
    assert_eq!(received_answer(&mut node.do_from(&from, 1, 1, Command::Next, stale)), LiveAnswer::Refused(Why::Late));
    let accepted = work(&node.do_from(&from, 2, 2, Command::Next, against));
    node.revoked = Some(from.place); // C12 applies Places first, before the queued player copy.
    assert!(node.finish(accepted, NOW).is_empty());
    assert!(node.do_from(&from, 3, 3, Command::Next, against).is_empty());
    node.device.places(LINE, PlaceList::new(vec![node.own.clone()]).unwrap(), NOW);
    node.revoked = None;
    assert!(node.do_from(&from, 4, 4, Command::Next, against).is_empty());
    assert!(node.player.applies.is_empty());
}

#[test]
fn substituted_session_cannot_judge_ingress_or_finish_old_work() {
    let (mut node, from) = talk();
    let stale = work(&node.do_from(&from, 1, 1, Command::Next, node.against()));
    let mut replacement = node.own.clone();
    replacement.place = PlaceId::from_bytes([4; 16]);
    let payload = LiveAsk::Do { command: Command::Next, against: node.against() }.payload().unwrap();
    let queued = MarkedPeer::at_ingress(LINE, FromPeer {
        from: from.place, device: from.device, nonce: nonce(3), kind: PeerKind::Ask, number: Some(request(2)), payload,
    });
    node.line = NEW_LINE;
    node.device.ready(NEW_LINE, ready(&replacement, vec![from.clone()]), NOW);
    assert!(node.device.close(LINE, NOW).is_empty());
    assert!(node.finish(stale, NOW).is_empty());
    assert!(node.receive_marked(queued, NOW).is_empty());
    let fresh = work(&node.do_from(&from, 1, 1, Command::Next, node.against()));
    assert_eq!(received_answer(&mut node.finish(fresh, NOW)), LiveAnswer::Changed);
    assert_eq!(node.player.applies.len(), 1);
}

#[test]
fn same_name_at_different_places_keeps_distinct_windows_and_view() {
    let own = place(1, "Den");
    let (left, right) = (place(2, "Pocket"), place(3, "Pocket"));
    let mut node = Node::new(&own, vec![left.clone(), right.clone()]);
    let mut a = Node::new(&left, vec![own.clone()]);
    let mut b = Node::new(&right, vec![own.clone()]);
    a.player.sound();
    node.hear(&mut a, Want::Full);
    node.hear(&mut b, Want::Full);
    let rows = node.rows(NOW);
    assert_eq!((&rows[0].name, &rows[1].name), (&"Pocket".to_string(), &"Pocket".to_string()));
    assert_eq!((rows[0].playing, rows[1].playing), (true, false));
    let row_pause = take_send(&mut node.turn(NOW, |device, turn| device.pause_row(peer(LINE, &left), nonce(9), turn)));
    let paused = a.receive(&node.own, row_pause, NOW);
    let reply = take_send(&mut a.finish(work(&paused), NOW));
    assert!(matches!(&node.receive(&a.own, reply, NOW)[..],
        [LiveEffect::Answered { .. }, LiveEffect::Say(note)] if note == "Paused Pocket (Phone 2)."));
    assert!(node.turn(NOW, |device, turn| device.steer(peer(LINE, &right), turn)));
    let view = node.view(NOW).unwrap().clone();
    assert!(!view.player.playing);
    assert_eq!(view.peer.place, right.place);
    let next = take_send(&mut node.turn(NOW, |device, turn| device.press(Some(&view), Press::Next, nonce(10), turn)));
    assert_eq!(sent(next).1.to, right.place);
    assert!(!node.rows(NOW)[1].playing);

    node.device.let_go();
    let a_first = work(&node.do_from(&left, 1, 1, Command::Next, node.against()));
    node.finish(a_first, NOW);
    let b_first = work(&node.do_from(&right, 1, 1, Command::Next, node.against()));
    node.finish(b_first, NOW);
    assert_eq!(node.player.applies.len(), 2);
}

#[test]
fn old_queue_with_same_first_song_is_refused_even_at_same_generation() {
    let (mut viewer, mut target) = pair();
    let remote = peer(viewer.line, &target.own);
    viewer.hear(&mut target, Want::Full);
    viewer.turn(NOW, |device, turn| assert!(device.steer(remote, turn)));
    let old = viewer.view(NOW).unwrap().clone();
    let queued = take_send(&mut viewer.turn(NOW, |device, turn| device.press(Some(&old), Press::Remove(0), nonce(2), turn)));

    target.player.facts.queue_number += 1; // same current and next id, new list
    let source = viewer.own.clone();
    let refusal = take_send(&mut target.receive(&source, queued, NOW));
    assert!(matches!(&refusal, LiveEffect::Send { peer, .. } if LiveAnswer::read(&peer.payload) == Some(LiveAnswer::Refused(Why::Changed))));
    viewer.receive(&target.own, refusal, NOW);
    assert!(target.player.applies.is_empty());
    viewer.hear(&mut target, Want::Full);
    assert_ne!(viewer.view(NOW).unwrap().against.queue_number, old.against.queue_number);
    assert!(matches!(&viewer.turn(NOW, |device, turn| device.press(Some(&old), Press::Remove(0), nonce(3), turn))[..], [LiveEffect::Say(note)] if note == words::STEERING_VIEW_CHANGED));
}

#[test]
fn a_live_senders_window_survives_other_places_churning_at_the_account_bound() {
    let own = place(1, "Den");
    let from = place(2, "Pocket");
    let other: Vec<_> = (3..=12).map(|id| place(id, "Shelf")).collect();
    let mut peers = vec![from.clone()];
    peers.extend(other);
    let mut node = Node::new(&own, peers);
    let original = node.against();
    let id = work(&node.do_from(&from, 1, 3, Command::Play, original));
    assert_eq!(received_answer(&mut node.finish(id, NOW)), LiveAnswer::Changed);
    for group in [20..30, 30..40, 40..50] {
        let mut places = vec![own.clone(), from.clone()];
        places.extend(group.map(|id| place(id, "Shelf")));
        assert!(node.device.places(LINE, PlaceList::new(places).unwrap(), NOW).is_empty());
    }
    assert_eq!(node.rows(NOW).len() + 1, line::MAX_PLACES);
    assert_eq!(received_answer(&mut node.do_from(&from, 1, 3, Command::Play, original)), LiveAnswer::Changed);
    assert_eq!(node.player.applies.len(), 1);
}

#[test]
fn volume_permission_is_rechecked_at_apply_and_fixed_volume_view_has_no_command() {
    let (mut node, from) = talk();
    let id = work(&node.do_from(&from, 1, 1, Command::Volume { to: 0.25 }, node.against()));
    node.player.facts.can_set_volume = false;
    assert_eq!(received_answer(&mut node.finish(id, NOW)), LiveAnswer::Refused(Why::Cannot));
    assert!(node.player.applies.is_empty());

    let mut viewer = Node::new(&from, vec![node.own.clone()]);
    viewer.hear(&mut node, Want::Full);
    let exact = peer(LINE, &node.own);
    viewer.turn(NOW, |device, turn| assert!(device.steer(exact, turn)));
    assert!(!viewer.view(NOW).unwrap().can_set_volume);
    assert!(viewer.view(NOW).unwrap().ask(Press::Volume(0.5)).is_none());
}

fn start_give(giver: &mut Node, taker: &mut Node) -> AskId {
    giver.hear(taker, Want::Brief);
    let recipient = peer(giver.line, &taker.own);
    let give = giver.turn(NOW, |device, turn| device.give(recipient, nonce(14), turn)).unwrap();
    work(&taker.receive(&giver.own, give, NOW))
}

#[test]
fn giving_to_empty_taker_waits_for_exact_sound_and_mark_before_pausing() {
    let (mut giver, mut taker) = pair();
    taker.player.has_song = false;
    taker.player.queued.clear();

    let give = start_give(&mut giver, &mut taker);
    assert!(taker.finish(give, NOW).is_empty());
    assert!(taker.device.rule().busy(NOW));
    assert!(taker.poll(NOW + 15).is_empty());
    assert!(giver.player.facts.playing);
    taker.player.facts.sounding_queue = Some(taker.player.facts.queue_number - 1);
    assert!(taker.poll(NOW + 16).is_empty());

    taker.player.sound();
    let answer = take_send(&mut taker.poll(NOW + 17));
    let mut effects = giver.receive(&taker.own, answer, NOW + 18);
    let request = mark_request(&mut effects);
    let installed = giver.install(&request);
    assert_eq!(installed.owner(), crate::handover::HANDED);
    assert!(giver.player.applies.is_empty() && giver.player.facts.playing);
    assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Say(note) if note.starts_with("Playing on"))));
    let key = request.key();
    let acknowledged = giver.turn(NOW + 19, |device, turn| device.mark_finished(request, MarkResult::Written, turn));
    assert!(matches!(&acknowledged[..], [LiveEffect::PauseMarked(got)] if *got == key));
    assert!(giver.player.facts.playing);
    let stopped = giver.turn(NOW + 20, |device, turn| device.pause_marked(key, turn));
    assert!(matches!(&stopped[..], [LiveEffect::Say(note)] if note == "Playing on Pocket."));
    assert_eq!(giver.player.applies, [(Command::Moved, Who::Nobody)]);
    assert!(!giver.player.facts.playing && taker.player.facts.playing);
}

#[test]
fn giving_to_an_unavailable_taker_leaves_giver_playing() {
    for taker_refuses in [true, false] {
        let (mut giver, mut taker) = pair();
        taker.player.can_load = !taker_refuses;
        let give = start_give(&mut giver, &mut taker);
        let mut effects = taker.finish(give, NOW);
        if !taker_refuses {
            assert!(effects.is_empty());
            effects = taker.poll(NOW + START_MS);
        }
        let reply = take_send(&mut effects);
        let effects = giver.receive(&taker.own, reply, NOW + START_MS);
        assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Say(note) if note.ends_with("Still playing here."))));
        assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::WriteMark(_))));
        assert!(giver.player.facts.playing);
        assert!(giver.player.applies.is_empty());
        assert!(!taker.player.facts.playing);
    }
}

#[test]
fn slow_mark_then_local_next_does_not_pause_or_undo_the_new_claim() {
    let (mut giver, mut taker) = pair();
    let give = start_give(&mut giver, &mut taker);
    assert!(taker.finish(give, NOW).is_empty());
    taker.player.sound();
    let answer = take_send(&mut taker.poll(NOW + 10));
    let mut effects = giver.receive(&taker.own, answer, NOW + 10);
    let request = mark_request(&mut effects);
    let installed = giver.install(&request);
    let key = request.key();

    let mut ways = Ways::default();
    let owed = ways.touch(Who::Here, What::Playing);
    assert!(owed.claim);
    giver.device.counted(owed);
    giver.player.carry_out(&Command::Next, &Ready::Nothing, Who::Here);
    let effects = giver.turn(NOW + 4_000, |device, turn| device.mark_finished(request, MarkResult::Written, turn));
    assert!(matches!(&effects[..], [LiveEffect::UndoMark(got), LiveEffect::Say(note)] if *got == key && note.contains("Both may be playing")));
    assert_eq!(installed.compare_and_undo(key, key.player.queue_number, None), None);
    assert_eq!(installed.compare_and_undo(key, key.player.queue_number + 1, Some(key)), None);
    // On an unchanged marked queue, even after an unrelated generation
    // change, rollback restores the owner carried by this exact mark.
    assert_eq!(installed.compare_and_undo(key, key.player.queue_number, Some(key)), Some(Some("previous-owner")));
    assert!(giver.turn(NOW + 4_001, |device, turn| device.pause_marked(key, turn)).is_empty());
    assert!(giver.player.facts.playing && taker.player.facts.playing);
    assert_eq!(giver.player.applies, [(Command::Next, Who::Here)]);
}

#[test]
fn mark_failed_or_line_lost_between_written_and_pause_keeps_both_playing() {
    for write_fails in [true, false] {
        let (mut giver, mut taker) = pair();
        let give = start_give(&mut giver, &mut taker);
        taker.finish(give, NOW);
        taker.player.sound();
        let answer = take_send(&mut taker.poll(NOW + 10));
    let mut effects = giver.receive(&taker.own, answer, NOW + 10);
        let request = mark_request(&mut effects);
        let key = request.key();
        let result = if write_fails { MarkResult::Failed } else { MarkResult::Written };
        let mut effects = giver.turn(NOW + 20, |device, turn| device.mark_finished(request, result, turn));
        if !write_fails {
            assert!(matches!(&effects[..], [LiveEffect::PauseMarked(got)] if *got == key));
            giver.connected = false; // the C12 close is still waiting for the player
            effects = giver.turn(NOW + 21, |device, turn| device.pause_marked(key, turn));
        }
        assert!(matches!(&effects[..], [LiveEffect::UndoMark(got), LiveEffect::Say(note)] if *got == key && note.contains("Both may be playing")));
        assert!(giver.player.applies.is_empty());
        assert!(giver.player.facts.playing && taker.player.facts.playing);
    }
}

#[test]
fn delayed_mark_ack_under_replaced_epoch_can_only_undo_its_exact_mark() {
    let (mut giver, mut taker) = pair();
    let give = start_give(&mut giver, &mut taker);
    taker.finish(give, NOW);
    taker.player.sound();
    let answer = take_send(&mut taker.poll(NOW + 10));
    let mut effects = giver.receive(&taker.own, answer, NOW + 10);
    let request = mark_request(&mut effects);
    let key = request.key();
    let installed = giver.install(&request);
    let mut new_place = giver.own.clone();
    new_place.place = PlaceId::from_bytes([30; 16]);
    giver.line = NEW_LINE;
    giver.device.ready(NEW_LINE, ready(&new_place, vec![taker.own.clone()]), NOW + 11);
    let ended = giver.turn(NOW + 12, |device, turn| device.mark_finished(request, MarkResult::Written, turn));
    assert!(matches!(&ended[..], [LiveEffect::UndoMark(got)] if *got == key));
    assert_eq!(installed.compare_and_undo(key, key.player.queue_number, Some(MarkKey { serial: key.serial + 1, ..key })), None);
    assert!(giver.player.facts.playing);
}

fn start_pull(giver: &mut Node, taker: &mut Node) -> AskId {
    taker.hear(giver, Want::Full);
    let source = peer(taker.line, &giver.own);
    taker.turn(NOW, |device, turn| assert!(device.steer(source, turn)));
    let ask = take_send(&mut taker.turn(NOW, |device, turn| device.play_here(nonce(11), turn)));
    let answer = take_send(&mut giver.receive(&taker.own, ask, NOW));
    let step = taker.receive(&giver.own, answer, NOW + 1);
    step.into_iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, queue } => {
            assert_eq!(queue.songs, ["hill", "bay"]);
            Some(id)
        }
        _ => None,
    }).unwrap()
}

#[test]
fn c43_item2_move_that_did_not_start_makes_no_claim_about_the_source() {
    let (mut pc, mut phone) = pair();
    pc.player.facts.playing = false;
    pc.player.facts.sounding_queue = None;
    phone.player.sound();
    let load = start_pull(&mut phone, &mut pc);
    pc.turn(NOW + 2, |device, turn| device.finish_pull(load, &LibraryHere, turn));
    phone.player.facts.playing = false;
    phone.player.facts.sounding_queue = None;

    let effects = pc.poll(NOW + MOVE_MS + 1);
    let note = "This PC didn't start in time. Check what's playing on Pocket before trying again.";
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Say(words) if words == note)), "{effects:?}");
    assert_eq!(pc.device.said(note).reason, Some(crate::link::notice::Reason::here("did-not-start")));
    assert!(effects.iter().all(|effect| !matches!(effect, LiveEffect::Send { peer, .. } if
        matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Do { command: Command::Moved, .. }, _))))));
    assert!(!pc.player.facts.playing && !phone.player.facts.playing);
}

#[test]
fn continue_here_uses_play_here_for_the_exact_live_queue_source() {
    let (mut giver, mut taker) = pair();
    let source = giver.own.device;
    let absent = DeviceId::new(source.get() + 50).unwrap();
    taker.hear(&mut giver, Want::Brief);
    assert!(taker.turn(NOW, |device, turn| device.continue_from(absent, Some(nonce(9)), turn)).is_none());
    let ask = take_send(&mut taker.turn(NOW + 1, |device, turn| device.continue_from(source, Some(nonce(10)), turn)).unwrap());
    assert_eq!(taker.device.selected_peer(), None);
    assert!(taker.device.continuing(nonce(10)));
    assert!(matches!(&ask, LiveEffect::Send { peer, .. } if peer.nonce == nonce(10)
        && matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Look(Want::Queue), _)))));
    let reply = take_send(&mut giver.receive(&taker.own, ask, NOW + 2));
    let effects = taker.receive(&giver.own, reply, NOW + 3);
    let load = effects.iter().find_map(|effect| match effect {
        LiveEffect::LoadPull { id, .. } => Some(*id),
        _ => None,
    }).unwrap();
    assert!(taker.device.continuing(nonce(10)));
    taker.turn(NOW + 4, |device, turn| device.finish_pull(load, &LibraryHere, turn));
    taker.player.sound();
    let stop = take_send(&mut taker.poll(NOW + 5));
    assert!(taker.device.continuing(nonce(10)));
    let stop_work = work(&giver.receive(&taker.own, stop, NOW + 6));
    let request = mark_request(&mut giver.finish(stop_work, NOW + 7));
    let key = request.key();
    giver.turn(NOW + 8, |device, turn| device.mark_finished(request, MarkResult::Written, turn));
    let stopped = take_send(&mut giver.turn(NOW + 9, |device, turn| device.pause_marked(key, turn)));
    let reported = taker.receive(&giver.own, stopped, NOW + 10);
    assert!(reported.iter().any(|effect| matches!(effect, LiveEffect::Continued(id) if *id == load)));
    assert!(!taker.device.continuing(nonce(10)));
    assert!(!giver.player.facts.playing && taker.player.facts.playing);
}

#[test]
fn continue_here_can_retry_after_a_failed_handover_and_does_not_steer() {
    let (mut giver, mut taker) = pair();
    let source = peer(taker.line, &giver.own);
    taker.turn(NOW, |device, turn| assert!(device.steer(source, turn)));
    let press = nonce(10);
    let ask = take_send(&mut taker.turn(NOW, |device, turn| device.continue_from(source.device, Some(press), turn)).unwrap());
    assert_eq!(taker.device.selected_peer(), None);
    let expired = taker.poll(NOW + WAIT_MS);
    assert!(expired.iter().any(|effect| matches!(effect, LiveEffect::Say(_))));
    assert!(!expired.iter().any(|effect| matches!(effect, LiveEffect::Continued(_) | LiveEffect::ContinueSaved(_))));
    assert!(!taker.device.continuing(press));
    let late = take_send(&mut giver.receive(&taker.own, ask, NOW + WAIT_MS + 1));
    assert!(taker.receive(&giver.own, late, NOW + WAIT_MS + 2).is_empty());
    assert_eq!(taker.device.selected_peer(), None);

    giver.player.facts.playing = false;
    let now = NOW + WAIT_MS + 3;
    let retry = take_send(&mut taker.turn(now, |device, turn| device.continue_from(source.device, Some(nonce(11)), turn)).unwrap());
    let reply = take_send(&mut giver.receive(&taker.own, retry, now));
    let effects = taker.receive(&giver.own, reply, now + 1);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::ContinueSaved(id) if id.nonce == nonce(11))));
    assert_eq!(taker.device.selected_peer(), None);
}

#[test]
fn continue_here_uses_the_saved_queue_when_the_source_is_paused_or_gone() {
    let (mut giver, mut taker) = pair();
    giver.player.facts.playing = false;
    taker.hear(&mut giver, Want::Brief);

    let source = giver.own.device;
    assert!(taker.turn(NOW, |device, turn| device.continue_from(source, Some(nonce(10)), turn)).is_none());
    assert_eq!(taker.device.selected_peer(), None);
    let absent = DeviceId::new(source.get() + 50).unwrap();
    assert!(taker.turn(NOW, |device, turn| device.continue_from(absent, Some(nonce(11)), turn)).is_none());
}

#[test]
fn continue_here_reports_an_incompatible_source_without_starting_the_saved_queue() {
    let (mut giver, mut taker) = pair();
    taker.hear(&mut giver, Want::Brief);
    let source = peer(taker.line, &giver.own);
    let heard = taker.device.peer_mut(source).unwrap().state.as_mut().unwrap();
    heard.state.speaks = SPEAKS + 1;

    let effects = taker.turn(NOW, |device, turn| device.continue_from(source.device, Some(nonce(10)), turn)).unwrap();
    assert!(matches!(&effects[..], [LiveEffect::Say(note)] if note.contains("update") || note.contains("Update")));
    assert_eq!(taker.device.selected_peer(), None);
}

#[test]
fn play_here_pressed_before_first_full_waits_and_pulls_once() {
    let (mut giver, mut taker) = pair();
    taker.hear(&mut giver, Want::Brief);
    let source = peer(taker.line, &giver.own);
    let full = take_send(&mut taker.turn(NOW, |device, turn| device.choose(source, false, nonce(10), turn)));
    assert!(taker.view(NOW).is_none());

    let effects = taker.turn(NOW + 1, |device, turn| device.play_here(nonce(11), turn));
    assert!(effects.is_empty(), "Play here must wait for Full, even with a fresh Brief");
    assert_eq!(taker.device.selected_peer(), Some(source));
    assert!(taker.device.play_here_pending());

    let reply = take_send(&mut giver.receive(&taker.own, full, NOW + 2));
    let mut effects = taker.receive(&giver.own, reply, NOW + 3);
    let ask = take_send(&mut effects);
    assert!(matches!(&ask, LiveEffect::Send { peer, .. } if peer.nonce == nonce(11)
        && matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Look(Want::Queue), _)))));
    assert_eq!(taker.device.selected_peer(), None);
    assert!(!taker.device.play_here_pending());

    let answer = take_send(&mut giver.receive(&taker.own, ask, NOW + 4));
    let effects = taker.receive(&giver.own, answer, NOW + 5);
    assert_eq!(effects.iter().filter(|effect| matches!(effect, LiveEffect::LoadPull { .. })).count(), 1);
}

#[test]
fn play_here_pressed_before_first_full_expires_with_core_words() {
    let (mut giver, mut taker) = pair();
    let source = peer(taker.line, &giver.own);
    let full = take_send(&mut taker.turn(NOW, |device, turn| device.choose(source, false, nonce(10), turn)));
    let reply = take_send(&mut giver.receive(&taker.own, full, NOW));
    taker.turn(NOW + 1, |device, turn| device.play_here(nonce(11), turn));

    let effects = taker.poll(NOW + WAIT_MS);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Say(note) if note == "1 queued press wasn't sent to Den.")));
    assert_eq!(taker.device.selected_peer(), Some(source));
    assert!(!taker.device.play_here_pending());
    assert!(taker.receive(&giver.own, reply, NOW + WAIT_MS + 1).is_empty());
}

#[test]
fn transport_pressed_before_first_full_uses_that_view_and_shares_the_queue() {
    let (mut source, mut steering) = pair();
    let target = peer(steering.line, &source.own);
    let full = take_send(&mut steering.turn(NOW, |device, turn| device.choose(target, false, nonce(10), turn)));
    for press in [Press::Shuffle, Press::Toggle, Press::Repeat, Press::Next, Press::Previous] {
        assert!(steering.turn(NOW + 1, |device, turn| device.press_on_player(None, press, nonce(11), turn)).is_empty());
    }
    for id in 12..15 {
        assert!(steering.turn(NOW + 1, |device, turn| device.play_here(nonce(id), turn)).is_empty());
    }
    let overflow = steering.turn(NOW + 1, |device, turn| device.play_here(nonce(15), turn));
    assert!(matches!(&overflow[..], [LiveEffect::Say(note)] if note == &words::steering_presses_full("Den")));

    let reply = take_send(&mut source.receive(&steering.own, full, NOW + 2));
    let command = take_send(&mut steering.receive(&source.own, reply, NOW + 3));
    assert!(matches!(&command, LiveEffect::Send { peer, .. } if matches!(
        LiveAsk::read(&peer.payload), Some((LiveAsk::Do { command: Command::Shuffle { on: true }, .. }, _)))));
    assert!(steering.device.play_here_pending());
}

#[test]
fn busy_lookup_uses_busy_words_and_does_not_modify_either_player() {
    let (mut giver, mut taker) = pair();
    let id = start_give(&mut giver, &mut taker);
    let busy = taker.turn(NOW, |dev, turn| take_send(&mut dev.lookup_busy(id, turn)));
    let effects = giver.receive(&taker.own, busy, NOW);
    assert!(matches!(&effects[..], [LiveEffect::Answered { answer: Some(LiveAnswer::Refused(Why::Busy)), .. },
        LiveEffect::Say(note)] if note == "Pocket was in the middle of something, so nothing was moved. Still playing here."));
    assert!(giver.player.facts.playing);
    assert!(giver.player.applies.is_empty() && taker.player.applies.is_empty());

    let (mut giver, mut taker) = pair();
    let id = start_pull(&mut giver, &mut taker);
    assert!(matches!(&taker.turn(NOW, |dev, turn| dev.lookup_busy(id, turn))[..],
        [LiveEffect::Say(note)] if note == "This phone was in the middle of something. Nothing was done."));
    assert!(taker.turn(NOW, |dev, turn| dev.finish_pull(id, &LibraryHere, turn)).is_empty());
    assert!(giver.player.facts.playing);
    assert!(giver.player.applies.is_empty() && taker.player.applies.is_empty());
}

#[test]
fn pulling_quotes_the_givers_exact_queue_and_only_stops_it_after_local_sound() {
    let (mut giver, mut taker) = pair();
    let load = start_pull(&mut giver, &mut taker);
    assert!(taker.turn(NOW + 2, |device, turn| device.finish_pull(load, &LibraryHere, turn)).is_empty());
    assert!(taker.poll(NOW + 3).is_empty());
    assert!(giver.player.facts.playing);

    taker.player.sound();
    let stop = take_send(&mut taker.poll(NOW + 4));
    assert!(taker.poll(NOW + 5).is_empty());
    let stop_work = work(&giver.receive(&taker.own, stop, NOW + 5));
    let request = mark_request(&mut giver.finish(stop_work, NOW + 6));
    let key = request.key();
    assert_eq!(key.player.queue_number, 42);
    assert!(giver.player.facts.playing);
    assert!(matches!(&giver.turn(NOW + 7, |device, turn| device.mark_finished(request, MarkResult::Written, turn))[..], [LiveEffect::PauseMarked(got)] if *got == key));
    let stopped = take_send(&mut giver.turn(NOW + 8, |device, turn| device.pause_marked(key, turn)));
    let reported = taker.receive(&giver.own, stopped, NOW + 9);
    assert!(reported.iter().any(|effect| matches!(effect, LiveEffect::Say(note) if note == "Playing here. Den is paused.")));
    assert!(!giver.player.facts.playing && taker.player.facts.playing);
}

#[test]
fn unavailable_pull_taker_never_asks_giver_to_stop() {
    let (mut giver, mut taker) = pair();
    let load = start_pull(&mut giver, &mut taker);
    taker.player.can_load = false;
    let effects = taker.turn(NOW + 2, |device, turn| device.finish_pull(load, &LibraryHere, turn));
    assert!(matches!(&effects[..], [LiveEffect::Say(note)] if note == "This phone couldn't load that. Den is still playing."));
    assert!(taker.poll(NOW + MOVE_MS).is_empty());
    assert!(giver.player.applies.is_empty() && giver.player.facts.playing);
}

#[test]
fn pull_after_giver_replaces_same_song_queue_refuses_pause() {
    let (mut giver, mut taker) = pair();
    let load = start_pull(&mut giver, &mut taker);
    taker.turn(NOW + 2, |device, turn| device.finish_pull(load, &LibraryHere, turn));
    giver.player.facts.queue_number += 1;
    giver.player.sound();
    taker.player.sound();
    let stop = take_send(&mut taker.poll(NOW + 4));
    assert_eq!(received_answer(&mut giver.receive(&taker.own, stop, NOW + 5)), LiveAnswer::Refused(Why::Changed));
    assert!(giver.player.applies.is_empty());
    assert!(giver.player.facts.playing && taker.player.facts.playing);
}

#[test]
fn remote_takeover_route_for_every_design_15_10_cell() {
    use PhoneAction::*;
    use PhoneInput::{Control, ResumeProbe, Start};
    use PhoneOrigin::*;
    use Press::{Next, Play, Previous, Toggle};

    let rows = [
        (App, Control(Play(true)), false, Remote(Play(true))),
        (App, Control(Play(false)), true, Remote(Play(false))),
        (App, Control(Toggle), false, Remote(Toggle)),
        (App, Control(Toggle), true, Remote(Toggle)),
        (App, Control(Next), false, Remote(Next)),
        (App, Control(Previous), true, Remote(Previous)),
        (App, Start, true, RemoteStart),
        (Notification, Control(Play(true)), true, TakeOver),
        (Notification, Control(Play(false)), false, Ignore),
        (Notification, Control(Toggle), false, TakeOver),
        (Notification, Control(Toggle), true, Ignore),
        (Notification, Control(Next), false, Remote(Next)),
        (Notification, Control(Previous), true, Remote(Previous)),
        (System, Control(Play(true)), true, TakeOver),
        (System, Control(Play(false)), false, Ignore),
        (System, Control(Toggle), false, TakeOver),
        (System, Control(Toggle), true, Ignore),
        (System, Control(Next), false, Remote(Next)),
        (System, Control(Previous), true, Remote(Previous)),
        (Headset, Control(Play(true)), true, TakeOver),
        (Headset, Control(Play(false)), false, Ignore),
        (Headset, Control(Toggle), false, TakeOver),
        (Headset, Control(Toggle), true, Ignore),
        (Headset, Control(Next), false, Remote(Next)),
        (Headset, Control(Previous), true, Remote(Previous)),
        (AuthorizedController, Control(Play(true)), true, TakeOver),
        (AuthorizedController, Control(Play(false)), false, Ignore),
        (AuthorizedController, Control(Toggle), false, TakeOver),
        (AuthorizedController, Control(Toggle), true, Ignore),
        (AuthorizedController, Control(Next), false, Remote(Next)),
        (AuthorizedController, Control(Previous), true, Remote(Previous)),
        (AuthorizedController, Start, true, TakeOver), // track/list, voice, empty play, pressed resume
        (AuthorizedController, ResumeProbe, false, Ignore),
        (ColdReceiver, Control(Play(true)), false, Existing),
        (OwnDevice, Control(Play(true)), false, Ignore),
        (OwnDevice, Control(Play(false)), true, Ignore),
        (OwnDevice, Control(Next), true, Ignore),
        (OwnDevice, Control(Previous), true, Ignore),
        (OwnDevice, Start, false, Ignore),
        (HostedJamGuest, Control(Play(true)), false, Ignore),
        (HostedJamGuest, Control(Play(false)), true, Ignore),
        (HostedJamGuest, Control(Next), true, Ignore),
        (HostedJamGuest, Control(Previous), true, Ignore),
        (HostedJamGuest, Start, false, Ignore),
        (Untrusted, Control(Play(true)), false, Ignore),
        (Untrusted, Control(Play(false)), true, Ignore),
        (Untrusted, Control(Next), true, Ignore),
        (Untrusted, Control(Previous), true, Ignore),
        (Untrusted, Start, false, Ignore),
        (LocalMayPlay, Start, true, TakeOverAndCountFallback),
        (LocalMayPlay, Control(Toggle), false, TakeOverAndCountFallback),
        (LocalMayPlay, Control(Toggle), true, TakeOverAndCountFallback),
        (LocalMayPlay, Control(Play(true)), false, TakeOverAndCountFallback),
        (LocalMayPlay, Control(Play(false)), true, Ignore),
        (LocalMayPlay, ResumeProbe, false, Ignore),
    ];
    for (origin, press, displayed_playing, expected) in rows {
        let snapshot = PhoneRouting::new(true, false, displayed_playing);
        let decision = snapshot.decide(origin, press);
        assert_eq!((decision.origin(), decision.action()), (origin, expected), "{origin:?} / {press:?} / playing {displayed_playing}");
    }
    let in_jam = PhoneRouting::new(true, true, true);
    assert_eq!(in_jam.decide(Headset, Control(Play(true))).action(), Existing);
    let cold = PhoneRouting::new(false, false, false);
    assert_eq!(cold.decide(ColdReceiver, Control(Play(true))).action(), Existing);
}

#[test]
fn external_play_detaches_with_line_up_down_or_swallowing_and_counts_only_fallback() {
    for (connected, cancel_delivered) in [(true, false), (false, false), (false, true)] {
        let (mut node, from) = talk();
        node.turn(NOW, |device, turn| assert!(device.steer(peer(LINE, &from), turn)));
        node.connected = connected;
        if cancel_delivered {
            node.device.close(LINE, NOW);
        }
        let snapshot = PhoneRouting::new(true, false, false);
        let fallback = snapshot.decide(PhoneOrigin::LocalMayPlay, PhoneInput::Start);
        let primary = snapshot.decide(PhoneOrigin::Headset, PhoneInput::Control(Press::Play(true)));
        let consumed = node.device.phone_takeover(if cancel_delivered { fallback } else { primary }).unwrap();
        assert_eq!(consumed, ("You pressed Play here, so this phone stopped steering Pocket. Pocket was left as it was.".into(), cancel_delivered));
        assert!(node.device.phone_takeover(fallback).is_none());
        assert!(node.device.steering().is_none());
        assert!(node.poll(NOW + 1).is_empty());
    }
}

#[test]
fn steering_payload_fixtures_carry_actual_queue_and_audible_playing() {
    let (mut node, from) = talk();
    node.player.facts.playing = true;
    let target = peer(LINE, &from);
    let ask = LiveAsk::Do { command: Command::Next, against: Against { at: At { generation: 7, minute: 12 }, queue_number: 42 } };
    assert_eq!(ask.payload().unwrap().bytes(), br#"{"at":[7,12],"do":"next","queue_number":42,"speaks":2,"t":"do"}"#);
    assert_eq!(LiveAnswer::AlreadySo.payload().unwrap().bytes(), br#"{"already_so":true}"#);
    assert!(LiveAsk::read(&Payload::read(br#"{"at":[7,12],"do":"next","speaks":2,"t":"do"}"#).unwrap()).is_none());

    let effect = node.turn(NOW, |device, turn| device.publish(target, nonce(3), Want::Full, turn)).unwrap();
    let state = LiveState::read(&sent(effect).1.payload).unwrap();
    assert!(!state.playing); // intent without advancing audio
    assert!(state.can_set_volume);
    assert_eq!(state.against.queue_number, 42);
    assert_eq!(state.full.unwrap().now.unwrap().id, "hill");
}

#[test]
fn stale_view_restores_only_after_same_device_gets_new_place_and_fresh_state() {
    let (mut node, from) = talk();
    let mut original = Node::new(&from, vec![node.own.clone()]);
    node.hear(&mut original, Want::Full);
    assert!(node.turn(NOW, |device, turn| device.steer(peer(LINE, &from), turn)));
    let old = node.view(NOW).unwrap().clone();
    assert!(!node.view(NOW).unwrap().stale);
    node.device.close(LINE, NOW + 1);
    assert!(node.view(NOW + 1).unwrap().stale);
    assert_eq!(node.view(NOW).unwrap().peer, old.peer);
    assert!(matches!(&node.turn(NOW + 1, |device, turn| device.press(Some(&old), Press::Next, nonce(22), turn))[..], [LiveEffect::Say(note)] if note == words::NOT_HERE));

    let new_remote = line::Place { place: PlaceId::from_bytes([44; 16]), ..from.clone() };
    node.own.place = PlaceId::from_bytes([45; 16]);
    node.line = NEW_LINE;
    node.device.ready(NEW_LINE, ready(&node.own, vec![new_remote.clone(), place(4, "Pocket")]), NOW + 2);
    assert_eq!(node.device.selected_peer(), Some(peer(NEW_LINE, &new_remote)));
    let mut replacement = Node::new(&new_remote, vec![node.own.clone()]);
    replacement.player.facts.queue_number = 100;
    node.hear_at(&mut replacement, Want::Full, NOW + 3);
    assert!(!node.view(NOW + 3).unwrap().stale);
    assert_eq!(node.view(NOW).unwrap().peer.place, new_remote.place);
    assert_eq!(node.view(NOW).unwrap().against.queue_number, 100);
    assert!(matches!(&node.turn(NOW + 3, |device, turn| device.press(Some(&old), Press::Next, nonce(22), turn))[..], [LiveEffect::Say(note)] if note == words::STEERING_VIEW_CHANGED));
}

#[test]
fn selected_device_words_distinguish_a_refresh_from_departure() {
    let (mut node, mut other) = pair();
    let target = peer(node.line, &other.own);
    assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
    let status = |node: &Node, now| {
        let view = node.view(now);
        node.device.steering_words(view.as_ref(), now, &|peer, now| node.authority(peer, now)).status
    };
    assert_eq!(status(&node, NOW), "Looking for it…");
    node.hear(&mut other, Want::Full);
    assert_eq!(status(&node, NOW), "");
    let mut pending = node.view(NOW).unwrap();
    pending.pending = true;
    assert_eq!(node.device.steering_words(Some(&pending), NOW, &|peer, now| node.authority(peer, now)).status, "",
        "a projected view by itself does not start the waiting cue");

    let refresh = node.turn(NOW + 1, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(71), turn)).unwrap();
    // The peer changes locally while the next Full is in flight.
    other.device.rule.moved();
    let observer = peer(other.line, &node.own);
    let state = other.turn(NOW + 1, |device, turn| device.publish(observer, nonce(72), Want::Brief, turn)).unwrap();
    node.receive(&other.own, state, NOW + 1);
    assert!(node.view(NOW + 1).unwrap().stale);
    assert_eq!(status(&node, NOW + 1), "Looking for it…");
    let reply = take_send(&mut other.receive(&node.own, refresh, NOW + 1));
    node.receive(&other.own, reply, NOW + 1);
    assert_eq!(status(&node, NOW + 1), "");

    node.device.close(node.line, NOW + 2);
    assert!(node.view(NOW + 2).unwrap().stale);
    assert_eq!(status(&node, NOW + 2), "Not here just now");
    node.device.let_go();
    assert_eq!(status(&node, NOW + 2), "");
}

#[test]
fn steered_add_reports_the_omitted_entries_after_the_receipt() {
    for next in [false, true] {
        for count in [1, 50, 54] {
            let (mut controller, mut target) = pair();
            controller.hear(&mut target, Want::Brief);
            let target_peer = peer(controller.line, &target.own);
            controller.turn(NOW, |device, turn| assert!(device.steer(target_peer, turn)));
            let ids = vec!["hill".into(); count];
            let ask = take_send(&mut controller.turn(NOW, |device, turn|
                device.add(&ids, next, nonce(37), turn)).unwrap());
            let effects = target.receive(&controller.own, ask, NOW);
            assert!(matches!(&effects[..], [LiveEffect::Work { command: Command::Add { ids, next: queued_next }, .. }]
                if ids.len() == count.min(MOST_ADDED) && *queued_next == next));
            let answer = take_send(&mut target.finish(work(&effects), NOW));
            let effects = controller.receive(&target.own, answer, NOW + 1);
            let expected = match count {
                1 => "Added to the queue on Pocket",
                50 => "Added 50 songs to the queue on Pocket",
                _ => "Added the first 50 of 54 songs to the queue on Pocket.",
            };
            assert!(matches!(&effects[..], [LiveEffect::Answered { .. }, LiveEffect::Say(note)] if note == expected));
        }
    }
}

#[test]
fn steered_add_caps_input_and_distinguishes_a_partial_receipt() {
    let (mut controller, mut target) = pair();
    controller.hear(&mut target, Want::Brief);
    let target_peer = peer(controller.line, &target.own);
    controller.turn(NOW, |device, turn| assert!(device.steer(target_peer, turn)));
    let ids: Vec<_> = std::iter::once(String::new())
        .chain(std::iter::once("hill".into()))
        .chain(std::iter::repeat_n("outside".into(), 80)).collect();
    let mut add = controller.turn(NOW, |device, turn| device.add(&ids, true, nonce(37), turn)).unwrap();
    let command = take_send(&mut add);
    let effects = target.receive(&controller.own, command, NOW);
    assert!(matches!(&effects[..], [LiveEffect::Work { command: Command::Add { ids, next: true }, .. }] if ids.len() == MOST_ADDED));
    let answer = take_send(&mut target.finish(work(&effects), NOW));
    let effects = controller.receive(&target.own, answer, NOW + 1);
    assert!(matches!(&effects[..], [LiveEffect::Answered { answer: Some(LiveAnswer::Added(1)), .. }, LiveEffect::Say(note)] if note == "Added 1 of 81 songs to the queue on Pocket."));
}

#[test]
fn steered_replacement_reports_the_byte_limited_list() {
    let (mut controller, mut target) = pair();
    controller.hear(&mut target, Want::Brief);
    let target_peer = peer(controller.line, &target.own);
    controller.turn(NOW, |device, turn| assert!(device.steer(target_peer, turn)));
    let song = "s".repeat(crate::link::command::MOST_ID);
    let ids = vec![song; 4_000];
    let (line, ask) = sent(take_send(&mut controller.turn(NOW, |device, turn|
        device.play(&ids, 500, "Long list", nonce(38), turn)).unwrap()));
    let Some((LiveAsk::Do { command: Command::Adopt(adopt), .. }, _)) = LiveAsk::read(&ask.payload) else {
        panic!("expected an Adopt request");
    };
    assert_eq!(adopt.index, 0);
    let sent = adopt.songs.len();
    assert!(sent < ids.len() - 500);
    let answer = LiveEffect::Send { line, until_ms: None, peer: ToPeer {
        to: controller.own.place, kind: PeerKind::Answer,
        payload: LiveAnswer::Changed.payload().unwrap(), ..ask
    }};
    let effects = controller.receive(&target.own, answer, NOW + 1);
    assert!(matches!(&effects[..], [LiveEffect::Answered { .. }, LiveEffect::Say(note)]
        if note == &format!("Pocket was sent {sent} of 4000 songs to play.")));
}

#[test]
fn choosing_idle_empty_peer_steers_and_asks_for_full_state() {
    let (mut node, from) = talk();
    let target = peer(LINE, &from);
    let mut choose = node.turn(NOW, |device, turn| device.choose(target, false, nonce(2), turn));
    assert_eq!(node.device.selected_peer(), Some(target));
    let (_, look) = sent(take_send(&mut choose));
    assert_eq!(LiveAsk::read(&look.payload), Some((LiveAsk::Look(Want::Full), SPEAKS)));
    assert_eq!(look.number, Some(request(1)));
}

#[test]
fn choosing_a_peer_pauses_local_radio_or_stalled_music_without_claiming_the_queue() {
    for radio in [false, true] {
        let (mut node, from) = talk();
        node.player.radio = radio;
        node.player.facts.playing = true;
        node.player.facts.sounding_queue = radio.then_some(node.player.facts.queue_number);
        let generation = node.device.rule().generation();
        let target = peer(LINE, &from);
        let mut effects = node.turn(NOW, |device, turn| device.choose(target, false, nonce(2), turn));
        assert_eq!(node.device.selected_peer(), Some(target));
        assert_eq!(node.player.applies, [(Command::Pause, Who::Nobody)]);
        assert!(!node.player.facts.playing);
        assert_eq!(node.player.facts.queue_number, 42);
        assert_eq!(node.device.rule().generation(), generation + 1);
        let (_, look) = sent(take_send(&mut effects));
        assert_eq!(LiveAsk::read(&look.payload), Some((LiveAsk::Look(Want::Full), SPEAKS)));
    }
}

#[test]
fn queued_volume_and_seek_presses_accumulate_with_independent_full_confirmation() {
    for seek in [false, true] {
        let (mut node, mut other) = pair();
        let target = peer(node.line, &other.own);
        assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
        node.hear(&mut other, Want::Full);
        let delta = if seek { 5.0 } else { 0.05 };
        let value = |view: &RemoteView| if seek { view.player.full.position } else { view.player.full.volume };
        let first = value(&node.view(NOW).unwrap());
        let mut sends = Vec::new();
        for n in 1..=3 {
            let view = node.view(NOW).unwrap();
            let to = value(&view) + delta;
            let press = if seek { Press::Seek(to) } else { Press::Volume(to) };
            sends.extend(node.turn(NOW, |device, turn| device.press(Some(&view), press, nonce(n), turn)));
            let shown = node.view(NOW).unwrap();
            assert!(shown.pending && !shown.stale);
            assert!((value(&shown) - (first + f64::from(n) * delta)).abs() < 0.0001);
        }
        // Only one request at a time. As acknowledged seeks change the
        // generation, the next seek can inherit that exact acknowledged mark.
        assert_eq!(sends.len(), 1);
        let expected_receipts = if seek { 3 } else { 2 };
        let interval = if seek { 1 } else { ABSOLUTE_VOLUME_SEND_MS };
        for n in 0..expected_receipts {
            let at = NOW + n * interval;
            if !seek && n != 0 {
                assert!(sends.iter().all(|effect| !matches!(effect, LiveEffect::Send { .. })));
                sends = node.poll(at);
            }
            let effects = other.receive(&node.own, take_send(&mut sends), at);
            let answer = take_send(&mut other.finish(work(&effects), at));
            sends = node.receive(&other.own, answer, at);
            let shown = node.view(at).unwrap();
            assert_eq!(shown.pending, seek || n + 1 < expected_receipts);
            assert!(!shown.stale);
            assert!((value(&shown) - (first + 3.0 * delta)).abs() < 0.0001);
        }
        assert_eq!(other.player.applies.len(), expected_receipts as usize);
        // Full can correct an optimistic value.
        other.player.position = 30.0;
        other.player.volume = 0.4;
        let at = NOW + (expected_receipts - 1) * interval + 1;
        node.hear_at(&mut other, Want::Full, at);
        let shown = node.view(at).unwrap();
        assert!(!shown.pending && !shown.stale);
        assert_eq!(value(&shown), if seek { 30.0 } else { 0.4 });
    }
}

#[test]
fn toggles_use_the_projected_controls_and_routing_uses_confirmed_sound() {
    let (mut node, mut other) = pair();
    let target = peer(node.line, &other.own);
    assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
    node.hear(&mut other, Want::Full);
    let view = node.view(NOW).unwrap();
    let mut first = node.turn(NOW, |device, turn| device.press(Some(&view), Press::Toggle, nonce(1), turn));
    let shown = node.view(NOW).unwrap();
    assert!(shown.pending && shown.player.playing && !shown.confirmed_playing);
    assert!(!node.routing(NOW).displayed_playing());
    // Even a press quoting the prior displayed view resolves against the
    // outstanding Play request, so this queues Pause.
    assert!(node.turn(NOW, |device, turn| device.press(Some(&view), Press::Toggle, nonce(2), turn)).is_empty());
    assert!(!node.view(NOW).unwrap().player.playing);
    let effects = other.receive(&node.own, take_send(&mut first), NOW);
    let answer = take_send(&mut other.finish(work(&effects), NOW));
    let (_, ask) = sent(take_send(&mut node.receive(&other.own, answer, NOW)));
    assert!(matches!(LiveAsk::read(&ask.payload), Some((LiveAsk::Do { command: Command::Pause, .. }, _))));
}

#[test]
fn late_confirmed_give_reports_sound_without_mark_or_pause() {
    let (mut giver, mut taker) = pair();
    let give = start_give(&mut giver, &mut taker);
    taker.finish(give, NOW);
    taker.player.sound();
    let answer = take_send(&mut taker.poll(NOW + 1));
    let effects = giver.receive(&taker.own, answer, NOW + MOVE_MS);
    assert!(matches!(&effects[..], [LiveEffect::Answered { answer: Some(LiveAnswer::Changed), .. }, LiveEffect::Say(note)] if note.contains("too late")));
    assert!(giver.player.facts.playing && giver.player.applies.is_empty());
}

#[test]
fn receiver_rate_limit_keeps_the_sequence_floor_without_a_second_effect() {
    let (mut node, from) = talk();
    node.player.sound();
    let against = node.against();
    let first = work(&node.do_from(&from, 1, 1, Command::Play, against));
    assert_eq!(received_answer(&mut node.finish(first, NOW)), LiveAnswer::AlreadySo);
    for _ in 1..crate::link::ASKS_A_SECOND {
        assert_eq!(received_answer(&mut node.do_from(&from, 1, 1, Command::Play, against)), LiveAnswer::AlreadySo);
    }
    assert!(node.do_from(&from, 3, 3, Command::Next, against).is_empty());

    let receive = |node: &mut Node, number: u8| {
        let payload = LiveAsk::Do { command: Command::Next, against }.payload().unwrap();
        let frame = FromPeer {
            from: from.place, device: from.device, nonce: nonce(number), kind: PeerKind::Ask,
            number: Some(request(u64::from(number))), payload,
        };
        node.receive_marked(MarkedPeer::at_ingress(LINE, frame), NOW + 1_000)
    };
    assert_eq!(received_answer(&mut receive(&mut node, 2)), LiveAnswer::Refused(Why::Invalid));
    assert_eq!(received_answer(&mut receive(&mut node, 3)), LiveAnswer::Refused(Why::Busy));
    assert_eq!(node.player.applies, [(Command::Play, Who::Elsewhere)]);
}

#[test]
fn car_toggle_takes_over_when_the_steered_players_sound_is_no_longer_known() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let target = peer(phone.line, &pc.own);
    phone.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
    assert!(phone.routing(NOW).displayed_playing());
    assert_eq!(phone.device.presentation_deadline_ms(NOW), Some(NOW + FRESH_MS));
    assert!(!phone.routing(NOW + FRESH_MS).displayed_playing());
    assert!(!phone.rows(NOW + FRESH_MS)[0].about.starts_with("Playing"));
    phone.connected = false; // C12's Cancel has yet to reach the player.
    assert!(!phone.routing(NOW + 1).displayed_playing());
    phone.device.close(phone.line, NOW + 1);
    let view = phone.view(NOW + 2).unwrap();
    assert!(view.stale && !view.player.playing);
    assert_eq!(view.player.position(NOW + 2), view.player.position(NOW + 4_000));
    let route = phone.routing(NOW + 2);
    assert!(route.steering() && !route.displayed_playing());
    let decision = route.decide(PhoneOrigin::AuthorizedController, PhoneInput::Control(Press::Toggle));
    assert_eq!(decision.action(), PhoneAction::TakeOver);
    assert!(phone.device.phone_takeover(decision).is_some());
    phone.player.carry_out(&Command::Play, &Ready::Nothing, Who::Here);
    assert!(phone.player.facts.playing && pc.player.facts.playing);
}


#[test]
fn a_brief_state_for_a_new_queue_clears_the_old_full_view() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let target = peer(phone.line, &pc.own);
    phone.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
    assert!(phone.view(NOW).is_some());
    pc.player.facts.queue_number += 1;
    phone.hear_at(&mut pc, Want::Brief, NOW + 1);
    assert!(phone.view(NOW + 1).is_none());
}

#[test]
fn queued_press_next_twice_within_one_second_reaches_both_skips() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let target = peer(phone.line, &pc.own);
    phone.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
    let view = phone.view(NOW).unwrap();
    let first = take_send(&mut phone.turn(NOW, |device, turn| device.press(Some(&view), Press::Next, nonce(51), turn)));
    let second = phone.turn(NOW + 500, |device, turn| device.press(None, Press::Next, nonce(52), turn));
    assert!(second.is_empty(), "queued behind the first command");
    let work_one = work(&pc.receive(&phone.own, first, NOW));
    let answer = take_send(&mut pc.finish(work_one, NOW + 600));
    let mut answered = phone.receive(&pc.own, answer, NOW + 601);
    let second = take_send(&mut answered);
    assert!(matches!(&second, LiveEffect::Send { peer, .. } if matches!(
        LiveAsk::read(&peer.payload), Some((LiveAsk::Do { against, command: Command::Next }, _))
            if against == pc.against()
    )));
    let work_two = work(&pc.receive(&phone.own, second, NOW + 602));
    let answer = take_send(&mut pc.finish(work_two, NOW + 603));
    assert!(matches!(&phone.receive(&pc.own, answer, NOW + 604)[..],
        [LiveEffect::Answered { answer: Some(LiveAnswer::Changed), .. }]));
    assert_eq!(pc.player.applies, [(Command::Next, Who::Elsewhere), (Command::Next, Who::Elsewhere)]);
}

#[test]
fn queued_press_next_while_a_look_is_held_reaches_the_player() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let target = peer(phone.line, &pc.own);
    phone.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
    let view = phone.view(NOW).unwrap();
    let look = phone.turn(NOW, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(51), turn)).unwrap();
    let next = take_send(&mut phone.turn(NOW + 1, |device, turn| device.press(Some(&view), Press::Next, nonce(52), turn)));
    let accepted = work(&pc.receive(&phone.own, next, NOW + 1));
    let old_snapshot = take_send(&mut pc.receive(&phone.own, look, NOW + 2));
    let applied = take_send(&mut pc.finish(accepted, NOW + 3));
    assert!(matches!(&phone.receive(&pc.own, applied, NOW + 4)[..], [LiveEffect::Answered { answer: Some(LiveAnswer::Changed), .. }]));
    assert!(matches!(&phone.receive(&pc.own, old_snapshot, NOW + 5_000)[..], [LiveEffect::Answered { answer: None, .. }]));
    assert_eq!(pc.player.applies, [(Command::Next, Who::Elsewhere)]);
}

#[test]
fn queued_presses_are_reported_when_device_leaves() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let target = peer(phone.line, &pc.own);
    phone.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
    let view = phone.view(NOW).unwrap();
    for nonce_id in 51..=53 {
        phone.turn(NOW, |device, turn| device.press(Some(&view), Press::Next, nonce(nonce_id), turn));
    }
    let gone = PlaceList::new(vec![phone.own.clone()]).unwrap();
    let effects = phone.device.places(phone.line, gone, NOW + 1);
    let notice = format!("{} 2 presses weren't carried out.", words::outcome(Outcome::Unknown, "Den"));
    assert!(matches!(effects.as_slice(),
        [LiveEffect::Unknown(id), LiveEffect::Say(note)] if id.nonce == nonce(51) && note == &notice));
    let dropped = phone.device.take_press_outcomes();
    assert_eq!(dropped.len(), 2);
    for (effect, key) in dropped.iter().zip([nonce(52), nonce(53)]) {
        assert!(matches!(effect, LiveEffect::PressRefused { nonce, reason: PressRefusalReason::SelectionChanged, announced: true, .. }
            if *nonce == key));
    }
    assert!(phone.poll(NOW + 2).is_empty());
    assert!(matches!(&phone.turn(NOW + 2, |device, turn| device.press(None, Press::Next, nonce(54), turn))[..],
        [LiveEffect::Say(note)] if note == words::NOT_HERE));
}


#[test]
fn repeated_pushed_state_does_not_extend_confirmed_playing() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Full);
    let target = peer(phone.line, &pc.own);
    phone.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
    let recipient = peer(pc.line, &phone.own);
    let push = pc.turn(NOW, |device, turn| device.publish(recipient, nonce(51), Want::Brief, turn)).unwrap();
    phone.receive(&pc.own, push, NOW + FRESH_MS - 1);
    assert!(phone.routing(NOW + FRESH_MS - 1).displayed_playing());
    assert!(!phone.routing(NOW + FRESH_MS).displayed_playing());
    assert!(phone.view(NOW + FRESH_MS).unwrap().stale);
}

#[test]
fn ninth_waiting_press_is_refused_with_shared_words() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Brief);
    let target = peer(phone.line, &pc.own);
    phone.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
    for n in 1..=MOST_PRESSED + 1 {
        let effects = phone.turn(NOW, |device, turn| device.press(None, Press::Next, nonce(n as u8), turn));
        if n == 1 {
            assert!(matches!(&effects[..], [LiveEffect::Send { .. }]));
        } else {
            assert!(effects.is_empty());
        }
    }
    let effects = phone.turn(NOW, |device, turn| device.press(None, Press::Next, nonce(27), turn));
    assert!(matches!(&effects[..], [LiveEffect::Say(note)] if note == &words::steering_presses_full("Den")));
}


#[test]
fn c12_not_delivered_stops_the_queued_sequence_without_replay() {
    let (mut pc, mut phone) = pair();
    phone.hear(&mut pc, Want::Brief);
    let target = peer(phone.line, &pc.own);
    phone.turn(NOW, |device, turn| assert!(device.steer(target, turn)));
    let first = take_send(&mut phone.turn(NOW, |device, turn| device.press(None, Press::Next, nonce(51), turn)));
    assert!(phone.turn(NOW, |device, turn| device.press(None, Press::Next, nonce(52), turn)).is_empty());
    let (_, first) = sent(first);
    let refused = phone.device.delivery(phone.line, line::Reply {
        to: target.place, nonce: first.nonce, delivery: line::Delivery::NotDelivered,
    });
    let notice = format!("{} 1 press wasn't carried out.", words::outcome(Outcome::NotReached, "Den"));
    assert!(matches!(refused.as_slice(),
        [LiveEffect::NotDelivered(id), LiveEffect::Say(note)] if id.nonce == first.nonce && note == &notice));
    assert!(matches!(phone.device.take_press_outcomes().as_slice(),
        [LiveEffect::PressRefused { nonce: key, reason: PressRefusalReason::EarlierRefused, announced: true, .. }]
            if *key == nonce(52)));
    assert!(phone.poll(NOW + 1).is_empty());
    assert!(pc.player.applies.is_empty());
}

/// C36: a refused move records who refused and why, beside the words: the taker's own "busy"
/// (and its device), and a taker that could not load ("cannot", or "no answer" when it never
/// answered in time). A notice with nothing recorded comes back plain.
#[test]
fn a_refused_move_records_who_refused_and_why() {
    use crate::link::notice::{NoticeKind, Reason, RefusedBy};
    let (mut giver, mut taker) = pair();
    let id = start_give(&mut giver, &mut taker);
    let busy = taker.turn(NOW, |dev, turn| take_send(&mut dev.lookup_busy(id, turn)));
    let effects = giver.receive(&taker.own, busy, NOW);
    let words = effects.iter().find_map(|effect| match effect { LiveEffect::Say(words) => Some(words.clone()), _ => None }).unwrap();
    let said = giver.device.said(&words);
    assert_eq!(said.words, words);
    assert_eq!(said.kind, NoticeKind::Happened);
    assert_eq!(said.reason, Some(Reason::device(Why::Busy)));
    assert_eq!(said.reason.map(|reason| reason.cause), Some("busy"));
    assert_eq!(said.name, "Pocket");
    assert!(said.about.is_some());
    assert_eq!(said.refusal_line().unwrap(), "refused: \"Pocket\"; decided by the other device; cause busy");
    // Taken once: asked again, it is plain.
    assert_eq!(giver.device.said(&words).reason, None);
    for taker_refuses in [true, false] {
        let (mut giver, mut taker) = pair();
        taker.player.can_load = !taker_refuses;
        let give = start_give(&mut giver, &mut taker);
        let mut effects = taker.finish(give, NOW);
        if !taker_refuses {
            effects = taker.poll(NOW + START_MS);
        }
        let reply = take_send(&mut effects);
        let effects = giver.receive(&taker.own, reply, NOW + START_MS);
        let words = effects.iter().find_map(|effect| match effect { LiveEffect::Say(words) => Some(words.clone()), _ => None }).unwrap();
        let said = giver.device.said(&words);
        // Either way the taker answers `cannot` (one that loaded and never sounded says so
        // too): the other device decided, and the record says exactly that.
        assert_eq!(said.reason, Some(Reason::device(Why::Cannot)), "taker refuses {taker_refuses}: {words:?}");
        assert_eq!(said.reason.unwrap().by, RefusedBy::Device);
    }
}

/// C36 review LATER 7: two notices with the same words in one batch (two devices both named
/// "Pixel 8") keep their own records, taken in the order said.
#[test]
fn two_notices_with_the_same_words_keep_their_own_records() {
    use crate::link::notice::Reason;
    let (giver, _) = pair();
    let words = "Pixel 8 couldn't play that. Still playing here.".to_owned();
    let first = DeviceId::new(41).unwrap();
    let second = DeviceId::new(42).unwrap();
    let mut device = giver.device;
    device.say_move(words.clone(), Some(first), "Pixel 8", Some(Reason::here("too-late")));
    device.say_move(words.clone(), Some(second), "Pixel 8", Some(Reason::device(Why::Busy)));
    let one = device.said(&words);
    let two = device.said(&words);
    assert_eq!((one.about, one.reason), (Some(first), Some(Reason::here("too-late"))));
    assert_eq!((two.about, two.reason), (Some(second), Some(Reason::device(Why::Busy))));
}

/// W31: the steered device answering a command that moves it past the full view shown (a
/// Next, a Play or Pause) owes a full look at once, not at the next periodic one up to
/// `LOOK_EVERY_MS` away; the look's answer brings the view up to date.
#[test]
fn an_answered_steered_command_owes_a_full_look_at_once() {
    for press in [Press::Next, Press::Toggle, Press::Previous] {
        let (mut node, mut other) = pair();
        let target = peer(node.line, &other.own);
        assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
        node.hear(&mut other, Want::Full);
        let view = node.view(NOW).unwrap();
        let mut asked = node.turn(NOW + 1_000, |device, turn| device.press(Some(&view), press, nonce(1), turn));
        let effects = other.receive(&node.own, take_send(&mut asked), NOW + 1_000);
        let answer = take_send(&mut other.finish(work(&effects), NOW + 1_000));
        node.receive(&other.own, answer, NOW + 1_200);
        assert!(node.view(NOW + 1_200).unwrap().stale, "{press:?}: moved past the view shown");
        assert_eq!(node.device.looks_due(NOW + 1_200), vec![(target, Want::Full)], "{press:?}: owed at once");
        node.hear_at(&mut other, Want::Full, NOW + 1_250);
        assert!(!node.view(NOW + 1_250).unwrap().stale, "{press:?}: up to date");
        assert!(node.device.looks_due(NOW + 1_300).is_empty(), "{press:?}: the owed look was the one sent");
    }
}

/// W31: an owed look is no sooner than `LOOK_SOON_MS` after the last look began, and the
/// device asks to be woken then.
#[test]
fn an_owed_look_waits_for_the_last_one_to_be_look_soon_ms_old() {
    let (mut node, mut other) = pair();
    let target = peer(node.line, &other.own);
    assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
    node.hear(&mut other, Want::Full);
    let view = node.view(NOW).unwrap();
    let mut asked = node.turn(NOW + 50, |device, turn| device.press(Some(&view), Press::Next, nonce(1), turn));
    let effects = other.receive(&node.own, take_send(&mut asked), NOW + 50);
    let answer = take_send(&mut other.finish(work(&effects), NOW + 50));
    node.receive(&other.own, answer, NOW + 100);
    assert!(node.device.looks_due(NOW + 100).is_empty(), "the last look began 100 ms ago");
    assert!(node.device.next_deadline_ms().is_some_and(|wake| wake <= NOW + LOOK_SOON_MS), "woken for it");
    assert_eq!(node.device.looks_due(NOW + LOOK_SOON_MS), vec![(target, Want::Full)]);
}

#[test]
fn steer_notice_and_command_refresh_share_c39_spacing() {
    let (mut node, mut other) = pair();
    let target = peer(node.line, &other.own);
    assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
    node.hear(&mut other, Want::Full);
    let view = node.view(NOW).unwrap();
    let mut asked = node.turn(NOW + 50, |device, turn| device.press(Some(&view), Press::Next, nonce(1), turn));
    let effects = other.receive(&node.own, take_send(&mut asked), NOW + 50);
    let answer = take_send(&mut other.finish(work(&effects), NOW + 50));
    node.receive(&other.own, answer, NOW + 100);
    assert!(node.device.peer(target).unwrap().look_owed.is_some());
    assert!(node.device.looks_due(NOW + 100).is_empty());

    other.device.rule.moved();
    let source = peer(other.line, &node.own);
    let notice = other.turn(NOW + 110, |device, turn|
        device.publish(source, nonce(2), Want::Brief, turn)).unwrap();
    node.receive(&other.own, notice, NOW + 110);
    assert!(node.device.looks_due(NOW + 110).is_empty());
    assert_eq!(node.device.next_deadline_ms(), Some(NOW + LOOK_SOON_MS));
    assert_eq!(node.device.looks_due(NOW + LOOK_SOON_MS), vec![(target, Want::Full)]);
}

/// W31: no full look goes while a command is out to the device or a press waits for it. So
/// presses closer together than the answer time (a held key) end in one look; presses spaced
/// wider than that get at most one look each (`presses_spaced_wider_than_the_answer_get_at_most_one_look_each`).
#[test]
fn no_full_look_goes_while_a_press_is_out_or_waiting() {
    let (mut node, mut other) = pair();
    let target = peer(node.line, &other.own);
    assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
    node.hear(&mut other, Want::Full);
    let view = node.view(NOW).unwrap();
    let mut sends = Vec::new();
    for n in 1..=4 {
        sends.extend(node.turn(NOW + 1_000, |device, turn| device.press(Some(&view), Press::Next, nonce(n), turn)));
    }
    assert_eq!(sends.len(), 1, "one command out at a time");
    let mut now = NOW + 1_000;
    let mut looks_mid_run = Vec::new();
    let mut answered = 0;
    while !sends.is_empty() {
        now += 100;
        let ask = take_send(&mut sends);
        let effects = other.receive(&node.own, ask, now);
        let answer = take_send(&mut other.finish(work(&effects), now));
        // The next waiting press goes out with the answer: keep only what is sent.
        sends = node.receive(&other.own, answer, now).into_iter().filter(|effect| matches!(effect, LiveEffect::Send { .. })).collect();
        answered += 1;
        let due = node.device.looks_due(now);
        if !sends.is_empty() && !due.is_empty() {
            looks_mid_run.push((answered, due));
        }
    }
    eprintln!("a run of four Next presses: {answered} answered; looks due mid-run: {looks_mid_run:?}");
    assert!(looks_mid_run.iter().all(|(_, due)| due.iter().all(|(_, want)| *want != Want::Full)) || looks_mid_run.is_empty(),
        "no owed full look while the run goes on");
    assert_eq!(node.device.looks_due(now), vec![(target, Want::Full)], "the run ends in its one look");
}

/// W31: the owed look's answer can find the steered device not yet as the command leaves it
/// (Next answered while the next song loads; a seek while it buffers): then it is looked at
/// again, `LOOK_SOON_MS` apart, until it is so, and no longer than `EXPECT_MS`.
#[test]
fn a_device_still_loading_after_a_command_is_looked_at_again_until_it_plays() {
    // (Next, loading when it answers), (a seek, buffering when it answers), (a seek answered
    // while it still plays, buffering just after).
    for (press, seek, after) in [(Press::Next, false, false), (Press::Next, true, false), (Press::Next, true, true)] {
        let (mut node, mut other) = pair();
        other.player.sound();
        let target = peer(node.line, &other.own);
        assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
        node.hear(&mut other, Want::Full);
        let view = node.view(NOW).unwrap();
        assert!(view.player.playing);
        let press = if seek { Press::Seek(40.0) } else { press };
        let mut asked = node.turn(NOW + 1_000, |device, turn| device.press(Some(&view), press, nonce(1), turn));
        // The device takes the command and is loading (or buffering): it means to play, nothing sounds.
        if !after {
            other.player.facts.sounding_queue = None;
        }
        let effects = other.receive(&node.own, take_send(&mut asked), NOW + 1_000);
        let answer = take_send(&mut other.finish(work(&effects), NOW + 1_000));
        node.receive(&other.own, answer, NOW + 1_000);
        other.player.facts.sounding_queue = None;
        let mut now = NOW + 1_000;
        let mut looks = 0;
        for _ in 0..3 {
            now += LOOK_SOON_MS;
            assert_eq!(node.device.looks_due(now), vec![(target, Want::Full)], "seek {seek} after {after}: looked at again at +{}", now - NOW - 1_000);
            node.hear_at(&mut other, Want::Full, now);
            looks += 1;
            assert!(!node.view(now).unwrap().player.playing, "seek {seek}: shown as it is, loading");
        }
        other.player.sound();
        now += LOOK_SOON_MS;
        assert_eq!(node.device.looks_due(now), vec![(target, Want::Full)]);
        node.hear_at(&mut other, Want::Full, now);
        looks += 1;
        let shown = node.view(now).unwrap();
        assert!(shown.player.playing && !shown.stale, "seek {seek}: up to date once it plays");
        assert!(node.device.looks_due(now + LOOK_SOON_MS).is_empty(), "seek {seek}: no more looks owed after {looks}");
    }
    // A device that never starts: `LOOK_SOON_MS` apart for `EXPECT_MS`, then `LOOK_AGAIN_MS`
    // apart until `EXPECT_LONG_MS` after the answer (W31 review, MUST 3), then the 5 s look.
    let (mut node, mut other) = pair();
    other.player.sound();
    let target = peer(node.line, &other.own);
    assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
    node.hear(&mut other, Want::Full);
    let view = node.view(NOW).unwrap();
    let mut asked = node.turn(NOW + 1_000, |device, turn| device.press(Some(&view), Press::Next, nonce(1), turn));
    other.player.facts.sounding_queue = None;
    let effects = other.receive(&node.own, take_send(&mut asked), NOW + 1_000);
    let answer = take_send(&mut other.finish(work(&effects), NOW + 1_000));
    node.receive(&other.own, answer, NOW + 1_000);
    let answered = NOW + 1_000;
    let mut now = answered;
    let (mut soon, mut again, mut after) = (Vec::new(), Vec::new(), Vec::new());
    while now < answered + EXPECT_LONG_MS + 2 * LOOK_EVERY_MS {
        now += 50;
        if node.device.looks_due(now).is_empty() {
            continue;
        }
        node.hear_at(&mut other, Want::Full, now);
        let at = now - answered;
        if at <= EXPECT_MS + LOOK_SOON_MS { soon.push(at) } else if at <= EXPECT_LONG_MS { again.push(at) } else { after.push(at) }
    }
    eprintln!("a device that never starts, looked at (ms after the answer): {soon:?} then {again:?} then {after:?}");
    assert!(soon.len() >= 2 && soon.len() <= (EXPECT_MS / LOOK_SOON_MS) as usize + 1, "{soon:?}");
    assert!(soon.windows(2).all(|pair| pair[1] - pair[0] >= LOOK_SOON_MS));
    assert!(again.len() <= ((EXPECT_LONG_MS - EXPECT_MS) / LOOK_AGAIN_MS) as usize, "at most ten more: {again:?}");
    assert!(again.windows(2).all(|pair| pair[1] - pair[0] >= LOOK_AGAIN_MS), "{again:?}");
    assert!(after.windows(2).all(|pair| pair[1] - pair[0] >= LOOK_EVERY_MS), "then only the 5 s look: {after:?}");
}

/// Steering `other`, its full view heard, a Next answered while it loads: a look is owed and
/// a playing state expected. Returns the node, the device and the time of the answer.
fn steered_and_loading_after_next() -> (Node, Node, LivePeer, u64) {
    let (mut node, mut other) = pair();
    other.player.sound();
    let target = peer(node.line, &other.own);
    assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
    node.hear(&mut other, Want::Full);
    let view = node.view(NOW).unwrap();
    let mut asked = node.turn(NOW + 1_000, |device, turn| device.press(Some(&view), Press::Next, nonce(1), turn));
    other.player.facts.sounding_queue = None;
    let effects = other.receive(&node.own, take_send(&mut asked), NOW + 1_000);
    let answer = take_send(&mut other.finish(work(&effects), NOW + 1_000));
    node.receive(&other.own, answer, NOW + 1_000);
    assert_eq!(node.device.looks_due(NOW + 1_000 + LOOK_SOON_MS), vec![(target, Want::Full)], "a look is owed");
    (node, other, target, NOW + 1_000)
}

/// W31 review MUST 1: letting go with a look owed leaves no owed look and no past deadline.
#[test]
fn letting_go_with_a_look_owed_leaves_no_deadline_behind() {
    let (mut node, _other, target, answered) = steered_and_loading_after_next();
    node.turn(answered + 20, |device, _| device.let_go());
    for now in [answered + 20, answered + LOOK_SOON_MS, answered + EXPECT_MS, answered + EXPECT_LONG_MS] {
        assert!(node.device.next_deadline_ms().is_none_or(|at| at > now), "no deadline left in the past at +{}", now - answered);
        assert!(!node.device.looks_due(now).contains(&(target, Want::Full)), "no full look to a device let go");
    }
}

/// W31 review MUST 1: Play here with a look owed: the owed look goes with the steering.
#[test]
fn play_here_with_a_look_owed_leaves_no_deadline_behind() {
    let (mut node, mut other, target, answered) = steered_and_loading_after_next();
    // The owed look finds it still loading: the view is whole, and a look is owed again.
    node.hear_at(&mut other, Want::Full, answered + LOOK_SOON_MS);
    let pressed = answered + LOOK_SOON_MS + 20;
    assert!(node.device.peer(target).unwrap().look_owed.is_some());
    let pull = node.turn(pressed, |device, turn| device.play_here(nonce(7), turn));
    assert!(pull.iter().any(|effect| matches!(effect, LiveEffect::Send { .. })), "the pull is asked: {pull:?}");
    assert_eq!(node.device.selected_peer(), None);
    for now in [pressed, pressed + LOOK_SOON_MS, answered + EXPECT_MS] {
        assert!(node.device.next_deadline_ms().is_none_or(|at| at > now), "no deadline left in the past at +{}", now - answered);
        assert!(!node.device.looks_due(now).contains(&(target, Want::Full)));
    }
}

/// W31 review MUST 1: an owed look held back behind a command that is out is no deadline: the
/// next deadline is that command's own (`WAIT_MS`), not a time the look cannot meet.
#[test]
fn an_owed_look_behind_a_command_out_is_no_deadline() {
    let (mut node, _other, target, answered) = steered_and_loading_after_next();
    let view = node.view(answered).unwrap();
    let asked = node.turn(answered + 10, |device, turn| device.press(Some(&view), Press::Next, nonce(2), turn));
    assert!(asked.iter().any(|effect| matches!(effect, LiveEffect::Send { .. })), "the second Next is out");
    assert_eq!(node.device.next_deadline_ms(), Some(NOW + LOOK_EVERY_MS), "the independent routine Full");
    assert!(node.device.looks_due(answered + 10 + LOOK_SOON_MS).is_empty(), "no look while it is out");
    let routine = NOW + LOOK_EVERY_MS;
    assert_eq!(node.device.looks_due(routine), vec![(target, Want::Full)]);
    assert!(node.turn(routine, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Full), nonce(3), turn)).is_some());
    assert!(node.device.peer(target).unwrap().outgoing.is_some());
}

/// W31 review LATER 5: an owed look that is never answered holds the look slot for `WAIT_MS`,
/// as any look does; then the 5 s look goes, and the deadline is never left behind.
#[test]
fn an_owed_look_never_answered_holds_its_slot_for_wait_ms() {
    let (mut node, _other, target, answered) = steered_and_loading_after_next();
    let asked = node.turn(answered + LOOK_SOON_MS, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(3), turn));
    assert!(asked.is_some(), "the owed look goes");
    let sent = answered + LOOK_SOON_MS;
    assert_eq!(node.device.next_deadline_ms(), Some(sent + WAIT_MS), "the look's own wait");
    assert!(node.device.looks_due(sent + WAIT_MS - 1).is_empty(), "nothing more while it is out");
    assert!(node.view(sent + 1_000).unwrap().stale, "Looking for it… meanwhile");
    node.poll(sent + WAIT_MS);
    assert_eq!(node.device.looks_due(sent + WAIT_MS), vec![(target, Want::Full)], "then a look again");
}

/// W31 review MUST 2 and LATER 5: presses spaced wider than the answer time get at most one
/// full look each, never more, and none while the press is out.
#[test]
fn presses_spaced_wider_than_the_answer_get_at_most_one_look_each() {
    let (mut node, mut other) = pair();
    other.player.sound();
    let target = peer(node.line, &other.own);
    assert!(node.turn(NOW, |device, turn| device.steer(target, turn)));
    node.hear(&mut other, Want::Full);
    let mut now = NOW + 1_000;
    let mut looks = 0;
    for n in 0..6u8 {
        let view = node.view(now).unwrap();
        let mut asked = node.turn(now, |device, turn| device.press(Some(&view), Press::Next, nonce(10 + n), turn));
        let effects = other.receive(&node.own, take_send(&mut asked), now + 100);
        let answer = take_send(&mut other.finish(work(&effects), now + 100));
        node.receive(&other.own, answer, now + 170);
        // Clicked every 0.3 s: 0.13 s with nothing out before the next press.
        for t in [now + 170, now + 250, now + 299] {
            if node.device.looks_due(t).contains(&(target, Want::Full)) {
                node.hear_at(&mut other, Want::Full, t);
                looks += 1;
            }
        }
        now += 300;
    }
    eprintln!("six presses 0.3 s apart: {looks} full looks");
    assert!(looks <= 6, "at most one full look per answered command: {looks}");
}

/// W31 review LATER 2 (raised in MUST 3): a command with no expectation of its own (a volume
/// change) leaves a standing one as it is, so a device still loading is still looked at again.
#[test]
fn a_volume_change_leaves_a_standing_expectation() {
    let (mut node, mut other, target, answered) = steered_and_loading_after_next();
    node.hear_at(&mut other, Want::Full, answered + LOOK_SOON_MS);
    let view = node.view(answered + 200).unwrap();
    let mut asked = node.turn(answered + 200, |device, turn| device.press(Some(&view), Press::Volume(0.4), nonce(4), turn));
    let effects = other.receive(&node.own, take_send(&mut asked), answered + 200);
    let answer = take_send(&mut other.finish(work(&effects), answered + 200));
    node.receive(&other.own, answer, answer_time(answered));
    assert!(node.device.peer(target).unwrap().expect.is_some_and(|expect| expect.playing), "still expected to play");
    // Still loading: looked at again.
    let mut again = false;
    for t in (answered + 300..answered + EXPECT_MS).step_by(50) {
        if node.device.looks_due(t).contains(&(target, Want::Full)) {
            again = true;
            break;
        }
    }
    assert!(again, "the volume change did not stop the looks again");
}

fn answer_time(answered: u64) -> u64 {
    answered + 220
}

/// In the idle notice search there are only the routine and notice looks. Its emitted
/// frames must be at least one floor apart. Command and selection paths are independent.
#[derive(Default)]
struct LookTraffic(BTreeMap<PlaceId, u64>);

impl LookTraffic {
    fn sent(&mut self, effect: &LiveEffect, now: u64) {
        if let LiveEffect::Send { peer, .. } = effect
            && peer.kind == PeerKind::Ask
            && matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Look(Want::Brief | Want::Full), _)))
            && let Some(last) = self.0.insert(peer.to, now)
        {
            assert!(now >= last + LOOK_SOON_MS, "discovery for {:?} at {last} and {now}", peer.to);
        }
    }
}

/// W31 review MUST 1: steer mode at random, with a stand-in device: choose it, press, answer
/// at once, late, while loading or never, let go, Play here, the device gone and back, time
/// passing. After every step core's next deadline is absent or ahead (the check in `turn`),
/// and full looks stay within the bound: one per answered command plus the repeats while it
/// loads, and the 5 s look. Small on purpose: it is not a model of steering.
#[test]
fn steer_mode_at_random_keeps_its_deadline_and_the_look_bound() {
    let mut discovery = discovery_search::Findings::default();
    let mut recovery_outcomes = [0; 2];
    for seed in 0..300u64 {
        let mut responsive = discovery_search::DiscoverySearch::new(seed);
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut roll = |n: u64| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng % n
        };
        let (mut node, mut other) = pair();
        other.player.sound();
        let target = peer(node.line, &other.own);
        let mut now = NOW;
        let mut to_other: Vec<(u64, LiveEffect)> = Vec::new();
        let mut to_node: Vec<(u64, LiveEffect)> = Vec::new();
        let (mut full_looks, mut done, mut steers) = (0u64, 0u64, 0u64);
        let mut presses = press_tests::PressLedger::default();
        let mut next_nonce = 0u64;
        let mut fresh = || {
            next_nonce += 1;
            let mut bytes = [0u8; 16];
            bytes[..8].copy_from_slice(&next_nonce.to_le_bytes());
            bytes[8] = 0xA7;
            Nonce::from_bytes(bytes)
        };
        let start = now;
        for step in 0..200 {
            let entropy = seed.wrapping_mul(0xD6E8_FEB8_6659_FD93) ^ (step as u64).wrapping_mul(0x9E37_79B9);
            responsive.step(step, entropy, &mut discovery);
            let mut out = Vec::new();
            match roll(12) {
                0 => {
                    if node.turn(now, |device, turn| device.steer(target, turn)) {
                        steers += 1;
                    }
                }
                1 | 2 => {
                    let press = [Press::Next, Press::Toggle, Press::Previous, Press::Seek(30.0), Press::Volume(0.5)][roll(5) as usize];
                    let view = node.view(now);
                    let nonce = fresh();
                    let peer = view.as_ref().map(|view| view.peer).or_else(|| node.device.selected_peer());
                    let refused = match peer {
                        None => Some(PressRefusalReason::NoSelection),
                        Some(peer) if !node.authority(peer, now) => Some(PressRefusalReason::SelectionChanged),
                        _ => None,
                    };
                    presses.pressed(nonce, peer, None, refused);
                    out = node.turn(now, |device, turn| device.press(view.as_ref(), press, nonce, turn));
                }
                3 => node.turn(now, |device, _| device.let_go()),
                4 if roll(4) == 0 => {
                    let nonce = fresh();
                    let peer = node.device.selected_peer();
                    let refused = match peer {
                        None => Some(PressRefusalReason::NoSelection),
                        Some(peer) if !node.authority(peer, now) => Some(PressRefusalReason::SelectionChanged),
                        _ => None,
                    };
                    presses.pressed(nonce, peer, None, refused);
                    out = node.turn(now, |device, turn| device.play_here(nonce, turn));
                }
                5 => node.revoked = if node.revoked.is_some() { None } else { Some(other.own.place) },
                6 => {
                    if other.player.facts.sounding_queue.is_some() { other.player.facts.sounding_queue = None } else { other.player.sound() }
                }
                7 | 8 => now += [10, 50, 150, 400, 1_000, 3_000, 6_000][roll(7) as usize],
                _ => {
                    let nonce = fresh();
                    out = node.turn(now, |device, turn| device.poll(Some(nonce), turn));
                    for (peer_id, want) in node.device.looks_due(now) {
                        let nonce = fresh();
                        out.extend(node.turn(now, |device, turn| device.ask(peer_id, LiveAsk::Look(want), nonce, turn)));
                    }
                }
            }
            out.extend(node.device.take_press_outcomes());
            // What the node sends goes to the device: delivered now, a moment later, or never.
            for effect in out {
                presses.effect(&effect);
                if let LiveEffect::Send { peer: message, .. } = &effect {
                    if message.kind == PeerKind::Ask && matches!(LiveAsk::read(&message.payload), Some((LiveAsk::Look(Want::Full), _))) {
                        full_looks += 1;
                    }
                    match roll(6) {
                        0 => {}
                        n => to_other.push((now + [0, 0, 80, 200, 900, 13_000][n as usize], effect)),
                    }
                }
            }
            // Deliveries due now, each way.
            to_other.sort_by_key(|(at, _)| *at);
            while to_other.first().is_some_and(|(at, _)| *at <= now) {
                let (_, effect) = to_other.remove(0);
                let effects = other.receive(&node.own, effect, now);
                for effect in effects {
                    match effect {
                        LiveEffect::Work { id, .. } => {
                            for answer in other.finish(id, now) {
                                if matches!(answer, LiveEffect::Send { .. }) {
                                    to_node.push((now + [0, 60, 170, 700][roll(4) as usize], answer));
                                }
                            }
                        }
                        send @ LiveEffect::Send { .. } => to_node.push((now + [0, 60, 170, 700][roll(4) as usize], send)),
                        _ => {}
                    }
                }
            }
            to_node.sort_by_key(|(at, _)| *at);
            while to_node.first().is_some_and(|(at, _)| *at <= now) {
                let (_, effect) = to_node.remove(0);
                if let LiveEffect::Send { peer: message, .. } = &effect
                    && message.kind == PeerKind::Answer
                    && matches!(LiveAnswer::read(&message.payload), Some(LiveAnswer::Changed | LiveAnswer::Done | LiveAnswer::AlreadySo))
                {
                    done += 1;
                }
                let mut more = node.receive(&other.own, effect, now);
                more.extend(node.device.take_press_outcomes());
                for effect in more {
                    presses.effect(&effect);
                    if matches!(effect, LiveEffect::Send { .. }) {
                        to_other.push((now, effect));
                    }
                }
            }
        }
        let mut closing = node.device.close(node.line, now);
        closing.extend(node.device.take_press_outcomes());
        for effect in &closing {
            presses.effect(effect);
        }
        presses.all_ended(seed);
        // One full look per answered command, the repeats while it loads, the 5 s look, and
        // the first look on each choice.
        let repeats = EXPECT_MS / LOOK_SOON_MS + (EXPECT_LONG_MS - EXPECT_MS) / LOOK_AGAIN_MS + 1;
        let bound = done * (1 + repeats) + (now - start) / LOOK_EVERY_MS + 1 + steers * 2 + 2;
        assert!(full_looks <= bound, "seed {seed}: {full_looks} full looks, bound {bound} ({done} answered, {steers} choices, {} ms)", now - start);
        let resent = steer_changed_recovery(seed + 1);
        recovery_outcomes[usize::from(resent)] += 1;
    }
    discovery.check("steer search");
    assert!(recovery_outcomes.into_iter().all(|count| count > 0));
    eprintln!("C39 steer: 300 × 200 steps, 300 recoveries (no resend, resend): {recovery_outcomes:?}");
}

#[test]
fn c39_a_same_version_playing_notice_updates_the_view_and_obeys_look_spacing() {
    let (mut controller, mut player) = pair();
    let target = peer(controller.line, &player.own);
    let controller_peer = peer(player.line, &controller.own);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    controller.hear(&mut player, Want::Full);
    assert!(!controller.view(NOW).unwrap().confirmed_playing);
    assert_eq!(controller.device.next_deadline_ms(), Some(NOW + LOOK_EVERY_MS));
    let correlated_at = controller.device.peer(target).unwrap().state.as_ref().unwrap().since_ms;
    let original = player.against();
    player.player.sound();
    let notice = player.turn(NOW + 10, |device, turn| device.publish(controller_peer, nonce(42), Want::Brief, turn)).unwrap();
    assert_eq!(player.against(), original);
    controller.receive(&player.own, notice, NOW + 10);
    assert!(controller.view(NOW + 10).unwrap().confirmed_playing);
    assert_eq!(controller.device.peer(target).unwrap().state.as_ref().unwrap().since_ms, correlated_at);
    assert_eq!(controller.device.next_deadline_ms(), Some(NOW + LOOK_SOON_MS));
    assert!(controller.device.looks_due(NOW + LOOK_SOON_MS - 1).is_empty());
    // The floor can pass while a command is out. Its reply, not another notice, releases it.
    let view = controller.view(NOW + 20).unwrap();
    let command = take_send(&mut controller.turn(NOW + 20, |device, turn| device.press(Some(&view), Press::Play(false), nonce(43), turn)));
    assert!(controller.device.looks_due(NOW + LOOK_SOON_MS).is_empty());
    let effects = player.receive(&controller.own, command, NOW + LOOK_SOON_MS);
    let reply = take_send(&mut player.finish(work(&effects), NOW + LOOK_SOON_MS));
    controller.receive(&player.own, reply, NOW + LOOK_SOON_MS);
    assert_eq!(controller.device.looks_due(NOW + LOOK_SOON_MS), vec![(target, Want::Full)]);

    controller.device.let_go();
    player.device.rule.moved();
    let notice = player.turn(NOW + 200, |device, turn| device.publish(controller_peer, nonce(44), Want::Brief, turn)).unwrap();
    controller.receive(&player.own, notice, NOW + 201);
    assert_eq!(controller.device.looks_due(NOW + 201), vec![(target, Want::Brief)]);
    let brief = controller.turn(NOW + 201, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Brief), nonce(45), turn)).unwrap();
    let reply = take_send(&mut player.receive(&controller.own, brief, NOW + 202));
    controller.receive(&player.own, reply, NOW + 203);
    assert_eq!(controller.device.next_deadline_ms(), Some(NOW + 201 + LOOK_IDLE_MS));
}

#[test]
fn c39_a_changed_pause_retries_once_after_seeing_the_same_queue_still_playing() {
    let (mut controller, mut player) = pair();
    player.player.sound();
    let target = peer(controller.line, &player.own);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    controller.hear(&mut player, Want::Full);
    let seen = controller.view(NOW).unwrap();
    let sent_at = NOW + 200;
    let pause = take_send(&mut controller.turn(sent_at, |device, turn| device.press(Some(&seen), Press::Play(false), nonce(1), turn)));
    player.device.rule.moved();
    let refused = take_send(&mut player.receive(&controller.own, pause, sent_at + 1));
    assert!(matches!(&refused, LiveEffect::Send { peer, .. } if LiveAnswer::read(&peer.payload) == Some(LiveAnswer::Refused(Why::Changed))));
    assert!(player.player.applies.is_empty());
    controller.receive(&player.own, refused, sent_at + 2);
    assert_eq!(controller.device.looks_due(sent_at + 2), vec![(target, Want::Full)]);
    let look = controller.turn(sent_at + 2, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(2), turn)).unwrap();
    let reply = take_send(&mut player.receive(&controller.own, look, sent_at + 3));
    let mut effects = controller.receive(&player.own, reply, sent_at + 4);
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Send { .. })), "fresh Full should send one retry: {effects:?}");
    let pause = take_send(&mut effects);
    player.device.rule.moved();
    let refused = take_send(&mut player.receive(&controller.own, pause, sent_at + 5));
    let effects = controller.receive(&player.own, refused, sent_at + 6);
    assert!(!effects.iter().any(|effect| matches!(effect, LiveEffect::Send { .. })));
    assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::ScopedRefusal(_))), "a second refusal is shown");
    controller.hear_at(&mut player, Want::Full, sent_at + 2 + LOOK_SOON_MS);
    assert!(player.player.applies.is_empty());
}

#[test]
fn c39_steer_notices_and_looks_keep_the_latest_playing() {
    let mut discovery = discovery_search::Findings::default();
    for seed in 1..=300u64 {
        let mut responsive = discovery_search::DiscoverySearch::new(seed);
        let (mut controller, mut player) = pair();
        let target = peer(controller.line, &player.own);
        let source = peer(player.line, &controller.own);
        assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
        controller.hear(&mut player, Want::Full);
        let mut traffic = LookTraffic(BTreeMap::from([(target.place, NOW)]));
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut sent = VecDeque::new(); // The peer's line preserves its send order.
        let mut held = (player.against(), false);
        let mut now = NOW;
        for n in 1..=80u8 {
            now += 10;
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            responsive.step(usize::from(n), rng, &mut discovery);
            match rng % 4 {
                0 | 1 => {
                    match (rng >> 16) % 5 {
                        0 => player.device.rule.moved(),
                        1 => player.player.facts.queue_number += 1,
                        _ => {}
                    }
                    player.player.facts.playing = !player.player.facts.playing;
                    player.player.facts.sounding_queue = player.player.facts.playing.then_some(player.player.facts.queue_number);
                    let frame = player.turn(now, |device, turn| device.publish(source, nonce(n), Want::Brief, turn)).unwrap();
                    sent.push_back((frame, (player.against(), player.player.facts.playing)));
                }
                2 => {
                    for (id, want) in controller.device.looks_due(now) {
                        let ask = controller.turn(now, |device, turn| device.ask(id, LiveAsk::Look(want), nonce(n), turn)).unwrap();
                        traffic.sent(&ask, now);
                        let reply = take_send(&mut player.receive(&controller.own, ask, now));
                        sent.push_back((reply, (player.against(), player.player.facts.playing)));
                    }
                }
                _ => {
                    if let Some((frame, expected)) = sent.pop_front() {
                        controller.receive(&player.own, frame, now);
                        held = expected;
                    }
                }
            }
            let latest = controller.device.peer(target).unwrap().last_state().unwrap();
            assert_eq!((latest.against, latest.playing), held, "seed {seed}, step {n}");
        }
        for (frame, expected) in sent {
            now += 1;
            controller.receive(&player.own, frame, now);
            let latest = controller.device.peer(target).unwrap().last_state().unwrap();
            assert_eq!((latest.against, latest.playing), expected, "seed {seed}, draining");
        }
        let latest = controller.device.peer(target).unwrap().last_state().unwrap();
        assert_eq!((latest.against, latest.playing), (player.against(), player.player.facts.playing));
    }
    discovery.check("notice search");
    eprintln!("C39 notices: 300 × 80 steps, checking emitted discoveries");
}

#[test]
fn c39_an_older_playing_notice_cannot_undo_a_newer_queue_or_generation() {
    for replaced in [false, true] {
        let (mut controller, mut player) = pair();
        let target = peer(controller.line, &player.own);
        let source = peer(player.line, &controller.own);
        assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
        let old = player.turn(NOW, |device, turn| device.publish(source, nonce(7), Want::Brief, turn)).unwrap();
        if replaced {
            player.player.facts.queue_number += 1;
        } else {
            player.device.rule.moved();
        }
        player.player.sound();
        controller.hear_at(&mut player, Want::Full, NOW + 100);
        controller.receive(&player.own, old, NOW + 110);
        let current = controller.view(NOW + 110).unwrap();
        assert_eq!(current.against, player.against());
        assert!(current.confirmed_playing);
        assert!(controller.device.looks_due(NOW + 110).is_empty());
    }
}

/// Search the recovery branch of the steer-mode command/answer exchange. The receiver
/// independently applies the existing generation and queue check to both transmissions.
fn steer_changed_recovery(seed: u64) -> bool {
    let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut roll = |n| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng % n
    };
    let (mut controller, mut player) = pair();
    let (press, command) = match roll(2) {
        0 => (Press::Play(false), Command::Pause),
        _ => (Press::Play(true), Command::Play),
    };
    if command != Command::Play {
        player.player.sound();
    }
    let target = peer(controller.line, &player.own);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    controller.hear(&mut player, Want::Full);
    let seen = controller.view(NOW).unwrap();
    let pressed = NOW + 100;
    let first = take_send(&mut controller.turn(pressed, |device, turn| device.press(Some(&seen), press, nonce(1), turn)));
    player.device.rule.moved();
    let declined = take_send(&mut player.receive(&controller.own, first, pressed + 2));
    assert!(matches!(&declined, LiveEffect::Send { peer, .. } if LiveAnswer::read(&peer.payload) == Some(LiveAnswer::Refused(Why::Changed))));
    assert!(player.player.applies.is_empty());
    controller.receive(&player.own, declined, pressed + 3);
    let look_at = pressed + 3;
    assert_eq!(controller.device.next_deadline_ms(), Some(look_at));
    assert_eq!(controller.device.looks_due(look_at), vec![(target, Want::Full)]);
    let look = controller.turn(look_at, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(2), turn)).unwrap();

    let replaced = roll(4) == 0;
    let switched = roll(3) == 0;
    if replaced {
        player.player.facts.queue_number += 1;
    }
    if switched {
        player.player.facts.playing = !player.player.facts.playing;
    }
    player.player.facts.sounding_queue = player.player.facts.playing.then_some(player.player.facts.queue_number);
    let state = take_send(&mut player.receive(&controller.own, look, look_at + 1));
    let age = [51, 1_999, 2_000, 2_001][roll(4) as usize];
    let expect_retry = !switched && !replaced && age < 2_000;
    let mut effects = controller.receive(&player.own, state, pressed + age);
    assert_eq!(effects.iter().any(|effect| matches!(effect, LiveEffect::Send { .. })), expect_retry, "seed {seed}");

    if expect_retry {
        let retry = take_send(&mut effects);
        let LiveEffect::Send { peer: frame, .. } = &retry else { unreachable!() };
        let Some((LiveAsk::Do { command: retried, against }, _)) = LiveAsk::read(&frame.payload) else { panic!("not a command") };
        assert_eq!(retried, command);
        assert_eq!(against, player.against());
        assert_eq!(against.queue_number, seen.against.queue_number);
        assert_ne!(frame.nonce, nonce(1));
        assert_ne!(frame.nonce, nonce(2));

        // The target can replace the queue even after the fresh Full. Its original
        // check remains the final protection against acting on that replacement.
        if roll(2) == 0 {
            player.player.facts.queue_number += 1;
            player.device.rule.moved();
        }
        let reply = player.receive(&controller.own, retry, pressed + age + 1);
        if player.player.facts.queue_number == seen.against.queue_number {
            let id = work(&reply);
            player.finish(id, pressed + age + 1);
            assert_eq!(player.player.applies.len(), 1);
        } else {
            assert!(player.player.applies.is_empty());
            assert!(matches!(&reply[..], [LiveEffect::Send { peer, .. }] if LiveAnswer::read(&peer.payload) == Some(LiveAnswer::Refused(Why::Changed))));
        }
    } else {
        assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::ScopedRefusal(_))), "seed {seed}");
    }
    expect_retry
}

#[test]
fn c39_changed_recovery_retires_an_older_look_and_expires_without_a_new_answer() {
    let (mut controller, mut player) = pair();
    player.player.sound();
    let target = peer(controller.line, &player.own);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    controller.hear(&mut player, Want::Full);
    let seen = controller.view(NOW).unwrap();
    let old_at = NOW + LOOK_SOON_MS;
    let old_look = controller.turn(old_at, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(7), turn)).unwrap();
    let pressed = old_at + 20;
    let pause = take_send(&mut controller.turn(pressed, |device, turn| device.press(Some(&seen), Press::Play(false), nonce(1), turn)));
    player.device.rule.moved();
    let refused = take_send(&mut player.receive(&controller.own, pause, pressed + 1));
    // The old look can have sampled the new generation too. It is still not the
    // Full requested because of this refusal, and cannot consume the pending press.
    let old_reply = take_send(&mut player.receive(&controller.own, old_look, pressed + 1));
    controller.receive(&player.own, refused, pressed + 2);
    let fresh_at = pressed + 2;
    assert_eq!(controller.device.looks_due(fresh_at), vec![(target, Want::Full)]);
    assert_eq!(controller.device.next_deadline_ms(), Some(fresh_at));
    let _unanswered = controller.turn(fresh_at, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Full), nonce(8), turn)).unwrap();
    assert!(controller.receive(&player.own, old_reply, pressed + 3).is_empty(), "old request id is gone");
    assert_eq!(controller.device.next_deadline_ms(), Some(pressed + 2_000));
    assert!(controller.poll(pressed + 1_999).is_empty());
    let timed_out = controller.poll(pressed + 2_000);
    assert!(matches!(&timed_out[..], [LiveEffect::ScopedRefusal(_)]));
    assert_eq!(controller.device.next_deadline_ms(), Some(fresh_at + WAIT_MS));
}

#[test]
fn c39_next_refusal_refreshes_duplicate_entries_and_edits_without_resending() {
    for duplicate in [true, false] {
        let (mut controller, mut player) = pair();
        player.player.sound();
        player.player.queued = if duplicate { vec!["hill".into(), "bay".into()] } else { vec!["glen".into()] };
        let id = peer(controller.line, &player.own);
        assert!(controller.turn(NOW, |device, turn| device.steer(id, turn)));
        controller.hear(&mut player, Want::Full);
        let seen = controller.view(NOW).unwrap();
        let pressed = NOW + LOOK_SOON_MS;
        let next = take_send(&mut controller.turn(pressed, |device, turn|
            device.press(Some(&seen), Press::Next, nonce(1), turn)));

        // A, A, B advances to the second A, or an edit replaces what follows the current A.
        // Neither changes the displayed song ID or the queue number.
        if duplicate {
            player.player.queued.remove(0);
        } else {
            player.player.queued[0] = "bay".into();
        }
        player.device.rule.moved();
        let declined = take_send(&mut player.receive(&controller.own, next, pressed + 1));
        let effects = controller.receive(&player.own, declined, pressed + 2);
        assert!(matches!(&effects[..], [LiveEffect::Answered { answer: Some(LiveAnswer::Refused(Why::Changed)), .. },
            LiveEffect::ScopedRefusal(refusal)] if refusal.said.words.ends_with("Nothing was done.")));
        assert_eq!(controller.device.looks_due(pressed + 2), vec![(id, Want::Full)]);
        controller.hear_at(&mut player, Want::Full, pressed + 2);
        let fresh = controller.view(pressed + 2).unwrap();
        assert_eq!(fresh.player.full.now, seen.player.full.now);
        assert_eq!(fresh.player.full.queue[0].id, "bay");
        assert_ne!(fresh.against, seen.against);
        assert!(controller.poll(pressed + RETRY_PRESS_MS).is_empty());
        assert!(player.player.applies.is_empty());
    }
}

fn refused_pause(controller: &mut Node, player: &mut Node) -> (LivePeer, u64) {
    player.player.sound();
    let target = peer(controller.line, &player.own);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    controller.hear(player, Want::Full);
    let seen = controller.view(NOW).unwrap();
    let at = NOW + LOOK_SOON_MS;
    let pause = take_send(&mut controller.turn(at, |device, turn|
        device.press(Some(&seen), Press::Play(false), nonce(1), turn)));
    player.device.rule.moved();
    let refused = take_send(&mut player.receive(&controller.own, pause, at + 1));
    assert!(matches!(&controller.receive(&player.own, refused, at + 2)[..],
        [LiveEffect::Answered { answer: Some(LiveAnswer::Refused(Why::Changed)), .. }]));
    (target, at + 2)
}

fn c41_steered_pair() -> (Node, Node, LivePeer) {
    let (mut controller, mut player) = pair();
    player.player.sound();
    let target = peer(controller.line, &player.own);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    controller.hear(&mut player, Want::Full);
    (controller, player, target)
}

fn c41_assert_new_bar(controller: &Node, now: u64, playing: bool) {
    let view = controller.view(now);
    assert!(view.as_ref().unwrap().stale);
    let (summary, words) = controller.device.steering_presentation(view.as_ref(), now, &|peer, now| controller.authority(peer, now));
    let shown = summary.as_ref().map(|summary| (summary.title.as_str(), summary.artist.as_str(), summary.playing));
    assert_eq!(shown, Some(("Harbour Road", "Cedar Mile", playing)));
    assert_ne!(words.status, words::LOOKING_FOR_IT);
}

#[test]
fn c41_changed_answer_updates_the_bar_before_the_full() {
    let (mut controller, mut player, target) = c41_steered_pair();
    let view = controller.view(NOW + 1);
    let next = take_send(&mut controller.turn(NOW + 1, |device, turn|
        device.press_on_player(view.as_ref(), Press::Next, nonce(31), turn)));
    let work = work(&player.receive(&controller.own, next, NOW + 2));
    player.player.current = "new-track";
    let reply = take_send(&mut player.finish(work, NOW + 3));
    assert!(matches!(controller.receive(&player.own, reply, NOW + 4).as_slice(),
        [LiveEffect::Answered { answer: Some(LiveAnswer::Changed), .. }]));
    assert_eq!(controller.rows(NOW + 4)[0].about, "Playing Harbour Road");
    c41_assert_new_bar(&controller, NOW + 4, true);
    let sent_at = NOW + LOOK_SOON_MS;
    assert_eq!(controller.device.looks_due(sent_at), vec![(target, Want::Full)]);
    let look = controller.turn(sent_at, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Full), nonce(34), turn)).unwrap();
    let mut replies = player.receive(&controller.own, look, sent_at);
    controller.receive(&player.own, take_send(&mut replies), sent_at + 2_000);
    assert!(controller.device.steering_summary(sent_at + 2_000, &|peer, now| controller.authority(peer, now)).is_none());
    let full = controller.view(sent_at + 2_000).unwrap().player.full;
    assert_eq!(full.now.unwrap().duration, 230);
    assert_eq!(full.queue.len(), 3);
    let (_, delays) = controller.device.steering_full_delays().unwrap();
    assert_eq!((delays.len(), delays.front().copied()), (1, Some(SteeringFullDelay::Completed(LOOK_SOON_MS + 2_000 - 4))));
}

#[test]
fn c41_new_notice_updates_the_bar_before_the_full() {
    let (mut controller, mut player, target) = c41_steered_pair();
    player.device.rule.moved();
    player.player.current = "new-track";
    player.player.facts.playing = false;
    busy_witness_notice(&mut controller, &mut player, NOW + 1, 32);
    c41_assert_new_bar(&controller, NOW + 1, false);
    assert_eq!(controller.rows(NOW + 1)[0].about, "Paused on Harbour Road");
    assert!(!controller.rows(NOW + 1)[0].ready, "a notice supplies display facts, not command evidence");
    assert!(controller.device.looks_due(NOW + LOOK_SOON_MS - 1).is_empty());
    assert_eq!(controller.device.looks_due(NOW + LOOK_SOON_MS), vec![(target, Want::Full)]);
    let expired = NOW + 1 + FRESH_MS;
    let view = controller.view(expired);
    let (_, words) = controller.device.steering_presentation(view.as_ref(), expired, &|peer, now| controller.authority(peer, now));
    assert_eq!(words.status, words::LOOKING_FOR_IT);
}

#[test]
fn c41_new_brief_updates_the_bar_before_the_full() {
    let (mut controller, mut player, _) = c41_steered_pair();
    player.device.rule.moved();
    player.player.current = "new-track";
    controller.hear_at(&mut player, Want::Brief, NOW + 1);
    c41_assert_new_bar(&controller, NOW + 1, true);
}

#[test]
fn c41_chosen_row_keeps_the_busy_brief_while_the_first_full_is_held() {
    let (mut controller, mut player) = pair();
    controller.player.facts.playing = false;
    controller.player.facts.sounding_queue = None;
    player.player.current = "new-track";
    player.player.sound();
    player.device.rule.wait(NOW, 500);
    controller.hear(&mut player, Want::Brief);
    let target = peer(controller.line, &player.own);
    let before = controller.rows(NOW);
    assert_eq!(before[0].about, "In the middle of something…");
    let look = take_send(&mut controller.turn(NOW + 1, |device, turn|
        device.choose(target, false, nonce(56), turn)));
    assert_eq!(controller.device.selected_peer(), Some(target));
    assert!(matches!(LiveAsk::read(&sent(look).1.payload), Some((LiveAsk::Look(Want::Full), _))));
    let (summary, _) = controller.device.steering_presentation(None, NOW + 2, &|peer, now| controller.authority(peer, now));
    assert!(summary.is_some_and(|summary| summary.title == "Harbour Road" && summary.playing));
    let chosen = controller.rows(NOW + 2);
    assert_eq!(chosen[0].about, before[0].about);
    assert_eq!(chosen[0].playing, before[0].playing);
}

#[test]
fn c41_reordered_full_after_busy_cannot_replace_newer_row_facts() {
    let (mut controller, mut player, target) = c41_steered_pair();
    let at = NOW + LOOK_EVERY_MS;
    assert_eq!(controller.device.looks_due(at), vec![(target, Want::Full)]);
    let look = controller.turn(at, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Full), nonce(60), turn)).unwrap();
    player.player.facts.playing = false;
    player.player.facts.sounding_queue = None;
    let old_full = take_send(&mut player.receive(&controller.own, look, at));
    // A relay holds the Full for A while it forwards the two later command answers.
    player.player.sound();
    c41_next_answer(&mut controller, &mut player, "new-track", at + 10, 61);
    let view = controller.view(at + 110);
    let next = take_send(&mut controller.turn(at + 110, |device, turn|
        device.press_on_player(view.as_ref(), Press::Next, nonce(62), turn)));
    player.device.rule.wait(at + 110, 50);
    let reply = take_send(&mut player.receive(&controller.own, next, at + 111));
    assert!(matches!(controller.receive(&player.own, reply, at + 112).first(),
        Some(LiveEffect::Answered { answer: Some(LiveAnswer::Refused(Why::Busy)), .. })));
    assert!(!controller.rows(at + 112)[0].ready);
    controller.receive(&player.own, old_full, at + 2_000);
    let heard = controller.device.peer(target).unwrap().state.as_ref().unwrap();
    assert!(heard.fresh(at + 2_000));
    assert_eq!(heard.state.title, "North Arcade");
    assert!(!heard.state.playing);
    let view = controller.view(at + 2_000);
    let (summary, words) = controller.device.steering_presentation(view.as_ref(), at + 2_000, &|peer, now| controller.authority(peer, now));
    assert!(summary.is_some_and(|summary| summary.title == "Harbour Road" && summary.playing));
    assert_ne!(words.status, words::LOOKING_FOR_IT);
    let rows = controller.rows(at + 2_000);
    assert_eq!(rows[0].about, "Playing Harbour Road");
    assert!(rows[0].playing);
    assert!(!rows[0].ready, "the old Full cannot make the row ready to pause the new song");
}

fn c41_next_answer(controller: &mut Node, player: &mut Node, title: &'static str, at: u64, number: u8) {
    let view = controller.view(at);
    let next = take_send(&mut controller.turn(at, |device, turn|
        device.press_on_player(view.as_ref(), Press::Next, nonce(number), turn)));
    let work = work(&player.receive(&controller.own, next, at + 1));
    player.player.current = title;
    let reply = take_send(&mut player.finish(work, at + 2));
    assert!(matches!(controller.receive(&player.own, reply, at + 3).as_slice(),
        [LiveEffect::Answered { answer: Some(LiveAnswer::Changed), .. }]));
}

#[test]
fn c41_a_bare_busy_reply_keeps_the_song_from_the_answer_ahead_of_it() {
    let (mut controller, mut player, target) = c41_steered_pair();
    c41_next_answer(&mut controller, &mut player, "new-track", NOW + 1, 40);
    let at = NOW + LOOK_SOON_MS;
    let look = controller.turn(at, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Full), nonce(41), turn)).unwrap();
    let full = take_send(&mut player.receive(&controller.own, look, at));
    let view = controller.view(at);
    let next = take_send(&mut controller.turn(at + 1, |device, turn|
        device.press_on_player(view.as_ref(), Press::Next, nonce(42), turn)));
    player.device.rule.wait(at + 1, 50);
    let reply = take_send(&mut player.receive(&controller.own, next, at + 2));
    assert!(matches!(controller.receive(&player.own, reply, at + 3).first(),
        Some(LiveEffect::Answered { answer: Some(LiveAnswer::Refused(Why::Busy)), .. })));
    c41_assert_new_bar(&controller, at + 3, true);
    assert_eq!(controller.rows(at + 3)[0].about, "Playing Harbour Road");
    assert!(controller.device.peer(target).unwrap().state.is_none());
    controller.receive(&player.own, full, at + 2_000);
    assert_eq!(controller.view(at + 2_000).unwrap().player.full.now.unwrap().title, "Harbour Road");
}

#[test]
fn c41_a_newer_notice_retires_the_pending_answer_before_a_different_full() {
    for queue in [42, 41] {
        let (mut controller, mut player, target) = c41_steered_pair();
        c41_next_answer(&mut controller, &mut player, "new-track", NOW + 1, 45);
        player.device.rule.moved();
        player.player.current = "hill";
        player.player.facts.queue_number = queue;
        busy_witness_notice(&mut controller, &mut player, NOW + 100, 46);
        assert!(controller.device.peer(target).unwrap().full_wait.is_none());
        controller.hear_at(&mut player, Want::Full, NOW + 2_000);
        assert!(controller.device.steering_full_delays().unwrap().1.is_empty());
    }
}

#[test]
fn c41_a_newer_answer_has_its_own_full_timing() {
    let (mut controller, mut player, target) = c41_steered_pair();
    c41_next_answer(&mut controller, &mut player, "new-track", NOW + 1, 51);
    let at = NOW + LOOK_SOON_MS;
    let look = controller.turn(at, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Full), nonce(52), turn)).unwrap();
    let old_full = take_send(&mut player.receive(&controller.own, look, at));
    c41_next_answer(&mut controller, &mut player, "hill", at + 10, 53);
    controller.receive(&player.own, old_full, at + 1_000);
    assert!(controller.device.steering_full_delays().unwrap().1.is_empty());
    controller.hear_at(&mut player, Want::Full, at + 2_000);
    let delays = controller.device.steering_full_delays().unwrap().1;
    assert_eq!((delays.len(), delays.front()), (1, Some(&SteeringFullDelay::Completed(1_987))));
}

#[test]
fn c41_an_unfinished_timing_ends_once_after_a_minute() {
    let (mut controller, mut player, _) = c41_steered_pair();
    c41_next_answer(&mut controller, &mut player, "new-track", NOW + 1, 47);
    let late = NOW + 4 + 60_001;
    controller.poll(late);
    let delays = controller.device.steering_full_delays().unwrap().1;
    assert_eq!((delays.len(), delays.front()), (1, Some(&SteeringFullDelay::OverMinute)));
    controller.hear_at(&mut player, Want::Full, late + 1);
    controller.poll(late + 2);
    assert_eq!(controller.device.steering_full_delays().unwrap().1.len(), 1);
}

#[test]
fn c41_diagnostics_keeps_ten_completed_intervals_for_the_right_version() {
    let (mut controller, mut player, target) = c41_steered_pair();
    let older = player.turn(NOW, |device, turn| device.state(Want::Full, turn));
    let mut newer = older.clone();
    newer.against.at.generation = 9;
    newer.against.at.minute += 1;
    let remote = controller.device.peer_mut(target).unwrap();
    for delay in 1..=12 {
        remote.full_wait = Some(FullWait {
            against: Against { at: At { minute: minute(NOW), ..newer.against.at }, ..newer.against },
            title: newer.title.clone(), artist: newer.artist.clone(), answered_ms: NOW,
        });
        remote.check_full_wait(&older, NOW + delay, true);
        assert!(remote.full_wait.is_some());
        remote.check_full_wait(&newer, NOW + delay, true);
        assert!(remote.full_wait.is_none());
    }
    let (_, delays) = controller.device.steering_full_delays().unwrap();
    assert_eq!(delays.iter().copied().collect::<Vec<_>>(), (3..=12).map(SteeringFullDelay::Completed).collect::<Vec<_>>());
    controller.device.close(controller.line, NOW + 13);
    assert!(controller.device.steering_full_delays().is_none());
}

fn busy_witness_look(controller: &mut Node, player: &mut Node, want: Want, at: u64, n: u8) -> Vec<LiveEffect> {
    let target = peer(controller.line, &player.own);
    assert_eq!(controller.device.looks_due(at), vec![(target, want)]);
    let ask = controller.turn(at, |device, turn| device.ask(target, LiveAsk::Look(want), nonce(n), turn)).unwrap();
    let reply = take_send(&mut player.receive(&controller.own, ask, at));
    controller.receive(&player.own, reply, at + 5)
}

fn busy_witness_notice(controller: &mut Node, player: &mut Node, at: u64, n: u8) {
    let target = peer(player.line, &controller.own);
    let notice = player.turn(at, |device, turn| device.publish(target, nonce(n), Want::Brief, turn)).unwrap();
    controller.receive(&player.own, notice, at);
}

#[test]
fn c39_busy_witness_row_pause_probes_after_urgent_brief_is_busy() {
    let (mut controller, mut player) = pair();
    player.player.sound();
    player.device.rule.wait(NOW, 500);
    busy_witness_look(&mut controller, &mut player, Want::Brief, NOW, 30);
    let target = peer(controller.line, &player.own);
    assert!(controller.turn(NOW + 10, |device, turn| device.pause_row(target, nonce(31), turn)).is_empty());
    player.device.rule.moved();
    busy_witness_notice(&mut controller, &mut player, NOW + 50, 32);
    busy_witness_look(&mut controller, &mut player, Want::Brief, NOW + 50, 33);
    let next = NOW + 50 + LOOK_AGAIN_MS;
    assert!(controller.device.looks_due(next - 1).is_empty());
    assert_eq!(controller.device.next_deadline_ms(), Some(next));
    let mut effects = busy_witness_look(&mut controller, &mut player, Want::Brief, next, 34);
    let pause = sent(take_send(&mut effects)).1;
    assert!(matches!(LiveAsk::read(&pause.payload), Some((LiveAsk::Do { command: Command::Pause, .. }, _))));
    assert_eq!(pause.nonce, nonce(31));
}

#[test]
fn c39_busy_witness_chosen_pause_probes_after_same_generation_playing_notice() {
    let (mut controller, mut player) = pair();
    let target = peer(controller.line, &player.own);
    player.device.rule.wait(NOW, 30);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    busy_witness_look(&mut controller, &mut player, Want::Full, NOW, 40);
    let view = controller.view(NOW + 10);
    assert!(controller.turn(NOW + 10, |device, turn|
        device.press(view.as_ref(), Press::Play(false), nonce(41), turn)).is_empty());
    player.device.rule.moved();
    busy_witness_notice(&mut controller, &mut player, NOW + 20, 42);
    busy_witness_look(&mut controller, &mut player, Want::Full, NOW + 20, 43);
    player.player.sound();
    busy_witness_notice(&mut controller, &mut player, NOW + 30, 44);
    let next = NOW + 20 + LOOK_AGAIN_MS;
    assert!(controller.device.looks_due(next - 1).is_empty());
    assert_eq!(controller.device.next_deadline_ms(), Some(next));
    let mut effects = busy_witness_look(&mut controller, &mut player, Want::Full, next, 45);
    let pause = sent(take_send(&mut effects)).1;
    assert!(matches!(LiveAsk::read(&pause.payload), Some((LiveAsk::Do { command: Command::Pause, .. }, _))));
    assert_eq!(pause.nonce, nonce(41));
}

#[test]
fn c39_busy_witness_unanswered_resend_retires_under_its_account() {
    for same_account in [false, true] {
        let (mut controller, mut player) = pair();
        let (target, at) = refused_pause(&mut controller, &mut player);
        let mut answer = busy_witness_look(&mut controller, &mut player, Want::Full, at, 50);
        let resend = sent(take_send(&mut answer)).1;
        assert!(matches!(LiveAsk::read(&resend.payload), Some((LiveAsk::Do { command: Command::Pause, .. }, _))));
        let retired = controller.device.close(controller.line, at + 1_000);
        assert!(retired.iter().any(|effect| matches!(effect, LiveEffect::Unknown(_))));
        assert!(retired.iter().all(|effect| !matches!(effect, LiveEffect::Say(_) | LiveEffect::ScopedRefusal(_))), "{retired:?}");
        assert!(controller.poll(at + 1_001).is_empty());
        let line = if same_account { NEW_LINE } else {
            LineId { account_generation: LINE.account_generation + 1, line_generation: 1 }
        };
        assert!(controller.device.ready(line, ready(&controller.own, vec![player.own.clone()]), at + 1_002).is_empty());
        controller.line = line;
        let out = controller.poll(at + 1_003);
        if same_account {
            assert!(matches!(&out[..], [LiveEffect::ScopedRefusal(refusal)]
                if refusal.account_generation == target.line.account_generation
                    && refusal.said.about == Some(target.device)
                    && refusal.said.reason == Some(crate::link::notice::Reason::here("no-answer"))), "{out:?}");
        } else {
            assert!(out.is_empty(), "{out:?}");
        }
        assert!(controller.poll(at + 1_004).is_empty());
        assert!(controller.device.retired_refusals.is_empty());
    }
}

#[test]
fn c39_unresolved_toggle_supersedes_the_refused_pause_before_the_look_answers() {
    for clear_view in [false, true] {
        let (mut controller, mut player) = pair();
        let (target, at) = refused_pause(&mut controller, &mut player);
        assert_eq!(controller.device.looks_due(at), vec![(target, Want::Full)]);
        let asked = controller.turn(at, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(2), turn)).unwrap();
        assert!(controller.view(at).unwrap().stale);
        if clear_view {
            controller.device.selection.as_mut().unwrap().last_view = None;
        }
        let shown = controller.view(at + 1);
        let effects = controller.turn(at + 1, |device, turn|
            device.press_on_player(shown.as_ref(), Press::Toggle, nonce(3), turn));
        assert!(matches!(&effects[..], [LiveEffect::ScopedRefusal(refusal), LiveEffect::Say(changed)]
            if refusal.said.words.ends_with("Nothing was done.") && changed == words::STEERING_VIEW_CHANGED));
        let full = take_send(&mut player.receive(&controller.own, asked, at + 2));
        assert!(matches!(&controller.receive(&player.own, full, at + 3)[..], [LiveEffect::Answered { .. }]));
        assert!(controller.view(at + 3).unwrap().confirmed_playing);
        assert!(player.player.applies.is_empty());
    }
}

#[test]
fn c39_an_unplayable_song_pick_supersedes_a_refused_pause() {
    let (mut controller, mut player) = pair();
    let (_, at) = refused_pause(&mut controller, &mut player);
    let effects = controller.turn(at, |device, turn| device.play(&[], 0, "", nonce(3), turn)).unwrap();
    assert!(matches!(&effects[..], [LiveEffect::ScopedRefusal(refusal), LiveEffect::Say(_)]
        if refusal.said.words.ends_with("Nothing was done.")));
    controller.hear_at(&mut player, Want::Full, at + 1);
    assert!(player.player.applies.is_empty());
}

#[test]
fn c39_peer_or_selection_retirement_reports_the_original_refusal_once() {
    for reason in ["line", "roster", "selection"] {
        let (mut controller, mut player) = pair();
        let (_, at) = refused_pause(&mut controller, &mut player);
        let line = controller.line;
        let own = controller.own.clone();
        match reason {
            "line" => {
                let retired = controller.device.close(line, at + 1);
                assert!(retired.iter().all(|effect| !matches!(effect, LiveEffect::Say(_) | LiveEffect::ScopedRefusal(_))));
                assert!(controller.poll(at + 2).is_empty());
                controller.line = NEW_LINE;
                controller.device.ready(NEW_LINE, ready(&own, vec![player.own.clone()]), at + 3);
            }
            "roster" => {
                assert!(controller.device.places(line, ready(&own, vec![]).places, at + 1).is_empty());
            }
            _ => {
                let replacement = place(3, "Room");
                controller.device.places(line, ready(&own, vec![player.own.clone(), replacement.clone()]).places, at + 1);
                assert!(controller.turn(at + 1, |device, turn| device.steer(peer(line, &replacement), turn)));
            }
        }
        let effects = controller.poll(at + 4);
        assert!(matches!(&effects[..], [LiveEffect::ScopedRefusal(refusal)]
            if refusal.account_generation == line.account_generation
                && refusal.said.about == Some(player.own.device)
                && refusal.said.words.ends_with("Nothing was done.")), "{reason}: {effects:?}");
        assert!(controller.poll(at + 5).is_empty());
    }
}

#[test]
fn c39_choosing_a_peer_asks_for_a_full_despite_its_recent_brief_and_unanswered_pause() {
    let (mut controller, mut player) = pair();
    controller.player.facts.playing = false;
    controller.player.facts.sounding_queue = None;
    player.player.sound();
    let target = peer(controller.line, &player.own);
    controller.hear(&mut player, Want::Brief);
    let _pause = take_send(&mut controller.turn(NOW + 1, |device, turn| device.pause_row(target, nonce(30), turn)));
    let full = take_send(&mut controller.turn(NOW + 2, |device, turn| device.choose(target, false, nonce(31), turn)));
    assert!(matches!(LiveAsk::read(&sent(full).1.payload), Some((LiveAsk::Look(Want::Full), _))));
}

#[test]
fn c39_selection_refusal_keeps_fifo_device_metadata_for_identical_words() {
    let (mut controller, mut first) = pair();
    let (first_id, at) = refused_pause(&mut controller, &mut first);
    controller.device.let_go();

    let mut second_place = place(3, "Pocket");
    second_place.name = first.own.name.clone();
    let mut second = Node::new(&second_place, vec![controller.own.clone()]);
    let line = controller.line;
    let own = controller.own.clone();
    controller.device.places(line, ready(&own, vec![second_place]).places, at + 1);
    second.player.sound();
    let second_id = peer(line, &second.own);
    assert!(controller.turn(at + 2, |device, turn| device.steer(second_id, turn)));
    controller.hear_at(&mut second, Want::Full, at + 2);
    let shown = controller.view(at + 2).unwrap();
    let pause = take_send(&mut controller.turn(at + 3, |device, turn|
        device.press(Some(&shown), Press::Play(false), nonce(32), turn)));
    second.device.rule.moved();
    let refused = take_send(&mut second.receive(&own, pause, at + 4));
    controller.receive(&second.own, refused, at + 5);
    controller.device.let_go();

    // An independent same-text notice remains in the old Say journal, separate from these.
    let unrelated = place(4, first.own.name.as_str());
    let unrelated_refusal = changed_refusal(line, unrelated.device, unrelated.name.as_str(), Here::Pc);
    controller.device.say_move(unrelated_refusal.said.words, Some(unrelated.device),
        unrelated.name.as_str(), unrelated_refusal.said.reason);
    let effects = controller.poll(at + 6);
    let [LiveEffect::ScopedRefusal(first), LiveEffect::ScopedRefusal(second)] = &effects[..] else {
        panic!("both queued refusals should be delivered: {effects:?}");
    };
    assert_eq!(first.account_generation, line.account_generation);
    assert_eq!(second.account_generation, line.account_generation);
    assert_eq!(first.said.about, Some(first_id.device));
    assert_eq!(second.said.about, Some(second_id.device));
    assert_eq!(first.said.words, second.said.words);
    assert_eq!(serde_json::to_value(&effects[0]).unwrap(), serde_json::json!({"say": first.said.words}));
    assert_eq!(controller.device.said(&first.said.words).about, Some(unrelated.device));
    assert!(controller.poll(at + 7).is_empty());
}

#[test]
fn c39_selection_refusal_is_dropped_on_account_change_before_poll() {
    let (mut controller, mut player) = pair();
    let (_target, at) = refused_pause(&mut controller, &mut player);
    controller.device.let_go();
    let a = controller.line;
    controller.device.close(a, at + 1);
    let b = LineId { account_generation: a.account_generation + 1, line_generation: 1 };
    controller.device.ready(b, ready(&controller.own, vec![player.own.clone()]), at + 2);
    controller.line = b;
    assert!(controller.poll(at + 3).is_empty());
    assert!(controller.device.retired_refusals.is_empty());
}

#[test]
fn c39_notice_reads_share_the_line_floor() {
    let own = place(1, "Desk");
    let a = place(2, "Pocket");
    let b = place(3, "Room");
    let mut controller = Node::new(&own, vec![a.clone(), b.clone()]);
    let mut a = Node::new(&a, vec![own.clone()]);
    let mut b = Node::new(&b, vec![own.clone()]);
    let source = peer(LINE, &own);
    controller.hear(&mut a, Want::Brief);
    controller.hear(&mut b, Want::Brief);

    for (n, player) in [&mut a, &mut b].into_iter().enumerate() {
        player.device.rule.moved();
        let notice = player.turn(NOW + 1, |device, turn|
            device.publish(source, nonce(50 + n as u8), Want::Brief, turn)).unwrap();
        controller.receive(&player.own, notice, NOW + 1);
    }
    let first = NOW + LOOK_SOON_MS;
    let a = peer(LINE, &a.own);
    let b = peer(LINE, &b.own);
    assert!(controller.device.looks_due(first - 1).is_empty());
    assert_eq!(controller.device.looks_due(first), vec![(a, Want::Brief)]);
    assert!(controller.turn(first, |device, turn|
        device.ask(a, LiveAsk::Look(Want::Brief), nonce(61), turn)).is_some());
    assert!(controller.device.looks_due(first).is_empty());
    assert_eq!(controller.device.next_deadline_ms(), Some(first + LOOK_SOON_MS));
    assert_eq!(controller.device.looks_due(first + LOOK_SOON_MS), vec![(b, Want::Brief)]);
}

#[test]
fn c39_idle_steer_deadlines_keep_the_lines_sixty_second_look_count() {
    let (mut clocked, mut player) = pair();
    let target = peer(clocked.line, &player.own);
    assert!(clocked.turn(NOW, |device, turn| device.steer(target, turn)));
    let mut sent = 0;
    let end = NOW + 60_000;
    while let Some(at) = clocked.device.next_deadline_ms().filter(|at| *at <= end) {
        assert_eq!(clocked.device.looks_due(at), vec![(target, Want::Full)]);
        clocked.hear_at(&mut player, Want::Full, at);
        sent += 1;
    }
    // The line's tick asks initially and every five seconds thereafter.
    assert_eq!(sent, 1 + (end - NOW) / LOOK_EVERY_MS);
}

#[test]
fn c39_retired_refusal_store_keeps_distinct_newest_outcomes() {
    let mut refusals = VecDeque::new();
    for n in 0..=REFUSALS_KEPT {
        let place = place(2 + n as u8, "Pocket");
        keep_changed_refusal(&mut refusals, LINE, &Peer::new(&place), Here::Pc);
    }
    let newest_again = place(3, "Pocket");
    keep_changed_refusal(&mut refusals, LINE, &Peer::new(&newest_again), Here::Pc);
    assert_eq!(refusals.len(), REFUSALS_KEPT);
    assert_eq!(refusals.front().unwrap().said.about, Some(place(4, "Pocket").device));
    assert_eq!(refusals.back().unwrap().said.about, Some(newest_again.device));
    assert_eq!(refusals.iter().filter(|refusal| refusal.said.about == Some(newest_again.device)).count(), 1);
}

#[test]
fn c39_replacement_ready_does_not_publish_another_accounts_retired_press() {
    let (mut controller, mut player) = pair();
    let (_, at) = refused_pause(&mut controller, &mut player);
    let b = LineId { account_generation: LINE.account_generation + 1, line_generation: 1 };
    let effects = controller.device.ready(b, ready(&controller.own, vec![player.own.clone()]), at + 1);
    assert!(effects.iter().all(|effect| !matches!(effect, LiveEffect::Say(_) | LiveEffect::ScopedRefusal(_))));
    controller.line = b;
    assert!(controller.poll(at + 2).is_empty());
    assert!(controller.device.retired_refusals.is_empty());
}

#[test]
fn c39_notice_looks_keep_w31_late_loading_spacing() {
    let (mut controller, mut player) = pair();
    let target = peer(controller.line, &player.own);
    let source = peer(player.line, &controller.own);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    let last = NOW + EXPECT_MS + 10;
    controller.hear_at(&mut player, Want::Full, last);
    controller.device.peer_mut(target).unwrap().expect = Some(Expect { playing: true, since_ms: NOW });
    player.player.sound();
    let notice = player.turn(last + 1, |device, turn|
        device.publish(source, nonce(70), Want::Brief, turn)).unwrap();
    controller.receive(&player.own, notice, last + 1);
    assert!(controller.device.looks_due(last + LOOK_AGAIN_MS - 1).is_empty());
    assert_eq!(controller.device.next_deadline_ms(), Some(last + LOOK_AGAIN_MS));
    assert_eq!(controller.device.looks_due(last + LOOK_AGAIN_MS), vec![(target, Want::Full)]);
}

#[test]
fn c39_seek_ack_releases_obsolete_read_before_its_reply() {
    let (mut controller, mut player) = pair();
    let target = peer(controller.line, &player.own);
    let source = peer(player.line, &controller.own);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    controller.hear(&mut player, Want::Full);
    let ambient = controller.turn(NOW + 1, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Full), nonce(80), turn)).unwrap();
    let old = take_send(&mut player.receive(&controller.own, ambient, NOW + 2));
    let shown = controller.view(NOW + 3).unwrap();
    let seek = take_send(&mut controller.turn(NOW + 3, |device, turn|
        device.press(Some(&shown), Press::Seek(35.0), nonce(81), turn)));
    let work = work(&player.receive(&controller.own, seek, NOW + 4));
    let reply = take_send(&mut player.finish(work, NOW + 5));
    controller.receive(&player.own, reply, NOW + 6);
    assert!(controller.device.peer(target).unwrap().look.is_none());

    player.device.rule.moved();
    let notice = player.turn(NOW + 7, |device, turn|
        device.publish(source, nonce(82), Want::Brief, turn)).unwrap();
    controller.receive(&player.own, notice, NOW + 7);
    assert!(controller.turn(NOW + 8, |device, turn|
        device.press(None, Press::Next, nonce(83), turn)).is_empty());
    assert_eq!(controller.device.looks_due(NOW + 8), vec![(target, Want::Full)]);
    let full = controller.turn(NOW + 8, |device, turn|
        device.ask(target, LiveAsk::Look(Want::Full), nonce(84), turn)).unwrap();
    assert!(controller.receive(&player.own, old, NOW + 9).is_empty());
    let reply = take_send(&mut player.receive(&controller.own, full, NOW + 10));
    let next = take_send(&mut controller.receive(&player.own, reply, NOW + 11));
    assert_eq!(sent(next).1.nonce, nonce(83));
}

#[test]
fn c49_a_sound_first_take_sends_the_stop_even_after_seven_asks() {
    let (mut giver, mut taker) = pair();
    let load = start_pull(&mut giver, &mut taker);
    taker.turn(NOW + 2, |device, turn| device.finish_pull(load, &LibraryHere, turn));
    // Drive the same Ask meter a burst of reads and commands fills.
    for _ in 0..7 {
        taker.device.note_ask_sent(NOW + 3, AskPace::Ordinary);
    }
    taker.player.sound();
    assert!(taker.device.ask_at(NOW + 4) > NOW + 4);
    let [LiveEffect::Send { peer, until_ms: Some(_), .. }] = &taker.poll(NOW + 4)[..] else {
        panic!("the stop must leave on the turn the taker is first heard");
    };
    assert!(matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Do { command: Command::Moved, .. }, _))));
}

#[test]
fn c49_a_new_press_replaces_a_deferred_resend_without_a_refusal() {
    let (mut controller, mut player) = pair();
    let target = peer(controller.line, &player.own);
    assert!(controller.turn(NOW, |device, turn| device.steer(target, turn)));
    controller.hear(&mut player, Want::Full);

    let first = NOW + 1_000;
    let play = controller.turn(first, |device, turn| device.press_on_player(None, Press::Play(true), nonce(20), turn));
    player.device.rule.moved();
    let mut refused = player.receive(&controller.own, play.into_iter().next().unwrap(), first + 1);
    controller.receive(&player.own, take_send(&mut refused), first + 2);
    let look = controller.turn(first + 3, |device, turn| device.ask(target, LiveAsk::Look(Want::Full), nonce(21), turn)).unwrap();
    for _ in 0..7 {
        controller.device.note_ask_sent(first + 4, AskPace::Ordinary);
    }
    let full = take_send(&mut player.receive(&controller.own, look, first + 5));
    controller.receive(&player.own, full, first + 6);
    assert!(controller.device.peer(target).unwrap().outgoing.as_ref()
        .is_some_and(|sent| sent.resend && sent.deferred_ask.is_some()));

    let replaced = controller.turn(first + 7, |device, turn|
        device.press_on_player(None, Press::Play(false), nonce(22), turn));
    assert!(replaced.iter().all(|effect| !matches!(effect, LiveEffect::ScopedRefusal(_) | LiveEffect::Say(_))), "{replaced:?}");
    let pause = controller.device.peer(target).unwrap().outgoing.as_ref().unwrap();
    assert_eq!(pause.id.nonce, nonce(22));
    assert!(pause.deferred_ask.is_none(), "Pause is also a stop");
}

#[test]
fn c70_like_hint_sends_receives_and_ignores_unknown_state_without_loop_in_both_modes() {
    use crate::link::message::LikeHint;
    for one_host in [false, true] {
        let mut sender = if one_host { LiveDevice::one_host(Here::Pc, 1) } else { LiveDevice::new(Here::Pc) };
        let mut receiver = if one_host { LiveDevice::one_host(Here::Phone, 2) } else { LiveDevice::new(Here::Phone) };
        let a = place(1, "Desk");
        let b = place(2, "Pocket");
        sender.ready(LINE, ready(&a, vec![b.clone()]), NOW);
        receiver.ready(LINE, ready(&b, vec![a.clone()]), NOW);
        let peer_b = peer(LINE, &b);
        let peer_a = peer(LINE, &a);

        let hint = LikeHint::Songs(vec!["song-1".into()]);
        let mut player = Player::new();
        let authorized = |_: LivePeer, _: u64| true;
        let sent = {
            let mut turn = LiveTurn { now_ms: NOW, authorized: &authorized, player: &mut player };
            sender.send_like_hint(peer_b, nonce(70), &hint, &mut turn).expect("sent")
        };
        let LiveEffect::Send { line, peer: frame, until_ms } = sent else { panic!("expected Send") };
        assert_eq!((line, frame.kind, frame.number, until_ms), (LINE, PeerKind::State, None, None));

        // Receiving emits LikeHint and zero Send effects (R5: no loop).
        let inbound = FromPeer { from: a.place, device: a.device, kind: frame.kind, number: frame.number, nonce: frame.nonce, payload: frame.payload.clone() };
        let marked = MarkedPeer::at_ingress(LINE, inbound.clone());
        assert!(!marked.carries_state_notice(), "like hint must not look like a playback state notice");
        let got = {
            let mut turn = LiveTurn { now_ms: NOW + 1, authorized: &authorized, player: &mut player };
            receiver.receive(marked, &mut turn)
        };
        assert!(matches!(&got[..], [LiveEffect::LikeHint { peer, hint: got_hint }] if *peer == peer_a && *got_hint == hint), "{got:?}");

        // Unauthorized peer is ignored silently.
        let denied = |_: LivePeer, _: u64| false;
        let blocked = {
            let mut turn = LiveTurn { now_ms: NOW + 2, authorized: &denied, player: &mut player };
            receiver.receive(MarkedPeer::at_ingress(LINE, inbound), &mut turn)
        };
        assert!(blocked.is_empty());

        // Old-build R4 path: an unknown State payload (`PeerPayload::State(None)`) is a silent no-op.
        let unknown = FromPeer {
            from: a.place, device: a.device, kind: PeerKind::State, number: None, nonce: nonce(71),
            payload: Payload::read(br#"{"t":"future_hint","v":9}"#).unwrap(),
        };
        let ignored = {
            let mut turn = LiveTurn { now_ms: NOW + 3, authorized: &authorized, player: &mut player };
            receiver.receive(MarkedPeer::at_ingress(LINE, unknown), &mut turn)
        };
        assert!(ignored.is_empty());
    }
}

/// PLAY-ANY-START: where one device steers the other, a list goes over as a move does, and says
/// nothing new: to the byte what a tapped song of it says.
#[test]
fn a_pressed_list_says_nothing_new_where_the_other_device_is_steered() {
    let pressed = |list: bool| {
        let (mut pc, mut phone) = pair();
        let target = peer(pc.line, &phone.own);
        assert!(pc.turn(NOW, |device, turn| device.steer(target, turn)));
        pc.hear(&mut phone, Want::Full);
        let songs = ["hill".to_owned(), "bay".to_owned()];
        let mut start = pc.turn(NOW + 10, |device, turn| if list {
            device.play_list(&songs, 0, "Evening", None, nonce(57), turn)
        } else {
            device.play_from(&songs, 0, "Evening", None, nonce(57), turn)
        }).unwrap();
        sent(take_send(&mut start)).1.payload.bytes().to_vec()
    };
    let (song, list) = (pressed(false), pressed(true));
    assert!(String::from_utf8_lossy(&song).contains(r#""do":"adopt""#));
    assert_eq!(list, song);
}
