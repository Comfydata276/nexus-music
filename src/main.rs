// Release builds are a windowed app: no console window behind it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod app_nexus_calls;
mod asked;
#[allow(dead_code)] // Until the pages and the presses are drawn from it.
mod asks;
mod added;
mod audio;
mod config;
mod confirmation;
mod controller;
mod corehttp;
mod covers;
mod diagnostics;
mod jam;
mod jam_guest;
mod journal;
mod keyboard;
mod downloads;
mod ids;
mod import;
#[cfg(windows)]
mod frame;
#[cfg(windows)]
mod instance;
#[cfg(windows)]
mod media;
#[cfg(test)]
mod lidarr;
mod lyrics;
mod listenbrainz;
mod listening;
mod link;
mod local_time;
mod mixes;
mod musicbrainz;
// The Nexus server's component, which signs in: installed here, after the controller, and
// named by nothing that plays music (see its own notes).
mod nexus;
mod offline;
mod pages;
#[cfg(test)]
mod pins;
#[cfg(windows)]
mod picker;
mod playback;
mod requests;
mod playlists;
mod plays;
mod pool;
mod saver;
mod search;
#[cfg(windows)]
mod session;
mod songcache;
mod subsonic;
mod sync;
#[cfg(windows)]
mod taskbar;
mod update;
mod version;
// The form is checked by build.rs (which includes this file); in the app only its tests use it.
#[cfg(test)]
mod version_form;
mod ways;

/// Everything generated from the `.slint` files.
pub mod ui {
    slint::include_modules!();
}

use slint::ComponentHandle;

/// Applies the "Interface size" setting. The toolkit reads its scale once, before the first
/// window exists, which is why changing the setting takes a restart.
fn apply_interface_size(paths: &config::Paths) {
    let scale = config::Settings::load(&paths.settings).ui_scale;
    if (scale - 1.0).abs() < 0.01 || std::env::var_os("SLINT_SCALE_FACTOR").is_some() {
        return;
    }
    #[cfg(windows)]
    let system = instance::system_scale();
    #[cfg(not(windows))]
    let system = 1.0;
    let factor = (system * scale.clamp(0.75, 1.5)).clamp(0.5, 4.0);
    // Safe here: nothing else is running yet.
    unsafe { std::env::set_var("SLINT_SCALE_FACTOR", format!("{factor:.3}")) };
}

fn main() -> Result<(), slint::PlatformError> {
    // Started as one look of the Nexus server's component: that, and nothing of the app.
    if let Some(code) = nexus::probe_mode() {
        std::process::exit(code);
    }
    diagnostics::install_panic_hook();
    // Opening the app a second time shows the copy that's already running.
    #[cfg(windows)]
    if !instance::claim() {
        return Ok(());
    }
    // A build switched to one-host linking says so once at start (scripts/release-beta
    // --one-host); a switched-off build says nothing, as before.
    if link::one_host() {
        eprintln!("one-host linking: on");
        nexus::trace(format_args!("one-host linking: on"));
    }
    let paths = config::Paths::new();
    apply_interface_size(&paths);
    let window = ui::MainWindow::new()?;
    let controller = controller::Controller::install(window, paths);
    diagnostics::install(&controller);
    journal::install(controller.paths.crash_log.with_file_name("listening-journal"));
    #[cfg(debug_assertions)]
    journal::test_account();
    // After the controller is made, never by it.
    listening::install(&controller.ui);
    nexus::install(&controller.ui);
    controller.ui.show()?;
    // The loop is ended explicitly (see `Controller::quit`): with a tray icon present it
    // would otherwise outlive the window.
    slint::run_event_loop_until_quit()?;
    // Likes not yet known to be on the server, written down for the next start (C59 A2-1).
    controller.likes_exit();
    controller.write_lists_now();
    // Remember where playback was for next time.
    controller.save_queue();
    // The last write of the settings, and the one that waits for the disk.
    controller.save_settings();
    controller.downloads.borrow_mut().save_if_due(true);
    // The queue is written by a thread of its own: wait for it to finish.
    controller.saver.flush();
    journal::finish();
    diagnostics::finish(&controller);
    // What the Nexus server's component still has running is ended (at most two seconds).
    nexus::shutdown();
    // The window's thread ends here, in order, while its values are whole: nothing of the
    // app's is left for them to drop after `main` (C55). The component's timers and slots
    // first, then the window's watchers, timers and the controller.
    nexus::end_window_thread();
    if !controller::end_window_thread(controller) {
        nexus::trace(format_args!("the controller was still held as the app ended"));
    }
    Ok(())
}
