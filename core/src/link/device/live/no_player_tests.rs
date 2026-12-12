//! F1p: a phone on the line that says it has no player is under "Not here just now", and a
//! click on it sends nothing. What it says only hides the offer: it is never state.

use super::*;

/// The PC and the phone, with the packets in the test's hands.
struct Two {
    pc: Node,
    phone: Node,
    number: u8,
}

impl Two {
    /// The PC is the host and plays; the phone has a player with queue 21.
    fn playing_here() -> Self {
        let mut two = Self::nobody();
        let act = two.pc.host_here();
        two.phone.word(Some((pc().device, act)), 0);
        two
    }

    fn nobody() -> Self {
        let mut two = Self { pc: host_node(), phone: Node::new(&phone(), vec![pc()], Mode::OneHost), number: 100 };
        two.open();
        two
    }

    fn open(&mut self) {
        self.phone.player.facts.queue_number = 21;
        self.phone.player.can_start = true;
    }

    /// The player goes: queue 0, nothing plays, and it cannot be started from elsewhere.
    fn lock(&mut self) {
        self.phone.player.facts = LiveFacts { queue_number: 0, playing: false, sounding_queue: None, can_set_volume: false, accepts_control: true };
        self.phone.player.can_start = false;
    }

    fn next(&mut self) -> Nonce {
        self.number += 1;
        nonce(self.number)
    }

    fn target(&self) -> LivePeer {
        LivePeer { line: LINE, place: phone().place, device: phone().device }
    }

    /// What the phone pushes unasked, made now and not yet delivered.
    fn push(&mut self, at: u64) -> LiveEffect {
        let (to, number) = (LivePeer { line: LINE, place: pc().place, device: pc().device }, self.next());
        self.phone.turn(at, |device, turn| device.publish(to, number, Want::Brief, turn)).unwrap()
    }

    /// The PC's look, answered by the phone and not yet delivered.
    fn look(&mut self, at: u64) -> LiveEffect {
        let (target, number) = (self.target(), self.next());
        let asked = self.pc.turn(at, |device, turn| device.ask(target, LiveAsk::Look(Want::Brief), number, turn)).unwrap();
        self.phone.receive_at(&pc(), asked, at).remove(0)
    }

    fn hear(&mut self, packet: LiveEffect, at: u64) {
        self.pc.receive_at(&phone(), packet, at);
    }

    fn pushed(&mut self, at: u64) {
        let packet = self.push(at);
        self.hear(packet, at);
    }

    fn looked(&mut self, at: u64) {
        let packet = self.look(at);
        self.hear(packet, at);
    }

    /// A state of the phone's with something changed, pushed.
    fn pushed_with(&mut self, at: u64, change: impl FnOnce(&mut LiveState)) {
        let mut state = self.phone.turn(at, |device, turn| device.state(Want::Brief, turn));
        change(&mut state);
        let to = LivePeer { line: LINE, place: pc().place, device: pc().device };
        let packet = send(to, self.next(), PeerKind::State, None, state.payload().unwrap());
        self.hear(packet, at);
    }

    fn view(&self, at: u64) -> HostView {
        self.pc.device.host_view(at, &|_, _| true).unwrap()
    }

    /// Where the phone is in the PC's list: ("play on", can be clicked) or ("not here", false).
    fn listed(&self, at: u64) -> (&'static str, bool) {
        let view = self.view(at);
        match (&view.play_on[..], &view.not_here[..]) {
            ([row], []) => ("play on", row.tappable),
            ([], [row]) => {
                assert_eq!((row.name.as_str(), row.about.as_str(), row.update.as_str()), ("Pocket", "", ""));
                ("not here", row.tappable)
            }
            other => panic!("the phone is in one place: {other:?}"),
        }
    }

    fn pick(&mut self, at: u64) -> Vec<LiveEffect> {
        let (target, number) = (self.target(), self.next());
        self.pc.turn(at, |device, turn| device.choose(target, false, number, turn))
    }

    /// A click on the phone's row, wherever it is drawn, sends nothing and says what to do.
    fn pick_says_open_first(&mut self, at: u64) {
        let effects = self.pick(at);
        assert!(sends(&effects).is_empty(), "{effects:?}");
        assert_eq!(effects, [LiveEffect::Say("Open Nexus Music on Pocket, then choose it here.".into())]);
        assert!(!self.view(at).not_here.iter().any(|row| row.moving));
    }

    /// All that the PC keeps as the phone's state: nothing of this may change it.
    fn kept(&self) -> String {
        let peer = self.pc.device.peer(self.target()).unwrap();
        format!("{:?} {:?} {:?}", peer.state, peer.notice, peer.display)
    }

    fn looks_now(&self, at: u64) -> bool {
        self.pc.device.looks_due(at).contains(&(self.target(), Want::Brief))
    }
}

const HERE: (&str, bool) = ("play on", true);
const AWAY: (&str, bool) = ("not here", false);
const MINUTE: u64 = 60_000;

// Gate 1: the observed change from queue 21 to 0 in one generation.

#[test]
fn queue_21_to_0_moves_the_row_at_once_fresh_or_not() {
    for age in [1_000, FRESH_MS - 1_000, FRESH_MS, FRESH_MS + 1_000, FRESH_MS + MINUTE] {
        for mut two in [Two::playing_here(), Two::nobody()] {
            two.looked(NOW);
            assert_eq!(two.listed(NOW), HERE);
            let before = two.kept();
            two.lock();
            two.pushed(NOW + age);
            assert_eq!(two.listed(NOW + age), AWAY, "{age} ms after the last look");
            assert_eq!(two.kept(), before, "the old queue and its time are as they were");
            two.pick_says_open_first(NOW + age);
            assert_eq!(two.listed(NOW + age), AWAY);
        }
    }
}

#[test]
fn it_stays_there_while_every_look_says_the_same() {
    let mut two = Two::playing_here();
    two.looked(NOW);
    two.lock();
    two.pushed(NOW + 1_000);
    for at in (1..20).map(|n| NOW + n * 31_000) {
        two.looked(at);
        assert_eq!(two.listed(at), AWAY);
        two.pick_says_open_first(at);
    }
}

#[test]
fn a_phone_first_met_locked_is_not_offered() {
    let mut two = Two::playing_here();
    two.lock();
    two.looked(NOW);
    assert_eq!(two.listed(NOW), AWAY, "even though its state is the newest there is");
    two.pick_says_open_first(NOW);
}

// Gate 2: a push and a delayed answer, both ways round.

#[test]
fn an_old_player_in_a_late_answer_does_not_bring_it_back() {
    let mut two = Two::playing_here();
    two.looked(NOW);
    let late = two.look(NOW + 1_000);
    two.lock();
    two.pushed(NOW + 2_000);
    two.hear(late, NOW + 3_000);
    assert_eq!(two.listed(NOW + 3_000), AWAY);
    two.pick_says_open_first(NOW + 3_000);
    assert!(two.looks_now(NOW + 3_000), "the order is not known: it is asked again");
    two.looked(NOW + 3_000);
    assert_eq!(two.listed(NOW + 3_000), AWAY);
    assert!(!two.looks_now(NOW + 3_000), "and asked once");
}

#[test]
fn a_late_answer_without_a_player_does_not_hide_a_newer_one() {
    // The same generation: a player pushed after the look went out.
    let mut two = Two::playing_here();
    two.looked(NOW);
    two.lock();
    let late = two.look(NOW + 1_000);
    two.open();
    two.pushed(NOW + 2_000);
    two.hear(late, NOW + 3_000);
    assert_eq!(two.listed(NOW + 3_000), HERE);
    assert!(two.looks_now(NOW + 3_000));
    two.looked(NOW + 3_001);
    assert_eq!(two.listed(NOW + 3_001), HERE);
    // A push made a minute before the player the PC has since asked about, delivered last.
    let mut two = Two::playing_here();
    two.lock();
    let late = two.push(NOW);
    two.open();
    two.looked(NOW + MINUTE);
    two.hear(late, NOW + MINUTE + 1);
    assert_eq!(two.listed(NOW + MINUTE + 1), HERE);
}

#[test]
fn a_push_of_the_same_minute_hides_at_once_and_is_asked_about() {
    let mut two = Two::playing_here();
    two.looked(NOW);
    two.lock();
    let replayed = two.push(NOW + 1_000);
    two.hear(replayed.clone(), NOW + 1_000);
    two.open();
    two.looked(NOW + 2_000);
    assert_eq!(two.listed(NOW + 2_000), HERE);
    two.hear(replayed, NOW + 3_000);
    assert_eq!(two.listed(NOW + 3_000), AWAY, "nothing in it says it is old");
    assert!(two.looks_now(NOW + 3_000));
    two.looked(NOW + 3_001);
    assert_eq!(two.listed(NOW + 3_001), HERE, "put right by the look");
}

#[test]
fn a_push_of_a_player_is_taken_only_when_it_shows_it_is_newer() {
    let mut two = Two::playing_here();
    two.looked(NOW);
    let replayed = two.push(NOW + 500);
    two.lock();
    two.pushed(NOW + 1_000);
    two.hear(replayed, NOW + 2_000);
    assert_eq!(two.listed(NOW + 2_000), AWAY, "a replay");
    two.open();
    two.pushed(NOW + 3_000);
    assert_eq!(two.listed(NOW + 3_000), AWAY, "the same generation and minute: not shown to be newer");
    assert!(two.looks_now(NOW + 3_000), "so it is asked");
    two.looked(NOW + 3_001);
    assert_eq!(two.listed(NOW + 3_001), HERE);
    // A later minute of the phone's own clock, and a later generation, show it.
    for later in [true, false] {
        let mut two = Two::playing_here();
        two.looked(NOW);
        two.lock();
        two.pushed(NOW + 1_000);
        two.open();
        two.pushed_with(NOW + 2_000, |state| if later { state.against.at.minute += 1 } else { state.against.at.generation += 1 });
        assert_eq!(two.listed(NOW + 2_000).0, "play on");
    }
}

#[test]
fn a_replayed_answer_renews_nothing() {
    let mut two = Two::playing_here();
    let answer = two.look(NOW);
    two.hear(answer.clone(), NOW);
    two.lock();
    two.pushed(NOW + 1_000);
    for at in [NOW + 2_000, NOW + FRESH_MS, NOW + 2 * FRESH_MS] {
        two.hear(answer.clone(), at);
        assert_eq!(two.listed(at), AWAY);
    }
}

#[test]
fn a_new_line_or_a_new_place_starts_without_it() {
    let mut two = Two::playing_here();
    two.looked(NOW);
    two.lock();
    two.pushed(NOW + 1_000);
    let old = two.push(NOW + 1_500);
    for next in [LineId { line_generation: 13, ..LINE }, LineId { account_generation: 8, line_generation: 1 }] {
        two.pc.device.ready(next, ready(&pc(), vec![phone()]), NOW + 2_000);
        assert!(two.pc.device.session.as_ref().unwrap().peers[&phone().place].said.is_none());
        let LiveEffect::Send { peer: message, .. } = old.clone() else { unreachable!() };
        let marked = MarkedPeer::at_ingress(LINE, message.forward(&phone()));
        let Node { device, player, .. } = &mut two.pc;
        device.receive(marked, &mut LiveTurn { now_ms: NOW + 2_000, player, authorized: &|peer, _| peer.line == next });
        assert!(two.pc.device.session.as_ref().unwrap().peers[&phone().place].said.is_none(), "the old line's word is not this one's");
    }
    // The phone leaves the line and comes back to it.
    let mut two = Two::playing_here();
    two.lock();
    two.pushed(NOW + 1_000);
    let places = |all: Vec<line::Place>| PlaceList::new(all).unwrap();
    two.pc.device.places(LINE, places(vec![pc()]), NOW + 2_000);
    two.pc.device.places(LINE, places(vec![pc(), phone()]), NOW + 3_000);
    assert_eq!(two.listed(NOW + 3_000).0, "play on");
}

// Gate 3: what keeps its ways.

#[test]
fn a_call_an_older_phone_a_pc_and_a_player_about_to_sound_are_listed_as_before() {
    let cases: [(&str, fn(&mut LiveState)); 5] = [
        ("in a call: a queue, and it cannot start", |state| state.against.queue_number = 21),
        ("an older phone does not say whether it can start", |state| state.can_start = None),
        ("an empty phone that can start", |state| state.can_start = Some(true)),
        ("it plays", |state| state.playing = true),
        ("another version", |state| state.speaks = SPEAKS),
    ];
    for (what, change) in cases {
        let mut two = Two::playing_here();
        two.looked(NOW);
        two.lock();
        two.pushed_with(NOW + 1_000, change);
        assert_eq!(two.listed(NOW + 1_000).0, "play on", "{what}");
        let effects = two.pick(NOW + 1_000);
        assert!(!effects.contains(&LiveEffect::Say(words::open_first("Pocket"))), "{what}");
    }
    // A computer saying the same.
    let mut here = Node::new(&pc(), vec![second_pc()], Mode::OneHost);
    let mut other = Node::new(&second_pc(), vec![pc()], Mode::OneHost);
    other.player.facts.queue_number = 0;
    other.player.can_start = false;
    look(&mut here, &mut other, 90);
    assert_eq!(here.device.host_view(NOW, &|_, _| true).unwrap().play_on.len(), 1);
}

#[test]
fn another_version_keeps_its_own_words() {
    let mut two = Two::playing_here();
    let mut answer = two.phone.turn(NOW, |device, turn| device.state(Want::Brief, turn));
    two.lock();
    (answer.speaks, answer.against.queue_number, answer.can_start) = (SPEAKS, 0, Some(false));
    let (target, number) = (two.target(), two.next());
    let asked = two.pc.turn(NOW, |device, turn| device.ask(target, LiveAsk::Look(Want::Brief), number, turn)).unwrap();
    let LiveEffect::Send { peer: asked, .. } = asked else { unreachable!() };
    let to = LivePeer { line: LINE, place: pc().place, device: pc().device };
    two.hear(send(to, number, PeerKind::Answer, asked.number, answer.payload().unwrap()), NOW);
    let view = two.view(NOW);
    assert!(view.play_on[0].update.contains("update"), "{view:?}");
    let effects = two.pick(NOW);
    assert!(sends(&effects).is_empty());
    assert!(matches!(&effects[..], [LiveEffect::Say(words)] if words.contains("update")), "{effects:?}");
}

#[test]
fn the_host_stays_under_playing_on() {
    let mut two = Two::nobody();
    two.pc.word(Some((phone().device, Act::new(7).unwrap())), 0);
    two.lock();
    two.pushed(NOW + 1_000);
    let view = two.view(NOW + 1_000);
    assert_eq!(view.playing_on.as_ref().map(|row| row.name.as_str()), Some("Pocket"));
    assert!(view.play_on.is_empty() && view.not_here.is_empty());
    two.pc.word_at(None, 0, false, NOW + 2_000);
    assert_eq!(two.listed(NOW + 2_000), AWAY, "and is not offered once it is the host no more");
}

#[test]
fn a_fresh_player_returns_and_one_not_allowed_on_the_line_does_not() {
    let mut two = Two::playing_here();
    two.looked(NOW);
    two.lock();
    two.pushed(NOW + 1_000);
    two.open();
    let LiveEffect::Send { peer: message, .. } = two.look(NOW + 2_000) else { unreachable!() };
    let marked = MarkedPeer::at_ingress(LINE, message.clone().forward(&phone()));
    let Node { device, player, .. } = &mut two.pc;
    device.receive(marked, &mut LiveTurn { now_ms: NOW + 2_000, player, authorized: &|_, _| false });
    assert_eq!(two.listed(NOW + 2_000), AWAY);
    two.pc.receive_at(&phone(), LiveEffect::Send { line: LINE, peer: message, until_ms: None }, NOW + 2_000);
    assert_eq!(two.listed(NOW + 2_000), HERE);
    assert_eq!(sends(&two.pick(NOW + 2_000)).len(), 1);
}

/// The word that brings it back is not itself what makes the row one to click.
#[test]
fn coming_back_is_still_asked_for_the_ordinary_freshness() {
    let mut two = Two::playing_here();
    two.looked(NOW);
    two.lock();
    two.pushed(NOW + 1_000);
    two.open();
    two.pushed_with(NOW + FRESH_MS + 1, |state| state.against.at.generation += 1);
    assert_eq!(two.listed(NOW + FRESH_MS + 1), ("play on", false));
    assert!(sends(&two.pick(NOW + FRESH_MS + 1)).is_empty());
}

// Gate 4: F2's positive case.

#[test]
fn a_locked_phone_that_can_start_is_offered_until_it_cannot() {
    let mut two = Two::playing_here();
    two.lock();
    two.looked(NOW);
    assert_eq!(two.listed(NOW), AWAY);
    // Still locked, and now with a player that may be started.
    two.phone.player.facts.queue_number = 22;
    two.phone.player.can_start = true;
    two.looked(NOW + 1_000);
    assert_eq!(two.listed(NOW + 1_000), HERE);
    let effects = two.pick(NOW + 1_000);
    let [sent] = sends(&effects)[..] else { panic!("{effects:?}") };
    assert!(String::from_utf8_lossy(sent.payload.bytes()).contains("adopt"));
    let mut two = Two::nobody();
    two.looked(NOW);
    let effects = two.pick(NOW);
    assert!(matches!(sends(&effects)[..], [sent] if String::from_utf8_lossy(sent.payload.bytes()).contains("start")));
    let mut two = Two::playing_here();
    two.looked(NOW);
    two.lock();
    two.pushed(NOW + 1_000);
    assert_eq!(two.listed(NOW + 1_000), AWAY);
    two.pick_says_open_first(NOW + 1_000);
}
