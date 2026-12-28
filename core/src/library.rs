//! Whether the music server's library has changed since a copy of it was made.
//!
//! Aurral does not say when it last scanned. It says two things that together are as good:
//! how many recordings it has (`getScanStatus`), and when anything in its library last changed
//! (`lastModified` of `getIndexes`: a file new, gone, tagged again or matched again). The two
//! are the [`Stamp`] kept with a copy, and [`Stamp::look`] says what to do about it.
//!
//! The same `lastModified` also moves when the person asking likes a song, so that alone does
//! not have a whole library fetched again at every heart ([`SETTLE_S`]).

use serde::{Deserialize, Serialize};

/// `getIndexes` with this as `ifModifiedSince` leaves the artists out, so that the answer is a
/// few hundred bytes: a time later than any change (the last moment of the year 9999), in ms.
pub const NEVER_SINCE_MS: u64 = 253_402_300_799_999;

/// A copy whose `lastModified` alone differs is left this long, in seconds.
pub const SETTLE_S: i64 = 60 * 60;

/// A copy this old is made again whatever the server says, in seconds: how often each song has
/// been played moves on without any change to the library.
pub const REFRESH_S: i64 = 24 * 60 * 60;

/// What the server said of its library when a copy was made.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stamp {
    /// `count` of `getScanStatus`: recordings. **Never compare it with the length of a
    /// listing**, which has a recording once for each album it is on; [`crate::ids::one_of_each`]
    /// of the listing is as long as this.
    pub count: u64,
    /// `lastModified` of `getIndexes`, in ms: 0 where it is not there.
    pub changed_ms: u64,
}

/// What to do about a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// It is as good as the server's.
    Same,
    /// The server is reading its files: ask again later.
    Wait,
    /// Make it again.
    Fetch,
}

impl Stamp {
    /// What to do about a copy with this stamp that is `age_s` seconds old, now that the server
    /// says `now` and whether it is `scanning`.
    ///
    /// A change is a stamp that is **different**, not a later one: `lastModified` goes back when
    /// the thing changed last is taken out.
    pub fn look(self, now: Stamp, scanning: bool, age_s: i64) -> Look {
        if scanning {
            Look::Wait
        } else if self.count != now.count
            || (self.changed_ms != now.changed_ms && !(0..SETTLE_S).contains(&age_s))
            || !(0..REFRESH_S).contains(&age_s)
        {
            Look::Fetch
        } else {
            Look::Same
        }
    }

    /// As [`Stamp::look`], for a reader that likes nothing and shows no counts of plays (the
    /// lyric index): any difference at once, and nothing for age.
    pub fn look_index(self, now: Stamp, scanning: bool) -> Look {
        match (scanning, self == now) {
            (true, _) => Look::Wait,
            (false, true) => Look::Same,
            (false, false) => Look::Fetch,
        }
    }

    /// Whether a listing that began at this stamp and ended at `after` is of one library. If
    /// not, a song may be missing from it or be in it twice: use it, but as one that is to be
    /// made again ([`Stamp::unsure`]).
    ///
    /// A listing is read by place, 500 at a time, to the first **empty** page: one in the
    /// middle can be short.
    ///
    /// The time alone says nothing here: the person's own like moves it. Such a copy is good
    /// and keeps the stamp from **before** it was read, so that a real change is still met by
    /// the next look once the copy is an hour old.
    pub fn held(self, after: Stamp, scanning: bool) -> bool {
        !scanning && self.count == after.count
    }

    /// The stamp for a copy that may not be whole: no server's, so the next look fetches.
    pub fn unsure() -> Self {
        Self { count: u64::MAX, changed_ms: 0 }
    }
}

/// What a page made out of the copy of the library still waits for. One that lists songs of a
/// copy waits for nothing, and has none of these: a later copy does not draw it again under
/// somebody's hand.
///
/// Copies go by a number, another for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waits {
    /// The copy it was made of. None: there was none yet.
    copy: Option<u64>,
}

impl Waits {
    /// For a page made of `copy` (None: there was none), and whether it `lists` any song. Without
    /// a copy it waits also if it does: what it lists then is only what else was to be had.
    pub fn of(copy: Option<u64>, lists: bool) -> Option<Self> {
        (copy.is_none() || !lists).then_some(Self { copy })
    }

    /// Whether the page is to be made again, now that `copy` is the one there is.
    pub fn over(self, copy: Option<u64>) -> bool {
        copy.is_some() && copy != self.copy
    }

    /// Made with no copy at all: it says only that, and is not kept to be shown another time.
    pub fn without_a_copy(self) -> bool {
        self.copy.is_none()
    }
}

/// Which copy of the library an open search page's library finds came from, and whether a newer
/// copy calls for looking the same words up again.
///
/// Copies are numbered in the app (`search::numbered`). A search answered by the server before
/// the first copy arrived, or read from disk after a restart, has `None` and is looked up once
/// a copy is in place. Each copy is looked through once per search page, never again while the
/// same copy stays in place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SearchCopy {
    copy: Option<u64>,
}

impl SearchCopy {
    /// A search page whose library finds came from `copy` (`None` when the server was asked
    /// before any copy had arrived).
    pub fn of(copy: Option<u64>) -> Self {
        Self { copy }
    }

    /// The copy number used, if any.
    pub fn number(self) -> Option<u64> {
        self.copy
    }

    /// Whether a search page for `query` (whose shown `context` matches `"“{query}”"` and is
    /// not a link) should be looked up again in `now`, the copy currently in place, given
    /// `in_flight` (the copy already being looked up for these same words, if any).
    ///
    /// A background library refresh (`explicit == false`) updates an open search only when it had
    /// no copy yet (`self.copy.is_none()`, e.g. answered by the server before the first copy
    /// arrived or read from disk), when it currently lists no library finds (`no_library_finds`),
    /// or when something already listed has gone (`find_gone`, LW4). A page that already lists
    /// live finds from a copy does not move rows under the person's hand on a background refresh;
    /// pressing Enter on the same words (`explicit == true`) always checks a newer copy.
    pub fn look_again(
        self,
        query: &str,
        context: &str,
        now: Option<u64>,
        in_flight: Option<u64>,
        no_library_finds: bool,
        find_gone: bool,
        explicit: bool,
    ) -> Option<u64> {
        if query.is_empty() {
            return None;
        }
        if context.strip_prefix('\u{201c}').and_then(|s| s.strip_suffix('\u{201d}')) != Some(query) {
            return None;
        }
        let copy = now?;
        if self.copy == Some(copy) || in_flight == Some(copy) {
            return None;
        }
        if self.copy.is_none() || no_library_finds || find_gone || explicit {
            Some(copy)
        } else {
            None
        }
    }
}

/// Why there is no copy of the library yet: what a page that waits for the first says, and when the
/// library is looked at again by itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Missing {
    /// It is being read, or is about to be.
    #[default]
    Coming,
    /// The server is going through its files: what it would hand out now is half a library.
    Scanning,
    /// It was looked at, and the server did not answer, or not to the end.
    Failed,
    /// Offline mode is on: nothing is asked.
    Offline,
}

impl Missing {
    pub fn words(self) -> &'static str {
        match self {
            Self::Coming => "Your library is still being fetched. It'll be here in a moment.",
            Self::Scanning => "Your music server is still going through its files. Your library will be here soon after it's done.",
            Self::Failed => "Your library couldn't be fetched just now. It's tried again by itself.",
            Self::Offline => "Your library hasn't been fetched to this PC yet. It will be once Offline mode is off.",
        }
    }

    /// How long after a look that came to nothing the next is, in ms; `before`: how many had, in a
    /// row, before it. None: not sooner than the app looks anyway (every five minutes).
    ///
    /// Ten seconds, and twice as long each time. While the server goes through its files a look is
    /// two small questions, so it goes on once a minute: somebody waits for the end of that. One that
    /// fails may have read most of a large library first, so it stops once five minutes have gone by.
    pub fn again_ms(self, before: u32) -> Option<u64> {
        let after = 10_000u64 << before.min(5);
        match self {
            Self::Scanning => Some(after.min(60_000)),
            Self::Failed => (after < 5 * 60_000).then_some(after),
            Self::Coming | Self::Offline => None,
        }
    }
}

/// How many looks at the server's library have ended with no copy here, and when the next is due.
/// A look that could not ask the server (Offline mode, or the server already known to be away) is
/// remembered so returning online looks at once, without using up the pace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pace {
    /// At least one look ended with no copy here.
    missing: bool,
    /// How many looks in a row actually asked the server and ended with no copy.
    asked: u32,
}

impl Pace {
    /// A copy of the library is here, or nobody is signed in.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Whether a look ended with no copy here, so returning online should look at once.
    pub fn missing(self) -> bool {
        self.missing
    }

    /// A look ended with no copy here (`why`), and `asked` says whether the server was asked.
    /// Returns when the next look is due, in ms, if sooner than the usual five minutes.
    pub fn missed(&mut self, why: Missing, asked: bool) -> Option<u64> {
        self.missing = true;
        if !asked || why == Missing::Offline {
            return None;
        }
        let before = self.asked;
        self.asked = before.saturating_add(1);
        why.again_ms(before)
    }
}

/// `indexes` of the answer to `getIndexes`, as far as a [`Stamp`] needs it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Indexes {
    pub last_modified: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEPT: Stamp = Stamp { count: 10_829, changed_ms: 1_766_540_000_000 };

    #[test]
    fn a_page_made_before_the_first_copy_is_made_again_when_it_comes_and_not_kept() {
        for lists in [false, true] {
            let waits = Waits::of(None, lists).unwrap();
            assert!(waits.without_a_copy());
            assert_eq!((waits.over(None), waits.over(Some(1))), (false, true));
        }
    }

    #[test]
    fn a_page_that_lists_songs_of_a_copy_waits_for_no_other() {
        assert_eq!(Waits::of(Some(1), true), None);
    }

    /// Once for each copy: that of a library with nothing in it is not looked at over and over.
    #[test]
    fn a_page_for_which_a_copy_had_nothing_is_made_again_from_another() {
        let waits = Waits::of(Some(1), false).unwrap();
        assert!(!waits.without_a_copy());
        assert_eq!((waits.over(None), waits.over(Some(1)), waits.over(Some(2))), (false, false, true));
    }

    #[test]
    fn a_search_looks_up_again_once_per_copy_and_never_on_the_same_copy() {
        let from_server = SearchCopy::of(None);
        assert_eq!(from_server.number(), None);
        assert_eq!(from_server.look_again("lantern", "\u{201c}lantern\u{201d}", None, None, true, false, false), None);
        assert_eq!(from_server.look_again("lantern", "\u{201c}lantern\u{201d}", Some(1), None, false, false, false), Some(1));
        assert_eq!(from_server.look_again("lantern", "\u{201c}lantern\u{201d}", Some(1), Some(1), true, false, false), None);

        let from_copy = SearchCopy::of(Some(1));
        assert_eq!(from_copy.number(), Some(1));
        // Same copy again asks for nothing, even on explicit Enter.
        assert_eq!(from_copy.look_again("lantern", "\u{201c}lantern\u{201d}", Some(1), None, true, true, true), None);
        // Newer copy: updates automatically when empty or when a listed find has gone, not when live
        // finds are already on screen (rows don't move under the person's hand); explicit Enter does.
        assert_eq!(from_copy.look_again("lantern", "\u{201c}lantern\u{201d}", Some(2), None, true, false, false), Some(2));
        assert_eq!(from_copy.look_again("lantern", "\u{201c}lantern\u{201d}", Some(2), None, false, true, false), Some(2));
        assert_eq!(from_copy.look_again("lantern", "\u{201c}lantern\u{201d}", Some(2), None, false, false, false), None);
        assert_eq!(from_copy.look_again("lantern", "\u{201c}lantern\u{201d}", Some(2), None, false, false, true), Some(2));
        assert_eq!(from_copy.look_again("lantern", "\u{201c}lantern\u{201d}", Some(2), Some(2), true, false, true), None);
        assert_eq!(from_copy.look_again("lantern", "\u{201c}lantern\u{201d}", None, None, true, false, true), None);

        // Empty queries, pasted links, and another query's page still on screen are left alone.
        assert_eq!(from_copy.look_again("", "\u{201c}\u{201d}", Some(2), None, true, false, true), None);
        assert_eq!(from_copy.look_again("https://example.invalid/album", "that link", Some(2), None, true, false, true), None);
        assert_eq!(from_copy.look_again("lantern", "\u{201c}other\u{201d}", Some(2), None, true, false, true), None);
    }

    #[test]
    fn a_library_that_is_not_here_yet_is_looked_at_again_soon_and_then_seldom() {
        let waits = |why: Missing| (0..7).map(|before| why.again_ms(before).map(|ms| ms / 1000)).collect::<Vec<_>>();
        assert_eq!(waits(Missing::Scanning), [Some(10), Some(20), Some(40), Some(60), Some(60), Some(60), Some(60)]);
        assert_eq!(waits(Missing::Failed), [Some(10), Some(20), Some(40), Some(80), Some(160), None, None]);
        for why in [Missing::Coming, Missing::Offline] {
            assert_eq!(waits(why), [None; 7]);
        }
        assert_eq!(Missing::Scanning.again_ms(u32::MAX), Some(60_000));
        assert_eq!(Missing::Failed.again_ms(u32::MAX), None);
    }

    /// "In a moment" is said only while it is being read.
    #[test]
    fn a_library_that_is_not_on_its_way_is_not_promised_in_a_moment() {
        assert_eq!(Missing::default(), Missing::Coming);
        for why in [Missing::Scanning, Missing::Failed, Missing::Offline] {
            assert!(!why.words().contains("in a moment"), "{why:?}");
        }
    }

    /// Looks that asked nothing (Offline mode, server already known to be away) remember that the
    /// copy is missing without using up the retry pace.
    #[test]
    fn looks_that_asked_nothing_do_not_use_up_the_pace() {
        let mut pace = Pace::default();
        assert!(!pace.missing());
        for _ in 0..6 {
            assert_eq!(pace.missed(Missing::Offline, false), None);
            assert_eq!(pace.missed(Missing::Failed, false), None);
        }
        assert!(pace.missing());
        assert_eq!(pace.missed(Missing::Failed, true), Some(10_000));
        // Another spell away or offline leaves the pace where it was.
        assert_eq!(pace.missed(Missing::Failed, false), None);
        assert_eq!(pace.missed(Missing::Offline, true), None);
        let rest: Vec<_> = (0..5).map(|_| pace.missed(Missing::Failed, true).map(|ms| ms / 1000)).collect();
        assert_eq!(rest, [Some(20), Some(40), Some(80), Some(160), None]);
        pace.clear();
        assert!(!pace.missing());
        assert_eq!(pace.missed(Missing::Failed, true), Some(10_000));
    }

    #[test]
    fn a_library_that_did_not_change_is_not_fetched() {
        for age in [0, 5, SETTLE_S, REFRESH_S - 1] {
            assert_eq!(KEPT.look(KEPT, false, age), Look::Same);
        }
        assert_eq!(KEPT.look(KEPT, false, REFRESH_S), Look::Fetch);
    }

    #[test]
    fn a_song_more_or_less_is_fetched_at_once_and_a_heart_is_not() {
        assert_eq!(KEPT.look(Stamp { count: 10_828, ..KEPT }, false, 0), Look::Fetch);
        for changed_ms in [KEPT.changed_ms + 1, KEPT.changed_ms - 1, 0] {
            let now = Stamp { changed_ms, ..KEPT };
            assert_eq!(KEPT.look(now, false, SETTLE_S - 1), Look::Same);
            assert_eq!(KEPT.look(now, false, SETTLE_S), Look::Fetch, "earlier or later, it is different");
        }
    }

    #[test]
    fn nothing_is_fetched_while_the_server_reads_its_files() {
        assert_eq!(KEPT.look(Stamp::default(), true, REFRESH_S * 9), Look::Wait);
        assert!(!KEPT.held(KEPT, true));
    }

    #[test]
    fn a_copy_that_may_not_be_whole_is_made_again() {
        assert!(KEPT.held(KEPT, false));
        assert!(!KEPT.held(Stamp { count: 1, ..KEPT }, false));
        // A like made while it was read is no reason to doubt it.
        let liked = Stamp { changed_ms: KEPT.changed_ms + 7, ..KEPT };
        assert!(KEPT.held(liked, false));
        assert_eq!(KEPT.look(liked, false, SETTLE_S), Look::Fetch, "the change is met an hour later");
        assert_eq!(Stamp::unsure().look(KEPT, false, 0), Look::Fetch);
        // A clock put back does not keep a copy for ever.
        assert_eq!(KEPT.look(KEPT, false, -1), Look::Fetch);
    }

    #[test]
    fn the_lyric_index_follows_every_change_and_none_of_the_age() {
        assert_eq!(KEPT.look_index(KEPT, false), Look::Same);
        assert_eq!(KEPT.look_index(Stamp { changed_ms: 7, ..KEPT }, false), Look::Fetch);
        assert_eq!(KEPT.look_index(Stamp { count: 7, ..KEPT }, true), Look::Wait);
    }

    #[test]
    fn reads_what_aurral_sends() {
        let small: Indexes = serde_json::from_str(r#"{"ignoredArticles":"The El La Los Las Le Les","lastModified":1766540000000}"#).unwrap();
        assert_eq!(small.last_modified, KEPT.changed_ms);
        let whole = r#"{"ignoredArticles":"The","lastModified":5,"index":[{"name":"L","artist":[{"id":"artist:name:l","name":"L"}]}]}"#;
        assert_eq!(serde_json::from_str::<Indexes>(r#"{"ignoredArticles":"The"}"#).unwrap().last_modified, 0);
        assert_eq!(serde_json::from_str::<Indexes>(whole).unwrap().last_modified, 5);
    }
}
