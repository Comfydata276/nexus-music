//! The one-host screens (design D2 3.2) from fixture data, for captures (slice W21). Not part
//! of the app: built only with `--features one-host-preview`. It reads a control file every
//! 100 ms ("<state> <theme> <width>x<height>"), shows that state and writes "<file>.ack" with
//! the same text once it has been drawn, so a driver can take the screenshot through Slint's
//! inspection port. Built with `--cfg w21_base` it sets only what the base commit has, to
//! compare the switch-off screens with the base's.

#![allow(unexpected_cfgs)]

#[allow(clippy::all, dead_code, unused)]
mod ui {
    slint::include_modules!();
}

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use ui::*;

fn track(title: &str, artist: &str, album: &str, duration: &str) -> Track {
    Track {
        id: title.into(), title: title.into(), artist: artist.into(), artist_id: "a".into(),
        album: album.into(), album_id: "b".into(), duration: duration.into(), progress: -1.0,
        ..Default::default()
    }
}

fn queue() -> Vec<Track> {
    vec![
        track("Back to Friends", "sombr", "I Barely Know Her", "3:19"),
        track("Undressed", "sombr", "I Barely Know Her", "2:57"),
        track("12 to 12", "sombr", "I Barely Know Her", "3:46"),
        track("Let You Down", "NF", "Perception", "3:32"),
        track("What Lovers Do", "Maroon 5", "Red Pill Blues", "3:19"),
        track("Dial Drunk", "Noah Kahan", "Stick Season", "3:08"),
        track("Pink Pony Club", "Chappell Roan", "The Rise and Fall", "4:18"),
    ]
}

fn themed(window: &MainWindow, mini: &MiniPlayer, theme: &str) {
    // From `THEMES` in src/config.rs.
    let (base, panel, raised, overlay, text, muted, faint, accent, bright, on, warm) = match theme {
        "green" => (0x000000, 0x121212, 0x1f1f1f, 0x2a2a2a, 0xffffff, 0xb3b3b3, 0x6a6a6a, 0x1db954, 0x1ed760, 0x04130a, 0x1ed760),
        "ember" => (0x0e0907, 0x17100c, 0x241811, 0x2f2017, 0xfbf3ec, 0xc2ab98, 0x7f6b5c, 0xf97316, 0xfb923c, 0x2a1203, 0xfbbf24),
        "ocean" => (0x070b12, 0x0e1420, 0x172033, 0x1e2a42, 0xeef3fb, 0x9fb0c9, 0x647692, 0x3b82f6, 0x60a5fa, 0x06142e, 0xf5b85c),
        "rose" => (0x110810, 0x1b0f18, 0x291724, 0x341d2e, 0xfbeff6, 0xc4a4b7, 0x866b7b, 0xec4899, 0xf472b6, 0x2d0a1c, 0xf5b85c),
        "graphite" => (0x0a0a0b, 0x131315, 0x1e1e21, 0x28282c, 0xf4f4f5, 0xa1a1aa, 0x6b6b74, 0xd4d4d8, 0xf4f4f5, 0x18181b, 0xf5b85c),
        _ => (0x0b0811, 0x14101d, 0x1e182b, 0x251e35, 0xf3effa, 0xa89fbb, 0x6f6783, 0x8b5cf6, 0xa98bfb, 0x150c2b, 0xf5b85c),
    };
    let c = |rgb: u32| slint::Color::from_argb_encoded(0xff00_0000 | rgb);
    for t in [window.global::<Theme>(), mini.global::<Theme>()] {
        t.set_base(c(base)); t.set_panel(c(panel)); t.set_raised(c(raised)); t.set_overlay(c(overlay));
        t.set_text(c(text)); t.set_muted(c(muted)); t.set_faint(c(faint)); t.set_accent(c(accent));
        t.set_accent_bright(c(bright)); t.set_on_accent(c(on)); t.set_warm(c(warm));
    }
}

#[cfg(not(w21_base))]
fn row(place: &str, name: &str, about: &str, phone: bool, tappable: bool) -> HostDevice {
    HostDevice { place: place.into(), name: name.into(), about: about.into(), phone, tappable, ..Default::default() }
}

/// The base state: signed in, a song on, queue closed, Connect closed, switch off.
fn reset(window: &MainWindow, mini: &MiniPlayer) {
    let app = window.global::<App>();
    app.set_signed_in(true);
    app.set_nexus_signed_in(true);
    app.set_nexus_on(true);
    app.set_server("https://music.example.org".into());
    app.set_username("alex".into());
    app.set_app_version("0.41.5".into());
    app.set_page(Page::Home);
    app.set_queue_open(false);
    app.set_queue_over(false);
    app.set_queue_tab(0);
    app.set_offline(false);
    app.set_offline_label("Offline mode".into());
    window.global::<Menu>().set_open(false);
    let toast = window.global::<Toast>();
    toast.set_visible(false);
    toast.set_text("".into());
    toast.set_action("".into());
    toast.set_wrap_note(false);
    let view = window.global::<View>();
    view.set_loading(false);
    view.set_error("".into());
    let player = window.global::<Player>();
    player.set_has_track(true);
    player.set_track(track("Homewrecker", "sombr", "I Barely Know Her", "3:29"));
    player.set_track_id("Homewrecker".into());
    player.set_playing(true);
    player.set_position(126.0);
    player.set_duration(209.0);
    player.set_volume(0.7);
    player.set_format("FLAC · 44.1 kHz · 16-bit".into());
    player.set_lossless(true);
    player.set_context("I Barely Know Her".into());
    let songs = queue();
    player.set_up_next(ModelRc::new(VecModel::from(songs[..3].to_vec())));
    player.set_queue(ModelRc::new(VecModel::from(songs)));
    player.set_queued(0);
    player.set_queue_gap(-1);
    player.set_elsewhere("".into());
    let linked = window.global::<Linked>();
    linked.set_available(true);
    linked.set_on(true);
    linked.set_open(false);
    linked.set_can_set_volume(true);
    linked.set_steering("".into());
    linked.set_note("".into());
    let settings = window.global::<Settings>();
    settings.set_tab(4);
    settings.set_device_name("STUDY-DESKTOP".into());
    // The account signed in, as Settings names it (made up).
    settings.set_nexus_who("Alex Morgan (alex.morgan@example.org)".into());
    settings.set_nexus_signed_in_as("alex.morgan@example.org".into());
    settings.set_nexus_live("".into());
    settings.set_sync_note("".into());
    mini.set_has_track(true);
    mini.set_song("Homewrecker".into());
    mini.set_artist("sombr".into());
    mini.set_playing(true);
    mini.set_progress(126.0 / 209.0);
    mini.set_elapsed("2:06".into());
    mini.set_total("3:29".into());
    mini.set_steering("".into());
    #[cfg(not(w21_base))]
    {
        player.set_elsewhere_device("".into());
        linked.set_one_host(false);
        linked.set_no_strip(false);
        linked.set_host_name("".into());
        linked.set_host_here(false);
        linked.set_device_line("".into());
        linked.set_dimmed(false);
        linked.set_playing_on(HostDevice::default());
        linked.set_nothing_playing("".into());
        linked.set_plays_here("".into());
        linked.set_here_tappable(false);
        linked.set_here_moving(false);
        linked.set_play_on(ModelRc::new(VecModel::from(Vec::<HostDevice>::new())));
        linked.set_not_here(ModelRc::new(VecModel::from(Vec::<HostDevice>::new())));
        linked.set_trouble("".into());
        linked.set_offer("".into());
        linked.set_settings_line("".into());
        linked.set_unlinked("".into());
        linked.set_unlinked_offline(false);
        mini.set_device_line("".into());
        mini.set_dimmed(false);
    }
}

fn open_queue(window: &MainWindow, wide: bool) {
    let app = window.global::<App>();
    if wide { app.set_queue_open(true) } else { app.set_queue_over(true) }
}

/// Settings, About, with the update channel's rows (0.41.6).
fn about(window: &MainWindow) {
    window.global::<App>().set_page(Page::Settings);
    let settings = window.global::<Settings>();
    settings.set_tab(5);
    settings.set_update_status("You have the newest version.".into());
    settings.set_update_channel(0);
    settings.set_update_channel_detail("Stable: the versions everyone gets.".into());
}

/// A toast (W28), as the app raises one: "toast-<plain|note|long|undo>[-connect|-queue]",
/// over the page alone, with Connect open, or with the queue open.
fn show_toast(window: &MainWindow, state: &str, wide: bool) -> bool {
    let mut parts = state["toast-".len()..].split('-');
    let (text, action, note) = match parts.next() {
        Some("plain") => ("Offline mode: only downloaded songs will play", "", false),
        Some("note") => ("Playing on Pocket Phone.", "", true),
        Some("long") => ("That took too long to reach Pocket Phone, so nothing was moved. Still playing here.", "", true),
        Some("undo") => ("Removed from the playlist", "Undo", false),
        // Two long plain ones (W28 review): a kept-songs folder, and an error's own text.
        Some("folder") => ("Kept songs will go in D:\\Music\\Nexus Music\\Kept songs for the car and the long drive north from the next time the app starts.", "", false),
        Some("error") => ("The server reported: the playlist could not be saved because another change to it arrived first; try again in a moment", "", false),
        _ => return false,
    };
    match parts.next() {
        None => {}
        Some("connect") => window.global::<Linked>().set_open(true),
        Some("queue") => open_queue(window, wide),
        Some(_) => return false,
    }
    let toast = window.global::<Toast>();
    toast.set_text(text.into());
    toast.set_action(action.into());
    toast.set_wrap_note(note);
    toast.set_visible(true);
    true
}

/// Connect when it can't link (W28): "unlinked-<offline|connecting|cantreach|unsupported>[-open]",
/// the button alone or the panel open, in core's words (`ConnectReason`).
#[cfg(not(w21_base))]
fn connect_unlinked(window: &MainWindow, state: &str) -> bool {
    use nexus_core::nexus::client::ConnectReason;
    let linked = window.global::<Linked>();
    let (why, open) = match state.strip_suffix("-open") {
        Some(why) => (why, true),
        None => (state, false),
    };
    let reason = match why {
        "unlinked-offline" => ConnectReason::Offline,
        "unlinked-connecting" => ConnectReason::Connecting,
        "unlinked-cantreach" => ConnectReason::CantReach,
        "unlinked-unsupported" => ConnectReason::NoLinking,
        "unlinked-tooold" => ConnectReason::TooOld,
        _ => return false,
    };
    linked.set_available(false);
    linked.set_on(false);
    linked.set_unlinked(reason.words().into());
    linked.set_unlinked_offline(reason == ConnectReason::Offline);
    let app = window.global::<App>();
    match reason {
        ConnectReason::Offline => {
            app.set_offline(true);
            app.set_offline_label("Offline mode".into());
        }
        // Can't reach: the Nexus server away, the music server answering (no chip).
        _ => {}
    }
    linked.set_open(open);
    true
}

/// Puts the window in `state`. Returns false for a name it does not know.
fn apply(window: &MainWindow, mini: &MiniPlayer, state: &str, wide: bool) -> bool {
    #[cfg(not(w21_base))]
    if let Some(op) = state.strip_prefix("op-") {
        return operate(window, op);
    }
    reset(window, mini);
    let linked = window.global::<Linked>();
    let player = window.global::<Player>();
    match state {
        // Switch off: today's screens.
        "off-idle" => {}
        "off-queue" => open_queue(window, wide),
        "off-connect" => linked.set_open(true),
        "off-connect-long-who" => {
            window.global::<Settings>().set_nexus_who("Alexandra Morgan-Whitfield (alexandra.morgan-whitfield@riverside-listening.example.org)".into());
            window.global::<Settings>().set_nexus_signed_in_as("alexandra.morgan-whitfield@riverside-listening-club.example.org".into());
            linked.set_open(true);
        }
        "off-connect-signed-out" => {
            window.global::<App>().set_nexus_signed_in(false);
            window.global::<Settings>().set_nexus_who("".into());
            window.global::<Settings>().set_nexus_signed_in_as("".into());
            linked.set_open(true);
        }
        "off-continue" => {
            player.set_elsewhere("Let You Down — NF".into());
            open_queue(window, wide);
        }
        "off-settings" => window.global::<App>().set_page(Page::Settings),
        "off-about" => about(window),
        "off-steering" => {
            linked.set_steering("STUDY-LAPTOP".into());
            linked.set_chosen_device("STUDY-LAPTOP".into());
        }
        "off-mini" => mini.show().map(|_| ()).unwrap_or(()),
        #[cfg(not(w21_base))]
        unlinked if unlinked.starts_with("unlinked-") => return connect_unlinked(window, unlinked),
        toast if toast.starts_with("toast-") => return show_toast(window, toast, wide),
        // The offline chip (W27): Offline mode switched on, and the server out of reach. The
        // capture script clicks the chip for the "-menu" states.
        "off-offline" | "off-offline-menu" => window.global::<App>().set_offline(true),
        "off-unreachable" | "off-unreachable-menu" => {
            window.global::<App>().set_offline(true);
            window.global::<App>().set_offline_label("Can't reach server".into());
        }
        #[cfg(not(w21_base))]
        other => return one_host(window, mini, other, wide),
        #[cfg(w21_base)]
        _ => return false,
    }
    true
}

#[cfg(not(w21_base))]
fn one_host(window: &MainWindow, mini: &MiniPlayer, state: &str, wide: bool) -> bool {
    let linked = window.global::<Linked>();
    let player = window.global::<Player>();
    let settings = window.global::<Settings>();
    linked.set_one_host(true);
    // "@long": a 40-character name; "@wide": 38 wide characters.
    let (state, phone) = match state.split_once('@') {
        Some((state, "long")) => (state, "Alex's Pixel 9 Pro (Work)"),
        Some((state, "wide")) => (state, "ジェレミーのギャラクシーＳ２６ウルトラ・仕事用の電話・リビングルームの棚の上"),
        Some((state, "huge")) => (state, "Alex's Pixel 9 Pro (Work) in the living room on the shelf by the TV"),
        Some(_) => return false,
        None => (state, "Alex's Pixel 9"),
    };
    let (state, fallback) = match state.strip_suffix("+fallback") {
        Some(state) => (state, true),
        None => (state, false),
    };
    linked.set_no_strip(fallback);
    let others = |tappable: bool| vec![
        row("p2", "Study PC", "Nothing playing", false, tappable),
    ];
    let away = vec![row("p3", "Tablet", "Last seen 2 hours ago", true, false)];
    let set = |rows: Vec<HostDevice>| ModelRc::new(VecModel::from(rows));
    let host_elsewhere = || {
        linked.set_host_name(phone.into());
        linked.set_device_line(format!("Playing on {phone}").into());
        linked.set_playing_on(row("p1", phone, "Homewrecker — sombr", true, false));
        linked.set_here_tappable(true);
        linked.set_play_on(set(others(false)));
        linked.set_not_here(set(away.clone()));
        // A phone has no volume to give.
        linked.set_can_set_volume(false);
        mini.set_device_line(format!("Playing on {phone}").into());
    };
    let nobody = || {
        linked.set_nothing_playing("Nothing is playing".into());
        linked.set_plays_here("Music you start plays on this computer.".into());
        linked.set_play_on(set(others(true)));
        linked.set_not_here(set(away.clone()));
    };
    let host_here = || {
        linked.set_host_here(true);
        linked.set_play_on(set(vec![
            row("p1", phone, "Last played Let You Down — NF", true, true),
            row("p2", "Study PC", "Nothing playing", false, true),
        ]));
        linked.set_not_here(set(away.clone()));
    };
    match state {
        "on-elsewhere" => host_elsewhere(),
        "on-elsewhere-queue" => { host_elsewhere(); open_queue(window, wide); }
        "on-elsewhere-paused" => { host_elsewhere(); player.set_playing(false); }
        "on-elsewhere-connect" => { host_elsewhere(); linked.set_open(true); }
        "on-held" => { host_elsewhere(); linked.set_dimmed(true); linked.set_here_tappable(false); mini.set_dimmed(true); }
        "on-held-connect" => { host_elsewhere(); linked.set_dimmed(true); linked.set_here_tappable(false); linked.set_open(true); }
        "on-isnt-answering" => {
            host_elsewhere();
            linked.set_trouble(format!("{phone} isn't answering.").into());
            linked.set_offer("Play on this computer".into());
        }
        "on-didnt-get" => {
            host_elsewhere();
            linked.set_trouble(format!("{phone} didn't get that.").into());
            linked.set_offer("Play on this computer".into());
        }
        "on-couldnt" => {
            host_elsewhere();
            linked.set_trouble(format!("{phone} couldn't do that.").into());
            linked.set_offer("Play on this computer".into());
        }
        "on-cant-start" => {
            host_elsewhere();
            player.set_playing(false);
            linked.set_trouble(format!("{phone} can't be started from here.").into());
            linked.set_offer("Play on this computer".into());
        }
        "on-car-no-offer" => {
            host_elsewhere();
            linked.set_trouble(format!("{phone} isn't answering.").into());
        }
        "on-moving" => {
            host_elsewhere();
            linked.set_here_moving(true);
            linked.set_open(true);
        }
        "on-moving-row" => {
            host_here();
            linked.set_play_on(set(vec![
                HostDevice { moving: true, ..row("p1", phone, "Last played Let You Down — NF", true, true) },
                row("p2", "Study PC", "Nothing playing", false, true),
            ]));
            linked.set_open(true);
        }
        "on-here" => host_here(),
        "on-here-connect" => { host_here(); linked.set_open(true); }
        "on-nobody" => { nobody(); player.set_playing(false); }
        "on-nobody-connect" => { nobody(); player.set_playing(false); linked.set_open(true); }
        "on-nobody-connect-long-who" => {
            nobody();
            player.set_playing(false);
            window.global::<Settings>().set_nexus_who("Alexandra Morgan-Whitfield (alexandra.morgan-whitfield@riverside-listening.example.org)".into());
            window.global::<Settings>().set_nexus_signed_in_as("alexandra.morgan-whitfield@riverside-listening-club.example.org".into());
            linked.set_open(true);
        }
        "on-nobody-empty" => {
            player.set_has_track(false);
            player.set_playing(false);
            player.set_position(0.0);
            player.set_duration(0.0);
            player.set_format("".into());
            player.set_queue(set_tracks(vec![]));
            player.set_up_next(set_tracks(vec![]));
            mini.set_has_track(false);
            nobody();
            linked.set_open(true);
        }
        "on-nobody-update" => {
            nobody();
            player.set_playing(false);
            linked.set_play_on(set(vec![
                row("p2", "Study PC", "Nothing playing", false, true),
                HostDevice { update: "Update Nexus Music on Living Room PC to control it from here".into(), ..row("p4", "Living Room PC", "Homewrecker — sombr", false, false) },
            ]));
            linked.set_open(true);
        }
        "on-nobody-queue-row" => {
            nobody();
            player.set_playing(false);
            player.set_elsewhere("Let You Down — NF".into());
            player.set_elsewhere_device("STUDY-LAPTOP".into());
            open_queue(window, wide);
        }
        "on-settings" => {
            nobody();
            window.global::<App>().set_page(Page::Settings);
            linked.set_settings_line("Your Nexus server needs an update before your devices can be linked. Each device plays by itself.".into());
        }
        "on-settings-off" => {
            nobody();
            window.global::<App>().set_page(Page::Settings);
            linked.set_settings_line("Your Nexus server has device linking switched off. Each device plays by itself.".into());
        }
        "on-about" => { nobody(); about(window); }
        "on-settings-none" => { nobody(); window.global::<App>().set_page(Page::Settings); }
        "on-mini" => { host_elsewhere(); mini.show().ok(); }
        "on-mini-held" => { host_elsewhere(); mini.set_dimmed(true); mini.show().ok(); }
        "on-mini-here" => { host_here(); mini.show().ok(); }
        unlinked if unlinked.starts_with("on-unlinked-") => return connect_unlinked(window, &unlinked["on-".len()..]),
        _ => return false,
    }
    let _ = settings;
    true
}

/// Changes made to the state already shown, without resetting it, for keyboard walks.
#[cfg(not(w21_base))]
fn operate(window: &MainWindow, op: &str) -> bool {
    use slint::Model;
    let linked = window.global::<Linked>();
    let rows: Vec<HostDevice> = linked.get_play_on().iter().collect();
    match op {
        "close" => linked.set_open(false),
        // The same rows in a new model, one of them with new words, as an app refresh would.
        "refresh-rows" => {
            let mut rows = rows;
            if let Some(last) = rows.last_mut() { last.about = "Something else now".into(); }
            linked.set_play_on(ModelRc::new(VecModel::from(rows)));
        }
        // The rows' own model changed in place, as an app that updates rows would.
        "update-row" => {
            let model = linked.get_play_on();
            let Some(vec) = model.as_any().downcast_ref::<VecModel<HostDevice>>() else { return false };
            let last = vec.row_count().saturating_sub(1);
            if let Some(mut row) = vec.row_data(last) {
                row.about = "Something else now".into();
                vec.set_row_data(last, row);
            }
        }
        "drop-row" => linked.set_play_on(ModelRc::new(VecModel::from(rows[..rows.len().saturating_sub(1)].to_vec()))),
        "clear-trouble" => { linked.set_trouble("".into()); linked.set_offer("".into()); }
        "host-gone" => {
            linked.set_host_name("".into());
            linked.set_device_line("".into());
            linked.set_trouble("".into());
            linked.set_offer("".into());
        }
        _ => return false,
    }
    true
}

#[cfg(not(w21_base))]
fn set_tracks(rows: Vec<Track>) -> ModelRc<Track> {
    ModelRc::new(VecModel::from(rows))
}

fn main() -> Result<(), slint::PlatformError> {
    let window = MainWindow::new()?;
    let mini = MiniPlayer::new()?;
    let control = std::env::var("ONE_HOST_CONTROL").expect("ONE_HOST_CONTROL names the control file");
    let shown: Rc<RefCell<String>> = Rc::default();
    // Each callback the screens fire is appended to "<control>.events", for keyboard walks.
    #[cfg(not(w21_base))]
    {
        let events = format!("{control}.events");
        let log = move |line: String| {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&events) {
                let _ = writeln!(file, "{line}");
            }
        };
        let linked = window.global::<Linked>();
        let l = log.clone();
        linked.on_pick(move |place| l(format!("pick {place}")));
        let l = log.clone();
        linked.on_pick_here(move || l("pick-here".into()));
        let l = log.clone();
        linked.on_take_offer(move || l("take-offer".into()));
        linked.on_opened(move || log("opened".into()));
        // The offline chip's menu, with the app's words (src/actions.rs, open_offline_menu).
        let weak = window.as_weak();
        window.global::<App>().on_offline_menu(move |x, y, _keyboard| {
            let Some(window) = weak.upgrade() else { return };
            let manual = window.global::<App>().get_offline_label() == "Offline mode";
            let icons = window.global::<Icons>();
            let entry = |id: &str, label: &str, icon: slint::Image| MenuEntry { id: id.into(), label: label.into(), icon, ..Default::default() };
            let first = if manual {
                entry("offline-off", "Turn off offline mode", icons.get_wifi_off())
            } else {
                entry("offline-retry", "Try again", icons.get_refresh_cw())
            };
            let menu = window.global::<Menu>();
            menu.set_title(if manual { "Offline mode is on" } else { "Can't reach your server" }.into());
            menu.set_entries(ModelRc::new(VecModel::from(vec![first, entry("offline-downloads", "Downloads", icons.get_download())])));
            menu.set_x(x);
            menu.set_y(y);
            menu.set_cursor(-1);
            menu.set_open(true);
        });
        let weak = window.as_weak();
        window.global::<Menu>().on_dismissed(move || {
            if let Some(window) = weak.upgrade() { window.global::<Menu>().set_open(false); }
        });
    }
    let timer = slint::Timer::default();
    {
        let window = window.as_weak();
        let mini = mini.as_weak();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(100), move || {
            let (Some(window), Some(mini)) = (window.upgrade(), mini.upgrade()) else { return };
            let Ok(text) = std::fs::read_to_string(&control) else { return };
            let text = text.trim().to_string();
            if text.is_empty() || *shown.borrow() == text {
                return;
            }
            let mut parts = text.split_whitespace();
            let (Some(state), Some(theme), Some(size)) = (parts.next(), parts.next(), parts.next()) else { return };
            let Some((w, h)) = size.split_once('x').and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))) else { return };
            let _ = mini.hide();
            window.window().set_size(slint::LogicalSize::new(w, h));
            themed(&window, &mini, theme);
            let known = apply(&window, &mini, state, w >= 1100.0);
            *shown.borrow_mut() = text.clone();
            let answer = if known { text } else { format!("unknown {text}") };
            // Answer on the next turn, after the change has been drawn.
            slint::Timer::single_shot(std::time::Duration::from_millis(400), {
                let control = control.clone();
                move || { let _ = std::fs::write(format!("{control}.ack"), &answer); }
            });
        });
    }
    let _: SharedString = "".into();
    window.run()
}
