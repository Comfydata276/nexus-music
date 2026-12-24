//! A file Aurral found and is not sure of: it keeps it for three days, and if nobody says
//! what it is by then, throws it away and looks again.

use super::{RowId, Text};
use serde::{Deserialize, Serialize};

/// The songs of one request that are held, in one row: the first of more.
pub const HELD_MAX: usize = 50;

/// Who may say whether a held file is the right one. **The one place for it:** the server asks
/// it before it does anything, and fills [`super::Row::may_decide`] by it.
pub const WHO_DECIDES: Deciders = Deciders::AskerOrAdmin;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deciders {
    /// The person who asked for the song, or an admin on the admin page.
    AskerOrAdmin,
    AdminOnly,
}

impl Deciders {
    /// Whether the person whose request it is may.
    pub fn asker_may(self) -> bool {
        self == Self::AskerOrAdmin
    }
}

/// Which download of Aurral's it is: opaque.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HeldId(String);

impl HeldId {
    pub fn new(id: &str) -> Option<Self> {
        let fits = (1..=128).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        fits.then(|| Self(id.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for HeldId {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        Self::new(&id).ok_or("not in its form")
    }
}

impl From<HeldId> for String {
    fn from(id: HeldId) -> Self {
        id.0
    }
}

/// One such file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub held: HeldId,
    /// When it was found. The next file found for the same song has another time.
    pub found_ms: u64,
    /// The song it is held for.
    pub title: Text,
    /// What does not fit. Empty: it is not said.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub doubts: Vec<Doubt>,
}

/// Names the very file a person was shown: the server does nothing if another is held by now
/// ([`super::Refusal::NotNow`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct This {
    pub row: RowId,
    pub held: HeldId,
    pub found_ms: u64,
}

impl Held {
    pub fn this(&self, row: RowId) -> This {
        This { row, held: self.held.clone(), found_ms: self.found_ms }
    }

    /// "It's longer than the song, and its title isn't quite the same".
    pub fn words(&self) -> String {
        let said = said(&self.doubts);
        let mut letters = said.chars();
        letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
    }
}

/// What does not fit. Aurral's own words for it are never shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Doubt {
    Longer,
    Shorter,
    NoLength,
    Title,
    Artist,
    NoArtist,
    /// Also one a later server might add.
    #[serde(other)]
    CannotTell,
}

impl Doubt {
    /// From the `error` of a held download in Aurral's answer (3.5.2).
    pub fn read(error: &str) -> Vec<Self> {
        let known = [
            ("longer than the requested track", Self::Longer),
            ("shorter than the requested track", Self::Shorter),
            ("no comparable length", Self::NoLength),
            ("a title that only partly matches", Self::Title),
            ("an artist tag that only partly matches", Self::Artist),
            ("no artist tag", Self::NoArtist),
        ];
        let doubts: Vec<Self> = known.into_iter().filter(|(words, _)| error.contains(words)).map(|(_, doubt)| doubt).collect();
        if doubts.is_empty() { vec![Self::CannotTell] } else { doubts }
    }

    fn said(self) -> &'static str {
        match self {
            Self::Longer => "it's longer than the song",
            Self::Shorter => "it's shorter than the song",
            Self::NoLength => "its length can't be compared",
            Self::Title => "its title isn't quite the same",
            Self::Artist => "its artist isn't quite the same",
            Self::NoArtist => "it doesn't say who the artist is",
            Self::CannotTell => "it can't be told what it is",
        }
    }
}

/// "it's longer than the song, and its title isn't quite the same". Empty if there is nothing
/// to say.
pub(super) fn said(doubts: &[Doubt]) -> String {
    let said: Vec<&str> = doubts.iter().map(|doubt| doubt.said()).collect();
    match said.split_last() {
        Some((last, before @ [_, ..])) => format!("{}, and {last}", before.join(", ")),
        _ => said.concat(),
    }
}

#[cfg(test)]
mod tests;
