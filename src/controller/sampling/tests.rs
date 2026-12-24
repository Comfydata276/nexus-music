//! What becomes of the person's own music while something else is heard, with a player that
//! writes what it plays to a file.

use nexus_core::nexus::asks::{Answer, Call, HeldId, This, Ticket};

use super::*;
use crate::asks::scene;
use crate::config::{self, Paths};
use crate::controller::test_loop;

const SOUND: &[u8] = include_bytes!("../../../tests/fixtures/half-second.mp3");

fn file() -> Sampled {
    Sampled::Held(This { row: RowId(1.try_into().unwrap()), held: HeldId::new("job-1").unwrap(), found_ms: 1 })
}

#[test]
fn own_music_waits_and_goes_on_afterwards_unless_it_is_to_be_quiet() {
    let events = test_loop::take();
    let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new("nexus-sampling")));
    let ctl = Controller::test_window(Paths::in_dir(&dir));
    std::fs::create_dir_all(&ctl.paths.buffers).unwrap();
    ctl.replace_client(Some(crate::subsonic::Client::new("http://127.0.0.1:9", "someone", "secret")));
    let _scene = scene::server(|call| match call {
        Call::Listen { .. } => Answer::Sound { sound: Sound::Held(Ticket::new(&"5e".repeat(32)).unwrap()) },
        other => panic!("{other:?}"),
    });
    scene::sounds_at(scene::sound_server(SOUND));

    let listed = || crate::pages::beyond::HeldFile {
        this: This { row: RowId(1.try_into().unwrap()), held: HeldId::new("job-1").unwrap(), found_ms: 1 }, title: "Fog".into(), words: String::new(), free: true,
    };
    ctl.page.borrow_mut().held = vec![listed()];
    let view = ctl.ui.global::<ui::View>();
    view.set_loading(false);

    let plays = || ctl.playback.borrow().playing;
    let mark = || ctl.sample_mark(&file());
    let run = |to: SampleMark| {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while mark() != to {
            events.jobs.recv_timeout(end.saturating_duration_since(std::time::Instant::now())).expect("nothing came of it")();
        }
    };
    // The person's own music plays, and this is heard.
    let hears = || {
        // (Its own player finds no device to play to, and says so: all of that comes first.)
        ctl.engine.set_playing(false);
        ctl.engine.let_go(Duration::from_secs(10));
        while let Ok(job) = events.jobs.try_recv() { job(); }
        let song = crate::subsonic::Song { id: "one".into(), title: "Isobar".into(), duration: 240, ..Default::default() };
        ctl.replace_queue_at(vec![song], 0, 0.0, 0, "");
        {
            let mut playback = ctl.playback.borrow_mut();
            (playback.playing, playback.current_token) = (true, 99);
        }
        ctl.press_sample(file());
        assert_eq!((mark(), plays()), (SampleMark::Asking, true), "it plays on until there is something to hear");
        run(SampleMark::Playing);
        assert!(!plays());
    };

    hears();
    run(SampleMark::Quiet);
    assert!(plays(), "it was heard to its end");
    hears();
    ctl.press_sample(file());
    assert_eq!((mark(), plays()), (SampleMark::Quiet, true), "Stop");

    // Its Stop button goes: another page, or its row was settled elsewhere.
    hears();
    ctl.sampling_tick();
    assert_eq!(mark(), SampleMark::Playing, "it is on the page");
    ctl.page.borrow_mut().held.clear();
    view.set_loading(true);
    ctl.sampling_tick();
    assert_eq!(mark(), SampleMark::Playing, "the page is being read");
    view.set_loading(false);
    ctl.sampling_tick();
    assert_eq!((mark(), plays(), ctl.sampling.engine.borrow().is_none()), (SampleMark::Quiet, true, true));
    ctl.page.borrow_mut().held = vec![listed()];
    hears();
    ctl.nav.borrow_mut().history = vec![crate::controller::HistoryEntry { route: Route::Settings, scroll: 0.0 }];
    ctl.nav.borrow_mut().index = 0;
    ctl.sampling_tick();
    assert_eq!((mark(), plays()), (SampleMark::Quiet, true), "Settings has no such button");
    ctl.nav.borrow_mut().history.clear();

    // The Pause key, another of their devices, or the sleep timer.
    hears();
    ctl.set_playing_here(false);
    assert_eq!((mark(), plays()), (SampleMark::Quiet, false), "nothing is to be heard");
    hears();
    crate::link::told(&ctl, &nexus_core::link::command::Command::Moved);
    assert_eq!((mark(), plays()), (SampleMark::Quiet, false), "the music is another device's now");
    hears();
    let elsewhere = crate::subsonic::Song { id: "two".into(), title: "Slow Rain".into(), duration: 240, ..Default::default() };
    ctl.link_adopt(vec![elsewhere], 0, 0, 12.0, "", false, None);
    assert_eq!((mark(), plays()), (SampleMark::Quiet, false), "a queue handed over paused stays so");
    hears();
    ctl.set_playing_here(true);
    assert_eq!((mark(), plays()), (SampleMark::Quiet, true), "their own music instead");
    hears();
    ctl.silence_samples();
    assert_eq!((mark(), plays()), (SampleMark::Quiet, false), "they signed out");

    hears();
    ctl.set_link_steering(true);
    ctl.sampling_tick();
    assert_eq!((mark(), plays()), (SampleMark::Quiet, false), "what plays is another device's to say");
    ctl.press_sample(file());
    assert_eq!((mark(), ctl.samples_offered()), (SampleMark::Quiet, false));
    ctl.set_link_steering(false);
    hears();
    ctl.settings.borrow_mut().offline = true;
    ctl.sampling_tick();
    assert_eq!((mark(), plays()), (SampleMark::Quiet, true), "what is on this PC goes on");
    ctl.settings.borrow_mut().offline = false;

    // Nothing to be had where it should be.
    scene::sounds_at("http://127.0.0.1:9/nothing".into());
    hears();
    run(SampleMark::Quiet);
    assert!(plays());
    assert_eq!(ctl.ui.global::<ui::Toast>().get_text(), "Couldn't play that just now. Try again in a moment.");

    ctl.engine.set_playing(false);
    ctl.release_test_window();
    events.finish();
    let _ = std::fs::remove_dir_all(&dir);
}
