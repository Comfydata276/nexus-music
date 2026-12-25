//! The choices devices share (pins, the theme, each list's shuffle and sort), as a device keeps
//! them until the account's record on the Nexus server has them.
//!
//! **A change made on a device is kept as the change**, and becomes a value with a time on it
//! only on top of what was agreed ([`Choices`], [`Change`], [`onto`]). Each item (the pins, the
//! theme, one list's choices) is a whole value and a time: if pinning one playlist on a device
//! that has read nothing yet made "the pins" the list of that one, stamped now, every device's
//! pins would become that one.
//!
//! A change the person makes ([`Choices::change`]) is saved, surely, **before** it is shown as
//! made, and is made under the account signed in: it is only ever shared for that account. What
//! becomes of it then is [`crate::nexus::record::Outbox::bootstrap`]'s.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::sync::ListPrefs;

// ---- what a device holds of the choices that are shared -------------------------------------

/// The pins, the theme and each list's choices as a device last agreed them, each with the time
/// it has.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Agreed {
    pub pins: Vec<String>,
    pub pins_at: i64,
    pub theme: String,
    pub theme_at: i64,
    /// By route key, e.g. "playlist:abc".
    pub lists: HashMap<String, ListPrefs>,
}

/// Something the person changed on this device, as the change itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Change {
    /// Pin a playlist (at the end of the pins).
    Pin(String),
    Unpin(String),
    /// Whether the list `key` plays shuffled.
    Shuffle { key: String, on: bool },
    /// The order the list `key` is shown in, chosen by the person.
    Sort { key: String, sort: usize, descending: bool },
    /// The list `key` is back to the usual choices (it has gone: a playlist deleted).
    Usual { key: String },
    Theme(String),
}

/// What a change is about. A later change about the same thing is the last word on it.
#[derive(PartialEq)]
enum About<'a> {
    Pin(&'a str),
    Shuffle(&'a str),
    Sort(&'a str),
    Theme,
}

impl Change {
    fn about(&self) -> Vec<About<'_>> {
        match self {
            Change::Pin(id) | Change::Unpin(id) => vec![About::Pin(id)],
            Change::Shuffle { key, .. } => vec![About::Shuffle(key)],
            Change::Sort { key, .. } => vec![About::Sort(key)],
            Change::Usual { key } => vec![About::Shuffle(key), About::Sort(key)],
            Change::Theme(_) => vec![About::Theme],
        }
    }

    /// Makes the change to the pins.
    fn pins(&self, pins: &mut Vec<String>) {
        match self {
            Change::Pin(id) if !pins.contains(id) => pins.push(id.clone()),
            Change::Unpin(id) => pins.retain(|pin| pin != id),
            _ => {}
        }
    }

    /// The list this change is to, and its choices with the change made (the time left as
    /// it was).
    fn list(&self, base: impl Fn(&str) -> ListPrefs) -> Option<(&str, ListPrefs)> {
        match self {
            Change::Shuffle { key, on } => Some((key, ListPrefs { shuffle: *on, ..base(key) })),
            Change::Sort { key, sort, descending } => Some((key, ListPrefs { sort: *sort, descending: *descending, sort_chosen: true, ..base(key) })),
            Change::Usual { key } => Some((key, ListPrefs { at: base(key).at, ..Default::default() })),
            _ => None,
        }
    }
}

/// A change that is waiting to be shared.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Waiting {
    /// Which change this is, among all this device has ever made.
    pub id: u64,
    /// The account it was made under: **the server's address and the username, each exactly
    /// as signed in with**, in one text (the caller's to put together, never shortened or
    /// made "safe": two accounts must never come out the same). It is compared as text. The
    /// change is only ever sent for that account; under any other it waits, untouched.
    #[serde(default)]
    pub account: String,
    pub change: Change,
    /// It may already have been sent, so a later change does not take its place. Nothing in
    /// 1.x sets this or `tried_at`; both are in what an app writes to its disk.
    #[serde(default)]
    pub tried: bool,
    #[serde(default)]
    pub tried_at: i64,
}

/// What a device shows: what was agreed, with the waiting changes on top.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    pub pins: Vec<String>,
    /// Empty when nothing was agreed and no theme is waiting: the app shows its own.
    pub theme: String,
    pub lists: HashMap<String, ListPrefs>,
}

/// What a device holds of the shared choices: what was last agreed, and the
/// changes the person has made here since. An app keeps this with its settings, saved
/// **before** a change is shown as made, and shows [`Choices::shown`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    pub agreed: Agreed,
    pub waiting: Vec<Waiting>,
    /// The number the next change will be given.
    pub next: u64,
}

fn same_choices(a: &ListPrefs, b: &ListPrefs) -> bool {
    (a.shuffle, a.sort, a.descending, a.sort_chosen) == (b.shuffle, b.sort, b.descending, b.sort_chosen)
}

impl Choices {
    /// The changes waiting under this account, in the order they were made.
    fn waiting_for<'a>(&'a self, account: &'a str) -> impl Iterator<Item = &'a Waiting> {
        self.waiting.iter().filter(move |waits| waits.account == account)
    }

    /// The person, signed in as `account`, changed something. The change waits; an earlier
    /// one about the same thing gives way to it, unless it may have been sent; and one that
    /// only puts back what was there before anything was sent is no change at all, and
    /// nothing waits. (Pinned and unpinned again before either was shared, the playlist
    /// must not be unpinned on the devices where it was pinned all along.)
    ///
    /// Returns whether anything now shown differs: if not, there is nothing to draw.
    pub fn change(&mut self, account: &str, change: Change) -> bool {
        let before = self.shown(account);
        let about = change.about();
        self.waiting.retain(|waits| waits.account != account || waits.tried || !waits.change.about().iter().all(|thing| about.contains(thing)));
        let without = self.shown(account);
        self.waiting.push(Waiting { id: self.next, account: account.to_string(), change: change.clone(), tried: false, tried_at: 0 });
        let tried = self.waiting_for(account).any(|waits| waits.tried && waits.change.about().iter().any(|thing| about.contains(thing)));
        if !tried && self.shown(account) == without {
            self.waiting.pop();
        } else {
            self.next = self.next.saturating_add(1);
        }
        self.shown(account) != before
    }

    /// What the device shows while signed in as `account`: what was agreed, with that
    /// account's waiting changes on top.
    pub fn shown(&self, account: &str) -> Shown {
        let waiting: Vec<&Waiting> = self.waiting_for(account).collect();
        let made = made(&self.agreed, &waiting);
        Shown { pins: made.pins, theme: made.theme, lists: made.lists }
    }
}

/// What was agreed with these changes made to it, and no time put on anything.
fn made(agreed: &Agreed, waiting: &[&Waiting]) -> Agreed {
    let mut out = agreed.clone();
    for waits in waiting {
        waits.change.pins(&mut out.pins);
        if let Some((key, prefs)) = waits.change.list(|key| out.lists.get(key).copied().unwrap_or_default()) {
            // (A list nobody has chosen anything for, put "back to the usual", stays out.)
            if out.lists.contains_key(key) || !same_choices(&prefs, &ListPrefs::default()) {
                out.lists.insert(key.to_string(), prefs);
            }
        }
        if let Change::Theme(name) = &waits.change {
            out.theme = name.clone();
        }
    }
    out
}

/// A time for an item changed at `now`: after the time of what it was changed from, whatever
/// clock put that on, so the change is the newer on every device.
fn after(at: i64, now: i64) -> i64 {
    now.max(at.saturating_add(1))
}

/// What was agreed with the waiting changes made to it, and only an item a change really altered
/// given a time. A change that makes no difference to what is there (pinning what is pinned, the
/// shuffle a list already has) alters nothing and puts a time on nothing.
pub fn onto(agreed: &Agreed, waiting: &[&Waiting], now: i64) -> Agreed {
    let mut out = made(agreed, waiting);
    if out.pins != agreed.pins {
        out.pins_at = after(agreed.pins_at, now);
    }
    if out.theme != agreed.theme {
        out.theme_at = after(agreed.theme_at, now);
    }
    for (key, prefs) in out.lists.iter_mut() {
        let was = agreed.lists.get(key).copied().unwrap_or_default();
        if !same_choices(prefs, &was) {
            prefs.at = after(was.at, now);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;
    const ME: &str = "Tester@music";

    fn pins(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    fn sorted() -> ListPrefs {
        ListPrefs { shuffle: true, sort: 3, descending: true, sort_chosen: true, at: 1_700_000_200 }
    }

    /// Two playlists pinned, a theme, and one list with choices of its own.
    fn agreed() -> Agreed {
        Agreed {
            pins: pins(&["p1", "p2"]), pins_at: 1_700_000_000, theme: "Ember".into(), theme_at: 1_700_000_100,
            lists: HashMap::from([("playlist:p1".to_string(), sorted())]),
        }
    }

    fn holds(agreed: Agreed, changes: Vec<Change>) -> Choices {
        let mut choices = Choices { agreed, ..Default::default() };
        for change in changes {
            choices.change(ME, change);
        }
        choices
    }

    /// What this account's changes make of what was agreed, at `now`.
    fn made_at(choices: &Choices, agreed: &Agreed, now: i64) -> Agreed {
        onto(agreed, &choices.waiting_for(ME).collect::<Vec<_>>(), now)
    }

    #[test]
    fn a_change_made_before_anything_was_read_is_made_to_what_there_is_and_does_not_replace_it() {
        // A device that has read nothing: all it can show is what was chosen on it.
        let choices = holds(Agreed::default(), vec![
            Change::Pin("c".into()), Change::Shuffle { key: "playlist:p1".into(), on: true }, Change::Shuffle { key: "liked".into(), on: true },
        ]);
        assert_eq!(choices.shown(ME).pins, ["c"]);
        // It is kept through a restart, as the change.
        let choices: Choices = serde_json::from_str(&serde_json::to_string(&choices).unwrap()).unwrap();
        let unshuffled = ListPrefs { shuffle: false, ..sorted() };
        let there = Agreed { lists: HashMap::from([("playlist:p1".to_string(), unshuffled)]), ..agreed() };
        let made = made_at(&choices, &there, NOW);
        assert_eq!((made.pins, made.pins_at), (pins(&["p1", "p2", "c"]), NOW));
        // The sort stands; only the shuffle is changed. What nobody touched keeps its time.
        assert_eq!(made.lists["playlist:p1"], ListPrefs { shuffle: true, at: NOW, ..unshuffled });
        assert_eq!(made.lists["liked"], ListPrefs { shuffle: true, at: NOW, ..Default::default() });
        assert_eq!((made.theme.as_str(), made.theme_at), ("Ember", agreed().theme_at));
    }

    #[test]
    fn an_unpin_a_sort_a_theme_and_a_list_that_has_gone_are_made_to_what_there_is() {
        let choices = holds(agreed(), vec![
            Change::Unpin("p1".into()), Change::Sort { key: "playlist:p1".into(), sort: 1, descending: false }, Change::Theme("Ocean".into()),
        ]);
        let made = made_at(&choices, &agreed(), NOW);
        assert_eq!((made.pins.clone(), made.pins_at, made.theme.as_str(), made.theme_at), (pins(&["p2"]), NOW, "Ocean", NOW));
        assert_eq!(made.lists["playlist:p1"], ListPrefs { shuffle: true, sort: 1, descending: false, sort_chosen: true, at: NOW });
        // A playlist that has gone puts its list back to the usual, where there is one.
        let gone = holds(made.clone(), vec![Change::Usual { key: "playlist:p1".into() }, Change::Usual { key: "playlist:never-chosen".into() }]);
        let made = made_at(&gone, &made, NOW + 10);
        assert_eq!(made.lists["playlist:p1"], ListPrefs { at: NOW + 10, ..Default::default() });
        assert!(!made.lists.contains_key("playlist:never-chosen"));
    }

    #[test]
    fn a_change_that_makes_no_difference_puts_no_time_on_anything() {
        // Pinning what is pinned, the shuffle the list has, the theme there is: a device that
        // has read nothing could not know.
        let choices = holds(Agreed::default(), vec![
            Change::Pin("p2".into()), Change::Shuffle { key: "playlist:p1".into(), on: true }, Change::Theme("Ember".into()),
        ]);
        assert_eq!(choices.waiting.len(), 3);
        assert_eq!(made_at(&choices, &agreed(), NOW), agreed());
    }

    #[test]
    fn a_change_gets_a_time_after_the_one_it_replaces_whatever_clock_put_that_on() {
        let ahead = Agreed { pins_at: NOW + 240, ..agreed() };
        let choices = holds(ahead.clone(), vec![Change::Pin("c".into())]);
        assert_eq!(made_at(&choices, &ahead, NOW).pins_at, NOW + 241);
    }

    #[test]
    fn the_last_word_on_one_thing_is_the_one_that_waits_and_one_taken_back_is_no_change() {
        let mut choices = holds(agreed(), Vec::new());
        // Three sorts for one list: one waits.
        for sort in [1, 2, 4] {
            assert!(choices.change(ME, Change::Sort { key: "liked".into(), sort, descending: false }));
        }
        assert_eq!(choices.waiting.len(), 1);
        // Back to what was there: nothing waits for it.
        assert!(choices.change(ME, Change::Shuffle { key: "playlist:p1".into(), on: false }));
        assert!(choices.change(ME, Change::Shuffle { key: "playlist:p1".into(), on: true }));
        assert!(!choices.change(ME, Change::Theme("Ember".into())));
        assert_eq!(choices.waiting.len(), 1);
        // Pinned and unpinned again on a device that has read nothing: no change at all, so it
        // takes no pin away where the playlist was pinned all along.
        let fresh = holds(Agreed::default(), vec![Change::Pin("p1".into()), Change::Unpin("p1".into())]);
        assert!(fresh.waiting.is_empty());
        // One that may have been sent stays, and taking it back is a change like any other.
        let mut sent = holds(agreed(), vec![Change::Pin("c".into())]);
        sent.waiting[0].tried = true;
        assert!(sent.change(ME, Change::Unpin("c".into())));
        assert_eq!((sent.waiting.len(), sent.shown(ME).pins), (2, pins(&["p1", "p2"])));
    }

    #[test]
    fn a_change_waits_for_the_account_it_was_made_under() {
        let mut choices = holds(agreed(), vec![Change::Pin("c".into())]);
        // Under another account it is not shown, and what is chosen there neither cancels nor
        // carries it.
        assert_eq!(choices.shown("Other@elsewhere").pins, ["p1", "p2"]);
        assert!(!choices.change("Other@elsewhere", Change::Unpin("c".into())));
        assert!(choices.change("Other@elsewhere", Change::Pin("q".into())));
        assert_eq!(choices.shown("Other@elsewhere").pins, ["p1", "p2", "q"]);
        assert_eq!(choices.shown(ME).pins, ["p1", "p2", "c"]);
        assert_eq!(made_at(&choices, &agreed(), NOW).pins, ["p1", "p2", "c"]);
    }
}
