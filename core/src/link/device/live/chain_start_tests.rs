//! C52: presses in a row form a chain from the first finger-down. A press quoting a view this
//! device's run started from or produced itself continues the run's latest press while it
//! is (a) still waiting here, in its look or behind the slot, (b) sent and outstanding, or
//! (c) confirmed, with the player still at the version that confirmation produced and the
//! press reaching core at most `CONFIRMED_CHAIN_MS` after core took it. Two devices talking
//! through their own frames.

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
    stranger: u8,
}

/// The host is a PC unless the controller is the PC, as both apps pair.
fn host_for(controller: &line::Place) -> line::Place {
    if controller.device == pc().device { second_pc() } else { pc() }
}

impl Rig {
    fn new(mode: Mode, controller: line::Place, route: Route) -> Self {
        let host_place = host_for(&controller);
        Self::hosted(mode, controller, host_place, route)
    }

    fn hosted(mode: Mode, controller: line::Place, host_place: line::Place, route: Route) -> Self {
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
        Rig { host, follower, route, now: NOW + 20, key: 220, said: Vec::new(), refused: Vec::new(), remote_refused: Vec::new(), carried: Vec::new(), theirs: 0, stranger: 0 }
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
        self.another_device_does(Command::Next, tell);
    }

    fn another_device_does(&mut self, command: Command, tell: bool) {
        self.stranger += 1;
        let stranger = LiveEffect::Send { line: LINE, until_ms: None, peer: ToPeer {
            to: self.host.own.place, nonce: nonce(240 + self.stranger), kind: PeerKind::Ask, number: Some(RequestId::new(9 + u64::from(self.stranger)).unwrap()),
            payload: LiveAsk::Do { command, against: self.host.against() }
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

    /// The surface repaints from what this device now knows: a Full is read again; a summary
    /// is painted at the newest version heard. What the read sends is handed back.
    fn repaint(&mut self) -> (Shown, Vec<LiveEffect>) {
        if self.route == Route::Summary {
            let peer = self.follower.device.selected_peer().unwrap();
            let against = self.follower.device.peer(peer).and_then(Peer::latest_player_version).unwrap();
            return (Shown { view: None, aim: Some(SummaryAim { peer, against, entry: None, playing: true }) }, Vec::new());
        }
        let read = closing_read(&mut self.follower, &mut self.host, Want::Full, 197, self.now);
        let read = self.note(read);
        (self.shown(), read)
    }

    /// The host's notice of its change reaches the follower; what it sends is handed back.
    fn tell_quietly(&mut self) -> Vec<LiveEffect> {
        let peer = self.host.device.rows(self.now, &|_, _| true).into_iter()
            .find(|row| row.peer.device == self.follower.me()).unwrap().peer;
        let now = self.now;
        let notice = self.host.turn(now, |device, turn| device.publish(peer, nonce(252), Want::Brief, turn)).unwrap();
        let effects = self.follower.receive_at(&self.host.own, notice, now + 1);
        self.note(effects)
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
fn c52_c_holds_while_the_press_reaches_core_within_the_bound() {
    for (mode, controller, route) in painted_routes() {
        let rig = confirmed_then(mode, controller.clone(), route, Press::Next, CONFIRMED_CHAIN_MS, |_| {});
        assert_eq!(rig.song(), "delta", "{mode:?} {controller:?} {route:?}: at the bound");
        let rig = confirmed_then(mode, controller.clone(), route, Press::Next, CONFIRMED_CHAIN_MS + 1, |_| {});
        assert_refused_as_before(&rig, "bay", &format!("{mode:?} {controller:?} {route:?}: past the bound"));
    }
}

/// The second press went on its own and was turned down, once, in the words of its route: on
/// a view that names its song, "The song on X changed" (a chain refused at the player's version
/// would say the song is unknown instead); a summary without a song id cannot say more.
fn assert_song_changed(rig: &Rig, song: &str, label: &str) {
    assert_eq!(rig.song(), song, "{label}");
    let (reason, words) = if rig.route == Route::Summary {
        (PressRefusalReason::ViewUnavailable, words::press_song_unknown(&rig.name()))
    } else {
        (PressRefusalReason::OlderView, words::press_song_changed(&rig.name()))
    };
    assert_eq!(rig.refused, [(nonce(201), reason)], "{label}");
    assert_eq!(rig.said, [words], "{label}");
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
        // Exactly these words: the player's version check stops it here, before any chain.
        assert_song_changed(&rig, "delta", &format!("{mode:?} {controller:?} {route:?}"));
        assert_eq!(rig.ours(), 1);
    }
}

#[test]
fn c52_c_fails_when_the_song_ended() {
    for (mode, controller, route) in painted_routes() {
        let rig = confirmed_then(mode, controller.clone(), route, Press::Next, 10, Rig::song_ends);
        assert_song_changed(&rig, "delta", &format!("{mode:?} {controller:?} {route:?}"));
        assert_eq!(rig.ours(), 1);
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

#[test]
fn c52_c_a_finger_held_from_before_the_confirmation_reaching_core_2100_ms_after_is_refused() {
    // The bound is measured to the press reaching core: no app passes a finger-down time.
    // A finger that came down on the old view before the first press was confirmed, and is
    // let go 2,100 ms after core took the confirmation, is refused, once, in core's words.
    for (mode, controller, route) in painted_routes() {
        let rig = confirmed_then(mode, controller.clone(), route, Press::Next, 2_100, |_| {});
        let label = format!("{mode:?} {controller:?} {route:?}");
        assert_song_changed(&rig, "bay", &label);
        assert_eq!(rig.ours(), 1, "{label}");
    }
}

/// Every one-host pairing of a controller and a host the apps make, for the same taps.
fn hosts() -> Vec<(line::Place, line::Place, Route)> {
    vec![(phone(), pc(), Route::HostView), (pc(), second_pc(), Route::HostView), (pc(), phone(), Route::HostView)]
}

#[test]
fn c52_c_a_change_elsewhere_to_the_same_song_before_the_first_press_goes_still_lets_the_second_chain() {
    // Rule 1: a run is decided by the song. Another device changes the host without changing
    // its song (the volume, a seek, a song added to play next: the harness models only the
    // volume, so the others are here) and this device hears it; Next 1, made on the older
    // view, goes on the same song and is confirmed; Next 2 on that same view 10 ms later
    // continues it and skips the song after the one Next 1 landed on. The same on every host.
    // (A summary without a song id cannot tell the song is the same: Next 1 is refused there
    // as before C52, so the summary route is not in this test.)
    let mut cases: Vec<_> = painted_routes().into_iter().filter(|(_, _, route)| *route != Route::Summary)
        .map(|(mode, controller, route)| (mode, controller.clone(), host_for(&controller), route)).collect();
    cases.extend(hosts().into_iter().map(|(controller, host, route)| (Mode::OneHost, controller, host, route)));
    let changes = [
        ("volume", Command::Volume { to: 0.25 }),
        ("seek", Command::Seek { to: 30.0 }),
        ("queue edit", Command::Add { ids: vec!["river".into()], next: false }),
    ];
    for (mode, controller, host, route) in cases {
        for (change, command) in &changes {
            let label = format!("{mode:?} {controller:?} on {host:?} {route:?}, {change}");
            let mut rig = Rig::hosted(mode, controller.clone(), host.clone(), route);
            let shown = rig.shown();
            let before = rig.follower.device.peer(rig.follower.device.selected_peer().unwrap()).and_then(Peer::latest_player_version);
            rig.another_device_does(command.clone(), true);
            let heard = rig.follower.device.peer(rig.follower.device.selected_peer().unwrap()).and_then(Peer::latest_player_version);
            assert_ne!(heard.map(player_order), before.map(player_order), "{label}: the change moved nothing");
            let first = rig.press(&shown, Press::Next, 200);
            let (confirmed, rest) = rig.until_confirmed(first, 200);
            rig.settle(rest);
            assert_eq!(rig.song(), "bay", "{label}");
            rig.now = rig.now.max(confirmed + 10);
            let second = rig.press(&shown, Press::Next, 201);
            rig.settle(second);
            assert_eq!(rig.song(), "delta", "{label}: {:?} {:?}", rig.refused, rig.said);
            assert_eq!(rig.ours(), 2, "{label}");
            assert!(rig.refused.is_empty() && rig.remote_refused.is_empty() && rig.said.is_empty(), "{label}: {:?} {:?}", rig.refused, rig.said);
        }
    }
}

/// Three taps: Next on V0, Next on V0, then Next on V1, the view the first Next produced, as
/// the surface repainted between the second and third. `between` runs before the third.
fn three_taps(mode: Mode, controller: line::Place, route: Route, between: impl FnOnce(&mut Rig)) -> Rig {
    let mut rig = Rig::new(mode, controller, route);
    let first_view = rig.shown();
    let first = rig.press(&first_view, Press::Next, 200);
    let (confirmed, rest) = rig.until_confirmed(first, 200);
    rig.settle(rest);
    let (repainted, read) = rig.repaint();
    rig.settle(read);
    assert_ne!(repainted.version(route), first_view.version(route), "{mode:?} {route:?}: no repaint");
    rig.now = rig.now.max(confirmed + 60);
    let second = rig.press(&first_view, Press::Next, 199);
    let (confirmed, rest) = rig.until_confirmed(second, 199);
    rig.settle(rest);
    assert_eq!(rig.song(), "delta", "{mode:?} {route:?}");
    between(&mut rig);
    rig.now = rig.now.max(confirmed + 60);
    let third = rig.press(&repainted, Press::Next, 201);
    rig.settle(third);
    rig
}

#[test]
fn c52_c_a_third_press_on_the_view_the_run_produced_continues_it() {
    for (mode, controller, route) in painted_routes() {
        let rig = three_taps(mode, controller.clone(), route, |_| {});
        let label = format!("{mode:?} {controller:?} {route:?}");
        assert_eq!(rig.song(), "cedar", "{label}: {:?} {:?}", rig.refused, rig.said);
        assert_eq!(rig.ours(), 3, "{label}");
        assert!(rig.refused.is_empty() && rig.said.is_empty(), "{label}: {:?} {:?}", rig.refused, rig.said);
    }
}

#[test]
fn c52_c_a_third_press_after_a_change_elsewhere_is_refused() {
    // Only the run's own versions: another device's skip in between ends it.
    for (mode, controller, route) in painted_routes() {
        let rig = three_taps(mode, controller.clone(), route, |rig| rig.another_device_skips(true));
        let label = format!("{mode:?} {controller:?} {route:?}");
        assert_song_changed(&rig, "cedar", &label);
        assert_eq!(rig.ours(), 2, "{label}");
    }
}

#[test]
fn c52_ab_a_press_on_a_newer_view_goes_on_its_own() {
    // Item 4: Next 1 is still on its way when another device skips and this surface repaints
    // from the news. Next 2 on the newer view does not join Next 1 (which the player turns
    // down, its song gone): it goes on its own, is checked against the player as it is, and
    // skips the song the person now sees.
    for (mode, controller, route) in painted_routes() {
        let label = format!("{mode:?} {controller:?} {route:?}");
        let mut rig = Rig::new(mode, controller.clone(), route);
        let older = rig.shown();
        let mut held = rig.press(&older, Press::Next, 200);
        rig.another_device_skips(false);
        held.extend(rig.tell_quietly());
        let (newer, read) = rig.repaint();
        held.extend(read);
        assert_ne!(newer.version(route), older.version(route), "{label}");
        held.extend(rig.press(&newer, Press::Next, 201));
        rig.settle(held);
        assert_eq!(rig.song(), "delta", "{label}: {:?} {:?} {:?}", rig.refused, rig.remote_refused, rig.said);
        assert_eq!(rig.ours(), 1, "{label}");
        assert!(rig.carried.iter().any(|(id, _)| *id == nonce(201)), "{label}: {:?}", rig.carried);
        let ended: Vec<_> = rig.refused.iter().map(|(key, _)| *key).chain(rig.remote_refused.iter().copied()).collect();
        assert_eq!(ended, [nonce(200)], "{label}: {:?}", rig.said);
    }
}

#[test]
fn c52_ab_a_run_does_not_continue_past_a_press_refused_as_it_came_in() {
    // Next 1 waits; a seek on the summary is refused as it comes in (the summary cannot
    // seek); Next 2 on the first view no longer continues Next 1: it goes on its own and is
    // refused once Next 1 has changed the song.
    for (mode, controller, route) in painted_routes().into_iter().filter(|(_, _, route)| *route == Route::Summary) {
        let label = format!("{mode:?} {controller:?} {route:?}");
        let mut rig = Rig::new(mode, controller.clone(), route);
        let shown = rig.shown();
        let mut held = rig.press(&shown, Press::Next, 200);
        let seek = rig.follower.turn(rig.now, |device, turn|
            device.press_on_summary(shown.aim.as_ref().unwrap(), Press::Seek(30.0), nonce(198), turn));
        held.extend(rig.note(seek));
        held.extend(rig.press(&shown, Press::Next, 201));
        rig.settle(held);
        assert_eq!(rig.song(), "bay", "{label}");
        assert_eq!(rig.ours(), 1, "{label}");
        assert!(rig.refused.iter().any(|(key, _)| *key == nonce(201)), "{label}: {:?}", rig.refused);
    }
}

#[test]
fn c52_ab_a_press_on_an_old_view_does_not_ride_behind_another_command() {
    // C50 keeps a press in order behind this device's other press (a volume here), but only
    // when its view is what this device last heard: another device skipped and this device
    // heard it, so a Next made on the view from before must not follow the volume onto the
    // new song.
    for (mode, controller, route) in painted_routes() {
        let label = format!("{mode:?} {controller:?} {route:?}");
        let mut rig = Rig::new(mode, controller.clone(), route);
        let older = rig.shown();
        rig.another_device_skips(true);
        let volume = rig.follower.turn(rig.now, |device, turn| device.press(None, Press::Volume(0.5), nonce(200), turn));
        let mut held = rig.note(volume);
        held.extend(rig.press(&older, Press::Next, 201));
        rig.settle(held);
        assert_eq!(rig.song(), "bay", "{label}: {:?} {:?}", rig.refused, rig.said);
        assert!(rig.carried.iter().all(|(id, _)| *id != nonce(201)), "{label}");
        assert!(rig.refused.iter().any(|(key, _)| *key == nonce(201)), "{label}: {:?} {:?}", rig.refused, rig.remote_refused);
    }
}

/// A press of this person's refused as it comes in, aimed at the host: an add with nothing
/// that can be added (a radio item has no library ID), refused with `NOT_RADIO`.
fn refused_add(rig: &mut Rig, key: u8, label: &str) {
    let add = rig.follower.turn(rig.now, |device, turn| device.add(&[], false, nonce(key), turn));
    let add = add.unwrap_or_else(|| panic!("{label}: the add was not steered"));
    let sends = rig.note(add);
    assert!(sends.is_empty(), "{label}: {sends:?}");
    assert_eq!(rig.said, [words::NOT_RADIO], "{label}");
    assert_eq!(rig.refused, [(nonce(key), PressRefusalReason::InvalidInput)], "{label}");
    rig.said.clear();
    rig.refused.clear();
}

#[test]
fn c52_c_a_press_refused_as_it_comes_in_ends_the_run() {
    // MUST 1 of the replay: Next 1 on V0 confirmed; 300 ms later an add of a radio item is
    // refused; 600 ms later Next 2 on V0 does not continue the run: refused once, in core's
    // words, and one press reached the player.
    for (mode, controller, route) in painted_routes() {
        let label = format!("{mode:?} {controller:?} {route:?}");
        let mut rig = Rig::new(mode, controller.clone(), route);
        let shown = rig.shown();
        let first = rig.press(&shown, Press::Next, 200);
        let (confirmed, rest) = rig.until_confirmed(first, 200);
        rig.settle(rest);
        rig.now = rig.now.max(confirmed + 300);
        refused_add(&mut rig, 198, &label);
        rig.now = rig.now.max(confirmed + 600);
        let second = rig.press(&shown, Press::Next, 201);
        rig.settle(second);
        assert_song_changed(&rig, "bay", &label);
        assert_eq!(rig.ours(), 1, "{label}");
    }
}

#[test]
fn c52_c_a_jump_to_a_row_the_view_no_longer_has_ends_the_run() {
    // The same with a tapped row the view no longer has in place of the add.
    for (mode, controller, route) in painted_routes().into_iter().filter(|(_, _, route)| *route == Route::HostView) {
        let label = format!("{mode:?} {controller:?} {route:?}");
        let mut rig = Rig::new(mode, controller.clone(), route);
        let shown = rig.shown();
        let first = rig.press(&shown, Press::Next, 200);
        let (confirmed, rest) = rig.until_confirmed(first, 200);
        rig.settle(rest);
        rig.now = rig.now.max(confirmed + 300);
        let jump = rig.follower.turn(rig.now, |device, turn| device.press_on_player(shown.view.as_ref(), Press::Jump(99), nonce(198), turn));
        let jump = rig.note(jump);
        assert!(jump.is_empty(), "{label}: {jump:?}");
        assert!(matches!(rig.refused.as_slice(), [(key, _)] if *key == nonce(198)), "{label}: {:?}", rig.refused);
        rig.said.clear();
        rig.refused.clear();
        rig.now = rig.now.max(confirmed + 600);
        let second = rig.press(&shown, Press::Next, 201);
        rig.settle(second);
        assert_song_changed(&rig, "bay", &label);
        assert_eq!(rig.ours(), 1, "{label}");
    }
}

#[test]
fn c52_ab_a_press_refused_as_it_comes_in_ends_the_run() {
    // (a)/(b): the same with Next 1 still on its way: Next 2 does not follow it.
    for (mode, controller, route) in painted_routes() {
        let label = format!("{mode:?} {controller:?} {route:?}");
        let mut rig = Rig::new(mode, controller.clone(), route);
        let shown = rig.shown();
        let held = rig.press(&shown, Press::Next, 200);
        refused_add(&mut rig, 198, &label);
        let mut held = held;
        held.extend(rig.press(&shown, Press::Next, 201));
        rig.settle(held);
        assert_eq!(rig.song(), "bay", "{label}: {:?} {:?}", rig.refused, rig.said);
        assert_eq!(rig.ours(), 1, "{label}");
        assert!(rig.carried.iter().all(|(id, _)| *id != nonce(201)), "{label}");
        assert!(rig.refused.iter().any(|(key, _)| *key == nonce(201)), "{label}: {:?} {:?}", rig.refused, rig.remote_refused);
    }
}

/// The follower's run with its host, as core holds it.
fn run_of(rig: &Rig) -> Option<PressRun> {
    let device = &rig.follower.device;
    device.selected_peer().and_then(|peer| device.peer(peer)).and_then(|peer| peer.run.clone())
}

#[test]
fn c52_f16_a_this_computer_press_ends_the_run_whether_it_starts_joins_or_replaces_a_take() {
    // F16 + C52: painted Next (confirmed) -> "This computer" (the take's ask out) -> painted
    // Next -> "This computer" again (joined to the take under way) -> painted Next on the same
    // view. The last Next must not continue the run from before the second take.
    let mut rig = Rig::new(Mode::OneHost, pc(), Route::HostView);
    let shown = rig.shown();
    let first = rig.press(&shown, Press::Next, 200);
    let (_, rest) = rig.until_confirmed(first, 200);
    rig.settle(rest);
    let (shown, read) = rig.repaint();
    rig.settle(read);
    let take = rig.follower.turn(rig.now, |device, turn| device.play_here_with_bounded_wait(nonce(197), turn));
    let take = rig.note(take);
    assert!(!take.is_empty(), "the take's ask did not go out");
    assert!(run_of(&rig).is_none_or(|run| !run.open), "the take left the run open: {:?}", run_of(&rig));
    rig.now += 5;
    let second = rig.press(&shown, Press::Next, 201);
    assert!(second.iter().all(|send| !is_command(send)), "the Next went out past the take: {second:?}");
    let run = run_of(&rig).expect("the Next started no run");
    assert!(run.open && run.latest == nonce(201), "{run:?} {:?}", rig.refused);
    rig.now += 5;
    let joined = rig.follower.turn(rig.now, |device, turn| device.play_here_with_bounded_wait(nonce(198), turn));
    let joined = rig.note(joined);
    assert!(joined.is_empty(), "the second This computer was not joined to the take: {joined:?}");
    rig.now += 5;
    let third = rig.press(&shown, Press::Next, 202);
    assert!(third.iter().all(|send| !is_command(send)), "{third:?}");
    let device = &rig.follower.device;
    let peer = device.peer(device.selected_peer().unwrap()).unwrap();
    let chained = peer.pressed.iter().find(|press| press.nonce == nonce(202))
        .is_some_and(|press| matches!(press.chain, Some(PressChain::After(earlier)) if earlier == nonce(201)));
    let continued = run_of(&rig).is_some_and(|run| run.members.contains(&nonce(201)) && run.members.contains(&nonce(202)));
    assert!(!chained && !continued, "the last Next continued the run from before the second take: {:?} {:?}",
        run_of(&rig), peer.pressed.iter().map(|press| (press.nonce, press.chain)).collect::<Vec<_>>());
    // A take replaced while it waits ends it too.
    let mut rig = Rig::new(Mode::OneHost, pc(), Route::HostView);
    let shown = rig.shown();
    let first = rig.press(&shown, Press::Next, 200);
    let flight = rig.until_command(first);
    let waiting = rig.follower.turn(rig.now, |device, turn| device.play_here_with_bounded_wait(nonce(197), turn));
    assert!(rig.note(waiting).is_empty() && rig.follower.device.take_waiting(), "the take did not wait behind the Next");
    let second = rig.press(&shown, Press::Next, 201);
    assert!(rig.note(second).is_empty());
    let replaced = rig.follower.turn(rig.now, |device, turn| device.play_here_with_bounded_wait(nonce(198), turn));
    let _ = rig.note(replaced);
    assert!(rig.follower.device.take_waiting(), "the replacing take does not wait");
    assert!(run_of(&rig).is_none_or(|run| !run.open), "a replacing take left the run open: {:?}", run_of(&rig));
    drop(flight);
}

#[test]
fn c52_f16_a_refused_command_ends_the_run_and_the_take_f16_keeps_stays() {
    // C52's "a refused press ends the run" with F16's kept take: a Next out, "This computer"
    // waiting behind it, the Next refused (another device moved the host on): the take is not
    // refused with it, and the run is over.
    let mut rig = Rig::new(Mode::OneHost, pc(), Route::HostView);
    let shown = rig.shown();
    let first = rig.press(&shown, Press::Next, 200);
    let flight = rig.until_command(first);
    let take = rig.follower.turn(rig.now, |device, turn| device.play_here_with_bounded_wait(nonce(198), turn));
    assert!(rig.note(take).is_empty() && rig.follower.device.take_waiting(), "the take did not wait behind the Next");
    rig.another_device_skips(false);
    let mut next = Vec::new();
    for frame in flight {
        next.extend(rig.deliver(frame));
    }
    assert!(rig.remote_refused.contains(&nonce(200)) || rig.refused.iter().any(|(key, _)| *key == nonce(200)),
        "the Next was not refused: {:?} {:?} {:?}", rig.refused, rig.remote_refused, rig.host.player.applies);
    assert!(!rig.remote_refused.contains(&nonce(198)) && rig.refused.iter().all(|(key, _)| *key != nonce(198)),
        "the take went with the refused Next: {:?} {:?}", rig.refused, rig.remote_refused);
    let device = &rig.follower.device;
    let target = device.selected_peer().unwrap();
    assert!(device.take_waiting() || device.bounded_take_under_way(target), "the take is gone: {next:?}");
    assert!(run_of(&rig).is_none_or(|run| !run.open), "the refused Next left the run open: {:?}", run_of(&rig));
}
