//! The one look more as the followed song ends (`end_look.rs`). The song is 230 seconds long.

use super::*;

/// The PC plays and the phone follows it. Every look is answered in the moment it is asked.
struct Pair {
    host: Node,
    follower: Node,
    peer: LivePeer,
    asked: u8,
}

/// Where the song is, with another to come and repeat off.
fn at(position: f64) -> Full {
    Full::fitted(position, Some(song("hill")), [song("bay")].into_iter(), 1, "Evening", false, 0, 0.75)
}

impl Pair {
    fn new(full: Full) -> Self {
        let (mut host, mut follower, peer, _) = follower_with_host();
        for node in [&mut host, &mut follower] {
            node.device.enable_applied_sound();
        }
        host.player.full = Some(full);
        let mut pair = Self { host, follower, peer, asked: 0 };
        pair.look(NOW);
        pair
    }

    fn ask(&mut self, now_ms: u64) -> LiveEffect {
        self.asked = self.asked.wrapping_add(1);
        let (peer, nonce) = (self.peer, nonce(self.asked));
        self.follower.turn(now_ms, |device, turn| device.ask(peer, LiveAsk::Look(Want::Full), nonce, turn)).unwrap()
    }

    fn look(&mut self, now_ms: u64) {
        let look = self.ask(now_ms);
        let reply = self.host.receive_at(&phone(), look, now_ms).remove(0);
        self.follower.receive_at(&pc(), reply, now_ms);
    }

    fn due(&self, now_ms: u64) -> bool {
        self.follower.device.looks_due(now_ms).contains(&(self.peer, Want::Full))
    }

    /// No look is due before the routine one, five seconds after the last at `last`.
    fn only_routine(&self, last: u64, why: &str) {
        for ms in (0..LOOK_EVERY_MS).step_by(250) {
            assert!(!self.due(last + ms), "{why}: a look {ms} ms after the last");
        }
        assert!(self.due(last + LOOK_EVERY_MS), "{why}: the routine look");
    }
}

#[test]
fn a_followed_song_that_ends_is_looked_at_once_more_a_second_later() {
    let mut pair = Pair::new(at(227.5));
    // Two and a half seconds are left, and lengths are told in whole seconds.
    assert!(!pair.due(NOW + 3_499));
    assert!(pair.due(NOW + 3_500));
    // The next song plays, and nobody had told of it.
    pair.host.player.queue_revision += 1;
    pair.host.player.current_id = "bay";
    pair.host.player.full = Some(Full { now: Some(song("bay")), ..at(1.0) });
    pair.look(NOW + 3_500);
    let shown = pair.follower.device.view(NOW + 3_500, &|_, _| true).unwrap();
    assert_eq!(shown.player.full.now.unwrap().id, "bay");
    pair.only_routine(NOW + 3_500, "the next song");
}

/// Its place says nothing new, so only one look goes out for each time it is over.
#[test]
fn a_song_that_stands_at_its_end_has_one_look_and_no_more() {
    let mut pair = Pair::new(at(227.5));
    pair.host.player.full = Some(at(230.0));
    let mut last = NOW + 3_500;
    assert!(pair.due(last));
    // Longer than its length says, or the next song is slow to begin.
    for _ in 0..4 {
        pair.look(last);
        pair.only_routine(last, "at its end");
        last += LOOK_EVERY_MS;
    }
}

#[test]
fn a_song_on_repeat_has_one_look_in_each_round() {
    // Three seconds in, so that no routine look falls just as a round ends.
    const BEGUN: u64 = 3_000;
    let mut pair = Pair::new(Full { repeat: 2, ..at(3.0) });
    let (mut looks, mut late) = (0u64, 0u64);
    const ROUNDS: u64 = 3;
    for ms in (250..=ROUNDS * 230_000 + 2_000).step_by(250) {
        let (round, place) = ((ms + BEGUN) / 230_000, ((ms + BEGUN) % 230_000) as f64 / 1_000.0);
        pair.host.player.full = Some(Full { repeat: 2, ..at(place) });
        let now = NOW + ms;
        if pair.due(now) {
            pair.look(now);
            looks += 1;
        }
        // The bar here stands at the end until the new round is known.
        let shown = pair.follower.device.view(now, &|_, _| true).unwrap().player.position(now);
        if round > 0 && shown > place + 1.0 {
            late = late.max((place * 1_000.0) as u64);
        }
    }
    assert!(late < 1_000, "the end stood for {late} ms");
    assert!(looks <= (ROUNDS * 230_000 + 2_000) / LOOK_EVERY_MS + ROUNDS, "{looks} looks");
}

#[test]
fn nothing_more_is_asked_where_no_next_song_can_be_learnt_of() {
    let song = |id: &str, duration| Entry { duration, ..song(id) };
    let alone = |repeat| Full::fitted(227.5, Some(self::song("hill")), std::iter::empty(), 0, "Evening", false, repeat, 0.75);
    Pair::new(alone(0)).only_routine(NOW, "the last song, repeat off");
    Pair::new(Full { now: Some(song("hill", 0)), ..at(227.5) }).only_routine(NOW, "a length nobody knows");
    Pair::new(Full { now: None, ..at(227.5) }).only_routine(NOW, "no song");
    for repeat in [1, 2] {
        assert!(Pair::new(alone(repeat)).due(NOW + 3_500), "one song, repeat {repeat}");
    }
    assert!(Pair::new(Full { queue: Vec::new(), more: 3, ..at(227.5) }).due(NOW + 3_500), "songs too many to be named");

    let mut paused = Pair::new(at(227.5));
    paused.host.player.facts.playing = false;
    paused.host.player.facts.sounding_queue = None;
    paused.look(NOW + 1);
    paused.only_routine(NOW + 1, "paused");
}

/// The place is that of the sound, where the other device says it.
#[test]
fn the_end_is_reckoned_from_the_sound_where_that_is_told() {
    let heard = |status, position_ms| {
        let mut pair = Pair::new(at(227.5));
        pair.host.player.sample = Some(SoundSample { status, position_ms });
        pair.look(NOW + 1_000);
        pair
    };
    let sounds = heard(SoundStatus::Playing, Some(228_500));
    assert!(!sounds.due(NOW + 3_499) && sounds.due(NOW + 3_500), "a second and a half of sound left");
    let unknown = heard(SoundStatus::Playing, None);
    assert!(!unknown.due(NOW + 4_499) && unknown.due(NOW + 4_500), "no place of the sound: that of the player");
    // It isn't moving, so when it ends can't be told.
    for status in [SoundStatus::Starting, SoundStatus::Buffering, SoundStatus::Stalled, SoundStatus::Paused] {
        heard(status, Some(228_500)).only_routine(NOW + 1_000, &format!("{status:?}"));
    }
}

#[test]
fn a_look_still_out_is_waited_for() {
    let mut pair = Pair::new(at(227.5));
    let _ = pair.ask(NOW + 2_000);
    for ms in (2_000..2_000 + WAIT_MS).step_by(250) {
        assert!(!pair.due(NOW + ms), "{ms} ms");
    }
}

/// A device that is not followed has its look every half minute, whatever it plays.
#[test]
fn a_device_not_followed_is_not_looked_at_more() {
    let (mut host, mut other) = (host_node(), Node::new(&phone(), vec![pc()], Mode::OneHost));
    host.host_here();
    host.player.full = Some(at(227.5));
    let peer = LivePeer { line: LINE, place: pc().place, device: pc().device };
    let look = other.turn(NOW, |device, turn| device.ask(peer, LiveAsk::Look(Want::Full), nonce(1), turn)).unwrap();
    let reply = host.receive(&phone(), look).remove(0);
    other.receive(&pc(), reply);
    assert_eq!(other.device.selected_peer(), None);
    for ms in (0..LOOK_IDLE_MS).step_by(250) {
        assert!(other.device.looks_due(NOW + ms).is_empty(), "{ms} ms");
    }
}

/// Told of the song, this device looks for that; the end it had reckoned is nothing any more.
#[test]
fn news_of_the_next_song_takes_the_place_of_the_look() {
    let mut pair = Pair::new(at(227.5));
    pair.host.player.queue_revision += 1;
    pair.host.player.current_id = "bay";
    pair.host.player.full = Some(Full { now: Some(song("bay")), ..at(0.2) });
    let follower = LivePeer { line: LINE, place: phone().place, device: phone().device };
    let news = pair.host.turn(NOW + 2_700, |device, turn| device.publish(follower, nonce(200), Want::Brief, turn)).unwrap();
    pair.follower.receive_at(&pc(), news, NOW + 2_700);
    assert!(pair.due(NOW + 2_700));
    pair.look(NOW + 2_700);
    pair.only_routine(NOW + 2_700, "after the news");
}
