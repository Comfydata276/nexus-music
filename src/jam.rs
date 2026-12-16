//! The Jam this app hosts: where the rules (`nexus_core::nexus::jam::host`) are kept, the thread
//! that takes their turns, and the line they speak on. Nothing is decided here.
//!
//! There is nothing of it at all, no thread, no state, no message, until the account's server has
//! opened this device's line for Jams, which it does only if it offers them and was asked.
//!
//! The rules are kept behind one lock, taken for moments only, and never while anything of the
//! Nexus component is called: that calls in here under its own lock. So what the line hears is
//! dealt with whatever the window is doing (dragged, minimised, behind a question), and only a
//! change to the queue waits for the window's thread, which asks [`edits`] at that moment
//! whether it is still to be made. Nothing of a Jam is ever written to disk or traced.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use nexus_core::nexus::client::{HostLineEvent, LineEvent, LineId};
use nexus_core::nexus::jam::app::{FromHost, Playing, ToHost};
use nexus_core::nexus::jam::host::{Carry, Do, Host, Measure, Queue, Seat, ends::Event};
use nexus_core::nexus::jam::ids::{Pixels, SongId};
use nexus_core::nexus::jam::text::Query;
use nexus_core::nexus::line::{ClientFrame, Envelope};

use crate::controller::post;
use crate::subsonic::Song;

/// The line is asked for a turn at most this often while what there is to say has not gone.
const ASK_AGAIN_MS: u64 = 100;
/// How many of the index's answers are looked through for the ten a guest may be shown.
const LOOK_THROUGH: usize = 60;

struct Desk {
    host: Host,
    line: Option<LineId>,
    /// What the rules want done and nobody has taken up yet.
    todo: Vec<Do>,
    /// Something happened that the window may show.
    news: bool,
    asked: u64,
    /// The line's worker has a message of the Jam's in hand.
    writing: bool,
}

static DESK: Mutex<Option<Desk>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();
/// A message of the Jam's has been written, or there is no line for any.
static WRITTEN: Condvar = Condvar::new();
/// A Jam is on, or being started: what the player does is told to the rules.
static ON: AtomicBool = AtomicBool::new(false);

fn desk() -> MutexGuard<'static, Option<Desk>> {
    DESK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The clock the rules are told of, and whatever is measured for them.
pub(crate) fn now() -> u64 {
    let now = crate::nexus::link_now_ms();
    #[cfg(test)]
    let now = now + stage::AHEAD.load(Ordering::Relaxed);
    now
}

impl Desk {
    fn turn<T>(&mut self, turn: impl FnOnce(&mut Host, u64, &mut Vec<Do>) -> T) -> T {
        let Self { host, todo, .. } = self;
        let it = turn(host, now(), todo);
        self.news = true;
        ON.store(self.host.is_on() || self.host.is_starting(), Ordering::Release);
        WAKE.notify_one();
        it
    }
}

/// One turn of the rules, if there are any.
fn turn<T>(turn: impl FnOnce(&mut Host, u64, &mut Vec<Do>) -> T) -> Option<T> {
    desk().as_mut().map(|desk| desk.turn(turn))
}

pub(crate) fn is_on() -> bool {
    ON.load(Ordering::Acquire)
}

// ---- the line (called under the Nexus component's lock) --------------------------------------------

/// The server opened this line for Jams, and it is judged. **This is the one place that makes a
/// desk or the thread**: with a server that offers no Jams no line is opened for them, so it is
/// never reached and everything else here finds nothing. No test says so of the app as it runs
/// (here the thread is not started, and a test has no server); it is to be read, by whoever adds
/// another.
pub(crate) fn opened(line: LineId) {
    let index = crate::search::numbered().map(|(number, _)| number);
    let mut slot = desk();
    let fresh = slot.is_none();
    let desk = slot.get_or_insert_with(|| Desk {
        host: Host::new(|bytes| getrandom::fill(bytes).is_ok()), line: None, todo: Vec::new(), news: false, asked: 0, writing: false,
    });
    desk.line = Some(line);
    desk.turn(|host, now, todo| {
        host.indexed(index);
        todo.extend(host.connected(now));
    });
    // (A test takes the turns itself.)
    if fresh && !cfg!(test) && std::thread::Builder::new().name("nexus-jam".into()).spawn(run).is_err() {
        // With nobody to take its turns there is no hosting here.
        *slot = None;
        ON.store(false, Ordering::Release);
    }
}

pub(crate) fn heard(line: LineId, said: ToHost) {
    if let Some(desk) = desk().as_mut().filter(|desk| desk.line == Some(line)) {
        desk.turn(|host, now, todo| todo.extend(host.told(said, now)));
    }
}

pub(crate) fn closed(line: LineId) {
    if let Some(desk) = desk().as_mut().filter(|desk| desk.line == Some(line)) {
        (desk.line, desk.writing) = (None, false);
        desk.turn(|host, now, todo| todo.extend(host.disconnected(now)));
        WRITTEN.notify_all();
    }
}

// ---- the line's worker -----------------------------------------------------------------------------

/// What the Jam has to say now on this line, for the worker to write at once.
pub(crate) fn next(line: LineId) -> Option<String> {
    let body = say(line)?.encode().ok()?;
    let frame = ClientFrame::Jam(Envelope::new(&body).ok()?).encode().ok()?;
    String::from_utf8(frame.bytes().to_vec()).ok()
}

fn say(line: LineId) -> Option<FromHost> {
    let mut slot = desk();
    let desk = slot.as_mut().filter(|desk| desk.line == Some(line))?;
    desk.asked = 0;
    WAKE.notify_one();
    let said = desk.host.next(now());
    desk.writing = said.is_some();
    said
}

/// What [`next`] gave is on its way to the server.
pub(crate) fn written(line: LineId) {
    if let Some(desk) = desk().as_mut().filter(|desk| desk.line == Some(line)) {
        desk.writing = false;
        WRITTEN.notify_all();
    }
}

/// A message of the line's own went. The rules count them all.
pub(crate) fn line_sent(line: LineId) {
    if let Some(desk) = desk().as_mut().filter(|desk| desk.line == Some(line)) {
        desk.host.line_sent(now());
    }
}

// ---- the thread ------------------------------------------------------------------------------------

fn run() {
    let mut slot = desk();
    while let Some(desk) = slot.as_mut() {
        let now = now();
        let late = desk.host.tick(now);
        desk.news |= !late.is_empty();
        desk.todo.extend(late);
        let (todo, news) = (std::mem::take(&mut desk.todo), std::mem::take(&mut desk.news));
        if news {
            ON.store(desk.host.is_on() || desk.host.is_starting(), Ordering::Release);
        }
        let due = desk.host.due(now);
        let ask = desk.line.filter(|_| due.is_some_and(|due| due <= now) && now >= desk.asked + ASK_AGAIN_MS);
        if ask.is_some() {
            desk.asked = now;
        }
        if news || ask.is_some() || !todo.is_empty() {
            drop(slot);
            todo.into_iter().for_each(perform);
            if news {
                post(|ctl| ctl.jam_show());
            }
            if let Some(line) = ask {
                crate::nexus::send_link(LineEvent::Host(HostLineEvent::Jam { line }));
            }
            slot = self::desk();
            continue;
        }
        slot = match due {
            Some(due) => {
                let wait = due.max(desk.asked + ASK_AGAIN_MS).saturating_sub(now).clamp(10, 60_000);
                WAKE.wait_timeout(slot, Duration::from_millis(wait)).unwrap_or_else(|poisoned| poisoned.into_inner()).0
            }
            None => WAKE.wait(slot).unwrap_or_else(|poisoned| poisoned.into_inner()),
        };
    }
}

fn perform(what: Do) {
    match what {
        Do::Search { query, text } => {
            let (index, songs) = search(&text).map_or((0, None), |(number, songs)| (number, Some(songs)));
            turn(|host, now, _| host.found(query, index, songs, now));
        }
        Do::Cover { song, art } => post(move |ctl| ctl.jam_cover(song, art)),
        what => post(move |ctl| ctl.jam_do(what)),
    }
}

/// Songs of this PC's copy of the library, in the order the app's own search would have them.
fn search(text: &Query) -> Option<(u64, Vec<Song>)> {
    let (number, index) = crate::search::numbered()?;
    Some((number, index.search(text.as_str(), &|_| false, 0, 0, LOOK_THROUGH).songs))
}

// ---- the window ------------------------------------------------------------------------------------

/// What the window shows of it.
#[derive(Clone, PartialEq, Eq, Default)]
pub(crate) struct Shown {
    pub on: bool,
    pub starting: bool,
    pub away: bool,
    pub waiting: bool,
    pub changing: bool,
    pub link: Option<String>,
    /// Number, name, and whether they are there now.
    pub people: Vec<(u64, String, bool)>,
    pub picks: Vec<Pick>,
    /// Who asked for the song that plays.
    pub asked_for: Option<String>,
    /// Whole minutes left of the twelve hours, and of the quiet if it is quiet.
    pub lasts_min: u64,
    pub quiet_min: Option<u64>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Pick {
    pub pick: SongId,
    pub title: String,
    pub artist: String,
    pub by: String,
}

/// None: this server has not opened a line for Jams in this run of the app.
pub(crate) fn shown() -> Option<Shown> {
    let slot = desk();
    let host = &slot.as_ref()?.host;
    let people = host.people();
    // Two of one name are told apart by the order they came in.
    let named = |number: u64, name: &str| {
        let twin = people.iter().any(|person| person.participant != number && person.name.as_str() == name);
        if twin { format!("{name} ({number})") } else { name.to_owned() }
    };
    let who = |number: u64, name: Option<&str>| name.map_or_else(|| format!("Guest {number}"), |name| named(number, name));
    let (lasts, quiet) = host.left(now()).unwrap_or_default();
    Some(Shown {
        on: host.is_on(),
        starting: host.is_starting(),
        away: host.is_away(),
        waiting: host.state() == Playing::Waiting,
        changing: host.state() == Playing::Changing,
        link: host.link().map(|link| link.text()),
        people: people.iter().map(|person| (person.participant, named(person.participant, person.name.as_str()), person.here)).collect(),
        picks: host.requests().into_iter().map(|row| Pick {
            pick: row.pick,
            title: row.title.as_str().to_owned(),
            artist: row.artist.as_str().to_owned(),
            by: who(row.participant, row.name.as_ref().map(|name| name.as_str())),
        }).collect(),
        asked_for: host.asked_for().map(|(number, name)| who(number, name.map(|name| name.as_str()))),
        lasts_min: lasts.div_ceil(60_000),
        quiet_min: quiet.map(|left| left.div_ceil(60_000)),
    })
}

/// A line is open for Jams, and judged.
pub(crate) fn has_line() -> bool {
    desk().as_ref().is_some_and(|desk| desk.line.is_some())
}

/// `recorded`: the server is to keep a history of it, which is settled here for as long as it
/// lasts.
pub(crate) fn start(queue: Queue, wants: bool, measure: Measure, seat: Seat, recorded: bool, steer: bool) {
    turn(|host, now, todo| {
        todo.extend(host.let_steer(steer, now));
        todo.extend(host.seated(seat, now));
        todo.extend(host.player(queue, wants, false, now));
        todo.extend(host.measured(measure, now));
        host.start(recorded, now);
    });
}

pub(crate) fn happened(event: Event) {
    let line = {
        let mut slot = desk();
        let Some(desk) = slot.as_mut() else { return };
        let says = desk.turn(|host, now, todo| {
            todo.extend(host.happened(event, now));
            host.due(now).is_some_and(|due| due <= now)
        });
        // (A turn with nothing to say in it would cost the line a place.)
        desk.line.filter(|_| says)
    };
    // The line may close behind this: its turn is asked for here, and not by the thread.
    if let Some(line) = line {
        crate::nexus::send_link(LineEvent::Host(HostLineEvent::Jam { line }));
    }
}

/// Waits, for a moment at most, until the word that the Jam is over is written: what comes next
/// cuts the line.
pub(crate) fn wait_until_said() {
    const A_MOMENT: Duration = Duration::from_millis(250);
    drop(WRITTEN.wait_timeout_while(desk(), A_MOMENT, |desk| {
        desk.as_ref().is_some_and(|desk| desk.line.is_some() && (desk.writing || desk.host.is_ending()))
    }));
}

/// The library's index is another one, or gone.
pub(crate) fn indexed(index: Option<u64>) {
    turn(|host, _, _| host.indexed(index));
}

/// The host's "Guests can steer", whenever it changes.
pub(crate) fn let_steer(on: bool) {
    turn(|host, now, todo| todo.extend(host.let_steer(on, now)));
}

pub(crate) fn seated(seat: Seat) {
    if is_on() {
        turn(|host, now, todo| todo.extend(host.seated(seat, now)));
    }
}

/// `whole`: this queue took the place of another, with what [`carry`] gave.
pub(crate) fn player(queue: Queue, whole: bool, wants: bool, changing: bool) {
    turn(|host, now, todo| {
        if whole {
            todo.extend(host.carried(queue.clone(), wants, now));
        }
        todo.extend(host.player(queue, wants, changing, now));
    });
}

pub(crate) fn measured(measure: Measure) {
    if let Some(desk) = desk().as_mut() {
        // (Four times a second, and it is seldom news: the window is not woken for it.)
        let now = now();
        let todo = desk.host.measured(measure, now);
        desk.todo.extend(todo);
        if !desk.todo.is_empty() || desk.host.due(now).is_some_and(|due| due <= now) {
            WAKE.notify_one();
        }
    }
}

pub(crate) fn carry(first: &Song) -> Option<Carry> {
    is_on().then(|| desk().as_ref().map(|desk| desk.host.carry(first))).flatten()
}

/// Whether this edit may be made now, by the rules' own check of the player as it is; if not,
/// what to answer (an edit already answered is told nothing more).
pub(crate) fn checks(edit: u64) -> Result<(), nexus_core::nexus::jam::app::WhyNot> {
    desk().as_ref().map_or(Err(nexus_core::nexus::jam::app::WhyNot::Expired), |desk| desk.host.checks(edit, now()))
}

pub(crate) fn edited(edit: u64, did: Result<(), nexus_core::nexus::jam::app::WhyNot>, queue: Queue) {
    turn(|host, now, todo| todo.extend(host.edited(edit, did, queue, now)));
}

pub(crate) fn pixels(song: SongId, pixels: Pixels) {
    turn(|host, _, _| host.pixels(song, pixels));
}

pub(crate) fn remove(participant: u64) {
    turn(|host, now, _| host.remove(participant, now));
}

pub(crate) fn replace_link() {
    turn(|host, now, _| host.replace_link(now));
}

pub(crate) fn clear(pick: SongId) {
    turn(|host, now, todo| todo.extend(host.clear(pick, now)));
}

/// What playing this waiting request is now, if it still waits.
pub(crate) fn play(pick: SongId) -> Option<Do> {
    turn(|host, _, _| host.play(pick)).flatten()
}

/// A Jam at the window with a test in the server's place: the rules' turns, the line's and the
/// clock are its own.
#[cfg(test)]
pub(crate) mod stage {
    use super::*;
    use std::sync::atomic::AtomicU64;

    pub(super) static AHEAD: AtomicU64 = AtomicU64::new(0);
    pub(crate) const LINE: LineId = LineId { account_generation: 1, line_generation: 1 };

    /// Held with the window's loop, which is one test's at a time: so is the desk.
    pub(crate) struct Stage;

    impl Drop for Stage {
        fn drop(&mut self) {
            *desk() = None;
            ON.store(false, Ordering::Release);
        }
    }

    pub(crate) fn set() -> Stage {
        opened(LINE);
        indexed(Some(1));
        Stage
    }

    /// The time goes by with nobody at the window.
    pub(crate) fn later(ms: u64) {
        AHEAD.fetch_add(ms, Ordering::Relaxed);
    }

    /// `ms` later everything due is done: what the rules want at the window, what they look for
    /// in `library`, and what they say, which comes back.
    pub(crate) fn pass(ctl: &std::rc::Rc<crate::controller::Controller>, library: &[Song], ms: u64) -> Vec<FromHost> {
        let mut said = Vec::new();
        for step in 0..=ms / 50 {
            if step > 0 {
                AHEAD.fetch_add(50, Ordering::Relaxed);
            }
            loop {
                let late = turn(|host, now, _| host.tick(now)).unwrap_or_default();
                let todo: Vec<Do> = desk().as_mut().map(|desk| desk.todo.drain(..).collect()).unwrap_or_default();
                let mut still = true;
                for what in late.into_iter().chain(todo) {
                    still = false;
                    match what {
                        Do::Search { query, text } => {
                            let words = text.as_str().to_lowercase();
                            let songs = library.iter().filter(|song| song.title.to_lowercase().contains(&words)).cloned().collect();
                            turn(|host, now, _| host.found(query, 1, Some(songs), now));
                        }
                        Do::Cover { song, .. } => pixels(song, Pixels::new(&[7; Pixels::BYTES])),
                        what => ctl.jam_do(what),
                    }
                }
                while let Some(word) = say(LINE) {
                    still = false;
                    said.push(word);
                }
                if still {
                    break;
                }
            }
        }
        ctl.jam_show();
        said
    }
}
