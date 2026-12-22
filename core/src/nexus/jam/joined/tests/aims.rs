//! Where a press outside the Jam's page goes while in one, and what it means that the own
//! player sounds.

use super::super::aims::{Aim, Aims, Asked, Control, OwnMusic, Song as Pressed, dragged, kept_from_hosting, kept_out};
use super::*;

fn jam(app: &App) -> Jam {
    app.shown().jam.expect("in a Jam")
}

fn aim(control: Control<'_>, app: &App) -> Aim {
    Aims::default().aim(control, &jam(app), app.now)
}

fn steer(press: Press) -> Aim {
    Aim::Jam(press)
}

#[test]
fn the_players_controls_are_the_jams() {
    let app = App::steering();
    assert!(jam(&app).controls.sounding);
    assert_eq!(aim(Control::Toggle, &app), steer(Press::Pause));
    assert_eq!(aim(Control::Play(false), &app), steer(Press::Pause));
    assert_eq!(aim(Control::Next, &app), steer(Press::Skip));
    assert_eq!(aim(Control::Previous, &app), steer(Press::Back));
    assert_eq!(aim(Control::Shuffle, &app), steer(Press::Shuffle(true)));
    assert_eq!(aim(Control::Repeat, &app), steer(Press::Repeat(Repeat::All)));
    // A key that says Play while it plays asks for nothing, and must not pause it.
    assert_eq!(aim(Control::Play(true), &app), Aim::Nothing);

    let mut paused = App::steering();
    paused.view(View { state: State::Playing, now: Some(Now { sounding: false, ..song("Tune") }), shuffle: true, repeat: Repeat::All, ..shared(2) });
    assert_eq!(aim(Control::Toggle, &paused), steer(Press::Play));
    assert_eq!(aim(Control::Play(true), &paused), steer(Press::Play));
    assert_eq!(aim(Control::Play(false), &paused), Aim::Nothing);
    assert_eq!(aim(Control::Shuffle, &paused), steer(Press::Shuffle(false)));
    assert_eq!(aim(Control::Repeat, &paused), steer(Press::Repeat(Repeat::One)));
    paused.view(View { repeat: Repeat::One, ..shared(3) });
    assert_eq!(aim(Control::Repeat, &paused), steer(Press::Repeat(Repeat::Off)));
}

/// None of them is ever done to the own player instead: what the machine will not have, it says.
#[test]
fn where_the_host_chooses_a_press_is_answered_with_why() {
    let mut app = App::steering();
    app.view(View { steer: false, ..shared(2) });
    let seeks = [Control::Seek { to_ms: 5_000 }, Control::SeekBy { ms: 5_000 }, Control::SeekBy { ms: -5_000 }];
    for control in [Control::Toggle, Control::Play(true), Control::Play(false), Control::Next, Control::Previous, Control::Shuffle, Control::Repeat].into_iter().chain(seeks) {
        let Aim::Jam(press) = aim(control, &app) else { panic!("nothing is said") };
        app.press(press);
        assert_eq!(app.said(), words::NOT_ALLOWED);
    }
    app.pass(5_000);
    assert!(app.steers().is_empty());
}

#[test]
fn what_a_jam_has_not_does_nothing_and_a_whole_list_asks_to_leave() {
    let mut app = App::steering();
    for steering in [true, false] {
        app.view(View { steer: steering, ..shared(if steering { 2 } else { 3 }) });
        assert_eq!(aim(Control::NotInAJam, &app), Aim::Nothing);
        assert_eq!(aim(Control::List, &app), Aim::AskToLeave);
    }
}

#[test]
fn a_song_of_ones_own_is_looked_for_and_several_are_refused() {
    let app = App::steering();
    let (rain, tune) = (Pressed { title: "Rain", artist: "Band" }, Pressed { title: "Tune", artist: "" });
    let own = |title: &str, artist: &str, when| steer(Press::Own { title: title.into(), artist: artist.into(), when });
    assert_eq!(aim(Control::Song(rain), &app), own("Rain", "Band", When::Now));
    assert_eq!(aim(Control::Add { songs: &[rain], next: true }, &app), own("Rain", "Band", When::Next));
    assert_eq!(aim(Control::Add { songs: &[tune], next: false }, &app), own("Tune", "", When::Later));
    assert_eq!(aim(Control::Add { songs: &[rain, tune], next: false }, &app), Aim::Say(words::ONE_AT_A_TIME));
    assert_eq!(aim(Control::Add { songs: &[], next: false }, &app), Aim::Nothing);
}

/// A tap on a song is that song; whatever is more than one asks, however it opens; and so does a station.
#[test]
fn only_what_was_asked_for_as_one_song_is_one() {
    let app = App::steering();
    let rain = Pressed { title: "Rain", artist: "Band" };
    let asked = |asked: Asked, station| aim(asked.control(Some(rain), station), &app);
    assert_eq!(asked(Asked::Song, false), aim(Control::Song(rain), &app));
    for (what, station) in [(Asked::List, false), (Asked::Radio, false), (Asked::Song, true), (Asked::List, true)] {
        assert_eq!(asked(what, station), Aim::AskToLeave, "{what:?}, a station: {station}");
    }
    for what in [Asked::Song, Asked::List, Asked::Radio] {
        assert_eq!(aim(what.control(None, false), &app), Aim::Nothing, "{what:?} of nothing");
    }
}

#[test]
fn the_arrow_keys_go_on_from_one_another_and_stay_in_the_song() {
    let mut app = App::steering();
    let mut aims = Aims::default();
    let song = jam(&app).song.unwrap();
    let (at, long) = (song.position.now(app.now, song.duration_ms), song.duration_ms);
    let to = |aim| if let Aim::Jam(Press::Seek { song: of, to_ms }) = aim { assert_eq!(of, song.song); to_ms } else { panic!("{aim:?}") };
    assert_eq!(to(aims.aim(Control::SeekBy { ms: 5_000 }, &jam(&app), app.now)), at + 5_000);
    // The host has not moved yet: three presses are fifteen seconds.
    assert_eq!(to(aims.aim(Control::SeekBy { ms: 5_000 }, &jam(&app), app.now + 300)), at + 10_000);
    assert_eq!(to(aims.aim(Control::SeekBy { ms: 5_000 }, &jam(&app), app.now + 600)), at + 15_000);
    // Later it is where the song is that counts.
    let later = app.now + 10_000;
    assert_eq!(to(aims.aim(Control::SeekBy { ms: -5_000 }, &jam(&app), later)), song.position.now(later, long) - 5_000);
    assert_eq!(to(aims.aim(Control::SeekBy { ms: i64::MIN }, &jam(&app), later)), 0);
    assert_eq!(to(aims.aim(Control::SeekBy { ms: i64::MAX }, &jam(&app), later)), long - 1_000);
    assert_eq!(to(aims.aim(Control::Seek { to_ms: long * 2 }, &jam(&app), later)), long - 1_000);
    // Another song: from its own place.
    app.view(View { now: Some(self::song("Rain")), ..shared(2) });
    let next = jam(&app).song.unwrap();
    let aim = aims.aim(Control::SeekBy { ms: 1_000 }, &jam(&app), later);
    assert_eq!(aim, steer(Press::Seek { song: next.song, to_ms: next.position.now(later, long) + 1_000 }));
    // No bar, no seek: a station, nothing playing, a length nobody knows.
    app.view(View { state: State::Radio, now: None, ..shared(3) });
    assert_eq!(aims.aim(Control::SeekBy { ms: 1_000 }, &jam(&app), later), Aim::Nothing);
    app.view(View { now: Some(Now { duration_ms: 0, ..self::song("Rain") }), ..shared(4) });
    assert_eq!(aims.aim(Control::SeekBy { ms: 1_000 }, &jam(&app), later), Aim::Nothing);
}

#[test]
fn the_own_music_is_paused_once_and_only_a_new_start_of_it_leaves() {
    let mut aims = Aims::default();
    assert_eq!(aims.own_music(false, true), None);
    assert_eq!(aims.own_music(true, true), Some(OwnMusic::Pause));
    // It takes a moment, or never plays: neither is a choice to leave.
    assert_eq!((aims.own_music(true, true), aims.own_music(true, true)), (None, None));
    assert_eq!((aims.own_music(true, false), aims.own_music(true, false)), (None, None));
    assert_eq!(aims.own_music(true, true), Some(OwnMusic::Leave));
    // Out of it, it plays as it always did; and the next Jam begins afresh.
    assert_eq!((aims.own_music(false, true), aims.own_music(false, false), aims.own_music(false, true)), (None, None, None));
    assert_eq!(aims.own_music(true, true), Some(OwnMusic::Pause));
    assert_eq!(aims.own_music(true, true), None);
    // Silent as the Jam begins: told to pause all the same, for a song that is still loading.
    let mut silent = Aims::default();
    assert_eq!(silent.own_music(true, false), Some(OwnMusic::Pause));
    assert_eq!(silent.own_music(true, false), None);
    assert_eq!(silent.own_music(true, true), Some(OwnMusic::Leave));
}

#[test]
fn the_small_places_show_the_jams_song_and_when_they_steer() {
    let mut app = App::steering();
    let brief = jam(&app).brief();
    assert_eq!((brief.title.as_str(), brief.artist.as_str(), brief.playing, brief.steers), ("Tune", "Band", true, true));
    assert_eq!(brief.duration_ms, jam(&app).song.unwrap().duration_ms);
    assert_eq!(format!("{brief:?}"), "Brief { playing: true, steers: true, .. }");
    app.view(View { steer: false, ..shared(2) });
    assert!(!jam(&app).brief().steers);
    app.view(View { state: State::HostAway, now: None, ..shared(3) });
    let away = jam(&app).brief();
    assert_eq!((away.title.as_str(), away.playing, away.steers), (words::HOST_AWAY, false, false));
    // The line is lost: nothing runs on.
    app.view(shared(4));
    app.closed();
    let lost = jam(&app).brief();
    assert_eq!((lost.title.as_str(), lost.playing, lost.steers), ("Tune", false, false));
}

#[test]
fn there_is_one_jam_at_a_time_and_none_offline() {
    assert_eq!(kept_out(false, false), None);
    assert_eq!(kept_out(true, false), Some(words::HOSTING));
    assert_eq!(kept_out(false, true), Some(words::OFFLINE));
    // (What can be put right from the Jam page first.)
    assert_eq!(kept_out(true, true), Some(words::HOSTING));
    for (stage, not) in [(Stage::Door, None), (Stage::Joining, Some(words::IN_ONE)), (Stage::In, Some(words::IN_ONE)), (Stage::Over, None)] {
        assert_eq!(kept_from_hosting(stage), not);
    }
}

/// Every place of a queue to every other, done as the host does it: the row is where it was let go.
#[test]
fn a_dragged_row_lands_where_it_was_let_go() {
    let row = |at: u8| Row { entry: SongId::from_bytes([at; 16]), title: String::new(), artist: String::new(), by: None, take_back: Can::Hidden, going: false };
    let queue: Vec<Row> = (0..5).map(row).collect();
    for from in 0..5usize {
        for to in 0..5usize {
            let press = dragged(&queue, from, to as i64 - from as i64);
            let Some(Press::Move { entry, after }) = press else {
                assert_eq!(from, to, "one let go where it was is no press");
                continue;
            };
            let mut now: Vec<SongId> = queue.iter().map(|row| row.entry).filter(|there| *there != entry).collect();
            let at = after.map_or(0, |after| now.iter().position(|there| *there == after).expect("not behind itself") + 1);
            now.insert(at, entry);
            assert_eq!(now[to], queue[from].entry, "{from} to {to}");
        }
    }
    // Past either end is the end.
    assert!(matches!(dragged(&queue, 3, -9), Some(Press::Move { after: None, .. })));
    assert!(matches!(dragged(&queue, 3, 9), Some(Press::Move { after: Some(last), .. }) if last == queue[4].entry));
    assert!(dragged(&queue, 5, -1).is_none() && dragged(&[], 0, 1).is_none());
}
