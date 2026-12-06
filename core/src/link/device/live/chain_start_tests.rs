//! C52: presses in a row form a chain from the first finger-down. A press quoting the view
//! of this device's own earlier press continues that press while it is (a) still waiting
//! here, in its look or behind the slot, (b) sent and outstanding, or (c) confirmed, with the
//! player still at the version that confirmation produced and the finger down at most
//! `CONFIRMED_CHAIN_MS` after it. Two devices talking through their own frames.

use super::*;

/// Who controls whom: the mode, the controlling device and how its presses reach core.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Route {
    /// `press_on_host_player` with the captured Full (the phone's Now Playing, Windows' bar).
    HostView,
    /// The painted summary's aim (`press_on_summary`), while the Full catches up.
    Summary,
    /// Steer's captured Full (`press_on_player`): transport is rebased there, as before.
    SteerView,
}

struct Rig {
    host: Node,
    follower: Node,
    route: Route,
    now: u64,
    key: u8,
    /// Every word said and every terminal result the follower gave, in order.
    said: Vec<String>,
    refused: Vec<(Nonce, PressRefusalReason)>,
    remote_refused: Vec<Nonce>,
    carried: Vec<(Nonce, u64)>,
    /// Commands the host carried out that the test does not count as the run's.
    theirs: usize,
}

/// The host is a PC unless the controller is the PC, as both apps pair.
fn host_for(controller: &line::Place) -> line::Place {
    if controller.device == pc().device { second_pc() } else { pc() }
}

impl Rig {
    fn new(mode: Mode, controller: line::Place, route: Route) -> Self {
        let host_place = host_for(&controller);
        let mut host = Node::new(&host_place, vec![controller.clone(), tablet()], mode);
        let mut follower = Node::new(&controller, vec![host_place], mode);
        host.player.transport_cursor = Some(0);
        host.player.current_id = TRANSPORT_SONGS[0];
        if mode == Mode::OneHost {
            let act = host.host_here();
            follower.word(Some((host.me(), act)), 0);
        } else {
            host.player.sound();
            let peer = follower.device.rows(NOW, &|_, _| true).into_iter()
                .find(|row| row.peer.device == host.me()).unwrap().peer;
            assert!(follower.turn(NOW, |device, turn| device.steer(peer, turn)));
        }
        // A summary is painted from a Brief while the Full catches up.
        let want = if route == Route::Summary { Want::Brief } else { Want::Full };
        closing_read(&mut follower, &mut host, want, 190, NOW);
        Rig { host, follower, route, now: NOW + 20, key: 220, said: Vec::new(), refused: Vec::new(), remote_refused: Vec::new(), carried: Vec::new(), theirs: 0 }
    }

    /// What the person's surface shows now.
    fn shown(&self) -> Shown {
        let view = self.follower.device.view(self.now, &|_, _| true);
        let aim = match self.follower.device.one_host_mode() {
            true => self.follower.device.host_summary(self.now, &|_, _| true),
            false => self.follower.device.steering_summary(self.now, &|_, _| true),
        }.map(|summary| summary.aim());
        Shown { view, aim }
    }

    fn press(&mut self, shown: &Shown, press: Press, key: u8) -> Vec<LiveEffect> {
        let route = self.route;
        let effects = self.follower.turn(self.now, |device, turn| match route {
            Route::HostView => device.press_on_host_player(Some(shown.view.as_ref().unwrap()), None, press, nonce(key), turn),
            Route::Summary => device.press_on_host_player(None, Some(shown.aim.as_ref().unwrap()), press, nonce(key), turn),
            Route::SteerView => device.press_on_player(Some(shown.view.as_ref().unwrap()), press, nonce(key), turn),
        });
        self.note(effects)
    }

    /// Record the words and results; hand back what is still to be sent.
    fn note(&mut self, effects: Vec<LiveEffect>) -> Vec<LiveEffect> {
        let mut sends = Vec::new();
        for effect in effects.into_iter().chain(self.follower.device.take_press_outcomes()) {
            match PressResult::from_effect(&effect) {
                Some(PressResult::CarriedOut { id, .. }) => self.carried.push((id.nonce, self.now)),
                Some(PressResult::Refused { nonce, reason: PressFailure::BeforeSend(reason), .. }) => self.refused.push((nonce, reason)),
                Some(PressResult::Refused { nonce, reason: PressFailure::Remote(_), .. }) => self.remote_refused.push(nonce),
                _ => {}
            }
            match effect {
                LiveEffect::Send { .. } => sends.push(effect),
                LiveEffect::Say(words) => self.said.push(words),
                LiveEffect::PressNotice(notice) => self.said.push(notice.words),
                _ => {}
            }
        }
        sends
    }

    fn looks(&mut self) -> Vec<LiveEffect> {
        let mut key = self.key;
        let effects = self.follower.turn(self.now, |device, turn| {
            let mut out = Vec::new();
            for (peer, want) in device.looks_due(turn.now_ms) {
                key += 1;
                out.extend(device.ask(peer, LiveAsk::Look(want), nonce(key), turn));
            }
            out
        });
        self.key = key;
        self.note(effects)
    }

    /// Carry one frame to the host and its answers back, finishing any work at once.
    fn deliver(&mut self, frame: LiveEffect) -> Vec<LiveEffect> {
        let mut back = Vec::new();
        for reply in self.host.receive_at(&self.follower.own, frame, self.now) {
            match reply {
                LiveEffect::Send { .. } => back.push(reply),
                LiveEffect::Work { id, .. } => back.extend(self.host.turn(self.now, |device, turn|
                    device.finish(id, &LibraryHere, &[], turn)).into_iter().filter(|e| matches!(e, LiveEffect::Send { .. }))),
                _ => {}
            }
        }
        let mut next = Vec::new();
        for answer in back {
            let effects = self.follower.receive_at(&self.host.own, answer, self.now);
            next.extend(self.note(effects));
        }
        next
    }

    /// Whether a press of the follower's is still waiting or in flight.
    fn pending(&self) -> bool {
        let device = &self.follower.device;
        device.selected_peer().and_then(|peer| device.peer(peer))
            .is_some_and(|peer| !peer.pressed.is_empty() || peer.outgoing.is_some() || peer.look.is_some())
    }

    /// Everything in flight, until nothing more is sent, due or waiting.
    fn settle(&mut self, mut outbox: Vec<LiveEffect>) {
        for _ in 0..200 {
            self.now += 3;
            outbox.extend(self.looks());
            if outbox.is_empty() {
                if !self.pending() {
                    return;
                }
                // Core paces its asks: go on to its next deadline or scheduled look, as the
                // apps' own ticks issue due looks.
                let device = &self.follower.device;
                let next = device.look_schedule(self.now).map(|(_, _, at)| at).chain(device.next_deadline_ms()).min();
                self.now = next.map_or(self.now, |at| at.max(self.now));
                let now = self.now;
                let polled = self.follower.turn(now, |device, turn| device.poll(None, turn));
                outbox.extend(self.note(polled));
                continue;
            }
            for frame in std::mem::take(&mut outbox) {
                outbox.extend(self.deliver(frame));
            }
        }
        let device = &self.follower.device;
        let peer = device.selected_peer().and_then(|peer| device.peer(peer)).unwrap();
        panic!("the exchange never settled: pressed {:?} outgoing {:?} look {:?} state {:?} next {:?}", peer.pressed, peer.outgoing.as_ref().map(|s| &s.purpose),
            peer.look.as_ref().map(|s| &s.purpose), peer.state.as_ref().map(|h| (h.since_ms, h.state.against, h.state.busy)), device.next_deadline_ms());
    }

    /// Deliver until the first command is in flight; hand it back unsent.
    fn until_command(&mut self, mut outbox: Vec<LiveEffect>) -> Vec<LiveEffect> {
        for _ in 0..20 {
            self.now += 3;
            outbox.extend(self.looks());
            if outbox.iter().any(is_command) {
                return outbox;
            }
            for frame in std::mem::take(&mut outbox) {
                outbox.extend(self.deliver(frame));
            }
        }
        panic!("{:?}: no command went out: {:?} {:?}", self.route, self.refused, self.said);
    }

    /// Deliver until `key`'s press is confirmed here; anything sent after it waits.
    fn until_confirmed(&mut self, mut outbox: Vec<LiveEffect>, key: u8) -> (u64, Vec<LiveEffect>) {
        for _ in 0..20 {
            self.now += 3;
            outbox.extend(self.looks());
            for frame in std::mem::take(&mut outbox) {
                outbox.extend(self.deliver(frame));
            }
            if let Some((_, at)) = self.carried.iter().find(|(id, _)| *id == nonce(key)) {
                return (*at, outbox);
            }
        }
        panic!("{:?}: press {key} was never confirmed: {:?} {:?} {:?}", self.route, self.refused, self.remote_refused, self.said);
    }

    /// Another controller presses Next on the host; the host's notice reaches the follower
    /// only when `tell` (otherwise it is still on its way).
    fn another_device_skips(&mut self, tell: bool) {
        let stranger = LiveEffect::Send { line: LINE, until_ms: None, peer: ToPeer {
            to: self.host.own.place, nonce: nonce(250), kind: PeerKind::Ask, number: Some(RequestId::new(9).unwrap()),
            payload: LiveAsk::Do { command: Command::Next, against: self.host.against() }
                .payload_speaking(self.speaks()).unwrap(),
        }};
        let (id, _) = work(&self.host.receive_at(&tablet(), stranger, self.now));
        self.host.turn(self.now, |device, turn| device.finish(id, &LibraryHere, &[], turn));
        self.theirs += 1;
        if tell {
            self.tell();
        }
    }

    /// The song ends by itself on the host and the next one starts.
    fn song_ends(&mut self) {
        let at = self.host.player.transport_cursor.unwrap() + 1;
        self.host.player.transport_cursor = Some(at);
        self.host.player.current_id = TRANSPORT_SONGS[at];
        self.host.player.queue_revision += 1;
        self.host.device.rule.moved();
        self.tell();
    }

    /// The host's notice of its change reaches the follower.
    fn tell(&mut self) {
        let peer = self.host.device.rows(self.now, &|_, _| true).into_iter()
            .find(|row| row.peer.device == self.follower.me()).unwrap().peer;
        let now = self.now;
        if let Some(notice) = self.host.turn(now, |device, turn| device.publish(peer, nonce(251), Want::Brief, turn)) {
            let effects = self.follower.receive_at(&self.host.own, notice, now + 1);
            let sends = self.note(effects);
            assert!(sends.iter().all(|send| !is_command(send)), "a notice released a command: {sends:?}");
            self.settle(sends);
        }
    }

    fn speaks(&self) -> u64 {
        if self.follower.device.one_host_mode() { Mode::OneHost.speaks() } else { Mode::Steer.speaks() }
    }

    fn song(&self) -> &'static str {
        self.host.player.current_id
    }

    fn ours(&self) -> usize {
        self.host.player.applies.len() - self.theirs
    }

    fn name(&self) -> String {
        self.host.own.name.as_str().to_string()
    }
}

struct Shown {
    view: Option<RemoteView>,
    aim: Option<SummaryAim>,
}

impl Shown {
    /// The version a press on this route quotes.
    fn version(&self, route: Route) -> (u64, u64) {
        match route {
            Route::Summary => player_order(self.aim.as_ref().unwrap().against),
            _ => player_order(self.view.as_ref().unwrap().against),
        }
    }
}

fn is_command(effect: &LiveEffect) -> bool {
    matches!(effect, LiveEffect::Send { peer, .. } if matches!(LiveAsk::read(&peer.payload), Some((LiveAsk::Do { .. }, _))))
}

/// Every route C52 applies to, with the controller that can reach it in each mode.
fn painted_routes() -> Vec<(Mode, line::Place, Route)> {
    vec![
        (Mode::OneHost, phone(), Route::HostView),
        (Mode::OneHost, pc(), Route::HostView),
        (Mode::OneHost, phone(), Route::Summary),
        (Mode::OneHost, pc(), Route::Summary),
        (Mode::Steer, pc(), Route::Summary),
        (Mode::Steer, phone(), Route::Summary),
    ]
}

fn second_press(press: Press) -> (&'static str, bool) {
    match press {
        Press::Next => ("delta", true),
        Press::Play(false) => ("bay", false),
        _ => unreachable!(),
    }
}

#[test]
fn c52_a_a_second_press_while_the_first_is_still_in_its_look_chains() {
    // On the line's code before C52 this already passed: a press waiting on its look is in
    // core's queue and the next press chains behind it (the walk's 60 ms refusals were (c)).
    for (mode, controller, route) in painted_routes() {
        for press in [Press::Next, Press::Play(false)] {
            let mut rig = Rig::new(mode, controller.clone(), route);
            let shown = rig.shown();
            let mut first = rig.press(&shown, Press::Next, 200);
            first.extend(rig.looks());
            assert!(!first.iter().any(is_command) || mode == Mode::Steer, "{mode:?} {route:?}: one-host looks first");
            let second = rig.press(&shown, press, 201);
            assert!(second.is_empty(), "{mode:?} {route:?}: {second:?}");
            first.extend(second);
            rig.settle(first);
            let (song, playing) = second_press(press);
            assert_eq!((rig.song(), rig.host.player.facts.playing), (song, playing), "{mode:?} {controller:?} {route:?} {press:?}");
            assert!(rig.refused.is_empty() && rig.said.is_empty(), "{:?} {:?}", rig.refused, rig.said);
        }
    }
}

#[test]
fn c52_b_a_second_press_while_the_first_is_outstanding_chains() {
    for (mode, controller, route) in painted_routes() {
        for press in [Press::Next, Press::Play(false)] {
            let mut rig = Rig::new(mode, controller.clone(), route);
            let shown = rig.shown();
            let first = rig.press(&shown, Press::Next, 200);
            let mut flight = rig.until_command(first);
            flight.extend(rig.press(&shown, press, 201));
            rig.settle(flight);
            let (song, playing) = second_press(press);
            assert_eq!((rig.song(), rig.host.player.facts.playing), (song, playing), "{mode:?} {controller:?} {route:?} {press:?}");
            assert!(rig.refused.is_empty() && rig.said.is_empty(), "{:?} {:?}", rig.refused, rig.said);
        }
    }
}

/// (c): the first press is confirmed here, the surface has not repainted, and the second
/// finger comes down `after` ms later on the same view.
fn confirmed_then(mode: Mode, controller: line::Place, route: Route, press: Press, after: u64,
    between: impl FnOnce(&mut Rig)) -> Rig
{
    let mut rig = Rig::new(mode, controller, route);
    let shown = rig.shown();
    let first = rig.press(&shown, Press::Next, 200);
    let (confirmed, rest) = rig.until_confirmed(first, 200);
    rig.settle(rest);
    assert_eq!(rig.song(), "bay");
    between(&mut rig);
    rig.now = rig.now.max(confirmed + after);
    let second = rig.press(&shown, press, 201);
    rig.settle(second);
    rig
}

#[test]
fn c52_c_a_second_press_after_the_first_is_confirmed_chains() {
    for (mode, controller, route) in painted_routes() {
        for press in [Press::Next, Press::Play(false)] {
            let rig = confirmed_then(mode, controller.clone(), route, press, 0, |_| {});
            let (song, playing) = second_press(press);
            assert_eq!((rig.song(), rig.host.player.facts.playing), (song, playing), "{mode:?} {controller:?} {route:?} {press:?}");
            assert_eq!(rig.ours(), 2);
            assert!(rig.refused.is_empty() && rig.said.is_empty(), "{:?} {:?}", rig.refused, rig.said);
        }
    }
}

#[test]
fn c52_c_holds_up_to_the_bound_and_not_past_it() {
    for (mode, controller, route) in painted_routes() {
        let rig = confirmed_then(mode, controller.clone(), route, Press::Next, CONFIRMED_CHAIN_MS, |_| {});
        assert_eq!(rig.song(), "delta", "{mode:?} {controller:?} {route:?}: at the bound");
        let rig = confirmed_then(mode, controller.clone(), route, Press::Next, CONFIRMED_CHAIN_MS + 1, |_| {});
        assert_refused_as_before(&rig, "bay", &format!("{mode:?} {controller:?} {route:?}: past the bound"));
    }
}

/// Today's refusal stands: one refusal of the second press, in core's words, and the host
/// keeps what it has.
fn assert_refused_as_before(rig: &Rig, song: &str, label: &str) {
    assert_eq!(rig.song(), song, "{label}");
    assert_eq!(rig.ours(), 1, "{label}: only the first press reached the player");
    assert!(matches!(rig.refused.as_slice(), [(key, PressRefusalReason::OlderView | PressRefusalReason::ViewUnavailable)]
        if *key == nonce(201)), "{label}: {:?}", rig.refused);
    let name = rig.name();
    assert!(rig.said.len() == 1 && (rig.said[0] == words::press_song_changed(&name) || rig.said[0] == words::press_song_unknown(&name)),
        "{label}: {:?}", rig.said);
}

#[test]
fn c52_c_fails_when_another_device_changed_the_player() {
    for (mode, controller, route) in painted_routes() {
        let rig = confirmed_then(mode, controller.clone(), route, Press::Next, 10, |rig| rig.another_device_skips(true));
        assert_refused_as_before(&rig, "delta", &format!("{mode:?} {controller:?} {route:?}"));
    }
}

#[test]
fn c52_c_fails_when_the_song_ended() {
    for (mode, controller, route) in painted_routes() {
        let rig = confirmed_then(mode, controller.clone(), route, Press::Next, 10, Rig::song_ends);
        assert_refused_as_before(&rig, "delta", &format!("{mode:?} {controller:?} {route:?}"));
    }
}

#[test]
fn c52_c_fails_on_a_different_view() {
    for (mode, controller, route) in painted_routes() {
        let mut rig = Rig::new(mode, controller.clone(), route);
        // An older paint: the surface before another device skipped and this one repainted.
        let older = rig.shown();
        rig.another_device_skips(true);
        let shown = if route == Route::Summary {
            // The summary as painted from the newer Brief.
            let peer = older.aim.as_ref().unwrap().peer;
            let against = rig.follower.device.peer(peer).and_then(Peer::latest_player_version).unwrap();
            Shown { view: None, aim: Some(SummaryAim { peer, against, entry: None, playing: true }) }
        } else {
            let read = closing_read(&mut rig.follower, &mut rig.host, Want::Full, 197, rig.now);
            let read = rig.note(read);
            rig.settle(read);
            rig.shown()
        };
        assert_ne!(shown.version(route), older.version(route), "{mode:?} {route:?}");
        let first = rig.press(&shown, Press::Next, 200);
        let (_, rest) = rig.until_confirmed(first, 200);
        rig.settle(rest);
        assert_eq!(rig.song(), "delta");
        let second = rig.press(&older, Press::Next, 201);
        rig.settle(second);
        assert_refused_as_before(&rig, "delta", &format!("{mode:?} {controller:?} {route:?}"));
    }
}

#[test]
fn c52_c_a_change_still_on_its_way_is_refused_by_the_player_and_nothing_is_done() {
    // The second press chains on what this device knows; the host's own fence refuses it.
    for (mode, controller, route) in painted_routes() {
        let rig = confirmed_then(mode, controller.clone(), route, Press::Next, 10, |rig| rig.another_device_skips(false));
        let label = format!("{mode:?} {controller:?} {route:?}");
        assert_eq!(rig.song(), "delta", "{label}");
        assert_eq!(rig.ours(), 1, "{label}");
        // Steer's Full route reads the host before it sends and refuses here; the others send
        // on what they know and the host's fence refuses it.
        let ended: Vec<_> = rig.refused.iter().map(|(key, _)| *key).chain(rig.remote_refused.iter().copied()).collect();
        assert_eq!(ended, [nonce(201)], "{label}: {:?} {:?}", rig.refused, rig.said);
        if mode == Mode::OneHost {
            assert_eq!(rig.remote_refused, [nonce(201)], "{label}");
        }
        assert_eq!(rig.said.len(), 1, "{label}: {:?}", rig.said);
    }
}

#[test]
fn c52_a_refused_first_press_ends_the_presses_chained_behind_it_with_one_message() {
    for (mode, controller, route) in painted_routes() {
        let mut rig = Rig::new(mode, controller.clone(), route);
        let shown = rig.shown();
        let mut first = rig.press(&shown, Press::Next, 200);
        first.extend(rig.press(&shown, Press::Next, 201));
        first.extend(rig.press(&shown, Press::Play(false), 202));
        // The song ends before the first press reaches the player.
        rig.host.player.transport_cursor = Some(1);
        rig.host.player.current_id = TRANSPORT_SONGS[1];
        rig.host.player.queue_revision += 1;
        rig.host.device.rule.moved();
        rig.settle(first);
        let label = format!("{mode:?} {controller:?} {route:?}");
        assert_eq!(rig.song(), "bay", "{label}");
        assert_eq!(rig.ours(), 0, "{label}");
        let mut ended: Vec<_> = rig.refused.iter().map(|(key, _)| *key).chain(rig.remote_refused.iter().copied()).collect();
        ended.sort();
        assert_eq!(ended, [nonce(200), nonce(201), nonce(202)], "{label}");
        assert_eq!(rig.said.len(), 1, "{label}: {:?}", rig.said);
        assert!(rig.said[0].contains("3 presses"), "{label}: {:?}", rig.said);
    }
}

#[test]
fn c52_a_refused_continuing_press_ends_its_own_followers_with_one_message() {
    // Press 2 continues the confirmed press 1 (c), press 3 waits behind press 2 (b), and the
    // host refuses press 2 because another device skipped meanwhile.
    for (mode, controller, route) in painted_routes() {
        let mut rig = Rig::new(mode, controller.clone(), route);
        let shown = rig.shown();
        let first = rig.press(&shown, Press::Next, 200);
        let (_, rest) = rig.until_confirmed(first, 200);
        rig.settle(rest);
        rig.another_device_skips(false);
        let mut flight = rig.press(&shown, Press::Next, 201);
        flight.extend(rig.press(&shown, Press::Next, 202));
        rig.settle(flight);
        let label = format!("{mode:?} {controller:?} {route:?}");
        assert_eq!(rig.song(), "delta", "{label}");
        assert_eq!(rig.ours(), 1, "{label}");
        let mut ended: Vec<_> = rig.refused.iter().map(|(key, _)| *key).chain(rig.remote_refused.iter().copied()).collect();
        ended.sort();
        assert_eq!(ended, [nonce(201), nonce(202)], "{label}");
        assert_eq!(rig.said.len(), 1, "{label}: {:?}", rig.said);
    }
}

#[test]
fn c52_a_press_refused_since_the_confirmation_ends_the_run() {
    // Only the person's latest press continues: a seek on the old view, refused there, stands
    // between the confirmed Next and the next Next.
    for controller in [phone(), pc()] {
        let (mode, route) = (Mode::OneHost, Route::HostView);
        let mut rig = Rig::new(mode, controller.clone(), route);
        let shown = rig.shown();
        let first = rig.press(&shown, Press::Next, 200);
        let (_, rest) = rig.until_confirmed(first, 200);
        rig.settle(rest);
        let seek = rig.follower.turn(rig.now, |device, turn| device.press_on_player(shown.view.as_ref(), Press::Seek(30.0), nonce(199), turn));
        let seek = rig.note(seek);
        rig.settle(seek);
        assert!(rig.refused.iter().any(|(key, _)| *key == nonce(199)), "{mode:?}: the seek was not refused: {:?}", rig.refused);
        rig.said.clear();
        rig.refused.clear();
        let second = rig.press(&shown, Press::Next, 201);
        rig.settle(second);
        assert_refused_as_before(&rig, "bay", &format!("{mode:?} {controller:?} {route:?}"));
    }
}

#[test]
fn c52_a_tapped_row_after_a_confirmed_press_stays_independent() {
    for (mode, controller) in [(Mode::OneHost, phone()), (Mode::OneHost, pc()), (Mode::Steer, pc())] {
        let mut rig = Rig::new(mode, controller.clone(), Route::HostView);
        let shown = rig.shown();
        let route = rig.route;
        let first = rig.follower.turn(rig.now, |device, turn| match (route, device.one_host_mode()) {
            (Route::HostView, true) => device.press_on_host_player(shown.view.as_ref(), None, Press::Next, nonce(200), turn),
            _ => device.press_on_player(shown.view.as_ref(), Press::Next, nonce(200), turn),
        });
        let first = rig.note(first);
        let (_, rest) = rig.until_confirmed(first, 200);
        rig.settle(rest);
        // Row 1 of the old paint names "delta", now the first row after "bay".
        let row = rig.follower.turn(rig.now, |device, turn| device.press_on_player(shown.view.as_ref(), Press::Jump(1), nonce(201), turn));
        let row = rig.note(row);
        rig.settle(row);
        assert_eq!(rig.song(), "delta", "{mode:?} {controller:?}");
        assert!(rig.refused.is_empty(), "{mode:?}: {:?} {:?}", rig.refused, rig.said);
        let jumped = rig.host.player.applies.iter().any(|(command, _)| matches!(command, Command::Jump { id, .. } if id == "delta"));
        assert!(jumped, "{mode:?}: {:?}", rig.host.player.applies);
    }
}

#[test]
fn c52_steer_view_transport_is_rebased_as_before() {
    // Steer's Full route never quoted the view for transport: the rule changes nothing there.
    for controller in [pc(), phone()] {
        let rig = confirmed_then(Mode::Steer, controller.clone(), Route::SteerView, Press::Next, 0, |_| {});
        assert_eq!(rig.song(), "delta", "{controller:?}");
        let rig = confirmed_then(Mode::Steer, controller.clone(), Route::SteerView, Press::Next, CONFIRMED_CHAIN_MS + 500, |_| {});
        assert_eq!(rig.song(), "delta", "{controller:?}: no bound applies to a rebased press");
    }
}

#[test]
fn c52_c_a_press_rebased_past_an_old_view_cannot_be_continued() {
    // Found by the long harness (3 devices, seed 505574): a volume press made on a view
    // another device had already moved on is rebased and confirmed; a Next on that same old
    // view must not continue it, or it skips a song nobody saw there.
    for controller in [phone(), pc()] {
        let (mode, route) = (Mode::OneHost, Route::HostView);
        let mut rig = Rig::new(mode, controller.clone(), route);
        let shown = rig.shown();
        rig.another_device_skips(true);
        assert_eq!(rig.song(), "bay");
        let volume = rig.follower.turn(rig.now, |device, turn| device.press_on_player(shown.view.as_ref(), Press::Volume(0.5), nonce(200), turn));
        let volume = rig.note(volume);
        let (_, rest) = rig.until_confirmed(volume, 200);
        rig.settle(rest);
        assert!(rig.host.player.applies.iter().any(|(command, _)| matches!(command, Command::Volume { .. })),
            "{controller:?}: {:?}", rig.host.player.applies);
        let theirs = rig.ours();
        let second = rig.press(&shown, Press::Next, 201);
        rig.settle(second);
        let label = format!("{mode:?} {controller:?} {route:?}");
        assert_eq!(rig.song(), "bay", "{label}");
        assert_eq!(rig.ours(), theirs, "{label}: the Next reached the player");
        assert!(matches!(rig.refused.as_slice(), [(key, PressRefusalReason::OlderView | PressRefusalReason::ViewUnavailable)]
            if *key == nonce(201)), "{label}: {:?}", rig.refused);
    }
}

#[test]
fn c52_c_a_take_after_the_confirmed_press_ends_the_run() {
    // The rule is for presses on the player; a take ("Play here") in between is not
    // continued, and a Next after it continues nothing from before it.
    for controller in [phone(), pc()] {
        let (mode, route) = (Mode::OneHost, Route::HostView);
        let mut rig = Rig::new(mode, controller.clone(), route);
        let shown = rig.shown();
        let first = rig.press(&shown, Press::Next, 200);
        let (_, rest) = rig.until_confirmed(first, 200);
        rig.settle(rest);
        let take = rig.follower.turn(rig.now, |device, turn| device.play_here(nonce(199), turn));
        let take = rig.note(take);
        let second = rig.press(&shown, Press::Next, 201);
        let label = format!("{mode:?} {controller:?} {route:?}");
        assert!(second.iter().all(|send| !is_command(send)), "{label}: the Next went out at once: {second:?}");
        rig.settle(take.into_iter().chain(second).collect());
        let nexts = rig.host.player.applies.iter().filter(|(command, _)| matches!(command, Command::Next)).count();
        assert_eq!(nexts, 1, "{label}: {:?}", rig.host.player.applies);
        assert!(rig.carried.iter().all(|(id, _)| *id != nonce(201)), "{label}: {:?}", rig.carried);
    }
}
