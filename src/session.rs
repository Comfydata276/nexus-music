//! Windows ending the session (shutdown, restart, signing out) with the app open (C57-2).
//!
//! Windows sends `WM_QUERYENDSESSION`, then `WM_ENDSESSION`, to every top-level window (the
//! app's main window too, also when it is hidden in the tray), and may end the process as soon
//! as it has returned from the second: `main`'s end never runs. So everything a close saves is
//! saved inside it (`Controller::end_windows_session`). Watched on its own, not by the title
//! bar's watcher (`frame`), so that it never depends on that one having been put on.

use std::cell::Cell;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::ComponentHandle;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{WM_ENDSESSION, WM_QUERYENDSESSION};

thread_local! {
    static WINDOW: Cell<isize> = const { Cell::new(0) };
}

/// The id `on_message` watches the window under.
const SUBCLASS: usize = 0x4e53;

unsafe extern "system" fn on_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // May the session end: yes. (Nothing is asked of Windows: no reason to block it is set,
    // which would have Windows show its "preventing shutdown" screen.)
    if message == WM_QUERYENDSESSION {
        return LRESULT(1);
    }
    // It ends (a non-zero `wparam`; zero is an end called off).
    if message == WM_ENDSESSION {
        if wparam.0 != 0 {
            crate::controller::with(|ctl| ctl.end_windows_session());
            // What the Nexus server's component still has running is ended (at most 2 s for an
            // in-flight start and 2 s for all helpers together), as `main` ends it.
            crate::nexus::shutdown();
        }
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Starts watching the window for the session's end. False while there is no window yet (it is
/// made as the event loop starts): tried again then. True once on, and again after.
pub fn install(ui: &crate::ui::MainWindow) -> bool {
    if WINDOW.get() != 0 {
        return true;
    }
    let window = ui.window().window_handle();
    let Ok(handle) = window.window_handle() else { return false };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else { return false };
    let hwnd = HWND(win32.hwnd.get() as *mut _);
    if !unsafe { SetWindowSubclass(hwnd, Some(on_message), SUBCLASS, 0) }.as_bool() {
        return false;
    }
    WINDOW.set(hwnd.0 as isize);
    true
}

/// Stops watching, as the app ends and before the controller is let go (as `frame::uninstall`,
/// C55). Says whether the watching was taken off.
pub fn uninstall() -> bool {
    let hwnd = HWND(WINDOW.replace(0) as *mut _);
    !hwnd.is_invalid() && unsafe { RemoveWindowSubclass(hwnd, Some(on_message), SUBCLASS) }.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, SendMessageW, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW};
    use windows::core::w;

    /// C57-2, on Windows itself: the session's watcher says yes to the end, lets an end that is
    /// called off pass with nothing done (no controller here either way), and comes off.
    #[test]
    fn the_session_is_watched_on_its_own_and_comes_off() {
        unsafe {
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("session test"), WS_OVERLAPPEDWINDOW,
                0, 0, 200, 100, None, None, None, None).expect("a window");
            assert!(SetWindowSubclass(hwnd, Some(on_message), SUBCLASS, 0).as_bool());
            WINDOW.set(hwnd.0 as isize);
            assert_eq!(SendMessageW(hwnd, WM_QUERYENDSESSION, Some(WPARAM(0)), Some(LPARAM(0))), LRESULT(1));
            assert_eq!(SendMessageW(hwnd, WM_ENDSESSION, Some(WPARAM(0)), Some(LPARAM(0))), LRESULT(0));
            assert!(uninstall(), "Windows took the watching off");
            assert!(!uninstall(), "a second end finds nothing");
            let _ = DestroyWindow(hwnd);
        }
    }
}
