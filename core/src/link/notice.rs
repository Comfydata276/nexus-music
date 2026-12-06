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

/// Whether `words` say this device now plays (core's "Playing here. …", `words::took` and
/// its kin): news that ends any notice about a press for it.
pub fn says_playing_here(words: &str) -> bool {
    words.starts_with("Playing here.")
}

/// F16 second closing round (M2, M4): the link's press notice kept until it is read, and the
/// notices that came while it was shown. One place decides; the app only shows.
///
/// A notice with a reason is kept: no timer removes it. It goes only by being read (the app
/// says what counts: Connect closed after it was shown there, a press on it, the next press),
/// or by a later notice with a reason about the same device, or by words saying this device
/// now plays. Any other notice that comes meanwhile is not lost and does not take its place:
/// it waits, and when the kept one goes, every waiting notice is shown as one, in the order
/// they came (kept in its turn if any of them has a reason).
#[derive(Debug, Default)]
pub struct KeptNotice {
    shown: Option<Said>,
    waiting: Vec<Said>,
}

impl KeptNotice {
    /// `said` arrives. Some(notice): show it now (it is `said`, or `said` after those that were
    /// waiting, when it takes the kept one's place). None: it waits behind the kept one.
    pub fn arrive(&mut self, said: &Said) -> Option<Said> {
        if let Some(kept) = &self.shown {
            let same_device = said.reason.is_some() && said.about.is_some() && said.about == kept.about;
            if !same_device && !says_playing_here(&said.words) {
                self.waiting.push(said.clone());
                return None;
            }
        }
        let mut all = std::mem::take(&mut self.waiting);
        all.push(said.clone());
        let show = joined(all);
        self.shown = show.reason.is_some().then(|| show.clone());
        Some(show)
    }

    /// The kept notice was read. Some(notice): the ones that waited, as one, to show now.
    pub fn read(&mut self) -> Option<Said> {
        self.shown.take()?;
        if self.waiting.is_empty() {
            return None;
        }
        let show = joined(std::mem::take(&mut self.waiting));
        self.shown = show.reason.is_some().then(|| show.clone());
        Some(show)
    }

    /// The notice kept until read, if one is shown.
    pub fn kept(&self) -> Option<&Said> {
        self.shown.as_ref()
    }

    /// A change of account: nothing said under the last one is shown under the next.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Notices shown as one: their words in the order they came; the last with a reason gives the
/// reason and the device (so the whole is kept until read if any part is).
fn joined(all: Vec<Said>) -> Said {
    let reasoned = all.iter().rposition(|said| said.reason.is_some()).unwrap_or(all.len() - 1);
    let words = all.iter().map(|said| said.words.as_str()).collect::<Vec<_>>().join(" ");
    let mut show = all[reasoned].clone();
    show.words = words;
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
        assert_eq!(notices.arrive(&plain).as_ref(), Some(&plain), "nothing kept: shown at once");
        assert!(notices.kept().is_none(), "a plain notice is not kept");
        assert_eq!(notices.arrive(&kept).as_ref(), Some(&kept));
        assert_eq!(notices.kept(), Some(&kept));
        assert_eq!(notices.arrive(&plain), None, "a plain one waits");
        assert_eq!(notices.arrive(&other), None, "one with a reason about another device waits");
        assert_eq!(notices.kept(), Some(&kept), "the kept one is still shown");
        let both = notices.read().expect("the two that waited");
        assert_eq!(both.words, "Next wasn't delivered. Study PC can't be reached, so nothing was moved.");
        assert_eq!((both.reason, both.about), (other.reason, other.about), "kept in its turn: it has a reason");
        assert_eq!(notices.kept(), Some(&both));
        assert_eq!(notices.read(), None, "read: nothing more");
        assert!(notices.kept().is_none());
        assert_eq!(notices.read(), None);
    }

    /// F16 second closing round (M2): a kept notice goes by a later one with a reason about the
    /// same device, or by words saying this device now plays; what waited is shown with them.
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
        notices.arrive(&kept);
        assert_eq!(notices.arrive(&later).as_ref(), Some(&later), "the same device, with a reason: replaces it");
        assert_eq!(notices.arrive(&plain), None);
        let playing = Said::plain("Playing here. Pocket is paused.");
        let shown = notices.arrive(&playing).expect("this device plays now");
        assert_eq!(shown.words, "Next wasn't delivered. Playing here. Pocket is paused.");
        assert!(notices.kept().is_none(), "nothing kept: it is read for its time");
        assert!(says_playing_here(&words::took(crate::link::steer::Outcome::Done, "Pocket")));
        notices.arrive(&kept);
        notices.clear();
        assert!(notices.kept().is_none() && notices.read().is_none(), "a change of account leaves nothing");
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
