//! Music to look at that nobody asked for. Nothing here asks for anything by itself.

use super::{FoundAlbum, FoundArtist, FoundSong, FOUND_MAX, LISTED_MAX, Answer, LIST_BYTES, Text, in_lists};
use crate::nexus::events::clean_display_text;
use serde::{Deserialize, Serialize};

/// The shelf on Home. With nobody to suggest there is no shelf, and nothing said of it.
pub const SUGGESTED_TITLE: &str = "Artists you might like";
/// How many artists the shelf has.
pub const SUGGESTED_SHOWN: usize = 14;
/// "Popular" on the page of an artist: this many songs, above the albums.
pub const POPULAR_SHOWN: usize = 5;
/// Artists one suggestion is made of.
pub const BECAUSE_MAX: usize = 3;
pub const STORY_CHARS: usize = 4_000;

const KEPT_S: i64 = 24 * 60 * 60;
/// Aurral works them out in the background: at first there are none.
const NONE_S: i64 = 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    pub artist: FoundArtist,
    /// Artists of the library they are like.
    pub because: Vec<Text>,
}

impl Suggestion {
    /// Under the name: "Like Juniper Static and Vesna Karrow". (Aurral goes by what is in the
    /// library as well as by what is played, so it does not say "because you play".)
    pub fn line(&self) -> String {
        let names: Vec<&str> = self.because.iter().map(Text::as_str).collect();
        match names.split_last() {
            None => String::new(),
            Some((one, [])) => format!("Like {one}"),
            Some((last, before)) => format!("Like {} and {last}", before.join(", ")),
        }
    }
}

/// What is written about an artist: plain text, whatever it looks like.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Story(String);

impl Story {
    pub fn new(text: &str) -> Option<Self> {
        let cut: String = clean_display_text(text).chars().take(STORY_CHARS).collect();
        Some(cut.trim_end().to_owned()).filter(|text| !text.is_empty()).map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Story {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::new(&text).filter(|made| made.0 == text).ok_or("not in its form")
    }
}

impl From<Story> for String {
    fn from(story: Story) -> Self {
        story.0
    }
}

/// What an artist's page has beside the albums. Each may be empty: then it is not there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Beside {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub popular: Vec<FoundSong>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub similar: Vec<FoundArtist>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub story: Option<Story>,
}

impl Beside {
    pub(super) fn fits(&self) -> bool {
        self.popular.len() <= FOUND_MAX && self.similar.len() <= FOUND_MAX
    }
}

/// The answer to `artist`, for the server: as many of the albums as one answer holds.
pub fn artist_answer(artist: FoundArtist, albums: Vec<FoundAlbum>, mut beside: Beside) -> Answer {
    beside.popular.truncate(FOUND_MAX);
    beside.similar.truncate(FOUND_MAX);
    let taken = serde_json::to_string(&(&artist, &beside)).map_or(LIST_BYTES, |text| text.len());
    let albums = in_lists(albums, LISTED_MAX, LIST_BYTES.saturating_sub(taken)).into_iter().next().unwrap_or_default();
    Answer::Artist { artist, albums, beside }
}

/// The suggestions as an app keeps them between runs, with the account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Suggested {
    /// When they were asked for last, in seconds, answered or not.
    asked_s: i64,
    unanswered: bool,
    artists: Vec<Suggestion>,
}

impl Suggested {
    /// Whether to ask, when Home is opened and the server offers it: once a day, and after an
    /// hour if there were none or no answer came.
    pub fn due(&self, now_s: i64) -> bool {
        let wait = if self.artists.is_empty() || self.unanswered { NONE_S } else { KEPT_S };
        // (Asked at a time to come: the clock was put right since.)
        !(0..wait).contains(&now_s.saturating_sub(self.asked_s))
    }

    pub fn took(&mut self, artists: Vec<Suggestion>, now_s: i64) {
        *self = Self { asked_s: now_s, unanswered: false, artists };
    }

    /// Those there were stay.
    pub fn failed(&mut self, now_s: i64) {
        (self.asked_s, self.unanswered) = (now_s, true);
    }

    /// The shelf: without the artists that are in the library by now. `have`: whether the app's
    /// own copy has an artist of this id.
    pub fn shown(&self, have: impl Fn(&str) -> bool) -> Vec<&Suggestion> {
        self.artists.iter().filter(|suggestion| !have(&format!("artist:mbid:{}", suggestion.artist.artist_id.as_str()))).take(SUGGESTED_SHOWN).collect()
    }
}

#[cfg(test)]
mod tests;
