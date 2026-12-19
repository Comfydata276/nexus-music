//! A2: the one-time recap notice and the Settings switches at a server that takes choices, as
//! core's view puts them on the window (`put_recap_choice` in src/nexus/signin.rs). The notice
//! is up while core wants it, in the old notice's place and turn; each of its buttons is its
//! own press; Escape and the window closing are `Closed`; nothing takes a second press while a
//! press is out; the words are core's. At a server without choices nothing of it is drawn.

use std::cell::RefCell;
use std::rc::Rc;

use nexus_core::nexus::account::AccountId;
use nexus_core::nexus::client::{JournalAccount, RecapChoiceView, RecapPress, RecapWords};
use nexus_core::nexus::client::words;
use nexus_core::nexus::events::recap::Recording;
use nexus_core::nexus::proto::BackendId;
use slint::ComponentHandle;
use slint::platform::Key;

use super::tests::Shown;
use crate::nexus::put_recap_choice;
use crate::ui;

const SIZES: [(f32, f32); 2] = [(1143.0, 746.0), (820.0, 560.0)];

/// Core's view for an account in `recording`, with the notice wanted while `not_told`.
pub(super) fn view(recording: Option<Recording>) -> RecapChoiceView {
    let recorded = matches!(recording, Some(Recording::Accepted | Recording::On));
    RecapChoiceView {
        account: JournalAccount { backend_id: BackendId::from_bytes([42; 16]), account: AccountId::new(3).unwrap() },
        life: 1,
        recording,
        notice_wanted: recording == Some(Recording::NotTold),
        working: false,
        switch_on: recording.map(|_| recorded),
        comparisons: recorded.then_some(true),
        line: None,
        unknown_line: recording.is_none().then_some(words::RECAP_STATE_CHECKING),
        words: RecapWords::WORDS,
    }
}

/// The window, with every press of the notice and the switches written down by its name.
struct Window { shown: Shown, pressed: Rc<RefCell<Vec<String>>> }

impl Window {
    fn new(name: &str, (width, height): (f32, f32)) -> Self {
        let shown = Shown::new(name, width, height);
        let pressed = Rc::new(RefCell::new(Vec::new()));
        let choice = shown.ctl.ui.global::<ui::RecapChoice>();
        let to = pressed.clone();
        choice.on_press(move |press| to.borrow_mut().push(press.to_string()));
        let (to, window) = (pressed.clone(), shown.ctl.ui.as_weak());
        choice.on_read_recorded(move || {
            to.borrow_mut().push("read".into());
            window.unwrap().global::<ui::Listening>().set_page("recap".into());
        });
        shown.settle();
        Self { shown, pressed }
    }

    fn ui(&self) -> &ui::MainWindow { &self.shown.ctl.ui }

    fn put(&self, view: Option<&RecapChoiceView>) {
        put_recap_choice(self.ui(), view, true);
        self.shown.settle();
    }

    /// The notice as core gives it after an answer and a new run: gone, then up again fresh.
    fn reopen(&self, view: &RecapChoiceView) {
        self.put(Some(&self::view(Some(Recording::On))));
        self.put(Some(view));
    }

    fn pressed(&self) -> Vec<String> {
        self.shown.settle();
        self.pressed.take()
    }

    /// Tabs to the notice's `at`th button (0: Read, 1: Switch off, 2: OK) and presses Return.
    fn button(&self, at: usize) {
        for _ in 0..=at { self.shown.key(Key::Tab); }
        self.shown.key(Key::Return);
    }
}

/// Each name the window presses by is the press core's bridge names it: one each, and no other.
#[test]
fn each_name_the_window_presses_by_is_cores_press() {
    for (name, press) in [("ok", RecapPress::Ok), ("switch_off", RecapPress::SwitchOff), ("switch_on", RecapPress::SwitchOn),
        ("leave_comparisons", RecapPress::LeaveComparisons), ("rejoin_comparisons", RecapPress::RejoinComparisons),
        ("closed", RecapPress::Closed)]
    {
        assert_eq!(crate::nexus::recap_press_of(name), Some(press), "{name}");
    }
    assert_eq!(crate::nexus::recap_press_of("later"), None);
    assert_eq!(crate::nexus::recap_press_of("accept"), None);
    // Every name the window can press by is one of them.
    let names = ["ui/overlays.slint", "ui/app.slint", "ui/pages.slint"].map(|file| std::fs::read_to_string(file).unwrap());
    for source in &names {
        for (at, _) in source.match_indices("RecapChoice.press(") {
            let call = &source[at..source[at..].find(';').map_or(source.len(), |end| at + end)];
            for name in call.split('"').skip(1).step_by(2) {
                assert!(crate::nexus::recap_press_of(name).is_some(), "{call}");
            }
        }
    }
}

/// The notice is up while core wants it and gone when it does not, with core's words; at a
/// server without choices (no view) nothing of it is drawn.
#[test]
fn the_notice_is_up_while_core_wants_it() {
    let _loop = crate::controller::test_loop::take();
    let window = Window::new("nexus-recap-choice-up", SIZES[0]);
    let ui = window.ui();
    window.put(None);
    assert!(!ui.get_recap_choice_drawn() && !ui.global::<ui::RecapChoice>().get_shown(), "no view: nothing new");
    window.put(Some(&view(Some(Recording::NotTold))));
    assert!(ui.get_recap_choice_drawn() && ui.get_recap_drawn(), "wanted: up, and core told it is on screen");
    let choice = ui.global::<ui::RecapChoice>();
    assert_eq!((choice.get_title().as_str(), choice.get_body().as_str()), (words::RECAP_ONCE_TITLE, words::RECAP_ONCE_BODY));
    assert_eq!((choice.get_ok().as_str(), choice.get_switch_off().as_str(), choice.get_read().as_str()),
        (words::RECAP_ONCE_OK, words::RECAP_ONCE_SWITCH_OFF, words::RECAP_ONCE_READ));
    window.put(Some(&view(Some(Recording::On))));
    assert!(!ui.get_recap_choice_drawn(), "not wanted: gone");
    // Not while the journal does not record for the account, as the old notice.
    put_recap_choice(ui, Some(&view(Some(Recording::NotTold))), false);
    window.shown.settle();
    assert!(!ui.get_recap_choice_drawn());
}

/// It takes the old notice's turn: what the Nexus server records, the requests notice, a
/// prompt and the password's sheet come before it, and it is there again after each.
#[test]
fn the_notice_waits_for_what_comes_before_it() {
    let _loop = crate::controller::test_loop::take();
    let window = Window::new("nexus-recap-choice-turn", SIZES[0]);
    let ui = window.ui();
    let (app, prompt, pane) = (ui.global::<ui::App>(), ui.global::<ui::Prompt>(), ui.global::<ui::Listening>());
    window.put(Some(&view(Some(Recording::NotTold))));
    let before_it: [(&str, &dyn Fn(bool)); 5] = [
        // R-A2W should-know 4: a kept session while the sign-in form is up (another backend
        // answered at the address): the form, never the notice over it.
        ("the sign-in form", &|on| app.set_show_sign_in(on)),
        ("what the server records", &|on| app.set_nexus_notice(if on { "It records." } else { "" }.into())),
        ("requests changed", &|on| app.set_requests_upgrade(if on { "Changed." } else { "" }.into())),
        ("a prompt", &|on| prompt.set_open(on)),
        ("the password", &|on| pane.set_page(if on { "delete" } else { "" }.into())),
    ];
    for (name, other) in before_it {
        other(true);
        window.shown.settle();
        assert!(!ui.get_recap_choice_drawn(), "{name} first");
        other(false);
        window.shown.settle();
        assert!(ui.get_recap_choice_drawn(), "{name}: back after it");
    }
    assert!(window.pressed().is_empty(), "nothing pressed by being covered");
}

/// OK and Switch off are their own presses; Read opens the text with the notice still wanted,
/// and Done brings it back; Escape is `closed`. At both sizes, with pictures.
#[test]
fn each_button_is_its_own_press() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let window = Window::new("nexus-recap-choice-buttons", size);
        let ui = window.ui();
        let wanted = view(Some(Recording::NotTold));
        window.put(Some(&wanted));
        window.shown.picture(&format!("recap-choice-notice-{}", size.0));
        window.button(2);
        assert_eq!(window.pressed(), ["ok"], "OK");
        window.reopen(&wanted);
        window.button(1);
        assert_eq!(window.pressed(), ["switch_off"], "Switch off");
        window.reopen(&wanted);
        window.shown.key(Key::Escape);
        assert_eq!(window.pressed(), ["closed"], "Escape");
        // Read: the text, under its own title, and the notice aside meanwhile.
        window.reopen(&wanted);
        window.button(0);
        assert_eq!(window.pressed(), ["read"]);
        let pane = ui.global::<ui::Listening>();
        assert_eq!(pane.get_page(), "recap");
        assert!(!ui.get_recap_choice_drawn(), "the text over the window, not the notice");
        window.shown.picture(&format!("recap-choice-read-{}", size.0));
        pane.set_page("".into());
        window.shown.settle();
        assert!(ui.get_recap_choice_drawn(), "Done: the notice again, still wanted");
        assert!(window.pressed().is_empty(), "Read and Done pressed nothing");
    }
}

/// While a press is out: Saving… on the notice, and neither OK nor Switch off takes a press.
/// A press that was not saved: the line on the notice, whole, and the notice stays.
#[test]
fn while_saving_no_button_takes_a_second_press() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let window = Window::new("nexus-recap-choice-saving", size);
        let ui = window.ui();
        let choice = ui.global::<ui::RecapChoice>();
        let mut saving = view(Some(Recording::NotTold));
        saving.working = true;
        window.put(Some(&saving));
        assert_eq!(choice.get_notice_status().as_str(), words::RECAP_SAVING);
        window.shown.picture(&format!("recap-choice-saving-{}", size.0));
        // Tab passes over the two that take no press (to Read, which may be opened).
        for tabs in 1..=4 {
            window.reopen(&saving);
            for _ in 0..tabs { window.shown.key(Key::Tab); }
            window.shown.key(Key::Return);
            let pressed = window.pressed();
            assert!(pressed.iter().all(|press| press == "read"), "{tabs} Tabs while saving: {pressed:?}");
            window.ui().global::<ui::Listening>().set_page("".into());
        }
        let mut failed = view(Some(Recording::NotTold));
        failed.line = Some(words::RECAP_NOT_SAVED);
        window.reopen(&failed);
        assert!(ui.get_recap_choice_drawn(), "the notice stays");
        assert_eq!(choice.get_notice_status().as_str(), words::RECAP_NOT_SAVED);
        window.shown.picture(&format!("recap-choice-not-saved-{}", size.0));
        window.button(2);
        assert_eq!(window.pressed(), ["ok"], "pressed again once nothing is out");
    }
}

/// Settings, About: the switch shows the server's answer and is put there by the view alone; a
/// press does not move it; unknown: no position and nothing to press, with the reason under it;
/// the comparisons switch only while core gives it; the lines under the switch in core's words.
#[test]
fn the_switches_show_only_what_the_view_says() {
    let _loop = crate::controller::test_loop::take();
    for size in SIZES {
        let window = Window::new("nexus-recap-choice-settings", size);
        let ui = window.ui();
        let (app, settings, choice) = (ui.global::<ui::App>(), ui.global::<ui::Settings>(), ui.global::<ui::RecapChoice>());
        app.set_nexus_signed_in(true);
        app.set_page(ui::Page::Settings);
        settings.set_tab(5);
        for (recording, known, on, comparisons) in [
            (Some(Recording::On), true, true, true), (Some(Recording::Accepted), true, true, true),
            (Some(Recording::Off), true, false, false), (Some(Recording::NotTold), true, false, false), (None, false, false, false),
        ] {
            window.put(Some(&view(recording)));
            assert_eq!((choice.get_known(), choice.get_on(), choice.get_comparisons_shown()), (known, on, comparisons), "{recording:?}");
            let detail = choice.get_recording_detail();
            assert!(detail.starts_with(words::RECAP_RECORDING_LINE), "{recording:?}: {detail}");
            assert_eq!(detail.contains(words::RECAP_STATE_CHECKING), !known, "{recording:?}: the reason while not known");
            window.shown.picture(&format!("recap-choice-settings-{recording:?}-{}", size.0).to_lowercase());
        }
        // A failed press: the switch where the view says, the line under it.
        let mut failed = view(Some(Recording::On));
        failed.line = Some(words::RECAP_NOT_SAVED);
        window.put(Some(&failed));
        assert!(choice.get_on());
        assert!(choice.get_recording_detail().ends_with(words::RECAP_NOT_SAVED));
        window.shown.picture(&format!("recap-choice-settings-not-saved-{}", size.0));
        let mut saving = view(Some(Recording::On));
        saving.working = true;
        window.put(Some(&saving));
        assert!(choice.get_working() && choice.get_recording_detail().contains(words::RECAP_SAVING));
        window.put(None);
        assert!(!choice.get_shown(), "no view: the rows are not drawn");
        assert!(window.pressed().is_empty());
    }
}

/// The Settings rows and the notice's buttons as drawn: each switch's position bound to the
/// view (never set by a press), no press while working, the comparisons row only while given,
/// the recording switch only while known; the window closing is `closed`.
#[test]
fn the_rows_are_bound_to_the_view() {
    let pages = std::fs::read_to_string("ui/pages.slint").unwrap();
    let rows = &pages[pages.find("if App.nexus-signed-in && RecapChoice.shown: SettingRow {").unwrap()..];
    let rows = &rows[..rows.find("title: \"What your Nexus server records\";").unwrap()];
    assert!(rows.contains("if RecapChoice.known: HorizontalLayout {"));
    assert!(rows.contains("on: RecapChoice.on;") && rows.contains("on: RecapChoice.comparisons-in;"));
    assert_eq!(rows.matches("enabled: !RecapChoice.working;").count(), 2);
    assert!(rows.contains("if App.nexus-signed-in && RecapChoice.shown && RecapChoice.comparisons-shown: SettingRow {"));
    assert!(!rows.contains("RecapChoice.on =") && !rows.contains("comparisons-in ="), "a press never moves a switch");
    // The row that opens the text: named by the text's own heading, its button core's
    // `words.read`, as on the phone (R-A2W should-know 3).
    assert!(rows.contains("title: RecapChoice.recorded-title;") && rows.contains("text: RecapChoice.read;")
        && rows.contains("RecapChoice.read-recorded();"));
    let toggle = std::fs::read_to_string("ui/widgets.slint").unwrap();
    let toggle = &toggle[toggle.find("export component Toggle").unwrap()..];
    let toggle = &toggle[..toggle.find("\n}\n").unwrap()];
    assert_eq!(toggle.matches("if root.enabled { root.toggled(!root.on); }").count(), 3, "disabled: no press by key, click or reader");
    let overlays = std::fs::read_to_string("ui/overlays.slint").unwrap();
    assert_eq!(overlays.matches("enabled: !RecapChoice.working;").count(), 2, "Switch off and OK");
    let controller = std::fs::read_to_string("src/controller.rs").unwrap();
    let close = &controller[controller.find("app.invoke_recap_hidden();").unwrap()..];
    let close = &close[..close.find("CloseRequestResponse").unwrap()];
    assert!(close.contains("ctl.recap_choice_gone_with_the_window();"), "the window's close: see the_window_closing_is_closed");
}

/// What core says is put on the window each time it changes, and "Read what is recorded"
/// opens the existing text under its own title, kept while core gives a view (the old rule
/// closed that page when the old row was not "accepted").
#[test]
fn the_view_is_put_on_the_window_and_the_text_kept_open() {
    let signin = std::fs::read_to_string("src/nexus/signin.rs").unwrap();
    let show = &signin[signin.find("fn show_recap(status: Option<RecapStatus>, choice: Option<RecapChoiceView>)").unwrap()..];
    let show = &show[..show.find("\n}\n").unwrap()];
    assert!(show.contains("put_recap_choice(&ctl.ui, choice.as_ref(), crate::journal::recording());"));
    assert!(show.contains("if choice.is_some() { shown.accepted = recap_choice_shown(choice.as_ref()).recorded; }"));
    let queue = &signin[signin.find("fn queue_batch(").unwrap()..];
    assert!(queue[..queue.find("\n}\n").unwrap()].contains("let recap_changed = recap_status != machine.recap || recap_choice != machine.recap_choice;"),
        "a change of the view alone gives a list");
    let read = &signin[signin.find("on_read_recorded(").unwrap()..];
    assert!(read[..300].contains("set_page(\"recap\".into())"));
    let listening = std::fs::read_to_string("ui/listening.slint").unwrap();
    assert!(listening.contains("Listening.page == \"recap\" ? \"What this server records\""), "its own title");
    let text = nexus_core::nexus::account::Notice::RECAP_TEXT;
    assert_eq!(text.split_once("\n\n").unwrap().0, "What this server records");
    assert_eq!(crate::nexus::recap_choice_shown_recorded(&view(Some(Recording::NotTold))), text.split_once("\n\n").unwrap().1);
    let _loop = crate::controller::test_loop::take();
    let window = Window::new("nexus-recap-choice-row-words", SIZES[0]);
    window.put(Some(&view(Some(Recording::On))));
    let choice = window.ui().global::<ui::RecapChoice>();
    assert_eq!((choice.get_recorded_title().as_str(), choice.get_read().as_str()), ("What this server records", words::RECAP_ONCE_READ));
}

/// R-A2W should-know 6: the window really closing while the notice is drawn is `closed`, once;
/// not drawn (at a server without choices, or after an answer), it presses nothing.
#[test]
fn the_window_closing_is_closed() {
    let _loop = crate::controller::test_loop::take();
    let window = Window::new("nexus-recap-choice-close", SIZES[0]);
    let ctl = window.shown.ctl.clone();
    window.ui().window().on_close_requested(move || {
        ctl.recap_choice_gone_with_the_window();
        slint::CloseRequestResponse::KeepWindowShown
    });
    let close = || {
        window.ui().window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
        window.pressed()
    };
    window.put(Some(&view(Some(Recording::NotTold))));
    assert_eq!(close(), ["closed"], "drawn: closed");
    window.put(Some(&view(Some(Recording::On))));
    assert!(close().is_empty(), "not wanted: nothing");
    window.put(None);
    assert!(close().is_empty(), "no view: nothing");
}

/// The middles of the switches drawn on (the accent's colour) in the right half of the
/// window, top to bottom.
fn switches_on(window: &Window) -> Vec<(f32, f32)> {
    let picture = window.ui().window().take_snapshot().unwrap();
    let (width, height) = (picture.width() as usize, picture.height() as usize);
    let accent = window.ui().global::<ui::Theme>().get_accent_bright();
    let near = |pixel: &slint::Rgba8Pixel| [(pixel.r, accent.red()), (pixel.g, accent.green()), (pixel.b, accent.blue())]
        .iter().all(|(a, b)| a.abs_diff(*b) <= 6);
    let pixels = picture.as_slice();
    let mut found: Vec<(f32, f32)> = Vec::new();
    for y in 0..height {
        for x in width / 2..width {
            if near(&pixels[y * width + x]) && !found.iter().any(|(fx, fy)| (fx - x as f32).abs() < 40.0 && (fy - y as f32).abs() < 30.0) {
                // A switch is 40 by 24: its middle from its first lit pixel (the top of its
                // round end, 12 below and 8 to the right of which is inside).
                found.push((x as f32 + 8.0, y as f32 + 12.0));
            }
        }
    }
    found
}

/// Whether the keyboard's ring is drawn around the switch at `at` (3 px outside its left end).
fn ringed(window: &Window, (x, y): (f32, f32)) -> bool {
    let picture = window.ui().window().take_snapshot().unwrap();
    let text = window.ui().global::<ui::Theme>().get_text();
    let pixel = picture.as_slice()[y as usize * picture.width() as usize + (x - 21.0) as usize];
    [(pixel.r, text.red()), (pixel.g, text.green()), (pixel.b, text.blue())].iter().all(|(a, b)| a.abs_diff(*b) <= 24)
}

/// R-A2W should-know 6: the Settings switches really worked, by the pointer and by the keys:
/// each asks the press of its row and is not moved by it; while saving, unknown, it asks
/// nothing; off, it asks to switch on.
#[test]
fn the_switches_are_worked_by_the_pointer_and_the_keys() {
    let _loop = crate::controller::test_loop::take();
    let window = Window::new("nexus-recap-choice-worked", SIZES[0]);
    let ui = window.ui();
    let (app, settings) = (ui.global::<ui::App>(), ui.global::<ui::Settings>());
    app.set_nexus_signed_in(true);
    app.set_page(ui::Page::Settings);
    settings.set_tab(5);
    window.put(Some(&view(Some(Recording::On))));
    let lit = switches_on(&window);
    assert!(lit.len() >= 2, "the recording and comparisons switches, on: {lit:?}");
    let (recording, comparisons) = (lit[0], lit[1]);
    window.shown.click(recording.0, recording.1);
    assert_eq!(window.pressed(), ["switch_off"], "the recording switch, clicked");
    assert_eq!(switches_on(&window)[..2], lit[..2], "not moved by the press");
    window.shown.click(comparisons.0, comparisons.1);
    assert_eq!(window.pressed(), ["leave_comparisons"], "the comparisons switch, clicked");
    // By the keys: Tab to the recording switch, then Return and Space.
    let mut tabs = 0;
    while !ringed(&window, recording) {
        window.shown.key(Key::Tab);
        tabs += 1;
        assert!(tabs < 40, "Tab never reached the recording switch");
    }
    assert!(window.pressed().is_empty(), "Tab presses nothing");
    window.shown.key(Key::Return);
    assert_eq!(window.pressed(), ["switch_off"], "Return");
    window.shown.key(" ");
    assert_eq!(window.pressed(), ["switch_off"], "Space");
    // Saving: neither the pointer nor the keys ask anything.
    let mut saving = view(Some(Recording::On));
    saving.working = true;
    window.put(Some(&saving));
    window.shown.click(recording.0, recording.1);
    window.shown.key(Key::Return);
    assert!(window.pressed().is_empty(), "while saving");
    // Off: the same switch asks to switch on.
    window.put(Some(&view(Some(Recording::Off))));
    window.shown.click(recording.0, recording.1);
    assert_eq!(window.pressed(), ["switch_on"], "off, clicked");
    // Not known: no switch there to work.
    window.put(Some(&view(None)));
    window.shown.click(recording.0, recording.1);
    assert!(window.pressed().is_empty(), "not known");
}
