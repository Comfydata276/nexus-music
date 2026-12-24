use super::*;
use crate::nexus::asks::{HeldId, Refusal, RowId, Text};
use SampleDo::*;

fn song(title: &str) -> Sampled {
    Sampled::Clip(Song::named(Text::new(title).unwrap(), Text::new("Saffron Pylon").unwrap()))
}

fn held() -> Sampled {
    Sampled::Held(This { row: RowId(5.try_into().unwrap()), held: HeldId::new("7").unwrap(), found_ms: 9 })
}

fn clip() -> Sound {
    Sound::Clip(ClipAddress::new("https://audio-ssl.example.com/a/b.m4a?c=1").unwrap())
}

fn file() -> Sound {
    Sound::Held(Ticket::new(&"0f".repeat(32)).unwrap())
}

fn home() -> Setting {
    Setting::default()
}

/// Pressed and playing, with the person's own music paused for it.
fn playing(what: Sampled, sound: Sound) -> Sampler {
    let mut sampler = Sampler::default();
    let [Ask(turn, _)] = sampler.press(what, home())[..] else { panic!() };
    assert_eq!(sampler.answered(turn, Ok(sound.clone()), true), [PauseOwn, Play(turn, sound)]);
    sampler
}

#[test]
fn own_music_stops_for_it_and_goes_on_after() {
    let mut sampler = Sampler::default();
    let isobar = Song::named(Text::new("Isobar").unwrap(), Text::new("Saffron Pylon").unwrap());
    assert_eq!(sampler.press(song("Isobar"), home()), [Ask(1, Call::Clip { song: isobar })]);
    assert_eq!((sampler.mark(&song("Isobar")), sampler.mark(&song("Halfway Tram"))), (SampleMark::Asking, SampleMark::Quiet));
    assert_eq!(sampler.answered(1, Ok(clip()), true), [PauseOwn, Play(1, clip())], "paused only when there is something to hear");
    assert_eq!(sampler.mark(&song("ISOBAR")), SampleMark::Playing);
    assert_eq!(sampler.answered(1, Ok(clip()), true), [], "answered twice");
    assert_eq!(sampler.ended(1), [Stop, ResumeOwn], "its player is let go of first");
    assert_eq!((sampler.mark(&song("Isobar")), sampler.ended(1)), (SampleMark::Quiet, vec![]));
    // Nothing of their own was playing: nothing starts afterwards.
    sampler.press(song("Isobar"), home());
    assert_eq!(sampler.answered(2, Ok(clip()), false), [Play(2, clip())]);
    assert_eq!(sampler.ended(2), [Stop]);
}

#[test]
fn pressed_again_it_stops() {
    let mut sampler = playing(held(), file());
    assert_eq!(sampler.press(held(), home()), [Stop, ResumeOwn]);
    let mut sampler = playing(held(), file());
    assert_eq!(sampler.leave(&song("Isobar")), []);
    assert_eq!(sampler.leave(&held()), [Stop, ResumeOwn], "it was decided while it played");
    // Before the answer came: that is not played any more.
    let mut sampler = Sampler::default();
    sampler.press(song("Isobar"), home());
    assert_eq!(sampler.press(song("Isobar"), home()), []);
    assert_eq!(sampler.answered(1, Ok(clip()), true), []);
}

#[test]
fn one_after_another_own_music_waits_for_the_last() {
    let mut sampler = playing(song("Isobar"), clip());
    let does = sampler.press(song("Halfway Tram"), home());
    assert!(matches!(does[..], [Stop, Ask(2, _)]), "{does:?}");
    assert_eq!(sampler.ended(1), [], "of the one before");
    assert_eq!(sampler.answered(2, Ok(clip()), false), [Play(2, clip())], "it is paused already");
    assert_eq!(sampler.ended(2), [Stop, ResumeOwn]);
}

#[test]
fn what_cannot_be_heard_is_said_and_own_music_goes_on() {
    let none = Trouble::Refused { reason: Refusal::NoClip };
    let mut sampler = Sampler::default();
    sampler.press(song("Isobar"), home());
    assert_eq!(sampler.answered(1, Err(none), true), [Say("There's no preview of this song.")], "own music was never paused");
    sampler.press(song("Isobar"), home());
    assert_eq!(sampler.answered(2, Err(Trouble::Stopped), true), []);
    sampler.press(song("Isobar"), home());
    assert_eq!(sampler.answered(3, Ok(file()), true), [Say(NOT_PLAYED)], "not what was asked for");
    let mut sampler = playing(song("Isobar"), clip());
    sampler.press(song("Halfway Tram"), home());
    assert_eq!(sampler.answered(2, Err(Trouble::NoAnswer), false), [ResumeOwn, Say(NOT_PLAYED)]);
    let mut sampler = playing(song("Isobar"), clip());
    assert_eq!(sampler.broke(1), [Stop, ResumeOwn, Say(NOT_PLAYED)]);
}

#[test]
fn own_music_started_meanwhile_is_left_alone() {
    let mut sampler = playing(song("Isobar"), clip());
    assert_eq!(sampler.silence(), [Stop]);
    assert_eq!(sampler.silence(), []);
}

#[test]
fn signed_out_nothing_goes_on() {
    let mut sampler = playing(held(), file());
    assert_eq!(sampler.silence(), [Stop], "the music of whoever signed out does not start again");
    // Another was asked for while their own music waited.
    let mut sampler = playing(song("Isobar"), clip());
    sampler.press(song("Halfway Tram"), home());
    assert_eq!(sampler.silence(), []);
    assert_eq!(sampler.answered(2, Ok(clip()), true), [], "the answer comes too late");
}

#[test]
fn a_file_of_a_row_that_is_taken_off_is_not_heard_any_longer() {
    let row = |n: u64| RowId(n.try_into().unwrap());
    let mut sampler = playing(held(), file());
    assert_eq!(sampler.leave_row(row(6)), []);
    assert_eq!(sampler.leave_row(row(5)), [Stop, ResumeOwn]);
    assert_eq!(sampler.leave_row(row(5)), []);
    let mut sampler = playing(song("Isobar"), clip());
    assert_eq!(sampler.leave_row(row(5)), [], "a song is of no row");
}

#[test]
fn what_has_no_stop_button_any_more_is_stopped() {
    let mut sampler = playing(song("Isobar"), clip());
    assert_eq!(sampler.on_page(&[song("Halfway Tram"), song("ISOBAR")]), [], "it is there, among others");
    assert_eq!(sampler.on_page(&[song("Halfway Tram")]), [Stop, ResumeOwn], "another page");
    assert_eq!(sampler.on_page(&[]), [], "nothing is heard");
    // Settled elsewhere: the row holds another file by now, or none.
    let other = Sampled::Held(This { row: RowId(5.try_into().unwrap()), held: HeldId::new("8").unwrap(), found_ms: 10 });
    for left in [&[][..], &[other]] {
        let mut sampler = playing(held(), file());
        assert_eq!(sampler.on_page(&[held()]), []);
        assert_eq!(sampler.on_page(left), [Stop, ResumeOwn]);
    }
    // Left before the answer came: it does not begin on the next page.
    let mut sampler = Sampler::default();
    sampler.press(song("Isobar"), home());
    assert_eq!(sampler.on_page(&[]), []);
    assert_eq!(sampler.answered(1, Ok(clip()), true), []);
    // Own music that waited for the one before goes on.
    let mut sampler = playing(song("Isobar"), clip());
    sampler.press(song("Halfway Tram"), home());
    assert_eq!(sampler.on_page(&[song("Isobar")]), [ResumeOwn]);
}

#[test]
fn it_is_not_offered_offline_in_the_car_in_a_jam_or_while_steering() {
    assert!(home().offers());
    for (setting, does) in [
        (Setting { offline: true, ..home() }, vec![Stop, ResumeOwn]),
        (Setting { in_car: true, ..home() }, vec![Stop, ResumeOwn]),
        (Setting { steering: true, ..home() }, vec![Stop]),
        (Setting { in_jam: true, ..home() }, vec![Stop]),
    ] {
        assert!(!setting.offers());
        assert_eq!(Sampler::default().press(song("Isobar"), setting), []);
        let mut sampler = playing(song("Isobar"), clip());
        assert_eq!(sampler.moved(home()), []);
        assert_eq!(sampler.moved(setting), does, "{setting:?}");
    }
}

#[test]
fn a_clip_is_fetched_from_the_public_web_only() {
    for wrong in [
        "http://audio.example.com/a.mp3", "https://10.0.0.7/a.mp3", "https://[::1]/a.mp3", "https://2130706433/a.mp3", "https://nas/a.mp3", "https://nas.local/a.mp3", "https://nas.localdomain/a.mp3",
        "https://localhost/a.mp3", "https://me:pass@audio.example.com/a.mp3", "https://audio.example.com:8443/a.mp3", "https://audio.example.com/a b", "file:///etc/hosts", "",
    ] {
        assert_eq!(ClipAddress::new(wrong), None, "{wrong}");
    }
    assert_eq!(ClipAddress::new(&format!("https://audio.example.com/{}", "a".repeat(ADDRESS_BYTES))), None);
}

#[test]
fn a_ticket_is_in_no_log() {
    let ticket = "0f".repeat(32);
    assert!(!format!("{:?}", file()).contains("0f"));
    for wrong in ["", "0F", &ticket[1..], &ticket.to_uppercase()] {
        assert_eq!(Ticket::new(wrong), None);
    }
    assert_eq!(serde_json::to_value(file()).unwrap(), serde_json::json!({"held": ticket}));
}
