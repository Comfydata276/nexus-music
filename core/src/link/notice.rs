//! C36: the notices linking says (`LiveEffect::Say`), as core records them and as both apps
//! keep them: what kind each is, what it is about, why a refusal was a refusal, and how long
//! it lasts. The words shown are unchanged; this is beside them.
//!
//! - [`Said`] is what core said and why: the app asks the device for it with
//!   `LiveDevice::said(words)` when a `Say` arrives.
//! - [`Notes`] is the notice at the foot of Connect and its life (W27's rules, moved here from
//!   the Windows app so that the phone keeps the same): read for 3 s and 80 ms a character
//!   (8 to 20 s) once shown; gone sooner when what it speaks of changes; a move in progress
//!   lasts until the move ends.

use crate::nexus::account::DeviceId;

use super::message::Why;

/// What a notice is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    /// Something that just happened: read, then gone (or gone sooner when what it speaks of
    /// changes).
    Happened,
    /// A move in progress ("Moving what's playing to …"): it lasts until the move's outcome is
    /// said, and at most until a move must have ended.
    Moving,
}

/// Who decided that something asked of another device did not happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusedBy {
    /// The other device answered, and said why.
    Device,
    /// The server: it could not deliver to the other device.
    Server,
    /// This device: a time limit here ran out, or the other device's answer did not prove what
    /// was asked.
    Here,
}

/// Why a refusal was a refusal: who decided it, and a fixed word for its cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Reason {
    pub by: RefusedBy,
    /// One of: the other device's stated cause (`changed`, `busy`, `late`, `invalid`, `cannot`,
    /// `nothing`, `not-host`, `empty`); the server's (`not-delivered`); or this device's
    /// (`no-answer`: no answer in time, and the other device changed or could not be looked
    /// at; `already-so`: it answered that it was already so, which does not prove a move;
    /// `started-late`: it started after this device could stop by itself; `this-changed`:
    /// something else was chosen here meanwhile; `kept-playing`: this device did not stop).
    /// F16's, for "This computer" on a one-host PC: `timed-out` (its own ten seconds ran out
    /// before the queue came), `not-live`, `no-host`, `incompatible`, `queue-full`; with the
    /// server's `device-gone` and this device's `moved-elsewhere`.
    /// The full list, with every sentence a move can end in, is in C36's report.
    pub cause: &'static str,
}

impl Reason {
    /// The other device's stated cause.
    pub fn device(why: Why) -> Self {
        Reason { by: RefusedBy::Device, cause: why_word(why) }
    }

    /// The other device's own state, as it sent it (busy, not playing, an empty queue, no state
    /// at all): its fact, read here.
    pub fn device_state(cause: &'static str) -> Self {
        Reason { by: RefusedBy::Device, cause }
    }

    pub fn server(cause: &'static str) -> Self {
        Reason { by: RefusedBy::Server, cause }
    }

    pub fn here(cause: &'static str) -> Self {
        Reason { by: RefusedBy::Here, cause }
    }
}

/// The fixed word for a refusal's stated cause.
pub fn why_word(why: Why) -> &'static str {
    match why {
        Why::Changed => "changed",
        Why::Busy => "busy",
        Why::Late => "late",
        Why::Invalid => "invalid",
        Why::Cannot => "cannot",
        Why::Nothing => "nothing",
        Why::NotHost => "not-host",
        Why::Empty => "empty",
    }
}

/// A notice core said: its words (exactly as shown), its kind, the device it is about, and,
/// for a refusal, its reason.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Said {
    pub words: String,
    pub kind: NoticeKind,
    /// The device it speaks of, when it speaks of one.
    pub about: Option<DeviceId>,
    /// The device's name as the notice gives it (as Connect shows it).
    pub name: String,
    pub reason: Option<Reason>,
    /// The one-host PC already paints these words under the player controls.
    #[serde(skip)]
    pub in_host_view: bool,
    /// A take's end that says nothing was moved (F16 M6): untrue once this device plays.
    #[serde(skip)]
    pub take_end: bool,
    /// Says this device now plays (core's `words::took` and its kin; F16 M6).
    #[serde(skip)]
    pub plays_here: bool,
}

impl Said {
    /// A notice core said with nothing more recorded: its kind is read from its words, and
    /// what it is about is found from them by the app (the longest name in its list).
    pub fn plain(words: &str) -> Said {
        Said {
            words: words.to_owned(),
            kind: if is_moving(words) { NoticeKind::Moving } else { NoticeKind::Happened },
            about: None,
            name: String::new(),
            reason: None,
            in_host_view: false,
            take_end: false,
            plays_here: false,
        }
    }

    /// One line for a log: who refused, why, and of which device (by the name Connect shows).
    /// None for a notice that is not a refusal.
    pub fn refusal_line(&self) -> Option<String> {
        let reason = self.reason?;
        let by = match reason.by {
            RefusedBy::Device => "the other device",
            RefusedBy::Server => "the server",
            RefusedBy::Here => "this device",
        };
        // Escaped: a name set on another device (a quote, a newline) cannot add or bend a line
        // of a saved file (C36 review M3).
        let name = if self.name.is_empty() { "a device".to_owned() } else { format!("{:?}", self.name) };
        Some(format!("refused: {name}; decided by {by}; cause {}", reason.cause))
    }
}

/// F16 second and third closing rounds (M2, M4, M6): the link's press notice kept until it is
/// read, and the notices that came while it was shown. One place decides; the app only shows.
///
/// A notice with a reason is kept: no timer removes it. It goes only by being read (the app
/// says what counts: Connect closed after it was shown there, a press on it, the next press),
/// by a later notice with a reason about the same device, by a notice that says this device
/// now plays (`Said::plays_here`), or, for a take's end (`Said::take_end`), when this device
/// starts playing ([`KeptNotice::plays_here`]). Any other notice that comes meanwhile is not
/// lost: it waits, and when the kept one goes, the waiting notices are shown as one, in the
/// order they came, kept in its turn if any has a reason. A plain notice that has waited more
/// than [`PLAIN_WAITS_MS`] is old news and goes; at most [`MOST_WAITING`] wait, and one with a
/// reason is never the one that goes. After a press, that press's outcome is shown first.
#[derive(Debug, Default)]
pub struct KeptNotice {
    /// The notice kept until read, and the notices it is made of (each keeps its own marks:
    /// a take's end goes by its part when this device starts playing).
    shown: Option<(Said, Vec<Said>)>,
    /// What waits, each with when it came, as its parts (two may have been joined at the cap).
    waiting: Vec<(u64, Vec<Said>)>,
    /// A press read the kept notice: what waited is held back for that press's outcome, which
    /// is shown first, with them after it (or shown alone by `flush`).
    after_press: bool,
}

/// How long a plain notice (no reason) may wait behind a kept one before it is old news.
pub const PLAIN_WAITS_MS: u64 = 10_000;
/// How many notices may wait behind a kept one.
pub const MOST_WAITING: usize = 8;

impl KeptNotice {
    /// `said` arrives at `now_ms`. Some(notice): show it now (it is `said`, or `said` with those
    /// that were waiting). None: it waits behind the kept one.
    pub fn arrive(&mut self, said: &Said, now_ms: u64) -> Option<Said> {
        if let Some((kept, _)) = &self.shown {
            let same_device = said.reason.is_some() && said.about.is_some() && said.about == kept.about;
            if !same_device && !said.plays_here {
                self.wait(said, now_ms);
                return None;
            }
        }
        let waiting = self.take_waiting(now_ms);
        let all = if std::mem::take(&mut self.after_press) {
            std::iter::once(said.clone()).chain(waiting).collect()
        } else {
            waiting.into_iter().chain(std::iter::once(said.clone())).collect()
        };
        Some(self.show(all))
    }

    /// The kept notice was read (Connect closed after showing it, "OK"). Some(notice): the ones
    /// that waited, as one, to show now.
    pub fn read(&mut self, now_ms: u64) -> Option<Said> {
        self.shown.take()?;
        let waiting = self.take_waiting(now_ms);
        (!waiting.is_empty()).then(|| self.show(waiting))
    }

    /// A press read it: what waited is held for the press's outcome (shown first, then them),
    /// or for `flush` once the press has been handled and said nothing.
    pub fn read_by_press(&mut self) {
        if self.shown.take().is_some() && !self.waiting.is_empty() {
            self.after_press = true;
        }
    }

    /// The press has been handled: if its outcome was not said, what waited is shown now.
    pub fn flush(&mut self, now_ms: u64) -> Option<Said> {
        if !std::mem::take(&mut self.after_press) || self.shown.is_some() {
            return None;
        }
        let waiting = self.take_waiting(now_ms);
        (!waiting.is_empty()).then(|| self.show(waiting))
    }

    /// This device started playing (the player's own start, a typed signal: M6). A take's end
    /// ("nothing was moved") is no longer true: every take's end goes, shown, waiting or joined
    /// with others (M7), by its part. Some(next): what is shown changed, and `next` is to show
    /// now: the rest of the kept notice (kept still if it has a reason), or else what waited
    /// (None: nothing). None: what is shown did not change.
    pub fn plays_here(&mut self, now_ms: u64) -> Option<Option<Said>> {
        for (_, parts) in &mut self.waiting {
            parts.retain(|part| !part.take_end);
        }
        self.waiting.retain(|(_, parts)| !parts.is_empty());
        let (_, parts) = self.shown.take_if(|(_, parts)| parts.iter().any(|part| part.take_end))?;
        let rest: Vec<_> = parts.into_iter().filter(|part| !part.take_end).collect();
        if rest.iter().any(|part| part.reason.is_some()) {
            return Some(Some(self.show(rest)));
        }
        let all: Vec<_> = rest.into_iter().chain(self.take_waiting(now_ms)).collect();
        Some((!all.is_empty()).then(|| self.show(all)))
    }

    /// The notice kept until read, if one is shown.
    pub fn kept(&self) -> Option<&Said> {
        self.shown.as_ref().map(|(kept, _)| kept)
    }

    /// A change of account: nothing said under the last one is shown under the next.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn show(&mut self, all: Vec<Said>) -> Said {
        let show = joined(all.clone());
        self.shown = show.reason.is_some().then(|| (show.clone(), all));
        show
    }

    fn wait(&mut self, said: &Said, now_ms: u64) {
        if self.waiting.len() == MOST_WAITING {
            match self.waiting.iter().position(|(_, parts)| parts.iter().all(|said| said.reason.is_none())) {
                Some(oldest_plain) => { self.waiting.remove(oldest_plain); }
                None => {
                    // Eight with reasons: the oldest two become one message; none is lost.
                    let (at, mut first) = self.waiting.remove(0);
                    let (_, second) = self.waiting.remove(0);
                    first.extend(second);
                    self.waiting.insert(0, (at, first));
                }
            }
        }
        self.waiting.push((now_ms, vec![said.clone()]));
    }

    /// What waited, in order, without plain notices that have become old news.
    fn take_waiting(&mut self, now_ms: u64) -> Vec<Said> {
        std::mem::take(&mut self.waiting).into_iter()
            .filter(|(at, parts)| parts.iter().any(|said| said.reason.is_some()) || now_ms.saturating_sub(*at) <= PLAIN_WAITS_MS)
            .flat_map(|(_, parts)| parts).collect()
    }
}

/// Notices shown as one: their words in the order given; the last with a reason gives the
/// reason and the device (so the whole is kept until read if any part is). A take's end only
/// if every part is one; says this device plays if any part does.
fn joined(all: Vec<Said>) -> Said {
    let reasoned = all.iter().rposition(|said| said.reason.is_some()).unwrap_or(all.len() - 1);
    let words = all.iter().map(|said| said.words.as_str()).collect::<Vec<_>>().join(" ");
    let take_end = all.iter().all(|said| said.take_end);
    let plays_here = all.iter().any(|said| said.plays_here);
    let mut show = all[reasoned].clone();
    show.words = words;
    show.take_end = take_end;
    show.plays_here = plays_here;
    show
}

/// Whether `words` are core's "Moving what's playing to <device>…".
pub fn is_moving(words: &str) -> bool {
    let marked = super::words::moving("\u{0}");
    let (before, after) = marked.split_once('\u{0}').unwrap_or((marked.as_str(), ""));
    words.len() > before.len() + after.len() && words.starts_with(before) && words.ends_with(after)
}

/// How long a notice about something that just happened stays to be read: 3 s and 80 ms a
/// character, at least 8 s and at most 20 s. Counted from when it is first shown.
pub fn reading_ms(words: &str) -> u64 {
    (3_000 + 80 * words.chars().count() as u64).clamp(8_000, 20_000)
}

/// Changes within this long of a notice are the ones it reports (a move that just happened),
/// not news that makes it stale.
pub const NOTE_SETTLES_MS: u64 = 2_000;

/// The most a "Moving…" notice is kept with no outcome said: a move ends, one way or the
/// other, within `MOVE_MS`, and its outcome is said then (which replaces it).
pub const MOVING_AT_MOST_MS: u64 = super::moving::MOVE_MS + 5_000;

/// A device's line without the age core adds once its news is 50 s old ("Playing X (as of
/// 52 seconds ago)"), which changes every second while the device does not.
pub fn about_now(about: &str) -> &str {
    match about.rfind(" (as of ") {
        Some(at) if about.ends_with(" seconds ago)") => &about[..at],
        _ => about,
    }
}

/// A notice being kept, and what it was said about, to know when that has changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub serial: u64,
    pub said_ms: u64,
    /// The device it names, and that device's line in the list when it was said, without its
    /// age (`about_now`).
    pub about: Option<(u64, String)>,
    /// What this device's player showed when it was said: the song and whether it played.
    pub here: (String, bool),
    /// Shown: its reading time has begun.
    pub seen: bool,
    /// A move in progress, which lasts until the move ends.
    pub moving: bool,
    keep_until_read: bool,
}

/// What the app is to do about the notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteDo {
    /// Nothing changes.
    Keep,
    /// Show these words (already given) and, if any, run the timer: `(serial, ms)`.
    Timer(Option<(u64, u64)>),
    /// Take it away.
    Clear,
}

/// The notice and its life. The app only shows the words and runs the one timer this asks
/// for; every decision is here.
#[derive(Debug, Default)]
pub struct Notes {
    pub note: Option<Note>,
    pub serial: u64,
}

impl Notes {
    /// Core said `words`. `rows`: the list now, `(device, name, about)`; `here`: this
    /// device's song and whether it plays; `open`: whether the list is open to show it. The
    /// device it is about is the longest name in the list the words contain.
    pub fn say<'a>(&mut self, words: &str, rows: impl IntoIterator<Item = (u64, &'a str, &'a str)>, here: (&str, bool),
        open: bool, now_ms: u64) -> NoteDo {
        self.say_said(&Said::plain(words), rows, here, open, now_ms)
    }

    /// Core said `said`: as [`Notes::say`], with the device it is about taken from what core
    /// recorded when it did, and its kind.
    pub fn say_said<'a>(&mut self, said: &Said, rows: impl IntoIterator<Item = (u64, &'a str, &'a str)>, here: (&str, bool),
        open: bool, now_ms: u64) -> NoteDo {
        self.serial += 1;
        let words = said.words.as_str();
        let rows: Vec<_> = rows.into_iter().collect();
        let named = said.about.and_then(|device| rows.iter().find(|(id, _, _)| *id == device.get()))
            .map(|(device, _, about)| (*device, about_now(about).to_string()));
        let about = named.or_else(|| rows.iter().filter(|(_, name, _)| !name.is_empty() && words.contains(name))
            .max_by_key(|(_, name, _)| name.len())
            .map(|(device, _, about)| (*device, about_now(about).to_string())));
        let moving = said.kind == NoticeKind::Moving;
        self.note = Some(Note { serial: self.serial, said_ms: now_ms, about, here: (here.0.to_string(), here.1), seen: open, moving, keep_until_read: false });
        let ms = if moving { Some(MOVING_AT_MOST_MS) } else { open.then(|| reading_ms(words)) };
        NoteDo::Timer(ms.map(|ms| (self.serial, ms)))
    }

    /// The list was opened. A notice already read is not news; one said while it was closed
    /// is shown now, and its reading time begins.
    pub fn opened(&mut self, words: &str) -> NoteDo {
        let Some(note) = self.note.as_mut() else { return NoteDo::Keep };
        if note.moving {
            return NoteDo::Keep;
        }
        if note.seen {
            self.note = None;
            return NoteDo::Clear;
        }
        note.seen = true;
        if note.keep_until_read {
            // Kept until read (F16 M2): shown now, and no timer is to end it.
            return NoteDo::Timer(None);
        }
        NoteDo::Timer(Some((note.serial, reading_ms(words))))
    }

    /// The timer of notice `serial` ran out. A notice kept until read stays (F16 M2).
    pub fn ran_out(&mut self, serial: u64) -> NoteDo {
        if self.note.as_ref().is_some_and(|note| note.serial == serial && !note.keep_until_read) {
            self.note = None;
            NoteDo::Clear
        } else {
            NoteDo::Keep
        }
    }

    /// The list was closed. A notice kept until read that it showed has been read (F16 M2):
    /// it goes. Any other is left for `opened` and its timer, as before.
    pub fn closed(&mut self) -> NoteDo {
        if self.note.as_ref().is_some_and(|note| note.keep_until_read && note.seen) {
            self.note = None;
            NoteDo::Clear
        } else {
            NoteDo::Keep
        }
    }

    /// F16 closing round (S2): whether the notice shown is one kept until it is read.
    pub fn holds_until_read(&self) -> bool {
        self.note.as_ref().is_some_and(|note| note.keep_until_read)
    }

    /// A press outcome records what happened and remains true if the player moves.
    pub fn keep_until_read(&mut self) {
        if let Some(note) = &mut self.note {
            note.keep_until_read = true;
        }
    }

    /// The list or the player changed: the notice goes if what it speaks of has changed (a
    /// move in progress goes by its outcome instead).
    pub fn check<'a>(&mut self, rows: impl IntoIterator<Item = (u64, &'a str)>, here: (&str, bool), now_ms: u64) -> NoteDo {
        let Some(note) = &self.note else { return NoteDo::Keep };
        if note.moving || note.keep_until_read || now_ms.saturating_sub(note.said_ms) < NOTE_SETTLES_MS {
            return NoteDo::Keep;
        }
        let there = note.about.as_ref().is_some_and(|(device, then)| {
            rows.into_iter().find(|(id, _)| id == device).is_none_or(|(_, about)| about_now(about) != then)
        });
        let changed_here = note.here.0 != here.0 || (!note.here.1 && here.1);
        if there || changed_here {
            self.note = None;
            NoteDo::Clear
        } else {
            NoteDo::Keep
        }
    }

    /// Taken away by a press or a change of account.
    pub fn clear(&mut self) -> NoteDo {
        if self.note.take().is_some() { NoteDo::Clear } else { NoteDo::Keep }
    }
}

/// W27's cases, moved here with `Notes` from the Windows app (C36): the same calls and the same
/// answers, so the old and the new behaviour agree.
#[cfg(test)]
mod tests {
    /// F16 second closing round (M2): a notice kept until read is not removed by a timer. Its
    /// reading time runs out and it stays; it goes when it has been read (Connect opened again
    /// after it was shown there) or is taken by a press.
    #[test]
    fn a_notice_kept_until_read_outlasts_its_reading_time() {
        let mut notes = Notes::default();
        let mut kept = Said::plain("Pocket can't be reached, so nothing was moved.");
        kept.reason = Some(Reason::here("not-live"));
        let NoteDo::Timer(Some((serial, _))) = notes.say_said(&kept, [], ("", false), true, 0) else { panic!("a timer") };
        notes.keep_until_read();
        assert_eq!(notes.ran_out(serial), NoteDo::Keep, "kept: the timer alone does not remove it");
        assert!(notes.holds_until_read());
        assert_eq!(notes.opened(&kept.words), NoteDo::Clear, "read: shown, Connect closed, opened again");
        notes.say_said(&kept, [], ("", false), false, 10);
        notes.keep_until_read();
        assert_eq!(notes.opened(&kept.words), NoteDo::Timer(None), "said while closed: shown now, no timer to end it");
        assert_eq!(notes.clear(), NoteDo::Clear, "a press takes it");
    }

    /// F16 second closing round (M4): no outcome is dropped. A notice kept until read is not
    /// replaced by a plain one, nor by one with a reason about another device: they wait, and
    /// show as one when it is read. Three arriving: the kept one, then the other two together.
    #[test]
    fn a_kept_notice_holds_the_others_and_they_show_together_when_it_is_read() {
        let pocket = DeviceId::new(2).unwrap();
        let study = DeviceId::new(3).unwrap();
        let mut kept = Said::plain("Pocket can't be reached, so nothing was moved.");
        kept.reason = Some(Reason::here("not-live"));
        kept.about = Some(pocket);
        let plain = Said::plain("Next wasn't delivered.");
        let mut other = Said::plain("Study PC can't be reached, so nothing was moved.");
        other.reason = Some(Reason::here("not-live"));
        other.about = Some(study);
        let mut notices = KeptNotice::default();
        assert_eq!(notices.arrive(&plain, 0).as_ref(), Some(&plain), "nothing kept: shown at once");
        assert!(notices.kept().is_none(), "a plain notice is not kept");
        assert_eq!(notices.arrive(&kept, 0).as_ref(), Some(&kept));
        assert_eq!(notices.kept(), Some(&kept));
        assert_eq!(notices.arrive(&plain, 1_000), None, "a plain one waits");
        assert_eq!(notices.arrive(&other, 2_000), None, "one with a reason about another device waits");
        assert_eq!(notices.kept(), Some(&kept), "the kept one is still shown");
        let both = notices.read(3_000).expect("the two that waited");
        assert_eq!(both.words, "Next wasn't delivered. Study PC can't be reached, so nothing was moved.");
        assert_eq!((both.reason, both.about), (other.reason, other.about), "kept in its turn: it has a reason");
        assert_eq!(notices.kept(), Some(&both));
        assert_eq!(notices.read(3_000), None, "read: nothing more");
        assert!(notices.kept().is_none());
        assert_eq!(notices.read(3_000), None);
    }

    /// F16 second closing round (M2): a kept notice goes by a later one with a reason about the
    /// same device, or by a notice that says this device now plays (typed, not read from its
    /// words: M6); what waited is shown with them.
    #[test]
    fn a_kept_notice_goes_for_news_of_the_same_device_or_of_playing_here() {
        let pocket = DeviceId::new(2).unwrap();
        let mut kept = Said::plain("Couldn't get the queue from Pocket in time, so nothing was moved. It may still be playing.");
        kept.reason = Some(Reason::here("timed-out"));
        kept.about = Some(pocket);
        let mut later = Said::plain("Pocket can't be reached, so nothing was moved.");
        later.reason = Some(Reason::server("device-gone"));
        later.about = Some(pocket);
        let plain = Said::plain("Next wasn't delivered.");
        let mut notices = KeptNotice::default();
        notices.arrive(&kept, 0);
        assert_eq!(notices.arrive(&later, 0).as_ref(), Some(&later), "the same device, with a reason: replaces it");
        assert_eq!(notices.arrive(&plain, 0), None);
        assert_eq!(notices.arrive(&Said::plain("Playing here. Pocket is paused."), 0), None, "words alone are not the signal");
        let mut playing = Said::plain("Playing here. Pocket is paused.");
        playing.plays_here = true;
        let shown = notices.arrive(&playing, 0).expect("this device plays now");
        assert_eq!(shown.words, "Next wasn't delivered. Playing here. Pocket is paused. Playing here. Pocket is paused.");
        assert!(notices.kept().is_none(), "nothing kept: it is read for its time");
        notices.arrive(&kept, 0);
        notices.clear();
        assert!(notices.kept().is_none() && notices.read(0).is_none(), "a change of account leaves nothing");
    }

    /// F16 third closing round (M6): a kept take's end ("nothing was moved") goes when this
    /// device starts playing (the player's start), and what waited is shown; a kept notice
    /// that is not a take's end stays.
    #[test]
    fn a_kept_take_end_goes_when_this_device_starts_playing() {
        let mut take = Said::plain("Couldn't get the queue from Pocket in time, so nothing was moved. It may still be playing.");
        take.reason = Some(Reason::here("timed-out"));
        take.take_end = true;
        let mut other = Said::plain("Pocket refused Next.");
        other.reason = Some(Reason::device(Why::Invalid));
        let plain = Said::plain("Next wasn't delivered.");
        let mut notices = KeptNotice::default();
        assert_eq!(notices.plays_here(0), None, "nothing kept: nothing changes");
        notices.arrive(&take, 0);
        notices.arrive(&plain, 1_000);
        assert_eq!(notices.plays_here(2_000), Some(Some(plain.clone())), "the take's end goes; what waited is shown");
        assert!(notices.kept().is_none());
        notices.arrive(&take, 3_000);
        assert_eq!(notices.plays_here(3_000), Some(None));
        notices.arrive(&other, 4_000);
        assert_eq!(notices.plays_here(5_000), None, "not a take's end: it stays");
        assert_eq!(notices.kept(), Some(&other));
    }

    /// F16 third closing round (S1): a plain notice that waited more than ten seconds is old
    /// news and goes; at most eight wait, the oldest plain one first; one with a reason is never
    /// lost (eight with reasons: the oldest two become one).
    #[test]
    fn waiting_notices_are_few_and_fresh_and_none_with_a_reason_is_lost() {
        let mut kept = Said::plain("Pocket can't be reached, so nothing was moved.");
        kept.reason = Some(Reason::here("not-live"));
        let reasoned = |n: u32| { let mut said = Said::plain(&format!("R{n}.")); said.reason = Some(Reason::here("r")); said };
        let mut notices = KeptNotice::default();
        notices.arrive(&kept, 0);
        notices.arrive(&Said::plain("Moving what's playing to Pocket…"), 0);
        notices.arrive(&reasoned(1), 5_000);
        assert_eq!(notices.read(10_001).map(|said| said.words), Some("R1.".into()), "the plain one is old news");
        let mut notices = KeptNotice::default();
        notices.arrive(&kept, 0);
        notices.arrive(&Said::plain("P0."), 0);
        for n in 1..=8 {
            notices.arrive(&reasoned(n), 0);
        }
        assert_eq!(notices.read(0).map(|said| said.words), Some("R1. R2. R3. R4. R5. R6. R7. R8.".into()),
            "the plain one made room; then the oldest two joined");
    }

    /// F16 third closing round (S2): after a press, its outcome is shown first when it arrives
    /// in the same event-loop turn as the press (before `flush`); what waited follows it in the
    /// same message. With no outcome, `flush` shows what waited. (An outcome arriving later is
    /// not yet first: see the ignored test below.)
    #[test]
    fn after_a_press_an_outcome_in_the_same_turn_comes_first() {
        let mut kept = Said::plain("Pocket can't be reached, so nothing was moved.");
        kept.reason = Some(Reason::here("not-live"));
        let mut older = Said::plain("Study PC can't be reached, so nothing was moved.");
        older.reason = Some(Reason::here("not-live"));
        let fresh = Said::plain("Next wasn't delivered.");
        let mut notices = KeptNotice::default();
        notices.arrive(&kept, 0);
        notices.arrive(&older, 0);
        notices.read_by_press();
        let shown = notices.arrive(&fresh, 100).expect("the press's outcome");
        assert_eq!(shown.words, "Next wasn't delivered. Study PC can't be reached, so nothing was moved.");
        assert!(notices.kept().is_some(), "kept: the older one has a reason");
        assert_eq!(notices.flush(100), None, "already shown");
        let mut notices = KeptNotice::default();
        notices.arrive(&kept, 0);
        notices.arrive(&older, 0);
        notices.read_by_press();
        assert_eq!(notices.flush(100).map(|said| said.words), Some(older.words.clone()), "no outcome: what waited");
    }

    /// F16 fourth closing round (M8, not done): a press's outcome that arrives after `flush`
    /// (a later turn: a host's answer, a take's end) should still come first.
    #[test]
    #[ignore = "the lead's later list: the general 'stays until read' work designs the order of a later outcome"]
    fn after_a_press_an_outcome_in_a_later_turn_comes_first() {
        let mut kept = Said::plain("Pocket can't be reached, so nothing was moved.");
        kept.reason = Some(Reason::here("not-live"));
        let mut older = Said::plain("Study PC can't be reached, so nothing was moved.");
        older.reason = Some(Reason::here("not-live"));
        older.about = DeviceId::new(3);
        let fresh = Said::plain("Next wasn't delivered.");
        let mut notices = KeptNotice::default();
        notices.arrive(&kept, 0);
        notices.arrive(&older, 0);
        notices.read_by_press();
        assert_eq!(notices.flush(10), None, "held for the press's outcome");
        let shown = notices.arrive(&fresh, 100).expect("the press's outcome");
        assert!(shown.words.starts_with("Next wasn't delivered."), "{shown:?}");
    }

    /// F16 fourth closing round (M7): this device starting to play takes a take's end from what
    /// waits too, not only from what is shown.
    #[test]
    fn a_waiting_take_end_goes_when_this_device_starts_playing() {
        let mut study = Said::plain("Study PC refused Next.");
        study.reason = Some(Reason::device(Why::Invalid));
        study.about = DeviceId::new(3);
        let mut take = Said::plain("Pocket can't be reached, so nothing was moved.");
        take.reason = Some(Reason::here("not-live"));
        take.about = DeviceId::new(2);
        take.take_end = true;
        let mut notices = KeptNotice::default();
        assert_eq!(notices.arrive(&study, 0).as_ref(), Some(&study));
        assert_eq!(notices.arrive(&take, 100), None, "another device: it waits");
        notices.plays_here(200);
        assert_eq!(notices.kept(), Some(&study), "not a take's end: it stays");
        assert_eq!(notices.read(300), None, "read: the take's end is gone, not shown");
    }

    /// F16 fourth closing round (M7): a take's end joined with another notice is marked by part:
    /// when this device starts playing the take's part goes, and the other stays, kept.
    #[test]
    fn a_joined_take_end_goes_by_its_part_and_the_rest_stays() {
        let mut first = Said::plain("Slate can't be reached, so nothing was moved.");
        first.reason = Some(Reason::here("not-live"));
        first.about = DeviceId::new(4);
        let mut study = Said::plain("Study PC refused Next.");
        study.reason = Some(Reason::device(Why::Invalid));
        study.about = DeviceId::new(3);
        let mut take = Said::plain("Pocket can't be reached, so nothing was moved.");
        take.reason = Some(Reason::here("not-live"));
        take.about = DeviceId::new(2);
        take.take_end = true;
        let mut notices = KeptNotice::default();
        notices.arrive(&first, 0);
        notices.arrive(&take, 0);
        notices.arrive(&study, 0);
        let joined = notices.read(0).expect("what waited, as one");
        assert_eq!(joined.words, "Pocket can't be reached, so nothing was moved. Study PC refused Next.");
        let rest = notices.plays_here(100).expect("its take's part went").expect("the rest is shown");
        assert_eq!(rest.words, "Study PC refused Next.");
        assert_eq!(notices.kept(), Some(&rest), "the rest has a reason: kept");
    }

    /// F16 second closing round (M2): Connect closed after it showed a kept notice: read.
    #[test]
    fn a_kept_notice_shown_in_the_list_is_read_when_the_list_closes() {
        let mut notes = Notes::default();
        let mut kept = Said::plain("Pocket can't be reached, so nothing was moved.");
        kept.reason = Some(Reason::here("not-live"));
        notes.say_said(&kept, [], ("", false), false, 0);
        notes.keep_until_read();
        assert_eq!(notes.closed(), NoteDo::Keep, "said while closed: not yet read");
        notes.opened(&kept.words);
        assert_eq!(notes.closed(), NoteDo::Clear, "shown, then closed: read");
        notes.say_said(&Said::plain("Moved."), [], ("", false), true, 0);
        assert_eq!(notes.closed(), NoteDo::Keep, "a notice not kept is left to its timer");
    }

    #[test]
    fn a_refusal_line_is_one_line_whatever_the_name() {
        let mut said = Said::plain("x");
        said.reason = Some(Reason::here("too-late"));
        said.name = "Sam's \"Pixel\"\nrefused: \"Fake\"".to_owned();
        let line = said.refusal_line().unwrap();
        assert!(!line.contains('\n'), "{line}");
        assert_eq!(line, r#"refused: "Sam's \"Pixel\"\nrefused: \"Fake\""; decided by this device; cause too-late"#);
    }

    use super::*;
    use crate::link::words;

    #[test]
    fn a_notice_is_read_for_eight_seconds_and_longer_for_longer_words() {
        assert_eq!(reading_ms("Pocket Phone couldn't play that. Still playing here."), 8_000);
        let long = "That hadn't reached Pocket Phone when checked. Still playing here; Pocket Phone may yet start.";
        assert_eq!(reading_ms(long), 3_000 + 80 * long.chars().count() as u64);
        assert_eq!(reading_ms(&"word ".repeat(100)), 20_000);
    }

    const PHONE: u64 = 7;
    const TABLET: u64 = 8;
    const REFUSED: &str = "Pocket Phone couldn't play that. Still playing here.";

    /// The list as `Notes` reads it: (device, name, about).
    fn listed<'a>(phone: &'a str, tablet: &'a str) -> Vec<(u64, &'a str, &'a str)> {
        vec![(PHONE, "Pocket Phone", phone), (TABLET, "Pocket Phone Mini", tablet)]
    }

    fn abouts<'a>(rows: &[(u64, &'a str, &'a str)]) -> Vec<(u64, &'a str)> {
        rows.iter().map(|(device, _, about)| (*device, *about)).collect()
    }

    #[test]
    fn a_notice_goes_when_what_it_speaks_of_changes_and_not_while_it_reports_it() {
        let rows = listed("Playing Song A", "Nothing playing");
        let here = ("s1", true);
        let mut notes = Notes::default();
        // Said with Connect open: its reading time runs from now.
        assert_eq!(notes.say(REFUSED, rows.clone(), here, true, 1_000), NoteDo::Timer(Some((1, 8_000))));
        // The device it names is the longest name the words contain: the phone, not the
        // tablet whose name also starts "Pocket Phone".
        assert_eq!(notes.note.as_ref().unwrap().about, Some((PHONE, "Playing Song A".into())));
        // Unchanged: it stays (its reading time ends it).
        assert_eq!(notes.check(abouts(&rows), here, 60_000), NoteDo::Keep);
        // Within its first two seconds a change is the one it reports: it stays.
        assert_eq!(notes.check(Vec::new(), ("s2", true), 2_500), NoteDo::Keep);
        // Another device's change is not news about this one.
        assert_eq!(notes.check(abouts(&listed("Playing Song A", "Playing Song C")), here, 4_000), NoteDo::Keep);
        // A pause here is not news about another device.
        assert_eq!(notes.check(abouts(&rows), ("s1", false), 4_000), NoteDo::Keep);
        // The device's news growing old (core adds its age once it is 50 s old, and the age
        // changes every second) is not the device doing something else (round 2, MUST 2).
        for age in [50, 51, 52, 90] {
            let old = format!("Playing Song A (as of {age} seconds ago)");
            assert_eq!(notes.check(vec![(PHONE, old.as_str())], here, 4_000 + age), NoteDo::Keep, "{old}");
        }
        // The device gone from the list, or playing something else: it goes.
        assert_eq!(notes.check(vec![(TABLET, "Nothing playing")], here, 4_000), NoteDo::Clear);
        assert!(notes.note.is_none());
        notes.say(REFUSED, rows.clone(), here, true, 10_000);
        assert_eq!(notes.check(vec![(PHONE, "Playing Song B (as of 61 seconds ago)")], here, 14_000), NoteDo::Clear);
        // Said when the device's news was already old, the same news later is still the same.
        notes.say(REFUSED, vec![(PHONE, "Pocket Phone", "Paused on Song A (as of 55 seconds ago)")], here, true, 20_000);
        assert_eq!(notes.check(vec![(PHONE, "Paused on Song A (as of 58 seconds ago)")], here, 23_000), NoteDo::Keep);
        assert_eq!(notes.check(vec![(PHONE, "Paused on Song A")], here, 24_000), NoteDo::Keep);
        // Other music here, or music started here: it goes.
        assert_eq!(notes.check(vec![(PHONE, "Paused on Song A")], ("s2", true), 25_000), NoteDo::Clear);
        notes.say(REFUSED, rows.clone(), ("s1", false), true, 30_000);
        assert_eq!(notes.check(abouts(&rows), ("s1", true), 33_000), NoteDo::Clear);
        // A notice naming no device in the list goes only by the player here and its time.
        notes.say("Couldn't make random numbers, so linking is off.", rows.clone(), here, true, 40_000);
        assert_eq!(notes.note.as_ref().unwrap().about, None);
        assert_eq!(notes.check(Vec::new(), here, 44_000), NoteDo::Keep);
    }

    /// Round 2 (LATER 7): the life of a notice as the window lives it, step by step: the
    /// timer of an earlier notice does not end a later one; a press clears; Connect opened
    /// again clears a notice it has shown, and a notice said while it was closed is read
    /// from when Connect shows it (LATER 6).
    #[test]
    fn a_notice_is_read_once_shown_and_its_timer_ends_only_itself() {
        let rows = listed("Playing Song A", "Nothing playing");
        let here = ("s1", true);
        let mut notes = Notes::default();
        assert_eq!(notes.say(REFUSED, rows.clone(), here, true, 0), NoteDo::Timer(Some((1, 8_000))));
        let later = "That took too long to reach Pocket Phone, so nothing was moved. Still playing here.";
        assert_eq!(notes.say(later, rows.clone(), here, true, 3_000), NoteDo::Timer(Some((2, reading_ms(later)))));
        // The first notice's timer (stopped by the window, and guarded here) ends nothing.
        assert_eq!(notes.ran_out(1), NoteDo::Keep);
        assert!(notes.note.is_some());
        assert_eq!(notes.ran_out(2), NoteDo::Clear);
        assert_eq!(notes.ran_out(2), NoteDo::Keep);
        // A press (another device, Play here, Stop steering, an account) clears it.
        notes.say(REFUSED, rows.clone(), here, true, 20_000);
        assert_eq!(notes.clear(), NoteDo::Clear);
        assert_eq!(notes.clear(), NoteDo::Keep);
        // Shown, then Connect closed and opened again: it was read; it goes.
        notes.say(REFUSED, rows.clone(), here, true, 30_000);
        assert_eq!(notes.opened(REFUSED), NoteDo::Clear);
        // Said while Connect was closed: no reading time yet, however long it waits ...
        assert_eq!(notes.say(REFUSED, rows.clone(), here, false, 40_000), NoteDo::Timer(None));
        assert_eq!(notes.check(abouts(&rows), here, 400_000), NoteDo::Keep);
        // ... Connect opened: it is shown, and read from now.
        let serial = notes.serial;
        assert_eq!(notes.opened(REFUSED), NoteDo::Timer(Some((serial, 8_000))));
        // Opened again later: it has been read now.
        assert_eq!(notes.opened(REFUSED), NoteDo::Clear);
        // Unseen, it still goes if what it speaks of changes meanwhile.
        notes.say(REFUSED, rows.clone(), here, false, 500_000);
        assert_eq!(notes.check(vec![(PHONE, "Playing Song B")], here, 510_000), NoteDo::Clear);
        assert_eq!(notes.opened(REFUSED), NoteDo::Keep);
    }

    /// Round 2 (LATER 3): "Moving … to <device>…" is a move in progress: it is not read out
    /// and does not go by the device's line changing mid-move; it goes when the move's
    /// outcome is said (which replaces it), by a press, or at the latest when a move must
    /// have ended.
    #[test]
    fn a_move_in_progress_lasts_until_the_move_ends() {
        let rows = listed("Playing Song A", "Nothing playing");
        let here = ("s1", true);
        let moving = words::moving("Pocket Phone");
        assert!(is_moving(&moving));
        assert!(is_moving(&words::moving("this computer")));
        assert!(!is_moving(REFUSED));
        assert!(!is_moving(&words::moving("")));
        let mut notes = Notes::default();
        assert_eq!(notes.say(&moving, rows.clone(), here, true, 0), NoteDo::Timer(Some((1, MOVING_AT_MOST_MS))));
        assert!(MOVING_AT_MOST_MS > crate::link::moving::MOVE_MS);
        // Mid-move the phone takes the queue and this PC stops: still moving.
        assert_eq!(notes.check(vec![(PHONE, "In the middle of something…")], ("s1", false), 12_000), NoteDo::Keep);
        assert_eq!(notes.check(vec![(PHONE, "Playing Song A")], ("", false), 20_000), NoteDo::Keep);
        // Connect opened mid-move: it stays.
        assert_eq!(notes.opened(&moving), NoteDo::Keep);
        // Said while Connect was closed, it is bounded all the same.
        let mut closed = Notes::default();
        assert_eq!(closed.say(&moving, rows.clone(), here, false, 0), NoteDo::Timer(Some((1, MOVING_AT_MOST_MS))));
        // The outcome replaces it, and is read as any notice.
        let outcome = "Playing on Pocket Phone.";
        assert_eq!(notes.say(outcome, rows.clone(), here, true, 25_000), NoteDo::Timer(Some((2, 8_000))));
        assert_eq!(notes.ran_out(1), NoteDo::Keep);
    }

    /// C36: the device a notice is about, as core recorded it, is used before any name in the
    /// words (a notice naming two devices, or a device named as another's prefix).
    #[test]
    fn the_device_core_recorded_is_the_one_a_notice_is_about() {
        let rows = listed("Playing Song A", "Nothing playing");
        let mut said = Said::plain(REFUSED);
        said.about = DeviceId::new(TABLET);
        let mut notes = Notes::default();
        notes.say_said(&said, rows.clone(), ("s1", true), true, 0);
        assert_eq!(notes.note.as_ref().unwrap().about, Some((TABLET, "Nothing playing".into())));
        // Unrecorded, the longest name the words contain, as before.
        notes.say_said(&Said::plain(REFUSED), rows, ("s1", true), true, 0);
        assert_eq!(notes.note.as_ref().unwrap().about, Some((PHONE, "Playing Song A".into())));
        assert_eq!(Said::plain(&words::moving("Pocket Phone")).kind, NoticeKind::Moving);
    }
}
