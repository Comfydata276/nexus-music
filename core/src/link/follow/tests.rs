//! The rules of "Following my PC", the ten hostile orders (both ways round where that means
//! something), and the findings of the two B1r reads that still apply to showing a remote.

use super::*;
use crate::nexus::{client::LineId, line::PlaceId};

const NOW: u64 = 1_000_000;
/// How long a made-up turn's word is good for.
const GOOD_MS: u64 = 45_000;
const LIFE: u64 = 40;
const BOTH: Controls = Controls { play: true, pause: true, next: true };

fn peer(pc: u64, line: u64) -> LivePeer {
    LivePeer {
        line: LineId { account_generation: 7, line_generation: line },
        place: PlaceId::from_bytes([pc as u8; 16]),
        device: DeviceId::new(pc).unwrap(),
    }
}

fn song(number: u64, playing: bool) -> Host {
    Host {
        pc: DeviceId::new(1).unwrap(),
        name: "Study PC".into(),
        aim: Some(peer(1, 12)),
        occurrence: Occurrence { queue_number: 3, entry: format!("song-{number}") },
        song: format!("Song {number}"),
        artist: "The Made Up".into(),
        duration_ms: 200_000,
        playing,
        position_ms: 10_000,
        at_ms: NOW,
        controls: BOTH,
    }
}

const CLEAR: Blocks = Blocks { signed_out: false, offline: false, link_off: false, local: false, recents: false, car: Car::Away };

/// The machine with the facts' writers beside it: the fence, the turn's number and the taps
/// count up here as they would there.
struct Rig {
    follow: Follow,
    now: u64,
    fence: Fence,
    seq: u64,
    tap: u64,
}

impl Rig {
    /// Signed in, nothing in the way, the app not on screen and no word from any PC.
    fn new() -> Self {
        let mut rig = Self { follow: Follow::new(LIFE), now: NOW, fence: Fence { account: 7, door: 1, cut: 1 }, seq: 0, tap: 0 };
        assert!(rig.may(CLEAR).is_empty());
        rig
    }

    /// Shown, up and written, with the app still on screen.
    fn following(host: Host) -> Self {
        let mut rig = Self::new();
        assert!(rig.turn(host).is_empty());
        assert!(matches!(rig.on(Event::Screen(true))[..], [Effect::Start(_)]));
        rig.up();
        rig.written();
        rig
    }

    /// The same, and the phone then locked.
    fn locked(host: Host) -> Self {
        let mut rig = Self::following(host);
        assert!(rig.on(Event::Screen(false)).is_empty());
        rig
    }

    fn on(&mut self, event: Event) -> Vec<Effect> {
        self.follow.on(event, self.now)
    }

    fn may(&mut self, blocks: Blocks) -> Vec<Effect> {
        self.on(Event::May { fence: self.fence, blocks })
    }

    /// A blocker set or cleared: counted as the observer counts it.
    fn cut(&mut self, blocks: Blocks) -> Vec<Effect> {
        self.fence.cut += 1;
        self.may(blocks)
    }

    fn made(&mut self, host: Option<Host>) -> Turn {
        self.seq += 1;
        Turn { fence: self.fence, seq: self.seq, until_ms: self.now + GOOD_MS, host }
    }

    fn turn(&mut self, host: Host) -> Vec<Effect> {
        let turn = self.made(Some(host));
        self.on(Event::Turn(turn))
    }

    fn no_host(&mut self) -> Vec<Effect> {
        let turn = self.made(None);
        self.on(Event::Turn(turn))
    }

    fn shown(&self) -> Render {
        match self.follow.showing() {
            Showing::Playing(render) | Showing::Paused(render) => render,
            Showing::Off => panic!("nothing is shown"),
        }
    }

    fn life(&self) -> u64 {
        self.follow.on.as_ref().map(|on| on.now.life).or(self.follow.leaving).expect("a life")
    }

    fn up(&mut self) -> Vec<Effect> {
        let life = self.life();
        self.on(Event::Up { life })
    }

    fn written(&mut self) -> Vec<Effect> {
        let Render { life, revision, .. } = self.shown();
        self.on(Event::Written { life, revision, ok: true })
    }

    fn gone(&mut self) -> Vec<Effect> {
        let life = self.life();
        self.on(Event::Gone { life })
    }

    /// The button as it stands on the display now.
    fn button(&mut self, control: Control) -> Press {
        let shown = self.shown();
        self.tap += 1;
        Press { tap: self.tap, life: shown.life, revision: shown.revision, occurrence: shown.host.occurrence, aim: shown.host.aim.unwrap(), control }
    }

    fn press(&mut self, control: Control) -> Vec<Effect> {
        let press = self.button(control);
        self.on(Event::Press(press))
    }

    fn off(&self) -> bool {
        self.follow.showing() == Showing::Off
    }

    /// Brought on screen again, after everything of the last life is seen gone.
    fn opened_again(&mut self) -> Vec<Effect> {
        self.on(Event::Screen(false));
        self.on(Event::Screen(true))
    }
}

fn stopped(effects: &[Effect]) -> Option<Over> {
    effects.iter().find_map(|effect| match effect {
        Effect::Stop { why, .. } => Some(*why),
        _ => None,
    })
}

fn sent(effects: &[Effect]) -> Vec<Control> {
    effects.iter().filter_map(|effect| match effect {
        Effect::Send { control, .. } => Some(*control),
        _ => None,
    }).collect()
}

fn starts(effects: &[Effect]) -> bool {
    effects.iter().any(|effect| matches!(effect, Effect::Start(_)))
}

// The rules.

#[test]
fn opening_the_app_beside_a_playing_pc_starts_the_row_then_the_card() {
    let mut rig = Rig::new();
    rig.turn(song(1, true));
    let effects = rig.on(Event::Screen(true));
    let [Effect::Start(first)] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((first.life, first.host.name.as_str()), (LIFE, "Study PC"));
    assert!(rig.off(), "nothing is claimed before the service is up");
    let effects = rig.up();
    let [Effect::Hold(true), Effect::Row(row), Effect::Card(card)] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(row, card);
    assert!(matches!(rig.follow.showing(), Showing::Playing(_)));
    assert_eq!(card.host.controls, Controls { play: false, pause: true, next: true });
    assert_eq!((card.host.song.as_str(), card.host.artist.as_str()), ("Song 1", "The Made Up"));
    assert_eq!((card.host.position_ms, card.host.at_ms, card.host.duration_ms), (10_000, NOW, 200_000));
}

#[test]
fn a_paused_pc_gets_the_row_with_play_and_next_and_no_card() {
    let mut rig = Rig::new();
    rig.turn(song(1, false));
    rig.on(Event::Screen(true));
    let effects = rig.up();
    let [Effect::Hold(true), Effect::Row(row)] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(row.host.controls, Controls { play: true, pause: false, next: true });
    assert!(matches!(rig.follow.showing(), Showing::Paused(_)));
}

#[test]
fn it_lasts_in_the_dark_for_as_long_as_the_pc_is_heard() {
    let mut rig = Rig::locked(song(1, false));
    let life = rig.shown();
    for _ in 0..60 {
        rig.now += 30_000;
        assert!(rig.turn(song(1, false)).is_empty(), "a paused PC saying the same is no news");
    }
    assert_eq!(rig.shown(), life);
    assert_eq!(sent(&rig.press(Control::Play)), [Control::Play]);
}

#[test]
fn every_song_change_is_a_new_revision_also_while_paused() {
    for playing in [true, false] {
        let mut rig = Rig::locked(song(1, playing));
        let before = rig.shown().revision;
        let effects = rig.turn(song(2, playing));
        assert!(matches!(&effects[0], Effect::Row(row) if row.host.song == "Song 2" && row.host.name == "Study PC"), "{effects:?}");
        assert_eq!(effects.len(), if playing { 2 } else { 1 });
        assert!(rig.shown().revision > before);
    }
}

#[test]
fn a_name_an_artist_or_a_new_queue_is_a_new_revision_too() {
    let changes: [fn(&mut Host); 6] = [
        |host| host.name = "Attic PC".into(),
        |host| host.artist = "Somebody Else".into(),
        |host| host.duration_ms += 1,
        |host| host.occurrence.queue_number += 1,
        |host| host.controls.next = false,
        |host| host.aim = Some(peer(1, 13)),
    ];
    for change in changes {
        let mut rig = Rig::locked(song(1, false));
        let before = rig.shown().revision;
        let mut host = song(1, false);
        change(&mut host);
        assert!(matches!(rig.turn(host)[..], [Effect::Row(_)]));
        assert!(rig.shown().revision > before);
    }
}

#[test]
fn only_a_seek_moves_a_playing_card() {
    let mut rig = Rig::locked(song(1, true));
    rig.now += 20_000;
    let at = |position_ms, at_ms, playing| Host { position_ms, at_ms, ..song(1, playing) };
    assert!(rig.turn(at(30_000 + SEEK_MS, rig.now, true)).is_empty(), "the card's own clock is near enough");
    let effects = rig.turn(at(90_000, rig.now, true));
    assert!(matches!(&effects[..], [Effect::Row(_), Effect::Card(card)] if card.host.position_ms == 90_000));
    let effects = rig.turn(at(5_000, rig.now, true));
    assert!(matches!(&effects[..], [Effect::Row(_), Effect::Card(card)] if card.host.position_ms == 5_000));
    let mut rig = Rig::locked(song(1, false));
    assert!(rig.turn(at(90_000, rig.now, false)).is_empty(), "a paused row shows no place");
    let effects = rig.turn(at(91_000, rig.now, true));
    assert!(matches!(&effects[..], [Effect::Row(_), Effect::Card(card)] if card.host.position_ms == 91_000));
}

#[test]
fn another_pc_withdraws_it_until_the_app_is_opened_again() {
    let mut rig = Rig::locked(song(1, true));
    let other = Host { pc: DeviceId::new(2).unwrap(), name: "Attic PC".into(), aim: Some(peer(2, 12)), ..song(1, true) };
    let effects = rig.turn(other.clone());
    assert_eq!(effects, [Effect::Hold(false), Effect::Stop { life: LIFE, why: Over::AnotherPc }]);
    assert!(rig.gone().is_empty());
    assert!(rig.turn(song(2, true)).is_empty(), "nor does the first PC bring it back in the dark");
    assert!(rig.turn(other).is_empty());
    let effects = rig.opened_again();
    assert!(matches!(&effects[..], [Effect::Start(render)] if render.host.name == "Attic PC" && render.life == LIFE + 1));
}

#[test]
fn each_blocker_ends_it_and_keeps_it_from_starting() {
    let cases = [
        (Blocks { signed_out: true, ..CLEAR }, Over::SignedOut),
        (Blocks { offline: true, ..CLEAR }, Over::Offline),
        (Blocks { link_off: true, ..CLEAR }, Over::LinkOff),
        (Blocks { local: true, ..CLEAR }, Over::PlaysHere),
        (Blocks { recents: true, ..CLEAR }, Over::Swiped),
        (Blocks { car: Car::Here, ..CLEAR }, Over::Car),
        (Blocks { car: Car::Unknown, ..CLEAR }, Over::Car),
    ];
    for (blocks, why) in cases {
        let mut rig = Rig::locked(song(1, true));
        assert_eq!(rig.cut(blocks), [Effect::Hold(false), Effect::Stop { life: LIFE, why }]);
        assert!(rig.off());
        let mut rig = Rig::new();
        rig.cut(blocks);
        rig.turn(song(1, true));
        assert!(rig.on(Event::Screen(true)).is_empty(), "{why:?}");
    }
}

#[test]
fn until_it_is_told_otherwise_everything_is_in_the_way() {
    let mut follow = Follow::new(LIFE);
    let turn = Turn { fence: Fence::default(), seq: 1, until_ms: NOW + GOOD_MS, host: Some(song(1, true)) };
    assert!(follow.on(Event::Turn(turn), NOW).is_empty());
    assert!(follow.on(Event::Screen(true), NOW).is_empty(), "the car has not been read yet");
}

#[test]
fn it_never_begins_in_the_dark() {
    let mut rig = Rig::new();
    assert!(rig.turn(song(1, true)).is_empty());
    rig.on(Event::Screen(true));
    rig.up();
    rig.on(Event::Screen(false));
    rig.no_host();
    rig.gone();
    assert!(rig.turn(song(1, true)).is_empty());
    assert!(rig.cut(CLEAR).is_empty());
    assert!(rig.turn(song(2, true)).is_empty());
    rig.now += 1_000;
    assert!(rig.on(Event::Tick).is_empty());
    assert!(starts(&rig.on(Event::Screen(true))));
}

#[test]
fn after_an_end_on_screen_it_waits_for_the_next_visit() {
    let mut rig = Rig::following(song(1, true));
    rig.cut(Blocks { local: true, ..CLEAR });
    rig.gone();
    rig.cut(CLEAR);
    assert!(rig.turn(song(1, true)).is_empty());
    assert!(rig.on(Event::Screen(true)).is_empty(), "still the same visit");
    assert!(starts(&rig.opened_again()));
}

#[test]
fn a_pc_found_or_freed_during_a_visit_still_starts_it() {
    let mut rig = Rig::new();
    rig.cut(Blocks { car: Car::Unknown, ..CLEAR });
    assert!(rig.on(Event::Screen(true)).is_empty());
    assert!(rig.cut(CLEAR).is_empty());
    let away = Host { aim: None, ..song(1, true) };
    assert!(rig.turn(away).is_empty(), "a PC that cannot be reached is not one to follow");
    assert!(starts(&rig.turn(song(1, true))));
}

#[test]
fn each_press_goes_once_and_two_presses_go_twice() {
    let mut rig = Rig::locked(song(1, true));
    let press = rig.button(Control::Next);
    let effects = rig.on(Event::Press(press.clone()));
    assert_eq!(effects, [Effect::Send { control: Control::Next, aim: peer(1, 12), occurrence: song(1, true).occurrence }]);
    assert!(rig.on(Event::Press(press)).is_empty(), "the same one delivered twice");
    assert_eq!(sent(&rig.press(Control::Next)), [Control::Next]);
    assert_eq!(sent(&rig.press(Control::Pause)), [Control::Pause]);
}

#[test]
fn a_press_must_match_in_every_part() {
    let wrong: [fn(&mut Press); 6] = [
        |press| press.life += 1,
        |press| press.revision -= 1,
        |press| press.occurrence.entry = "song-9".into(),
        |press| press.occurrence.queue_number += 1,
        |press| press.aim = peer(1, 13),
        |press| press.control = Control::Play,
    ];
    for spoil in wrong {
        let mut rig = Rig::locked(song(1, true));
        let mut press = rig.button(Control::Pause);
        spoil(&mut press);
        assert!(rig.on(Event::Press(press)).is_empty());
        assert!(!rig.off(), "dropped without a word");
    }
    let mut rig = Rig::locked(Host { controls: Controls { next: false, ..BOTH }, ..song(1, true) });
    assert!(rig.press(Control::Next).is_empty(), "the PC does not permit it");
}

// The ten hostile orders.

#[test]
fn order_1_start_then_lock() {
    let mut rig = Rig::new();
    rig.turn(song(1, true));
    rig.on(Event::Screen(true));
    rig.up();
    assert!(rig.on(Event::Screen(false)).is_empty(), "up first: it stays");
    assert!(!rig.off());
}

/// Second read 2: locked before Android delivered the start. It never qualified.
#[test]
fn order_1_lock_before_the_start_is_delivered() {
    let mut rig = Rig::new();
    rig.turn(song(1, true));
    rig.on(Event::Screen(true));
    assert_eq!(rig.on(Event::Screen(false)), [Effect::Stop { life: LIFE, why: Over::NeverUp }]);
    assert!(rig.up().is_empty(), "the late start puts no face up, and holds no link");
    assert!(rig.off());
    assert!(rig.on(Event::Screen(true)).is_empty(), "nothing over a life not seen gone");
    assert!(starts(&rig.gone()), "this is already a new visit");
}

#[test]
fn order_2_a_cut_before_or_after_entry() {
    let blocked = Blocks { offline: true, ..CLEAR };
    let mut rig = Rig::new();
    rig.turn(song(1, true));
    rig.cut(blocked);
    assert!(rig.on(Event::Screen(true)).is_empty());
    let mut rig = Rig::new();
    rig.turn(song(1, true));
    rig.on(Event::Screen(true));
    assert_eq!(rig.cut(blocked), [Effect::Stop { life: LIFE, why: Over::Offline }]);
    assert!(rig.up().is_empty());
}

#[test]
fn order_2_a_cut_that_came_and_went_unseen_still_ends_it() {
    let mut rig = Rig::locked(song(1, true));
    rig.fence.cut += 2;
    assert_eq!(stopped(&rig.may(CLEAR)), Some(Over::Cut));
    let mut rig = Rig::locked(song(1, true));
    rig.fence.cut += 2;
    assert_eq!(stopped(&rig.turn(song(1, true))), Some(Over::Cut), "the turn may be first with it");
}

#[test]
fn order_2_another_account_or_sign_in_is_a_cut() {
    for change in [|fence: &mut Fence| fence.account += 1, |fence: &mut Fence| fence.door += 1] {
        let mut rig = Rig::locked(song(1, true));
        change(&mut rig.fence);
        rig.fence.cut = 0;
        assert_eq!(stopped(&rig.may(CLEAR)), Some(Over::Cut));
    }
}

#[test]
fn order_2_a_turn_from_before_the_cut_counts_for_nothing() {
    let mut rig = Rig::new();
    let old = rig.made(Some(song(1, true)));
    rig.cut(Blocks { offline: true, ..CLEAR });
    rig.cut(CLEAR);
    rig.on(Event::Screen(true));
    assert!(rig.on(Event::Turn(old)).is_empty(), "made before it, arriving after");
    assert!(starts(&rig.turn(song(1, true))));
    let old = Fence { cut: 0, ..rig.fence };
    let blocks = Blocks { offline: true, ..CLEAR };
    assert!(rig.on(Event::May { fence: old, blocks }).is_empty(), "nor does an old blocker end it");
}

#[test]
fn order_2_a_kept_word_from_before_the_cut_starts_nothing() {
    let mut rig = Rig::new();
    rig.turn(song(1, true));
    rig.cut(Blocks { offline: true, ..CLEAR });
    rig.cut(CLEAR);
    assert!(rig.on(Event::Screen(true)).is_empty(), "the PC must be heard again first");
    assert!(starts(&rig.turn(song(1, true))));
}

#[test]
fn order_2_an_end_from_before_the_cut_ends_nothing() {
    let mut rig = Rig::locked(song(1, true));
    let turn = Turn { fence: Fence { cut: 0, ..rig.fence }, ..rig.made(None) };
    assert!(rig.on(Event::Turn(turn)).is_empty(), "however late it was numbered");
    assert!(!rig.off());
}

#[test]
fn order_3_pause_and_resume() {
    let mut rig = Rig::locked(song(1, true));
    let pause = rig.button(Control::Pause);
    let effects = rig.turn(song(1, false));
    let [Effect::NoCard { life: LIFE }, Effect::Row(row)] = &effects[..] else { panic!("{effects:?}") };
    assert!(row.host.controls.play && !row.host.controls.pause);
    let play = rig.button(Control::Play);
    assert!(rig.on(Event::Press(play.clone())).is_empty(), "not a button until it is written");
    rig.written();
    assert!(rig.on(Event::Press(pause)).is_empty(), "the card's Pause, late");
    let effects = rig.turn(song(1, true));
    assert!(matches!(&effects[..], [Effect::Row(_), Effect::Card(_)]), "{effects:?}");
    rig.written();
    assert!(rig.on(Event::Press(Press { tap: 99, ..play })).is_empty(), "the row's Play, late");
    assert_eq!(sent(&rig.press(Control::Pause)), [Control::Pause]);
}

#[test]
fn order_4_a_tap_against_a_song_change() {
    let mut rig = Rig::locked(song(1, true));
    let next = rig.button(Control::Next);
    assert_eq!(sent(&rig.on(Event::Press(next.clone()))), [Control::Next], "the tap first");
    rig.turn(song(2, true));
    let late = Press { tap: 99, ..next };
    assert!(rig.on(Event::Press(late.clone())).is_empty(), "the song first, not written yet");
    rig.written();
    assert!(rig.on(Event::Press(late)).is_empty(), "and written");
    assert_eq!(sent(&rig.press(Control::Next)), [Control::Next]);
}

#[test]
fn order_4_a_tap_against_a_new_line_to_the_same_pc() {
    let mut rig = Rig::locked(song(1, true));
    let next = rig.button(Control::Next);
    rig.turn(Host { aim: Some(peer(1, 13)), ..song(1, true) });
    rig.written();
    assert!(rig.on(Event::Press(next)).is_empty());
    let effects = rig.press(Control::Next);
    assert!(matches!(effects[..], [Effect::Send { aim, .. }] if aim == peer(1, 13)));
}

#[test]
fn order_5_a_failed_write_against_a_late_press() {
    let mut rig = Rig::locked(song(1, true));
    let old = rig.button(Control::Next);
    rig.turn(song(2, true));
    let Render { life, revision, .. } = rig.shown();
    let effects = rig.on(Event::Written { life, revision, ok: false });
    assert_eq!(effects, [Effect::Hold(false), Effect::Stop { life, why: Over::WriteFailed }]);
    assert!(rig.on(Event::Press(old.clone())).is_empty());
    assert!(rig.on(Event::Press(Press { revision, ..old })).is_empty());
    rig.gone();
    assert!(rig.turn(song(2, true)).is_empty(), "no second try");
    assert!(starts(&rig.opened_again()));
}

#[test]
fn order_5_a_service_error_ends_it_whenever_it_comes() {
    let mut rig = Rig::new();
    rig.turn(song(1, true));
    rig.on(Event::Screen(true));
    let life = rig.life();
    assert_eq!(rig.on(Event::Failed { life }), [Effect::Stop { life, why: Over::ServiceFailed }]);
    rig.gone();
    assert!(rig.turn(song(1, true)).is_empty(), "refused once: not asked again this visit");
    let mut rig = Rig::locked(song(1, true));
    assert_eq!(stopped(&rig.on(Event::Failed { life: LIFE })), Some(Over::ServiceFailed));
}

/// First read 7: a PC whose word has lapsed is not brought back by itself.
#[test]
fn order_6_a_lapse_against_the_pcs_return() {
    let mut rig = Rig::locked(song(1, true));
    let due = rig.follow.next_deadline_ms().unwrap();
    assert_eq!(due, NOW + GOOD_MS);
    rig.now = due - 1;
    assert!(rig.on(Event::Tick).is_empty());
    rig.turn(song(1, true));
    rig.now = due;
    assert!(rig.on(Event::Tick).is_empty(), "back in time");
    rig.now = rig.follow.next_deadline_ms().unwrap();
    let press = rig.button(Control::Pause);
    let effects = rig.on(Event::Press(press));
    assert_eq!(effects, [Effect::Hold(false), Effect::Stop { life: LIFE, why: Over::Lapsed }], "even if a press is first to notice");
    rig.gone();
    assert!(rig.turn(song(1, true)).is_empty(), "back too late");
    assert_eq!(rig.follow.next_deadline_ms(), None);
}

#[test]
fn order_6_a_lapsed_word_starts_nothing() {
    let mut rig = Rig::new();
    rig.turn(song(1, true));
    rig.now += GOOD_MS;
    assert!(rig.on(Event::Screen(true)).is_empty());
    assert!(starts(&rig.turn(song(1, true))));
}

#[test]
fn order_6_a_short_drop_takes_the_buttons_and_gives_them_back() {
    let mut rig = Rig::locked(song(1, false));
    let play = rig.button(Control::Play);
    let effects = rig.turn(Host { aim: None, ..song(1, false) });
    assert!(matches!(&effects[..], [Effect::Row(row)] if row.host.controls == Controls::default()));
    rig.written();
    assert!(rig.on(Event::Press(play)).is_empty());
    rig.turn(Host { aim: Some(peer(1, 13)), ..song(1, false) });
    rig.written();
    assert_eq!(sent(&rig.press(Control::Play)), [Control::Play]);
}

#[test]
fn order_6_a_turn_overtaken_by_a_newer_one_is_dropped() {
    let mut rig = Rig::locked(song(1, true));
    let old = rig.made(Some(song(1, true)));
    let old_end = rig.made(None);
    rig.turn(song(2, true));
    assert!(rig.on(Event::Turn(old)).is_empty());
    assert!(rig.on(Event::Turn(old_end)).is_empty());
    assert_eq!(rig.shown().host.song, "Song 2");
}

#[test]
fn order_7_play_here_against_the_followers_leaving() {
    let local = Blocks { local: true, ..CLEAR };
    let mut rig = Rig::locked(song(1, true));
    let pause = rig.button(Control::Pause);
    assert_eq!(stopped(&rig.cut(local)), Some(Over::PlaysHere), "the choice first");
    assert!(rig.no_host().is_empty());
    assert!(rig.on(Event::Press(pause)).is_empty(), "no word to the PC about the phone's song");
    let mut rig = Rig::locked(song(1, true));
    assert_eq!(stopped(&rig.no_host()), Some(Over::NoHost), "the PC's word first");
    assert!(rig.cut(local).is_empty(), "and the choice waits for nothing here");
}

#[test]
fn order_8_the_car_against_the_card() {
    let car = Blocks { car: Car::Here, ..CLEAR };
    let mut rig = Rig::new();
    rig.turn(song(1, true));
    rig.on(Event::Screen(true));
    assert_eq!(stopped(&rig.cut(car)), Some(Over::Car));
    assert!(rig.up().is_empty(), "the car first: no card at all");
    let mut rig = Rig::locked(song(1, true));
    let next = rig.button(Control::Next);
    assert_eq!(stopped(&rig.cut(car)), Some(Over::Car), "the card first: gone in the same step");
    assert!(rig.on(Event::Press(next)).is_empty());
    rig.gone();
    assert!(rig.cut(CLEAR).is_empty(), "the car leaving brings nothing back");
    assert!(rig.turn(song(1, true)).is_empty());
    assert!(starts(&rig.opened_again()));
}

/// First read 5 and second read 5: what an old life says late is about that life only.
#[test]
fn order_9_a_late_word_from_a_service_that_died() {
    let mut rig = Rig::locked(song(1, true));
    let old = rig.button(Control::Next);
    assert_eq!(rig.gone(), [Effect::Hold(false)], "seen gone by itself: nothing left to stop");
    assert!(rig.off());
    assert!(starts(&rig.opened_again()));
    let shown = {
        rig.up();
        rig.written();
        rig.shown()
    };
    assert_eq!(shown.life, LIFE + 1);
    let late = [
        Event::Up { life: LIFE },
        Event::Written { life: LIFE, revision: shown.revision, ok: false },
        Event::Failed { life: LIFE },
        Event::Gone { life: LIFE },
        Event::Press(old.clone()),
        Event::Press(Press { tap: 99, revision: shown.revision, ..old }),
    ];
    for event in late {
        assert!(rig.on(event).is_empty());
    }
    assert_eq!(rig.shown(), shown);
}

/// First read 8, second read 6 and 8: nothing new over something not seen gone.
#[test]
fn order_10_a_successor_waits_until_the_last_one_is_seen_gone() {
    let mut rig = Rig::locked(song(1, true));
    rig.no_host();
    rig.turn(song(2, true));
    assert!(rig.opened_again().is_empty());
    assert!(rig.turn(song(3, true)).is_empty());
    assert!(rig.on(Event::Failed { life: LIFE }).is_empty(), "an error on the way out settles nothing");
    assert!(rig.on(Event::Gone { life: LIFE - 1 }).is_empty());
    let effects = rig.gone();
    assert!(matches!(&effects[..], [Effect::Start(render)] if render.life == LIFE + 1 && render.host.song == "Song 3"));
}

#[test]
fn order_10_gone_then_the_visit_is_the_same() {
    let mut rig = Rig::locked(song(1, true));
    rig.no_host();
    rig.gone();
    rig.turn(song(2, true));
    assert!(starts(&rig.on(Event::Screen(true))));
}

// The reads' findings that still apply to a display, where no order above is the test.

/// First read 4: a receipt for an older display does not make the newer one's buttons good.
#[test]
fn read_1_4_an_old_receipt_does_not_vouch_for_a_new_display() {
    let mut rig = Rig::locked(song(1, false));
    let first = rig.shown();
    rig.turn(song(2, false));
    rig.on(Event::Written { life: first.life, revision: first.revision, ok: true });
    assert!(rig.press(Control::Play).is_empty());
    rig.written();
    assert_eq!(sent(&rig.press(Control::Play)), [Control::Play]);
}

/// First read 6: whatever changed while the service came up, the newest is what goes up.
#[test]
fn read_1_6_the_newest_goes_up_after_the_switch() {
    let mut rig = Rig::new();
    rig.turn(song(1, true));
    rig.on(Event::Screen(true));
    assert!(rig.turn(song(2, true)).is_empty());
    assert!(rig.turn(song(3, false)).is_empty(), "nothing is written before the service is up");
    let effects = rig.up();
    let [Effect::Hold(true), Effect::Row(row)] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((row.host.song.as_str(), row.host.controls.play), ("Song 3", true));
}

/// Second read 4: a stale press is dropped after a failed write as well, and a press for a
/// life that never was.
#[test]
fn read_2_4_a_press_from_before_a_restart_names_no_life_here() {
    let mut rig = Rig::locked(song(1, true));
    let press = Press { life: LIFE - 1, ..rig.button(Control::Next) };
    assert!(rig.on(Event::Press(press)).is_empty());
    let mut fresh = Rig::new();
    let press = rig.button(Control::Next);
    assert!(fresh.on(Event::Press(press)).is_empty());
}

// Every order of a small set of facts, against what must hold whatever the order.

#[derive(Clone, Copy, Debug)]
enum Step {
    Open,
    Lock,
    Song(u64, bool),
    OtherPc,
    NoHost,
    Car,
    Clear,
    Up,
    Written(bool),
    Gone,
    OldWord,
    Press,
    OldPress,
    Lapse,
}

const STEPS: [Step; 16] = [
    Step::Open, Step::Lock, Step::Song(1, true), Step::Song(2, true), Step::Song(2, false), Step::OtherPc,
    Step::NoHost, Step::Car, Step::Clear, Step::Up, Step::Written(true), Step::Written(false), Step::Gone,
    Step::OldWord, Step::Press, Step::OldPress,
];

/// What a watcher of the effects alone knows.
#[derive(Default)]
struct Watch {
    open: bool,
    blocked: bool,
    live: Option<u64>,
    not_gone: Option<u64>,
    last_life: u64,
    revision: u64,
    held: bool,
    card: bool,
    /// The last display written, and one from before it.
    written: Option<Render>,
    pending: Option<Render>,
    old: Option<Press>,
}

fn walk(order: &[Step]) {
    let mut rig = Rig::new();
    let mut seen = Watch::default();
    for step in order {
        let mut pressed = None;
        let effects = match *step {
            Step::Open => { seen.open = true; rig.on(Event::Screen(true)) }
            Step::Lock => { seen.open = false; rig.on(Event::Screen(false)) }
            Step::Song(number, playing) => rig.turn(song(number, playing)),
            Step::OtherPc => rig.turn(Host { pc: DeviceId::new(2).unwrap(), aim: Some(peer(2, 12)), ..song(1, true) }),
            Step::NoHost => rig.no_host(),
            Step::Car => { seen.blocked = true; rig.cut(Blocks { car: Car::Here, ..CLEAR }) }
            Step::Clear => { seen.blocked = false; rig.cut(CLEAR) }
            Step::Lapse => { rig.now += GOOD_MS; rig.on(Event::Tick) }
            Step::Up => { let Some(life) = seen.live else { continue }; rig.on(Event::Up { life }) }
            Step::Written(ok) => {
                let Some(asked) = seen.pending.take() else { continue };
                seen.written = ok.then(|| asked.clone());
                rig.on(Event::Written { life: asked.life, revision: asked.revision, ok })
            }
            Step::Gone => {
                let Some(life) = seen.not_gone.take() else { continue };
                if seen.live.take().is_some() { (seen.card, seen.written, seen.pending) = (false, None, None); }
                rig.on(Event::Gone { life })
            }
            Step::OldWord => {
                let life = seen.last_life.wrapping_sub(1);
                let mut all = rig.on(Event::Failed { life });
                all.extend(rig.on(Event::Written { life, revision: seen.revision, ok: false }));
                all.extend(rig.on(Event::Gone { life }));
                all
            }
            Step::Press => {
                let Some(shown) = seen.written.clone() else { continue };
                let Some(aim) = shown.host.aim else { continue };
                rig.tap += 1;
                let press = Press { tap: rig.tap, life: shown.life, revision: shown.revision, occurrence: shown.host.occurrence, aim, control: Control::Next };
                seen.old = Some(press.clone());
                pressed = Some(press.clone());
                rig.on(Event::Press(press))
            }
            Step::OldPress => { let Some(press) = seen.old.clone() else { continue }; rig.on(Event::Press(press)) }
        };
        assert_eq!(sent(&effects).len(), usize::from(pressed.is_some()), "a good press goes, and only that: {order:?}");
        for effect in &effects {
            let fail = || format!("{effect:?} in {order:?}");
            match effect {
                Effect::Start(render) => {
                    assert!(seen.open && !seen.blocked && seen.not_gone.is_none(), "{}", fail());
                    assert!(render.life > seen.last_life && render.revision > seen.revision, "{}", fail());
                    (seen.live, seen.not_gone, seen.last_life, seen.revision) = (Some(render.life), Some(render.life), render.life, render.revision);
                }
                Effect::Hold(on) => { assert_ne!(seen.held, *on, "{}", fail()); seen.held = *on; }
                Effect::Row(render) => {
                    assert!(seen.live == Some(render.life) && seen.held && !seen.blocked, "{}", fail());
                    assert!(render.revision >= seen.revision && (render.host.playing || !seen.card), "{}", fail());
                    seen.revision = render.revision;
                    (seen.pending, seen.written) = (Some(render.clone()), None);
                }
                Effect::Card(render) => {
                    assert!(seen.pending.as_ref() == Some(render) && render.host.playing, "{}", fail());
                    seen.card = true;
                }
                Effect::NoCard { life } => { assert!(seen.card && seen.live == Some(*life), "{}", fail()); seen.card = false; }
                Effect::Send { .. } => {
                    let good = pressed.as_ref().is_some_and(|press| Some(press.life) == seen.live && press.revision == seen.revision);
                    assert!(good && !seen.blocked, "{}", fail());
                }
                Effect::Stop { life, .. } => {
                    assert!(seen.live == Some(*life) && !seen.held, "{}", fail());
                    (seen.live, seen.card, seen.written, seen.pending) = (None, false, None, None);
                }
            }
        }
        assert_eq!(rig.off(), !seen.held, "the link is held for exactly as long as something is shown: {order:?}");
        assert!(!(seen.live.is_some() && seen.blocked), "{order:?}");
        if let Showing::Playing(render) | Showing::Paused(render) = rig.follow.showing() {
            assert_eq!((render.revision, render.host.playing), (seen.revision, seen.card), "what is shown is what was sent: {order:?}");
        }
    }
}

/// How many steps, in every order there is: 16 to this power of walks from each beginning.
/// Six pass too (12 Dec 2026), but take minutes.
const DEPTH: u32 = 4;

/// From a song just up, from one locked and written, and from one on its way out with the PC
/// already back.
#[test]
fn no_order_of_steps_breaks_what_must_always_hold() {
    let up = [Step::Song(1, true), Step::Open, Step::Up];
    let locked = [Step::Song(1, true), Step::Open, Step::Up, Step::Written(true), Step::Lock];
    let leaving = [Step::Song(1, true), Step::Open, Step::Up, Step::Written(true), Step::Press, Step::NoHost, Step::Song(2, true)];
    for from in [&up[..], &locked[..], &leaving[..]] {
        for number in 0..STEPS.len().pow(DEPTH) {
            let mut order = from.to_vec();
            let mut left = number;
            for _ in 0..DEPTH {
                order.push(STEPS[left % STEPS.len()]);
                left /= STEPS.len();
            }
            walk(&order);
        }
    }
    for step in STEPS {
        walk(&[&locked[..], &[step, Step::Lapse, step, Step::Open, step]].concat());
    }
}
