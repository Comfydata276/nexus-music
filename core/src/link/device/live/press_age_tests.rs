//! A press is good for 12 seconds from when it was sent. One that has waited longer in the
//! line of a device that was asleep is refused as it is read, and nothing starts by itself.
//! The other half matters more: a press that arrives in time is never refused as late.
//!
//! Each device has a clock of its own here, as they have: it counts on while its device
//! sleeps, and nothing makes two of them agree.
use super::*;

/// How long a press is good for, from when it was sent.
const GOOD_MS: u64 = 12_000;
/// What the two clocks show at the start: hours apart, and either may be ahead.
const CLOCKS: [(u64, u64); 3] = [(90_000_000, 3_000_000), (3_000_000, 90_000_000), (NOW, NOW)];

/// A host and a device that follows it. Every time is in ms from the start; `sleep` is not
/// modelled as a state: a device that sleeps does nothing until later, and its clock goes on.
struct Pair {
    host: Node,
    follower: Node,
    /// What each clock showed at the start.
    host_from: u64,
    from: u64,
}

fn node_at(own: &line::Place, peer: &line::Place, now: u64) -> Node {
    let here = if own.kind == DeviceKind::Pc { Here::Pc } else { Here::Phone };
    let mut device = LiveDevice::one_host(here, 0x5eed + own.device.get());
    assert!(device.ready(LINE, ready(own, vec![peer.clone()]), now).is_empty());
    Node { device, player: Player::new(), own: own.clone(), claims: Vec::new(), seq: 0, word: 0 }
}

impl Pair {
    /// The host's music is there and paused, and the follower's line has just opened.
    fn new(host: line::Place, follower: line::Place, (host_from, from): (u64, u64)) -> Self {
        let mut host = node_at(&host, &follower, host_from);
        let mut follower = node_at(&follower, &host.own, from);
        let act = host.device.activated(false, false, host_from).unwrap();
        host.player.sound();
        host.player.transport_cursor = Some(0);
        host.device.host_sounding(true);
        host.device.host_report(host_from).unwrap();
        let named = Some((host.me(), act));
        host.word_at(named, 1, false, host_from);
        follower.word_at(named, 0, false, from);
        host.device.host_paused();
        host.player.facts.playing = false;
        host.player.facts.sounding_queue = None;
        host.device.host_report(host_from);
        Self { host, follower, host_from, from }
    }

    fn pc_and_phone(clocks: (u64, u64)) -> Self {
        Self::new(pc(), phone(), clocks)
    }

    fn peer(&self) -> LivePeer {
        LivePeer { line: LINE, place: self.host.own.place, device: self.host.me() }
    }

    /// The follower looks at `asked`, the host answers at `answered`, and the follower reads
    /// that answer at `heard`.
    fn look(&mut self, number: u8, asked: u64, answered: u64, heard: u64) {
        let peer = self.peer();
        let look = self.follower.turn(self.from + asked, |device, turn|
            device.ask(peer, LiveAsk::Look(Want::Full), nonce(number), turn)).expect("a look goes out");
        let reply = self.host.receive_at(&self.follower.own, look, self.host_from + answered).remove(0);
        self.follower.receive_at(&self.host.own, reply, self.from + heard);
    }

    /// The person's press at `at`, as it is sent.
    fn press(&mut self, press: Press, number: u8, at: u64) -> LiveEffect {
        let now = self.from + at;
        let view = self.follower.device.view(now, &|_, _| true).expect("the host's player is shown");
        let effects = self.follower.turn(now, |device, turn| device.press(Some(&view), press, nonce(number), turn));
        sent_command(effects)
    }

    /// A song of the library tapped at `at`, as it is sent.
    fn tap(&mut self, number: u8, at: u64) -> LiveEffect {
        let effects = self.follower.turn(self.from + at, |device, turn|
            device.play(&["hill".into(), "bay".into()], 0, "Evening", nonce(number), turn)).expect("it is for the host");
        sent_command(effects)
    }

    /// The host reads a press at `at`.
    fn read(&mut self, press: LiveEffect, at: u64) -> Vec<LiveEffect> {
        self.host.receive_at(&self.follower.own, press, self.host_from + at)
    }

    /// The host has read a press and looks its songs up until `at`.
    fn carry_out(&mut self, read: &[LiveEffect], at: u64) -> Vec<LiveEffect> {
        let (id, _) = work(read);
        self.host.turn(self.host_from + at, |device, turn| device.finish(id, &LibraryHere, &[], turn))
    }

    #[track_caller]
    fn is_carried_out(&mut self, press: LiveEffect, read_at: u64) {
        let read = self.read(press, read_at);
        assert_eq!(answer(&read), None, "a press read in time is not refused");
        let done = self.carry_out(&read, read_at + 5);
        assert_eq!(answer(&done), Some(LiveAnswer::Done));
        assert_eq!(self.host.player.applies.len(), 1);
    }

    #[track_caller]
    fn is_too_late(&mut self, press: LiveEffect, read_at: u64) {
        let read = self.read(press, read_at);
        assert_eq!(answer(&read), Some(LiveAnswer::Refused(Why::Late)));
        assert!(!read.iter().any(|effect| matches!(effect, LiveEffect::Work { .. })), "{read:?}");
        assert!(self.host.player.applies.is_empty(), "nothing is done for it");
        assert!(!self.host.player.facts.playing, "nothing starts by itself");
    }
}

#[track_caller]
fn sent_command(effects: Vec<LiveEffect>) -> LiveEffect {
    let said = format!("{effects:?}");
    effects.into_iter().find(|effect| matches!(effect, LiveEffect::Send { peer, .. }
        if matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Do { .. }, _)))))
        .unwrap_or_else(|| panic!("a press is sent: {said}"))
}

/// The walk's trace of 26 December (L28f). A song of the sleeping PC's queue is tapped on the
/// phone; the phone gives up; the PC wakes 23 seconds after the tap and used to play it.
/// The other way round too: a press from the PC in the line of a phone that was frozen.
#[test]
fn a_press_that_waited_out_the_host_s_sleep_starts_nothing() {
    for (host, follower) in [(pc(), phone()), (phone(), pc())] {
        for clocks in CLOCKS {
            let mut pair = Pair::new(host.clone(), follower.clone(), clocks);
            pair.look(10, 0, 40, 80);
            let tapped = pair.press(Press::Jump(0), 11, 1_000);
            pair.is_too_late(tapped, 24_000);
        }
    }
}

/// Every press, not only one that starts music: a Next or a volume 23 seconds late is as wrong.
#[test]
fn no_kind_of_press_is_carried_out_after_its_time() {
    for press in [Press::Play(true), Press::Next, Press::Previous, Press::Volume(0.5), Press::Shuffle, Press::Jump(0)] {
        let mut pair = Pair::pc_and_phone(CLOCKS[0]);
        pair.look(10, 0, 0, 0);
        let sent = pair.press(press, 11, 1_000);
        pair.is_too_late(sent, 24_000);
    }
    // A song of the library, which the phone itself waits 30 seconds for: 12 to arrive too.
    let mut pair = Pair::pc_and_phone(CLOCKS[0]);
    pair.look(10, 0, 0, 0);
    let sent = pair.tap(11, 1_000);
    pair.is_too_late(sent, 24_000);
}

/// The edge, whatever the two clocks show. The look was answered at once, so nothing is
/// allowed for its way.
#[test]
fn a_press_is_good_for_twelve_seconds_from_when_it_was_sent() {
    for clocks in CLOCKS {
        for (age, good) in [(0, true), (100, true), (11_900, true), (GOOD_MS, true), (12_100, false), (60_000, false)] {
            for library in [false, true] {
                let mut pair = Pair::pc_and_phone(clocks);
                pair.look(10, 0, 0, 0);
                let sent = if library { pair.tap(11, 1_000) } else { pair.press(Press::Jump(0), 11, 1_000) };
                if good {
                    pair.is_carried_out(sent, 1_000 + age);
                } else {
                    pair.is_too_late(sent, 1_000 + age);
                }
            }
        }
    }
}

/// A refusal that reaches the person while they still wait says what happened, and it is true:
/// a tapped song is waited for 30 seconds, so its refusal at 15 is read.
#[test]
fn a_late_song_is_said_to_have_taken_too_long() {
    let mut pair = Pair::pc_and_phone(CLOCKS[0]);
    pair.look(10, 0, 0, 0);
    let sent = pair.tap(11, 1_000);
    let refusal = pair.read(sent, 16_000).remove(0);
    let told = pair.follower.receive_at(&pc(), refusal, pair.from + 16_100);
    let words = words::outcome(Outcome::Refused(Why::Late), "Den");
    assert_eq!(words, "That took too long to reach Den. Nothing was done.");
    assert!(told.iter().any(|effect| matches!(effect, LiveEffect::Say(said) if *said == words)), "{told:?}");
}

/// An answer the PC wrote before it slept, read by the phone long after, says an old time.
/// The phone heard a fresh one before it: the next press, in time, is good.
#[test]
fn an_old_answer_read_late_does_not_shorten_the_next_press() {
    for clocks in CLOCKS {
        let mut pair = Pair::pc_and_phone(clocks);
        pair.look(10, 0, 20, 40);
        pair.look(11, 1_000, 1_100, 10_000);
        let sent = pair.press(Press::Jump(0), 12, 10_100);
        pair.is_carried_out(sent, 14_100);
    }
}

/// A Pause may be pressed on news alone, before the phone's first look at the PC is answered.
/// The news had waited 40 seconds in the line, and nobody can say so: the Pause is in time.
#[test]
fn a_pause_on_news_that_waited_is_in_time() {
    for clocks in CLOCKS {
        let mut pair = Pair::new(phone(), pc(), clocks);
        pair.host.player.sound();
        let follower = LivePeer { line: LINE, place: pair.follower.own.place, device: pair.follower.me() };
        let news = pair.host.turn(pair.host_from + 100, |device, turn|
            device.publish(follower, nonce(10), Want::Brief, turn)).unwrap();
        pair.follower.receive_at(&phone(), news, pair.from + 40_000);
        let now = pair.from + 40_100;
        let shown = pair.follower.device.host_summary(now, &|_, _| true).unwrap();
        let sent = sent_command(pair.follower.turn(now, |device, turn|
            device.press_on_host_player(None, Some(&shown.aim()), Press::Play(false), nonce(11), turn)));
        pair.is_carried_out(sent, 44_000);
        assert_eq!(pair.host.player.applies[0].0, Command::Pause);
    }
}

/// The very first answer took 11 seconds, and nothing else is known of the PC's clock. A press
/// that then takes four seconds is in time.
#[test]
fn a_slow_first_answer_does_not_shorten_the_first_press() {
    for clocks in CLOCKS {
        let mut pair = Pair::pc_and_phone(clocks);
        pair.look(10, 0, 100, 11_000);
        let sent = pair.press(Press::Jump(0), 11, 11_100);
        pair.is_carried_out(sent, 15_100);
        // It is still not good for ever.
        let mut pair = Pair::pc_and_phone(clocks);
        pair.look(10, 0, 100, 11_000);
        let sent = pair.press(Press::Jump(0), 11, 11_100);
        pair.is_too_late(sent, 11_100 + 2 * GOOD_MS);
    }
}

/// The phone slept (its clock went on) and the person presses on what it still shows, 40
/// seconds old. The age of the state shown is not the age of the press.
#[test]
fn a_press_on_a_state_forty_seconds_old_is_in_time() {
    // Whole minutes, and just before one: the state's minute is not the press's age either.
    for host_from in [90_000_000, 90_000_000 + 59_000, 90_000_000 + 30_000] {
        let mut pair = Pair::pc_and_phone((host_from, 3_000_000));
        pair.look(10, 0, 20, 40);
        let sent = pair.press(Press::Jump(0), 11, 40_000);
        pair.is_carried_out(sent, 51_000);
    }
}

/// The time to arrive is judged once, as the press is read. A list that arrived in time and
/// takes 20 seconds to look up is carried out, also across two of the state's minutes.
#[test]
fn a_list_slow_to_look_up_is_not_late() {
    for host_from in [90_000_000, 90_000_000 + 59_000, 90_000_000 + 30_000] {
        let mut pair = Pair::pc_and_phone((host_from, 3_000_000));
        pair.look(10, 0, 20, 40);
        let sent = pair.tap(11, 40_000);
        let read = pair.read(sent, 51_000);
        assert_eq!(answer(&read), None);
        let done = pair.carry_out(&read, 71_000);
        assert_eq!(answer(&done), Some(LiveAnswer::Done));
        assert!(pair.host.player.facts.playing);
    }
}

/// The same press sent again after its time gets the answer it got: it is not judged twice,
/// and it is not done twice.
#[test]
fn a_repeat_of_a_press_gets_its_first_answer_however_late() {
    let mut pair = Pair::pc_and_phone(CLOCKS[0]);
    pair.look(10, 0, 0, 0);
    let sent = pair.press(Press::Jump(0), 11, 1_000);
    let LiveEffect::Send { line, peer, .. } = &sent else { unreachable!() };
    let again = LiveEffect::Send { line: *line, peer: peer.clone(), until_ms: None };
    pair.is_carried_out(sent, 1_100);
    assert_eq!(answer(&pair.read(again, 40_000)), Some(LiveAnswer::Done));
    assert_eq!(pair.host.player.applies.len(), 1);
}

/// A press that does not say until when it is good is not one this version sends: refused as
/// one that cannot be read, and never carried out. (1.x has no older devices to allow for.)
#[test]
fn a_press_without_its_time_is_refused() {
    let mut host = host_node();
    host.host_here();
    let against = host.against();
    let payload = LiveAsk::Do { command: Command::Pause, against }.payload_speaking(3).unwrap();
    let message = ToPeer { to: host.own.place, nonce: nonce(9), kind: PeerKind::Ask, number: Some(RequestId::new(1).unwrap()), payload };
    let marked = MarkedPeer::at_ingress(LINE, message.forward(&phone()));
    let effects = host.turn(NOW, |device, turn| device.receive(marked, turn));
    assert_eq!(answer(&effects), Some(LiveAnswer::Refused(Why::Invalid)));
    assert!(host.player.facts.playing);
}
