//! The update on offer where Settings can't be opened: the sign-in screen, which everybody starts
//! 1.x on, and the screen of an account with no music sign-in yet.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::Key;
use slint::ComponentHandle;

use crate::config::Paths;
use crate::controller::Controller;
use crate::keyboard::{button_with_the_keyboard, tests::Shown};
use crate::ui;
use crate::update::Release;

const SIZES: [(f32, f32); 2] = [(1143.0, 746.0), (820.0, 560.0)];

fn release(version: &str, beta: bool) -> Release {
    Release { version: version.into(), page: String::new(), installer: None, beta, chosen: nexus_core::update::version(version).unwrap() }
}

/// One Tab from the start of the screen and Return: what that pressed, and where it is.
fn first_press(shown: &Shown, pressed: &Rc<Cell<u32>>) -> (u32, Option<(f32, f32)>) {
    let app = shown.ctl.ui.global::<ui::App>();
    app.set_main_focus(app.get_main_focus() + 1);
    shown.settle();
    let before = pressed.get();
    shown.key(Key::Tab);
    let at = button_with_the_keyboard(shown.ctl.ui.window());
    shown.key(Key::Return);
    (pressed.get() - before, at)
}

/// The keyboard begins in the address; Shift+Tab goes from there to the offer above it, and Return
/// installs it. (In the walks of 25 Dec 2026 two such presses of twelve did nothing: both in the
/// window the installer had just opened again, where under Wine no key arrives.)
#[test]
fn shift_and_tab_go_back_from_the_address_to_the_update() {
    use slint::platform::WindowEvent;
    let _loop = crate::controller::test_loop::take();
    for (width, height) in SIZES {
        let shown = Shown::new("nexus-update-back", width, height);
        let ctl = &shown.ctl;
        let (app, page) = (ctl.ui.global::<ui::App>(), ctl.ui.global::<ui::Settings>());
        let pressed = Rc::new(Cell::new(0));
        let count = pressed.clone();
        page.on_install_update(move || count.set(count.get() + 1));
        app.set_signed_in(false);
        page.set_can_self_update(true);
        ctl.show_update_offer(release("1.0.1", true));
        app.set_main_focus(app.get_main_focus() + 1);
        shown.settle();
        shown.key(Key::Tab);
        shown.key(Key::Tab);
        let window = ctl.ui.window();
        assert_eq!(button_with_the_keyboard(window), None, "{width}: the address has it");
        // (As Windows' keys arrive: Tab, with Shift held.)
        window.dispatch_event(WindowEvent::KeyPressed { text: Key::Shift.into() });
        shown.key(Key::Tab);
        window.dispatch_event(WindowEvent::KeyReleased { text: Key::Shift.into() });
        assert!(button_with_the_keyboard(window).is_some(), "{width}: the button has it");
        shown.key(Key::Return);
        assert_eq!(pressed.get(), 1, "{width}");
    }
}

#[test]
fn an_update_can_be_installed_without_being_signed_in() {
    let _loop = crate::controller::test_loop::take();
    for (width, height) in SIZES {
        let shown = Shown::new("nexus-update-sign-in", width, height);
        let ctl = &shown.ctl;
        let (app, page) = (ctl.ui.global::<ui::App>(), ctl.ui.global::<ui::Settings>());
        let pressed = Rc::new(Cell::new(0));
        let count = pressed.clone();
        page.on_install_update(move || count.set(count.get() + 1));
        app.set_signed_in(false);
        app.set_starts_fresh(true);
        page.set_can_self_update(true);
        // The sign-in screen, then the one of an account with no music sign-in.
        for no_music in [false, true] {
            app.set_nexus_signed_in(no_music);
            let screen = if no_music { "no-music" } else { "sign-in" };
            ctl.clear_update_offer();
            shown.picture(&format!("update-{screen}-none-{width}"));
            assert_eq!(first_press(&shown, &pressed).0, 0, "{screen} {width}: nothing is on offer");

            ctl.show_update_offer(release("1.0.1", true));
            assert_eq!(page.get_update_status(), "Beta 1.0.1 is available.");
            shown.picture(&format!("update-{screen}-{width}"));
            let (presses, at) = first_press(&shown, &pressed);
            assert_eq!(presses, 1, "{screen} {width}: the offer's button is the first thing Tab comes to");
            let (top, bottom) = at.expect("a button has the keyboard");
            assert!(top >= 32.0 && bottom <= height, "{screen} {width}: seen without scrolling, {top} to {bottom}");

            // Being downloaded: said, and not to be pressed again.
            page.set_update_busy(true);
            page.set_update_status("Downloading the update… 37%".into());
            shown.picture(&format!("update-{screen}-busy-{width}"));
            assert_eq!(first_press(&shown, &pressed).0, 0, "{screen} {width}: pressed while it was being downloaded");
            page.set_update_busy(false);
            page.set_update_download_failed(true);
            page.set_update_status("The update couldn't be downloaded. Get it from the release page.".into());
            shown.picture(&format!("update-{screen}-failed-{width}"));
            assert_eq!(first_press(&shown, &pressed).0, 1, "{screen} {width}: the way to the release page");
        }
    }
}

/// "Open Settings to update." is said once for a version, and only where Settings can be opened.
#[test]
fn the_word_to_open_settings_waits_until_they_can_be_opened() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("nexus-update-told", 1143.0, 746.0);
    let ctl = &shown.ctl;
    let app = ctl.ui.global::<ui::App>();
    let told = || ctl.settings.borrow().update_notified.clone();
    for (what, signed_in, starting, form) in [
        ("the sign-in screen", false, false, false),
        ("the form over the window", true, false, true),
    ] {
        app.set_signed_in(signed_in);
        app.set_nexus_starting(starting);
        app.set_show_sign_in(form);
        ctl.show_update_offer(release("1.0.1", false));
        assert_eq!(told(), "", "{what}");
        assert!(app.get_update_available(), "{what}");
    }
    app.set_show_sign_in(false);
    ctl.show_update_offer(release("1.0.1", false));
    assert_eq!(told(), "1.0.1");
    // As before: also while the kept sign-in is still being tried.
    app.set_signed_in(false);
    app.set_nexus_starting(true);
    ctl.show_update_offer(release("1.0.2", false));
    assert_eq!(told(), "1.0.2");
}

/// An installer the app started ends without a word when it fails: the old version opens again and
/// is offered the same one.
#[test]
fn a_version_offered_again_after_its_installer_was_started_says_it_did_not_work() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("nexus-update-failed-before", 820.0, 560.0);
    let ctl = &shown.ctl;
    let page = ctl.ui.global::<ui::Settings>();
    ctl.ui.global::<ui::App>().set_signed_in(false);
    ctl.settings.borrow_mut().update_started = "1.0.1".into();
    for (beta, said) in [
        (true, "Beta 1.0.1 is available. Installing it didn't work last time."),
        (false, "Version 1.0.1 is available. Installing it didn't work last time."),
    ] {
        ctl.show_update_offer(release("1.0.1", beta));
        assert_eq!(page.get_update_status(), said);
        shown.picture(&format!("update-again-{beta}"));
    }
}

#[test]
fn another_version_than_the_one_that_was_started_is_offered_as_ever() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("nexus-update-other", 820.0, 560.0);
    let ctl = &shown.ctl;
    for (started, offered) in [("1.0.1", "1.0.2"), ("1.0.1", "1.0.10"), ("", "1.0.1")] {
        ctl.settings.borrow_mut().update_started = started.into();
        ctl.show_update_offer(release(offered, true));
        assert_eq!(ctl.ui.global::<ui::Settings>().get_update_status(), format!("Beta {offered} is available.").as_str());
    }
}

/// The first run can last for days, with the window in the tray: once somebody has signed in, its
/// sign-in screen no longer says that the old songs must be downloaded again.
#[test]
fn that_it_starts_fresh_is_not_said_again_after_a_sign_in() {
    let _loop = crate::controller::test_loop::take();
    let shown = Shown::new("nexus-fresh-once", 1143.0, 746.0);
    let ctl = &shown.ctl;
    let app = ctl.ui.global::<ui::App>();
    app.set_signed_in(false);
    app.set_starts_fresh(true);
    // In Offline mode nothing is sent to the made-up music server.
    ctl.settings.borrow_mut().offline = true;
    ctl.enter(crate::subsonic::Client::from_pair("https://music.example.org", "ada", "salt", "token"), None, false);
    assert!(app.get_signed_in() && !app.get_starts_fresh());
    ctl.leave("");
    assert!(!app.get_signed_in() && !app.get_starts_fresh(), "signed out in the same run");
}

/// Who closes the app before signing in is told again at the next start, and at every one until
/// somebody has signed in. After that at none, signed out or not.
///
/// Each start is a process of its own on one home, as whether a run is the first over 0.x is found
/// once for a whole process. It ends with nothing saved but what was saved on the way, as when the
/// app is killed.
#[test]
fn that_it_starts_fresh_is_said_at_every_start_until_somebody_has_signed_in() {
    const START: &str = "NEXUS_FRESH_START_CHILD";
    if let Some(sign_in) = std::env::var_os(START).map(|how| how == "sign in") {
        let paths = Paths::new();
        let _loop = crate::controller::test_loop::take();
        let ctl = Controller::test_window(paths);
        let app = ctl.ui.global::<ui::App>();
        // (The test's own thread is the window's, and has flushed nothing before.)
        println!("[said {}, flushed {}]", app.get_starts_fresh(), crate::config::window_flushes());
        if sign_in {
            // In Offline mode nothing is sent to the made-up music server.
            ctl.settings.borrow_mut().offline = true;
            ctl.enter(crate::subsonic::Client::from_pair("https://music.example.org", "ada", "salt", "token"), None, false);
            ctl.leave("");
            println!("[then said {}]", app.get_starts_fresh());
        }
        assert!(ctl.saver.flush());
        ctl.release_test_window();
        return;
    }

    let home = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-fresh-until")));
    let start = |how: &str| {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture", "controller::update_offer_tests::that_it_starts_fresh_is_said_at_every_start_until_somebody_has_signed_in"])
            .env(START, how)
            .env("NEXUS_MUSIC_HOME", &home)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stdout).into_owned();
        assert!(child.status.success(), "{how}: {said}{}", String::from_utf8_lossy(&child.stderr));
        said
    };
    let kept = || {
        let text = std::fs::read_to_string(home.join("config/v1/settings.json")).unwrap_or_default();
        serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|settings| settings["starts_fresh"].as_bool())
    };
    let has = |said: String, words: &str, what: &str| assert!(said.contains(words), "{what}: {words} is not in {said}");

    for new in ["a new PC", "its second start"] {
        has(start("look"), "[said false, flushed 0]", new);
    }
    std::fs::remove_dir_all(&home).unwrap();

    // 0.x was here.
    let old = home.join("config/settings.json");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, r#"{"volume":0.3}"#).unwrap();
    has(start("look"), "[said true, flushed 1]", "the first start over 0.x, kept on the disk at once");
    assert_eq!(kept(), Some(true));
    for again in ["the second start", "the third"] {
        has(start("look"), "[said true, flushed 0]", again);
    }
    let signed_in = start("sign in");
    has(signed_in.clone(), "[said true, flushed 0]", "nobody signed in yet");
    has(signed_in, "[then said false]", "signed in, then out");
    assert_eq!(kept(), Some(false));
    has(start("look"), "[said false, flushed 0]", "the start after it");
    assert_eq!(std::fs::read_to_string(&old).unwrap(), r#"{"volume":0.3}"#);
    let _ = std::fs::remove_dir_all(&home);
}

/// An update is looked for again when Offline mode ends, and not over and over. (In the tests a
/// check gets no answer, and none asks GitHub: `Checker::check`.)
#[test]
fn an_update_is_looked_for_when_offline_mode_ends_and_not_against_the_settings() {
    let window = crate::controller::test_loop::take();
    let shown = Shown::new("nexus-update-again", 820.0, 560.0);
    let ctl = &shown.ctl;
    ctl.ui.global::<ui::App>().set_signed_in(false);
    // Once one was made, the next has to wait.
    let made = || !ctl.update_checker.again_delay().is_zero();

    ctl.settings.borrow_mut().offline = true;
    ctl.look_for_an_update_again();
    assert!(!ctl.an_update_is_to_be_looked_for(), "Offline mode is on");
    ctl.settings.borrow_mut().check_updates = false;
    ctl.switch_offline(false);
    assert!(!ctl.an_update_is_to_be_looked_for(), "automatic checks are switched off");

    ctl.settings.borrow_mut().check_updates = true;
    ctl.settings.borrow_mut().offline = true;
    ctl.switch_offline(false);
    assert!(ctl.an_update_is_to_be_looked_for());
    shown.settle();
    while ctl.automatic_update_in_flight.get() {
        window.jobs.recv_timeout(Duration::from_secs(10)).expect("the check's end")();
    }
    assert!(made() && !ctl.an_update_is_to_be_looked_for());

    // Asked for again at once: it waits, and nothing is sent meanwhile.
    ctl.look_for_an_update_again();
    shown.settle();
    assert!(ctl.an_update_is_to_be_looked_for() && !ctl.automatic_update_in_flight.get());
}
