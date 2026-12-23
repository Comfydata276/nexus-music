//! The Jam this person joins, on somebody else's PC and maybe on somebody else's server: where
//! the rules (`nexus_core::nexus::jam::joined`) are kept, the thread that takes their turns, and
//! the lines they speak on. Nothing is decided here, nothing is written to disk, and nothing of
//! it, not even that there is one, is traced.
//!
//! The rules are kept behind one lock, taken for moments only. What a line hears is dealt with
//! whatever the window is doing (dragged, minimised, in the tray), and the window is told only
//! when there is something else to paint.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

/// Where a press goes, for those that play and so do not name the server's component themselves.
pub(crate) use nexus_core::nexus::jam::joined::aims;
use nexus_core::nexus::jam::joined::shown::{Press, Shown};
use nexus_core::nexus::jam::joined::{Do, Heard, Joined};

use crate::controller::post;
#[cfg(not(test))]
use crate::nexus::GuestLine;

/// Whether this build has it at all. **Off, unless a build says otherwise**, until all of it is
/// accepted (JAM-W1): with it off nothing below is ever reached, and nothing in the window leads
/// here. A value compiled in decides alone, and `scripts/package-windows` always compiles one:
/// `0`, or `1` with `--jam-guest`, which neither release script knows. A build made for walking
/// with nothing compiled in reads the same name when it runs.
pub(crate) fn offered() -> bool {
    #[cfg(test)]
    if let Some(told) = stage::OFFERED.with(std::cell::Cell::get) {
        return told;
    }
    static ON: LazyLock<bool> = LazyLock::new(|| switched_on(option_env!("NEXUS_MUSIC_JAM_GUEST"), cfg!(feature = "one-host-walk"), std::env::var("NEXUS_MUSIC_JAM_GUEST").ok().as_deref()));
    *ON
}

fn switched_on(built: Option<&str>, walking: bool, run: Option<&str>) -> bool {
    match built {
        Some(built) => built == "1",
        None => walking && run == Some("1"),
    }
}

struct Desk {
    rules: Joined,
    lines: HashMap<u64, Speaks>,
    shown: Arc<Shown>,
    /// The window has not been told of `shown`.
    news: bool,
    /// Another account's, or nobody's: what a line of the last one still says is not for this.
    turn: u64,
}

/// In a test, what was said and whether it was closed.
#[cfg(not(test))]
type Speaks = GuestLine;
#[cfg(test)]
type Speaks = stage::Line;

static DESK: Mutex<Option<Desk>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();

fn desk() -> MutexGuard<'static, Option<Desk>> {
    DESK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Only ever goes forward, and counts the time asleep: the rules hold a Clear and a Play now to
/// half a minute by it.
pub(crate) fn now() -> u64 {
    let now = crate::nexus::link_now_ms();
    #[cfg(test)]
    let now = now + stage::AHEAD.load(std::sync::atomic::Ordering::Relaxed);
    now
}

impl Desk {
    fn new(turn: u64) -> Self {
        let rules = Joined::new(|bytes| getrandom::fill(bytes).is_ok());
        let shown = Arc::new(rules.shown());
        Self { rules, lines: HashMap::new(), shown, news: true, turn }
    }

    fn does(&mut self, mut todo: Vec<Do>) {
        while !todo.is_empty() {
            let mut more = Vec::new();
            for what in todo {
                match what {
                    Do::Open { line, link } => {
                        let turn = self.turn;
                        match Speaks::open(&link, move |it| heard(turn, line, it)) {
                            Some(speaks) => { self.lines.insert(line, speaks); }
                            None => more.extend(self.rules.line(line, Heard::Closed, now())),
                        }
                    }
                    // (One that cannot take it any more says by itself that it is gone.)
                    Do::Send { line, text } => { self.lines.get(&line).map(|speaks| speaks.say(text)); }
                    Do::Close { line } => { self.lines.remove(&line); }
                }
            }
            todo = more;
        }
        let shown = self.rules.shown();
        if *self.shown != shown {
            (self.shown, self.news) = (Arc::new(shown), true);
        }
        WAKE.notify_one();
    }
}

fn turn(turn: impl FnOnce(&mut Joined, u64) -> Vec<Do>) {
    if let Some(desk) = desk().as_mut() {
        let todo = turn(&mut desk.rules, now());
        desk.does(todo);
    }
}

/// From a line's own thread.
fn heard(of: u64, line: u64, it: Heard<'_>) {
    if let Some(desk) = desk().as_mut().filter(|desk| desk.turn == of) {
        if matches!(it, Heard::Closed | Heard::Refused(_)) {
            desk.lines.remove(&line);
        }
        let todo = desk.rules.line(line, it, now());
        desk.does(todo);
    }
}

fn run() {
    let mut slot = desk();
    loop {
        let Some(desk) = slot.as_mut() else {
            slot = WAKE.wait(slot).unwrap_or_else(|poisoned| poisoned.into_inner());
            continue;
        };
        let now = now();
        if desk.rules.due().is_some_and(|due| due <= now) {
            let todo = desk.rules.tick(now);
            desk.does(todo);
        }
        if std::mem::take(&mut desk.news) {
            drop(slot);
            post(|ctl| ctl.guest_show());
            slot = self::desk();
            continue;
        }
        slot = match desk.rules.due() {
            Some(due) => WAKE.wait_timeout(slot, Duration::from_millis(due.saturating_sub(now).clamp(1, 60_000))).unwrap_or_else(|poisoned| poisoned.into_inner()).0,
            None => WAKE.wait(slot).unwrap_or_else(|poisoned| poisoned.into_inner()),
        };
    }
}

// ---- the window ------------------------------------------------------------------------------------


/// Who is signed in now, by their name (never their email address); None: nobody. Another person
/// begins with nothing of the last: they left whatever Jam that one was in, and neither its link
/// nor the name used there is on the page.
pub(crate) fn account(name: Option<&str>) {
    if !offered() {
        return;
    }
    part();
    static THREAD: LazyLock<bool> = LazyLock::new(|| cfg!(test) || std::thread::Builder::new().name("nexus-jam-guests".into()).spawn(run).is_ok());
    let mut slot = desk();
    // (With nobody to take their turns there are no rules, and Join does nothing.)
    let turn = slot.as_ref().map_or(0, |desk| desk.turn) + 1;
    *slot = LazyLock::force(&THREAD).then(|| Desk::new(turn));
    if let Some(desk) = slot.as_mut() {
        desk.rules.account(name.unwrap_or_default());
        desk.does(Vec::new());
    }
}

pub(crate) fn press(press: Press) {
    turn(|rules, now| rules.press(press, now));
}

/// Out of any Jam at once: another account, or no line at all, is next.
pub(crate) fn part() {
    turn(|rules, now| rules.part(now));
}

pub(crate) fn shown() -> Arc<Shown> {
    desk().as_ref().map(|desk| desk.shown.clone()).unwrap_or_default()
}

/// Waits, a moment at most, until a goodbye has gone: what comes next cuts every line.
pub(crate) fn wait_until_said() {
    #[cfg(not(test))]
    crate::nexus::guests_said_goodbye(Duration::from_millis(250));
}

/// The rules with a test in the place of the line: it hears what is said, answers, and moves the
/// time on.
#[cfg(test)]
pub(crate) mod stage {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) static AHEAD: AtomicU64 = AtomicU64::new(0);
    static SOCKETS: Mutex<Vec<Socket>> = Mutex::new(Vec::new());

    thread_local! {
        pub(super) static OFFERED: Cell<Option<bool>> = const { Cell::new(None) };
    }

    pub(crate) struct Socket {
        pub said: Vec<String>,
        pub closed: bool,
        heard: Arc<dyn Fn(Heard<'_>) + Send + Sync>,
    }

    pub(crate) struct Line(usize);

    impl Line {
        pub(super) fn open(_: &nexus_core::nexus::jam::ids::Link, heard: impl Fn(Heard<'_>) + Send + Sync + 'static) -> Option<Self> {
            let mut sockets = SOCKETS.lock().unwrap();
            sockets.push(Socket { said: Vec::new(), closed: false, heard: Arc::new(heard) });
            Some(Self(sockets.len() - 1))
        }

        pub(super) fn say(&self, text: String) -> bool {
            SOCKETS.lock().unwrap()[self.0].said.push(text);
            true
        }
    }

    impl Drop for Line {
        fn drop(&mut self) {
            if let Some(socket) = SOCKETS.lock().unwrap().get_mut(self.0) {
                socket.closed = true;
            }
        }
    }

    /// Held with the window's loop, which is one test's at a time: so are the rules.
    pub(crate) struct Stage;

    pub(crate) fn set() -> Stage {
        OFFERED.set(Some(true));
        SOCKETS.lock().unwrap().clear();
        Stage
    }

    pub(crate) fn shut() -> Stage {
        OFFERED.set(Some(false));
        Stage
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            *desk() = None;
            OFFERED.set(None);
        }
    }

    /// The newest line's.
    pub(crate) fn hears(it: Heard<'_>) {
        let heard = SOCKETS.lock().unwrap().last().expect("a line").heard.clone();
        heard(it);
    }

    pub(crate) fn sockets<T>(look: impl FnOnce(&[Socket]) -> T) -> T {
        look(&SOCKETS.lock().unwrap())
    }

    /// The time goes by, and the rules take each of their turns in it.
    pub(crate) fn later(ms: u64) {
        let until = now() + ms;
        loop {
            // (Looked at by itself: the lock is let go before the turn takes it.)
            let due = desk().as_ref().and_then(|desk| desk.rules.due()).filter(|due| *due <= until);
            let Some(due) = due else { break };
            AHEAD.fetch_add(due.saturating_sub(now()), Ordering::Relaxed);
            turn(|rules, now| rules.tick(now));
        }
        AHEAD.fetch_add(until.saturating_sub(now()), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Until JAM-W1 is accepted whole. The scripts that make what people install are read, so that
    /// a build with it cannot be made by them without this failing.
    #[test]
    fn no_build_has_it_that_does_not_ask_for_it() {
        assert!(!offered(), "an ordinary build");
        for (built, walking, run, has) in [
            (None, false, Some("1"), false), (None, true, None, false), (None, true, Some("1"), true), (Some("0"), true, Some("1"), false), (Some(""), true, Some("1"), false),
            (Some("1"), false, None, true),
        ] {
            assert_eq!(switched_on(built, walking, run), has, "{built:?} {walking} {run:?}");
        }
        let package = include_str!("../scripts/package-windows");
        assert!(package.contains("jam_guest=0") && package.contains("-e NEXUS_MUSIC_JAM_GUEST=$jam_guest"));
        for release in [include_str!("../scripts/release"), include_str!("../scripts/release-beta")] {
            assert!(!release.contains("jam-guest") && !release.contains("JAM_GUEST"));
        }
    }
}
