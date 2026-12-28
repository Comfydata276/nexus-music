//! What is said after a press, and asked before one: the same in both apps.

use super::{Fill, Refusal, Row, RowId, State, Trouble, Went, What};
use serde::{Deserialize, Serialize};

/// How long a note with a button stands.
pub const NOTE_MS: u64 = 8_000;

/// Said of a press that Offline mode stopped, and on the Requests page.
pub const OFFLINE: &str = "Turn off Offline mode to use Requests.";

/// Said when a list of songs was pressed and none of it is left to ask for ([`super::Left`]).
pub const NOTHING_LEFT: &str = "Everything on this list is asked for or in your library.";

/// How many skipped titles are named before summarizing the rest.
const SKIPPED_NAMED: usize = 5;

/// Said when a list of songs was pressed and none of it is left to ask for, naming any skipped
/// non-retryable titles.
pub fn nothing_left(skipped: &[String]) -> String {
    match skipped_sentence(skipped) {
        Some(note) => format!("Nothing left to ask for. {note}"),
        None => NOTHING_LEFT.to_owned(),
    }
}

fn skipped_sentence(skipped: &[String]) -> Option<String> {
    if skipped.is_empty() {
        return None;
    }
    let quoted = |title: &str| format!("“{title}”");
    let list = if skipped.len() > SKIPPED_NAMED {
        let shown: Vec<String> = skipped[..SKIPPED_NAMED].iter().map(|title| quoted(title)).collect();
        format!("{} and {} more", shown.join(", "), skipped.len() - SKIPPED_NAMED)
    } else {
        match skipped.split_last() {
            Some((one, [])) => quoted(one),
            Some((last, before)) => {
                let head: Vec<String> = before.iter().map(|title| quoted(title)).collect();
                format!("{} and {}", head.join(", "), quoted(last))
            }
            None => return None,
        }
    };
    Some(format!("Skipped (can't be tried again): {list}."))
}

/// A sentence that passes, with one button at most.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Note {
    pub words: String,
    pub button: Option<Button>,
}

/// What the button of a note does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    /// Takes off what was just asked for.
    TakeBack(RowId),
    /// Asks again for what was just taken off.
    Undo(RowId),
    /// Opens the Requests page.
    Requests,
    Play(What),
}

impl Button {
    pub fn label(&self) -> &'static str {
        match self {
            Self::TakeBack(_) => "Take back",
            Self::Undo(_) => "Undo",
            Self::Requests => "Requests",
            Self::Play(_) => "Play",
        }
    }
}

/// Asked before many requests are made with one press.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Question {
    pub title: String,
    pub detail: String,
    pub yes: &'static str,
}

impl Question {
    /// Before "Request all 9 albums".
    pub fn all_albums(count: usize, artist: &str) -> Self {
        Self { title: format!("Request {} by {artist}?", counted(count, false)), detail: "Singles and EPs aren't included.".into(), yes: "Request" }
    }

    /// Before a list of songs, `fills` where they are for playlists.
    pub fn songs(count: usize, fills: &[Fill]) -> Self {
        let detail = match fills {
            [] => String::new(),
            [first, rest @ ..] if rest.iter().all(|fill| fill.beside(first)) => format!("They go into “{}” as they arrive.", first.name),
            _ => "They go into their playlists as they arrive.".into(),
        };
        Self { title: format!("Request {}?", counted(count, true)), detail, yes: "Request" }
    }

    /// Names any titles skipped because their failed row cannot be tried again.
    pub fn skipping(mut self, skipped: &[String]) -> Self {
        if let Some(note) = skipped_sentence(skipped) {
            if !self.detail.is_empty() {
                self.detail.push(' ');
            }
            self.detail.push_str(&note);
        }
        self
    }
}

impl Note {
    fn plain(words: impl Into<String>) -> Self {
        Self { words: words.into(), button: None }
    }

    fn with(words: String, button: Button) -> Self {
        Self { words, button: Some(button) }
    }

    /// A press was answered with this row.
    pub fn asked(row: &Row) -> Self {
        let reused = row.state.open() && (row.state != State::Asked || row.why.is_some());
        Self::asked_for(row, reused)
    }

    /// A press was answered with this row; `reused` is true when it matched an open row already
    /// on this account, so immediate withdrawal is not offered.
    pub fn asked_for(row: &Row, reused: bool) -> Self {
        // The press before it got no answer, and what that asked for was taken off elsewhere.
        if row.state == State::TakenBack {
            return Self::plain(format!("Couldn't ask for “{}”. Try again.", row.what.title()));
        }
        if reused && row.state.open() {
            return Self::with("Already requested on this account.".into(), Button::Requests);
        }
        Self::with(format!("Asked for “{}”.", row.what.title()), Button::TakeBack(row.row))
    }

    /// A press was let go of ([`Trouble::Stopped`]). `offline`: Offline mode is on now, and so
    /// that is why. Else nobody waits to hear it: they signed out.
    fn stopped(offline: bool) -> Option<Self> {
        offline.then(|| Self::plain(OFFLINE))
    }

    /// Several were asked for ([`super::Known::press_many`]) while those before were being sent.
    pub fn still_asking() -> Self {
        Self::plain("Still asking for the ones before. Try again in a moment.")
    }

    /// A press was not taken. `offline`: whether Offline mode is on now. None: nobody waits to
    /// hear it.
    pub fn not_asked(what: &What, trouble: Trouble, offline: bool) -> Option<Self> {
        match trouble {
            Trouble::Stopped => Self::stopped(offline),
            Trouble::NoAnswer | Trouble::Busy { .. } => Some(Self::plain(format!("Couldn't ask for “{}”. Try again.", what.title()))),
            Trouble::Refused { reason } => Some(Self::plain(reason.sentence())),
        }
    }

    /// A press met what the library has. `on`: the album it is on in the app's own copy.
    /// `playable`: that copy has it.
    pub fn already_here(what: &What, on: Option<&str>, playable: bool) -> Self {
        let title = what.title();
        let words = match on.filter(|album| !album.is_empty() && matches!(what, What::Song(_))) {
            Some(album) => format!("“{title}” is already in your library, on “{album}”."),
            None => format!("“{title}” is already in your library."),
        };
        Self { words, button: playable.then(|| Button::Play(what.clone())) }
    }

    /// A row was taken off or tried again: the row as it is now. None: it had come meanwhile,
    /// and the next look at the list says so.
    pub fn changed(row: &Row) -> Option<Self> {
        let title = row.what.title();
        match row.state {
            State::Here => None,
            State::TakenBack => {
                let stays = if matches!(row.what, What::Album(_)) && row.here > 0 { " What's already here stays." } else { "" };
                Some(Self::with(format!("Took “{title}” off the list.{stays}"), Button::Undo(row.row)))
            }
            _ => Some(Self::plain(format!("Looking for “{title}” again."))),
        }
    }

    /// "Keep it" was pressed for a held file, or "Find another", and it was done. (That it is in
    /// the library is told as everything that arrives is.)
    pub fn decided(title: &str, kept: bool) -> Self {
        Self::plain(if kept { format!("Kept “{title}”.") } else { format!("Looking for another “{title}”.") })
    }

    /// A row could not be taken off, tried again or decided: look at the list, too. `offline`
    /// and None as in [`Note::not_asked`].
    pub fn not_changed(trouble: Trouble, offline: bool) -> Option<Self> {
        if trouble == Trouble::Stopped { Self::stopped(offline) } else { Some(Self::plain(trouble.sentence())) }
    }

    /// What has come, from [`super::Kept::library_read`]. `filled`: the names of the playlists
    /// that got something of it. `playable`: the app's own copy has it (asked of one alone).
    pub fn arrived(arrived: &[Row], filled: &[String], playable: bool) -> Option<Self> {
        let into = match filled {
            [] => String::new(),
            [one] => format!(" and in “{one}”"),
            several => format!(" and in {} playlists", several.len()),
        };
        match arrived {
            [] => None,
            [one] => Some(Self { words: format!("“{}” is in your library{into}.", one.what.title()), button: playable.then(|| Button::Play(one.what.clone())) }),
            several => {
                let songs = several.iter().filter(|row| matches!(row.what, What::Song(_))).count();
                let what = match (songs, several.len() - songs) {
                    (songs, 0) => counted(songs, true),
                    (0, albums) => counted(albums, false),
                    (songs, albums) => format!("{} and {}", counted(songs, true), counted(albums, false)),
                };
                Some(Self::with(format!("{what} you asked for are in your library{into}."), Button::Requests))
            }
        }
    }
}

impl Went {
    /// `offline` and None as in [`Note::not_asked`].
    pub fn note(self, offline: bool) -> Option<Note> {
        let were = |taken: u32| if taken == 1 { "1 was".to_owned() } else { format!("{taken} were") };
        let what = |count: u32| counted(count as usize, self.songs);
        Some(match (self.taken, self.trouble) {
            (0, Some(Trouble::Stopped)) => return Note::stopped(offline),
            (0, Some(Trouble::Refused { reason })) => Note::plain(reason.sentence()),
            (0, _) => Note::plain(format!("Couldn't ask for {}. Try again.", what(self.total))),
            // The call before this one filled what one person may have open: no use trying again.
            (taken, None | Some(Trouble::Refused { reason: Refusal::TooManyOpen })) if taken < self.total => {
                Note::with(format!("{} asked for. Ask for the rest when some have arrived.", were(taken)), Button::Requests)
            }
            (taken, Some(_)) => Note::with(format!("{} asked for. Couldn't ask for the rest. Try again.", were(taken)), Button::Requests),
            (taken, None) => Note::with(format!("Asked for {}.", what(taken)), Button::Requests),
        })
    }
}

/// "1 album", "9 albums".
pub(super) fn counted(count: usize, songs: bool) -> String {
    let what = if songs { "song" } else { "album" };
    if count == 1 { format!("1 {what}") } else { format!("{count} {what}s") }
}

#[cfg(test)]
mod tests;
