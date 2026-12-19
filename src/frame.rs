//! The app's own title bar on Windows.
//!
//! The window keeps its normal frame (so resizing, snapping, the shadow and rounded corners
//! all still come from Windows), but the title bar Windows would draw is taken out and the
//! top of the app's interface is treated as one: its empty parts drag the window.

use std::cell::{Cell, RefCell};

use nexus_core::title_bar::{CameBack, Moment, Refusal, Takeover, Tried, caption_shown};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::ComponentHandle;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GUI_INMOVESIZE, GUITHREADINFO, GetClientRect, GetForegroundWindow, GetGUIThreadInfo, GetWindowRect, HTCAPTION, HTCLIENT,
    HTTOP, HTTOPLEFT, HTTOPRIGHT, IsIconic, IsWindowVisible, IsZoomed, NCCALCSIZE_PARAMS, PostMessageW, RegisterWindowMessageW, SIZE_MAXIMIZED, SIZE_RESTORED, SM_CXPADDEDBORDER,
    SM_CYSIZEFRAME, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WM_ACTIVATE,
    WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCCALCSIZE, WM_NCHITTEST, WM_SHOWWINDOW, WM_SIZE,
    SIZE_MINIMIZED, WM_POWERBROADCAST, WM_SETTINGCHANGE, WM_TIMECHANGE,
};

/// Where things are in the top bar, in the interface's own units.
#[derive(Clone, Copy, Default)]
struct Layout {
    /// The app is drawing the title bar (as opposed to Windows).
    enabled: bool,
    height: f32,
    /// Left of this are the back and forward buttons.
    nav_right: f32,
    search_left: f32,
    search_right: f32,
    /// Right of this are the settings and window buttons.
    controls_left: f32,
    /// Screen pixels per interface unit.
    scale: f32,
}

thread_local! {
    static LAYOUT: Cell<Layout> = const { Cell::new(Layout {
        enabled: false, height: 0.0, nav_right: 0.0, search_left: 0.0, search_right: 0.0, controls_left: 0.0, scale: 1.0,
    }) };
    static WINDOW: Cell<isize> = const { Cell::new(0) };
    /// C68: the takeover at this start, and what was said of Windows' caption found back.
    static TAKEOVER: RefCell<Takeover> = RefCell::default();
    static CAME_BACK: RefCell<CameBack> = RefCell::default();
    /// A frame check is queued or running: no other is queued (working the frame out again
    /// resizes the client area, which must not queue another). And the person is moving or
    /// sizing the window (a drag, a snap): nothing is checked until they let go.
    static CHECK_QUEUED: Cell<bool> = const { Cell::new(false) };
    static SIZING: Cell<bool> = const { Cell::new(false) };
    /// The registered id of `check_message`, once asked for (0 if Windows refused it).
    static CHECK_MESSAGE: Cell<Option<u32>> = const { Cell::new(None) };
}

/// The message the watcher sends itself to check the frame once the moment's messages are
/// over. None if Windows refused to register it: then nothing is posted, and no message (not
/// WM_NULL, 0) is taken for it (C68 F4).
fn check_message() -> Option<u32> {
    let id = CHECK_MESSAGE.get().unwrap_or_else(|| unsafe { RegisterWindowMessageW(windows::core::w!("NexusMusic.CheckFrame")) });
    CHECK_MESSAGE.set(Some(id));
    (id != 0).then_some(id)
}

/// Whether Windows' move or size loop is running (a drag, a resize, a drag-snap): seen by the
/// watcher, or by Windows itself for a loop that began before the watcher was on (C68 F1).
fn moving() -> bool {
    let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    SIZING.get()
        || (unsafe { GetGUIThreadInfo(windows::Win32::System::Threading::GetCurrentThreadId(), &mut info) }.is_ok()
            && info.flags.contains(GUI_INMOVESIZE))
}

/// Queues a frame check for after `moment`, unless one is queued or the person is moving or
/// sizing the window.
fn queue_check(hwnd: HWND, moment: Moment) {
    let Some(message) = check_message() else { return };
    if !CHECK_QUEUED.get() && !moving() && unsafe { PostMessageW(Some(hwnd), message, WPARAM(moment as usize), LPARAM(0)) }.is_ok() {
        CHECK_QUEUED.set(true);
    }
}

/// Whether Windows' caption is on the window (`None` while it is minimised or hidden, when
/// there's nothing to measure): the client area's top against the window's (C68).
fn caption(hwnd: HWND) -> Option<bool> {
    let (mut window, mut top) = (RECT::default(), POINT::default());
    unsafe {
        if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() || GetWindowRect(hwnd, &mut window).is_err() || !ClientToScreen(hwnd, &mut top).as_bool() {
            return None;
        }
        Some(caption_shown(top.y - window.top, border(hwnd)))
    }
}

/// At a moment Windows works the frame out anew: if its caption is back on the window, the
/// frame is worked out again, and that is written down (once a moment and outcome). A moment
/// where that didn't help isn't tried again (C68 R1).
/// While not taken over, it shares the tries' once-a-second limit; a check that didn't work the
/// frame out (the limit, a drag) leaves its moment free to try again (C68 S1).
fn check_frame(hwnd: HWND, moment: Moment) {
    let at_ms = now_ms();
    if CAME_BACK.with_borrow(|came| came.gave_up(moment)) || caption(hwnd) != Some(true)
        || !TAKEOVER.with_borrow(|takeover| takeover.reframe_due(at_ms)) || !reframe() {
        return;
    }
    let after = caption(hwnd);
    let mut lines: Vec<String> = TAKEOVER.with_borrow_mut(|takeover| takeover.reframed(at_ms, after == Some(false))).into_iter().collect();
    lines.extend(CAME_BACK.with_borrow_mut(|came| came.line(moment, after == Some(true))));
    if !lines.is_empty() {
        crate::controller::post(move |ctl| lines.iter().for_each(|line| crate::diagnostics::title_bar(&ctl.paths, line)));
    }
}

/// Milliseconds since this start's first takeover try (or this call).
fn now_ms() -> u64 {
    static FIRST: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    FIRST.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Thickness of the window's resize border, in screen pixels.
unsafe fn border(hwnd: HWND) -> i32 {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

unsafe extern "system" fn on_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // System menu, taskbar and keyboard paths bypass the Slint buttons.
    // Clear on hide. Re-check visibility after Windows has applied the change.
    if (message == WM_SIZE && wparam.0 as u32 == SIZE_MINIMIZED) || (message == WM_SHOWWINDOW && wparam.0 == 0) {
        crate::controller::with(crate::listening::hide);
    } else if matches!(message, WM_SHOWWINDOW | WM_SIZE) {
        crate::controller::post(crate::listening::visibility_changed);
    } else if matches!(message, WM_TIMECHANGE | WM_SETTINGCHANGE | WM_POWERBROADCAST) {
        crate::controller::post(crate::listening::calendar_changed);
    }
    if message == WM_ACTIVATE && wparam.0 & 0xffff != 0 {
        if crate::nexus::shared_state_enabled() {
            crate::controller::post(|ctl| ctl.refresh_shared());
        }
        // Liked songs or a playlist on screen is asked for again (C59).
        crate::controller::post(|ctl| ctl.came_to_front());
    }
    // (Windows ending the session is watched on its own: `session`, C57-2.)
    match message {
        WM_ENTERSIZEMOVE => SIZING.set(true),
        WM_EXITSIZEMOVE => SIZING.set(false),
        _ => {}
    }
    let layout = LAYOUT.get();
    // The queued check (C68 R1): only while the app's title bar is asked for; the next can be
    // queued only once this one, and what it set off, is over.
    if check_message() == Some(message) {
        // Not inside a drag that began after it was posted: that drag's check comes when the
        // person lets go (C68 F1).
        if layout.enabled && !moving() {
            let moment = match wparam.0 { 0 => Moment::Shown, 1 => Moment::Activated, _ => Moment::Restored };
            check_frame(hwnd, moment);
        }
        CHECK_QUEUED.set(false);
        return LRESULT(0);
    }
    if !layout.enabled {
        return unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    }
    unsafe {
        match message {
            // Windows asks how much of the window is frame. Let it take the sides and bottom
            // as usual, then give the top back to the app: that removes the title bar.
            WM_NCCALCSIZE if wparam.0 != 0 => {
                let params = lparam.0 as *mut NCCALCSIZE_PARAMS;
                let top = (*params).rgrc[0].top;
                let result = DefSubclassProc(hwnd, message, wparam, lparam);
                // A maximised window hangs over the screen's edge by the border's thickness.
                let inset = if IsZoomed(hwnd).as_bool() { border(hwnd) } else { 0 };
                (*params).rgrc[0].top = top + inset;
                result
            }
            // Windows asks what part of the window the pointer is over.
            WM_NCHITTEST => {
                let hit = DefSubclassProc(hwnd, message, wparam, lparam);
                if hit.0 != HTCLIENT as isize {
                    return hit;
                }
                let mut point = POINT {
                    x: (lparam.0 & 0xffff) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xffff) as i16 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut point);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                // The top edge still resizes the window, as the missing title bar's did.
                let edge = border(hwnd);
                if !IsZoomed(hwnd).as_bool() && point.y < edge {
                    return LRESULT(if point.x < edge * 2 {
                        HTTOPLEFT
                    } else if point.x >= client.right - edge * 2 {
                        HTTOPRIGHT
                    } else {
                        HTTOP
                    } as isize);
                }
                let (x, y) = (point.x as f32 / layout.scale, point.y as f32 / layout.scale);
                let on_control = x < layout.nav_right
                    || (x >= layout.search_left && x < layout.search_right)
                    || x >= layout.controls_left;
                LRESULT(if y < layout.height && !on_control { HTCAPTION } else { HTCLIENT } as isize)
            }
            // Moments the frame is worked out anew: checked once Windows, winit and the move or
            // resize are done with them.
            WM_ACTIVATE | WM_SHOWWINDOW | WM_SIZE | WM_EXITSIZEMOVE => {
                let result = DefSubclassProc(hwnd, message, wparam, lparam);
                let moment = match message {
                    WM_ACTIVATE if wparam.0 & 0xffff != 0 => Some(Moment::Activated),
                    WM_SHOWWINDOW if wparam.0 != 0 => Some(Moment::Shown),
                    WM_SIZE if matches!(wparam.0 as u32, SIZE_RESTORED | SIZE_MAXIMIZED) => Some(Moment::Restored),
                    WM_EXITSIZEMOVE => Some(Moment::Restored),
                    _ => None,
                };
                if let Some(moment) = moment {
                    queue_check(hwnd, moment);
                }
                result
            }
            _ => DefSubclassProc(hwnd, message, wparam, lparam),
        }
    }
}

/// Has Windows work out the window's frame again, after the title bar is taken out or put back.
/// Never while Windows' move or size loop runs (C68 F1): false then, and the work waits for the
/// next moment (the drag's end) or try. True when the SetWindowPos was made, whatever Windows
/// answered (C68 S1).
fn reframe() -> bool {
    let hwnd = HWND(WINDOW.get() as *mut _);
    if hwnd.is_invalid() || moving() {
        return false;
    }
    let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    let _ = unsafe { SetWindowPos(hwnd, None, 0, 0, 0, 0, flags) };
    true
}

/// The id `on_message` watches the window under.
const SUBCLASS: usize = 0x4e46;

/// Stops watching the window's messages, as the app ends and before the controller (and with
/// it the window) is let go (C55): nothing of the app's runs for a message the window gets
/// after this. Says whether the watching was taken off (false if it was never on).
pub fn uninstall() -> bool {
    let hwnd = HWND(WINDOW.replace(0) as *mut _);
    !hwnd.is_invalid() && unsafe { RemoveWindowSubclass(hwnd, Some(on_message), SUBCLASS) }.as_bool()
}

/// Starts watching the window's messages (again: Windows keeps one watcher per id). While it
/// can't (no window yet, or refused), Windows' own title bar stays.
/// With whether that worked the frame out (the takeover itself, at the first).
fn install(ui: &crate::ui::MainWindow, enabled: bool) -> Result<(HWND, bool), Refusal> {
    let window = ui.window().window_handle();
    let Ok(handle) = window.window_handle() else { return Err(Refusal::NoWindow) };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else { return Err(Refusal::NoWindow) };
    let hwnd = HWND(win32.hwnd.get() as *mut _);
    if !unsafe { SetWindowSubclass(hwnd, Some(on_message), SUBCLASS, 0) }.as_bool() {
        return Err(Refusal::Refused);
    }
    WINDOW.set(hwnd.0 as isize);
    Ok((hwnd, set_enabled(enabled)))
}

/// Tries to take the title bar over, unless it was at this start (C68 R1: for as long as the
/// window is open, not only at the start). `own`: the setting asks for the app's. The line for
/// the PC's log (R2).
pub fn take_over(ui: &crate::ui::MainWindow, own: bool) -> Vec<String> {
    if taken() {
        return Vec::new();
    }
    let at_ms = now_ms();
    // C68 F2: taken only when a measurement shows Windows' caption gone. While it is still on,
    // each try may work the frame out again, at most once a second with the moments' checks
    // (`REFRAME_EVERY_MS`) and not after 20 that left it on (C68 S1, S3): one SetWindowPos and
    // two measurements at most, never in a drag. With Windows' own title bar asked for, the
    // frame isn't touched. The first install is the takeover itself, as before.
    let mut lines = Vec::new();
    let tried: Tried = install(ui, own).map(|(hwnd, first)| {
        let mut shown = if own { caption(hwnd) } else { None };
        if own && !first && shown == Some(true) && TAKEOVER.with_borrow(|takeover| takeover.try_may_reframe(at_ms)) && reframe() {
            shown = caption(hwnd);
        } else if !(own && first) {
            return shown;
        }
        lines.extend(TAKEOVER.with_borrow_mut(|takeover| takeover.reframed(at_ms, shown == Some(false))));
        shown
    });
    let in_front = unsafe { GetForegroundWindow() }.0 as isize == WINDOW.get();
    lines.extend(TAKEOVER.with_borrow_mut(|takeover| takeover.tried(at_ms, own, tried, in_front)));
    lines
}

/// Whether the title bar was taken over at this start: measured, not merely watched (C68 F2).
pub fn taken() -> bool {
    !TAKEOVER.with_borrow(|takeover| takeover.wanted())
}

/// Whether the title bar's watcher is on the window: the app's title bar is drawn while it is
/// asked for.
pub fn watching() -> bool {
    WINDOW.get() != 0
}

/// Switches between the app's title bar and Windows' own; whether the frame was worked out.
pub fn set_enabled(enabled: bool) -> bool {
    let mut layout = LAYOUT.get();
    if layout.enabled == enabled {
        return false;
    }
    layout.enabled = enabled;
    LAYOUT.set(layout);
    reframe()
}

/// Notes where the top bar's controls are; everything else in the bar drags the window.
pub fn set_layout(height: f32, nav_right: f32, search_left: f32, search_right: f32, controls_left: f32, scale: f32) {
    let enabled = LAYOUT.get().enabled;
    LAYOUT.set(Layout { enabled, height, nav_right, search_left, search_right, controls_left, scale: scale.max(0.25) });
}

pub fn set_scale(scale: f32) {
    let mut layout = LAYOUT.get();
    layout.scale = scale.max(0.25);
    LAYOUT.set(layout);
}

#[cfg(test)]
mod end_tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, KillTimer, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, SC_MOVE,
        SW_HIDE, SendMessageW, SetTimer, ShowWindow, WINDOW_EX_STYLE, WM_KEYDOWN, WM_NULL, WM_SYSCOMMAND, WS_OVERLAPPEDWINDOW,
        WS_VISIBLE,
    };
    use windows::core::w;

    /// Runs the queued frame checks; how many there were.
    unsafe fn run_checks(hwnd: HWND) -> u32 {
        let (mut msg, mut count, id) = (MSG::default(), 0, check_message().unwrap());
        while unsafe { PeekMessageW(&mut msg, Some(hwnd), id, id, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&msg) };
            count += 1;
        }
        count
    }

    /// C55, on Windows itself: `uninstall` takes the title bar's watching off the window
    /// (Windows says it was there and is now gone) and forgets the window.
    #[test]
    fn uninstall_takes_the_watching_off() {
        unsafe {
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("frame test"), WS_OVERLAPPEDWINDOW,
                0, 0, 200, 100, None, None, None, None).expect("a window");
            assert!(SetWindowSubclass(hwnd, Some(on_message), SUBCLASS, 0).as_bool());
            WINDOW.set(hwnd.0 as isize);
            assert!(uninstall(), "Windows took the watching off");
            assert_eq!(WINDOW.get(), 0, "the window is forgotten");
            assert!(!RemoveWindowSubclass(hwnd, Some(on_message), SUBCLASS).as_bool(), "and it is not on any more");
            assert!(!uninstall(), "a second end finds nothing");
            let _ = DestroyWindow(hwnd);
        }
    }

    /// C68, on Windows itself: Windows' caption is measured on a real window, gone once the
    /// title bar is taken over, and when it is back while the app's is asked for (worked out
    /// before the watcher could take the top), the next moment finds it and works it out again.
    #[test]
    fn the_caption_is_measured_taken_off_and_found_back() {
        unsafe {
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("frame test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                0, 0, 400, 300, None, None, None, None).expect("a window");
            assert_eq!(caption(hwnd), Some(true), "Windows' own title bar");
            assert!(SetWindowSubclass(hwnd, Some(on_message), SUBCLASS, 0).as_bool());
            WINDOW.set(hwnd.0 as isize);
            set_enabled(true);
            assert_eq!(caption(hwnd), Some(false), "taken over");
            // Windows' caption back, with the app's title bar still asked for.
            set_enabled(false);
            LAYOUT.set(Layout { enabled: true, ..LAYOUT.get() });
            assert_eq!(caption(hwnd), Some(true));
            check_frame(hwnd, Moment::Activated);
            assert_eq!(caption(hwnd), Some(false), "found back and worked out again");
            assert!(CAME_BACK.with_borrow(|came| !came.gave_up(Moment::Activated)), "it helped");
            // Hidden (to the tray): nothing to measure (C68 F2).
            let _ = ShowWindow(hwnd, SW_HIDE);
            assert_eq!(caption(hwnd), None);
            set_enabled(false);
            uninstall();
            let _ = DestroyWindow(hwnd);
        }
    }

    /// C68, on Windows itself: a frame check waits for the moment to be over, never runs while
    /// the window is moved or sized, and cannot loop: the check's own working out (which
    /// resizes the client area) and an activation meanwhile queue nothing more.
    #[test]
    fn the_frame_check_waits_and_cannot_loop() {
        unsafe {
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("frame test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                0, 0, 400, 300, None, None, None, None).expect("a window");
            assert!(SetWindowSubclass(hwnd, Some(on_message), SUBCLASS, 0).as_bool());
            WINDOW.set(hwnd.0 as isize);
            // Windows' caption on the window, with the app's title bar asked for.
            LAYOUT.set(Layout { enabled: true, ..LAYOUT.get() });
            assert_eq!(caption(hwnd), Some(true));
            let send = |message, wparam| SendMessageW(hwnd, message, Some(WPARAM(wparam)), Some(LPARAM(0)));
            send(WM_ENTERSIZEMOVE, 0);
            send(WM_SIZE, SIZE_RESTORED as usize);
            assert_eq!(run_checks(hwnd), 0, "nothing while the window is sized");
            send(WM_EXITSIZEMOVE, 0);
            send(WM_ACTIVATE, 1);
            assert_eq!(caption(hwnd), Some(true), "nothing done inside the moment");
            assert_eq!(run_checks(hwnd), 1, "one check, once the person let go");
            assert_eq!(caption(hwnd), Some(false), "worked out again");
            assert_eq!(run_checks(hwnd), 0, "and nothing more queued by it");
            assert!(!CHECK_QUEUED.get());
            // Asked for Windows' own: a check queued before is let go without acting.
            send(WM_ACTIVATE, 1);
            LAYOUT.set(Layout { enabled: false, ..LAYOUT.get() });
            reframe();
            assert_eq!(caption(hwnd), Some(true));
            assert_eq!(run_checks(hwnd), 1);
            assert_eq!(caption(hwnd), Some(true), "Windows' own left alone");
            assert!(!CHECK_QUEUED.get());
            uninstall();
            let _ = DestroyWindow(hwnd);
        }
    }

    /// C68 F1, on Windows itself: a check posted before a drag (an activation as the drag
    /// begins) and dispatched inside Windows' move loop does no frame work; nor does any other
    /// working out then; the drag's check comes when the person lets go.
    #[test]
    fn a_check_posted_before_a_drag_does_nothing_inside_it() {
        unsafe {
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("frame test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                0, 0, 400, 300, None, None, None, None).expect("a window");
            assert!(SetWindowSubclass(hwnd, Some(on_message), SUBCLASS, 0).as_bool());
            WINDOW.set(hwnd.0 as isize);
            LAYOUT.set(Layout { enabled: true, ..LAYOUT.get() });
            assert_eq!(caption(hwnd), Some(true));
            let send = |message, wparam| SendMessageW(hwnd, message, Some(WPARAM(wparam)), Some(LPARAM(0)));
            send(WM_ACTIVATE, 1);
            send(WM_ENTERSIZEMOVE, 0);
            assert_eq!(run_checks(hwnd), 1, "the activation's check, dispatched inside the loop");
            assert_eq!(caption(hwnd), Some(true), "no frame work inside the drag");
            assert!(!CHECK_QUEUED.get(), "and it is let go");
            assert!(!reframe(), "nor any other working out (the late takeover's)");
            assert_eq!(caption(hwnd), Some(true));
            send(WM_EXITSIZEMOVE, 0);
            assert_eq!(run_checks(hwnd), 1, "the drag's check, once let go");
            assert_eq!(caption(hwnd), Some(false));
            set_enabled(false);
            uninstall();
            let _ = DestroyWindow(hwnd);
        }
    }

    thread_local! { static SEEN_MOVING: Cell<Option<bool>> = const { Cell::new(None) }; }

    unsafe extern "system" fn in_loop(hwnd: HWND, _message: u32, id: usize, _time: u32) {
        if SEEN_MOVING.get().is_none() {
            SEEN_MOVING.set(Some(moving()));
            let _ = unsafe { PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(0x1b), LPARAM(0)) };
        } else {
            let _ = unsafe { KillTimer(Some(hwnd), id) };
            unsafe { PostQuitMessage(0) };
        }
    }

    /// C68 F1, on Windows itself: a move loop that began before the watcher was on (its enter
    /// message missed) is told by Windows' own state.
    #[test]
    fn a_move_loop_the_watcher_missed_is_told_by_windows() {
        unsafe {
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("frame test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                0, 0, 400, 300, None, None, None, None).expect("a window");
            assert!(!moving());
            SetTimer(Some(hwnd), 1, 100, Some(in_loop));
            SendMessageW(hwnd, WM_SYSCOMMAND, Some(WPARAM(SC_MOVE as usize)), Some(LPARAM(0)));
            assert_eq!(SEEN_MOVING.get(), Some(true), "inside Windows' move loop");
            let _ = KillTimer(Some(hwnd), 1);
            let _ = DestroyWindow(hwnd);
        }
    }

    /// C68 F4, on Windows itself: with the check's message refused (id 0), nothing is posted
    /// and WM_NULL is not taken for a check.
    #[test]
    fn a_refused_message_id_is_never_taken_for_wm_null() {
        unsafe {
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("frame test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                0, 0, 400, 300, None, None, None, None).expect("a window");
            assert!(SetWindowSubclass(hwnd, Some(on_message), SUBCLASS, 0).as_bool());
            WINDOW.set(hwnd.0 as isize);
            LAYOUT.set(Layout { enabled: true, ..LAYOUT.get() });
            CHECK_MESSAGE.set(Some(0));
            CHECK_QUEUED.set(true);
            SendMessageW(hwnd, WM_NULL, Some(WPARAM(0)), Some(LPARAM(0)));
            assert!(CHECK_QUEUED.get(), "WM_NULL is not a check");
            assert_eq!(caption(hwnd), Some(true));
            CHECK_QUEUED.set(false);
            SendMessageW(hwnd, WM_ACTIVATE, Some(WPARAM(1)), Some(LPARAM(0)));
            assert!(!CHECK_QUEUED.get(), "nothing posted");
            let mut msg = MSG::default();
            assert!(!PeekMessageW(&mut msg, Some(hwnd), WM_NULL, WM_NULL, PM_REMOVE).as_bool() || msg.message != WM_NULL);
            LAYOUT.set(Layout { enabled: false, ..LAYOUT.get() });
            uninstall();
            let _ = DestroyWindow(hwnd);
        }
    }

    /// C68 S1, on Windows itself: while not taken over, a moment's check that didn't work the
    /// frame out (a drag, or within a second of the last working out, whoever made it) leaves
    /// its moment free to try; one that did holds the tries back for a second.
    #[test]
    fn a_check_that_did_not_run_leaves_its_moment_free() {
        unsafe {
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("frame test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                0, 0, 400, 300, None, None, None, None).expect("a window");
            assert!(SetWindowSubclass(hwnd, Some(on_message), SUBCLASS, 0).as_bool());
            WINDOW.set(hwnd.0 as isize);
            LAYOUT.set(Layout { enabled: true, ..LAYOUT.get() });
            assert_eq!(caption(hwnd), Some(true));
            SIZING.set(true);
            check_frame(hwnd, Moment::Activated);
            SIZING.set(false);
            assert_eq!(caption(hwnd), Some(true), "not in a drag");
            assert!(CAME_BACK.with_borrow(|came| !came.gave_up(Moment::Activated)), "free to try after the drag");
            TAKEOVER.with_borrow_mut(|takeover| drop(takeover.reframed(now_ms(), false)));
            check_frame(hwnd, Moment::Activated);
            assert_eq!(caption(hwnd), Some(true), "held back by the tries' working out");
            assert!(CAME_BACK.with_borrow(|came| !came.gave_up(Moment::Activated)), "free to try after the limit");
            TAKEOVER.set(Takeover::default());
            check_frame(hwnd, Moment::Activated);
            assert_eq!(caption(hwnd), Some(false), "worked out once due");
            assert!(!TAKEOVER.with_borrow(|takeover| takeover.try_may_reframe(now_ms())), "and that holds the tries back");
            set_enabled(false);
            uninstall();
            let _ = DestroyWindow(hwnd);
        }
    }
}
