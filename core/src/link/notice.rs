//! C36: the notices linking says (`LiveEffect::Say`), as core records them and as both apps
//! keep them: what kind each is, what it is about, why a refusal was a refusal, and how long
//! it lasts. The words shown are unchanged; this is beside them.
//!
//! - [`Said`] is what core said and why: the app asks the device for it with
//!   `LiveDevice::said(words)` when a `Say` arrives.
//! - [`KeptNotice`] is a notice kept until read and what waits behind it. The Windows app shows
//!   every notice as its one toast; Connect draws none (C56, which removed W27's `Notes`, the
//!   life of a notice at the foot of Connect).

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
    /// server's `device-gone`.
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
    /// Untrue once this device plays, so it goes then: a take's end that says nothing was moved
    /// (F16 M6), or "Playback has moved to another device." (C56).
    #[serde(skip)]
    pub take_end: bool,
    /// Says this device now plays (core's `words::took` and its kin; F16 M6).
    #[serde(skip)]
    pub plays_here: bool,
    /// More waits behind it that did not fit ([`JOINED_AT_MOST_CHARS`]): kept until read, so
    /// the rest comes up at "OK" (C56 K1).
    #[serde(skip)]
    pub more: bool,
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
            more: false,
        }
    }

    /// Kept until read: it has a reason, or more waits behind it (C56 K1). Shown with "OK"
    /// and every one of its words.
    pub fn kept_until_read(&self) -> bool {
        self.reason.is_some() || self.more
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
/// says what counts: on Windows, "OK" on its toast or the person's next press; C56 took away
/// "Connect closed after it was shown there", as Connect shows no notice now),
/// by a later notice with a reason about the same device, by a notice that says this device
/// now plays (`Said::plays_here`), or, for a take's end (`Said::take_end`), when this device
/// starts playing ([`KeptNotice::plays_here`]). Any other notice that comes meanwhile is not
/// lost: it waits, and when the kept one goes, the waiting notices are shown as one, in the
/// order they came, kept in its turn if any has a reason. Joined only while the words stay
/// within [`JOINED_AT_MOST_CHARS`]: the rest waits, first in line, and comes up at the next
/// reading, so a kept notice is never too long to show whole (C56 K1). A notice that is ended
/// because the host shown changed is read too ([`KeptNotice::host_shown`], C56 K3). A plain
/// notice that has waited more
/// than [`PLAIN_WAITS_MS`] is old news and goes; at most [`MOST_WAITING`] wait, and one with a
/// reason is never the one that goes. After a press, that press's outcome is shown first.
#[derive(Debug, Default)]
pub struct KeptNotice {
    /// The notice kept until read, and the notices it is made of (each keeps its own marks:
    /// a take's end goes by its part when this device starts playing).
    shown: Option<(Said, Vec<Said>)>,
    /// What waits, each with when it came, as its parts (two may have been joined at the cap).
    waiting: Vec<(u64, Vec<Said>)>,
    /// What did not fit in the notice shown: next in line, before what waits, never old news.
    more: Vec<Said>,
    /// The other device last shown as the host (sticky: this device or nobody leaves it), and
    /// the one shown when the kept notice was said (C56 K3).
    host: Option<DeviceId>,
    host_then: Option<DeviceId>,
    /// A press read the kept notice: what waited is held back for that press's outcome, which
    /// is shown first, with them after it (or shown alone by `flush`).
    after_press: bool,
}

/// How long a plain notice (no reason) may wait behind a kept one before it is old news.
pub const PLAIN_WAITS_MS: u64 = 10_000;
/// How many notices may wait behind a kept one.
pub const MOST_WAITING: usize = 8;
/// The most characters (Unicode scalar values, with the spaces between) notices are joined to
/// as one; a single notice longer than this is shown alone, whole (C56 K1). About five lines of
/// the narrowest kept toast; the longest link sentence with the longest name is about 255.
pub const JOINED_AT_MOST_CHARS: usize = 300;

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

    /// The kept notice was read ("OK" on its toast). Some(notice): the ones
    /// that waited, as one, to show now.
    pub fn read(&mut self, now_ms: u64) -> Option<Said> {
        self.shown.take()?;
        let waiting = self.take_waiting(now_ms);
        (!waiting.is_empty()).then(|| self.show(waiting))
    }

    /// A press read it: what waited is held for the press's outcome (shown first, then them),
    /// or for `flush` once the press has been handled and said nothing.
    pub fn read_by_press(&mut self) {
        if self.shown.take().is_some() && !(self.waiting.is_empty() && self.more.is_empty()) {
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
        self.more.retain(|part| !part.take_end);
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

    /// The host shown now: `Some(device)` when another device is shown as the host (or held),
    /// None for this device or nobody. A kept notice said while another device was shown (or
    /// none) is overtaken when a different device is shown: it is read, and what waited is to
    /// show now (C56 K3), as [`KeptNotice::read`] gives it. None: nothing changed.
    pub fn host_shown(&mut self, host: Option<DeviceId>, now_ms: u64) -> Option<Option<Said>> {
        let Some(host) = host else { return None };
        self.host = Some(host);
        if self.shown.is_none() || self.host_then == Some(host) {
            return None;
        }
        Some(self.read(now_ms))
    }

    /// The notice kept until read, if one is shown.
    pub fn kept(&self) -> Option<&Said> {
        self.shown.as_ref().map(|(kept, _)| kept)
    }

    /// A change of account: nothing said under the last one is shown under the next.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn show(&mut self, mut all: Vec<Said>) -> Said {
        // As many as fit, in order (at least one); the rest is next in line (C56 K1).
        let mut length = 0;
        let fit = all.iter().position(|said| {
            length += said.words.chars().count() + usize::from(length > 0);
            length > JOINED_AT_MOST_CHARS
        }).unwrap_or(all.len()).max(1);
        let rest = all.split_off(fit);
        self.more.splice(0..0, rest);
        let mut show = joined(all.clone());
        show.more = !self.more.is_empty();
        self.shown = show.kept_until_read().then(|| (show.clone(), all));
        self.host_then = self.host;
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
        let waiting = std::mem::take(&mut self.waiting).into_iter()
            .filter(|(at, parts)| parts.iter().any(|said| said.reason.is_some()) || now_ms.saturating_sub(*at) <= PLAIN_WAITS_MS)
            .flat_map(|(_, parts)| parts);
        std::mem::take(&mut self.more).into_iter().chain(waiting).collect()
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

#[cfg(test)]
mod tests {
    /// The longest link sentence, with the longest name the server allows (128 bytes, made up).
    fn longest() -> Said {
        let name = "Wren's Long Room Speaker by the Window over the Garden, the Second One from the Left of the Door, Bought Last Spring at the Mark";
        assert!(name.len() <= crate::nexus::account::NAME_MAX_BYTES && name.len() > 120);
        let mut said = Said::plain(&format!("The player on {name} changed before the request could be carried out. \
            Check what\u{2019}s playing there and try again. Nothing was done."));
        said.reason = Some(Reason::device(Why::Changed));
        said.about = DeviceId::new(4);
        said
    }

    /// C56 K1: a kept notice is never cut. Notices that waited are joined only while their words
    /// stay within [`JOINED_AT_MOST_CHARS`]; what does not fit comes up at the next "OK", in
    /// order, kept until read so it is seen whole; nothing is dropped.
    #[test]
    fn notices_are_joined_only_while_they_fit_and_the_rest_comes_at_the_next_ok() {
        let long = longest();
        assert!(long.words.chars().count() > 240 && long.words.chars().count() <= JOINED_AT_MOST_CHARS);
        let mut busy = Said::plain("Pocket was busy, so nothing was moved.");
        busy.reason = Some(Reason::device(Why::Busy));
        busy.about = DeviceId::new(2);
        let mut study = Said::plain("Study PC was busy, so nothing was moved.");
        study.reason = Some(Reason::device(Why::Busy));
        study.about = DeviceId::new(3);
        let plain = Said::plain("Next wasn't delivered.");
        // Alone: shown whole, kept.
        let mut notices = KeptNotice::default();
        let shown = notices.arrive(&long, 0).unwrap();
        assert_eq!(shown.words, long.words);
        assert!(shown.kept_until_read() && !shown.more);
        // Waiting behind a kept one with two more: at OK the long one and the next fit, the third
        // would pass the measure, so it waits behind them (more), whole and with OK.
        let mut notices = KeptNotice::default();
        notices.arrive(&busy, 0).unwrap();
        assert_eq!(notices.arrive(&long, 1_000), None);
        assert_eq!(notices.arrive(&study, 2_000), None);
        assert_eq!(notices.arrive(&plain, 3_000), None);
        let first = notices.read(4_000).expect("what waited");
        assert_eq!(first.words, format!("{} {}", long.words, study.words), "within the measure");
        assert!(first.more && first.kept_until_read());
        assert_eq!(notices.kept(), Some(&first));
        // Long after (the plain one would be old news if it were only waiting): the rest, in
        // order, nothing dropped; plain, so timed.
        let rest = notices.read(60_000).expect("the rest at the next OK");
        assert_eq!(rest.words, plain.words);
        assert!(!rest.more && !rest.kept_until_read() && notices.kept().is_none());
        assert_eq!(notices.read(60_000), None);
        // A press reads it too: the press's outcome first, then what did not fit.
        let mut notices = KeptNotice::default();
        notices.arrive(&busy, 0).unwrap();
        notices.arrive(&long, 0);
        notices.arrive(&long, 0);
        assert_eq!(notices.read(0).map(|said| said.words), Some(long.words.clone()));
        notices.read_by_press();
        let after = notices.arrive(&plain, 0).expect("the press's outcome");
        assert_eq!(after.words, format!("{} {}", plain.words, long.words), "within the measure: joined");
        for count in [1, 2, 3, 8] {
            let mut notices = KeptNotice::default();
            notices.arrive(&busy, 0).unwrap();
            for _ in 0..count {
                notices.arrive(&long, 0);
            }
            let mut seen = Vec::new();
            while let Some(next) = notices.read(0) {
                assert!(next.words.chars().count() <= JOINED_AT_MOST_CHARS);
                seen.push(next.words);
            }
            assert_eq!(seen, vec![long.words.clone(); count], "each whole, each in turn");
        }
    }

    /// C56 K3: a kept notice is overtaken when a different device is shown as the host than when
    /// it was said; the same host shown again, this device or nobody shown, leaves it.
    #[test]
    fn a_kept_notice_goes_when_a_different_host_is_shown() {
        let pocket = DeviceId::new(2).unwrap();
        let study = DeviceId::new(3).unwrap();
        let mut kept = Said::plain("Couldn't get the queue from Pocket in time, so nothing was moved. It may still be playing.");
        kept.reason = Some(Reason::here("timed-out"));
        kept.about = Some(pocket);
        let plain = Said::plain("Next wasn't delivered.");
        let mut notices = KeptNotice::default();
        assert_eq!(notices.host_shown(Some(pocket), 0), None);
        notices.arrive(&kept, 0).unwrap();
        assert_eq!(notices.host_shown(None, 0), None, "this device starting (or nobody) is not another host");
        assert_eq!(notices.host_shown(Some(pocket), 0), None, "the same host: it stays until read");
        assert_eq!(notices.arrive(&plain, 1_000), None);
        assert_eq!(notices.host_shown(Some(study), 2_000).map(|next| next.map(|said| said.words)), Some(Some(plain.words.clone())),
            "another host: overtaken; what waited shows");
        assert!(notices.kept().is_none());
        notices.arrive(&kept, 3_000).unwrap();
        assert_eq!(notices.host_shown(Some(study), 3_000), None, "said while Study PC was shown: stays");
        assert_eq!(notices.host_shown(Some(pocket), 4_000), Some(None), "overtaken, nothing waited");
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

    /// A "Moving what's playing to …" notice is known by its words.
    #[test]
    fn a_move_in_progress_is_known_by_its_words() {
        assert_eq!(Said::plain(&words::moving("Pocket Phone")).kind, NoticeKind::Moving);
        assert!(is_moving(&words::moving("this computer")));
        assert!(!is_moving("Pocket Phone couldn't play that. Still playing here."));
        assert!(!is_moving(&words::moving("")));
    }
}
