//! Music to look at that nobody asked for. Nothing here asks for anything by itself.

use super::{FoundAlbum, FoundArtist, FoundSong, FOUND_MAX, LISTED_MAX, Answer, LIST_BYTES, Refusal, Text, Trouble, What, in_lists};
use crate::ids;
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
/// An ask that has had no answer for this long is lost. (Longer than the app's call waits.)
const LOST_S: i64 = 60;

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

/// What is written about an artist: plain text, whatever it looks like, a paragraph to a line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Story(String);

impl Story {
    pub fn new(text: &str) -> Option<Self> {
        let lines: Vec<String> = text.lines().map(clean_display_text).filter(|line| !line.is_empty()).collect();
        let cut: String = lines.join("\n").chars().take(STORY_CHARS).collect();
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

/// The answer to `artist`, for the server: as many of the albums as one answer holds, and each
/// popular song once. (Aurral lists one again for every album and single it is on.)
pub fn artist_answer(artist: FoundArtist, albums: Vec<FoundAlbum>, mut beside: Beside) -> Answer {
    let mut popular: Vec<FoundSong> = Vec::new();
    for found in std::mem::take(&mut beside.popular) {
        let song = What::Song(found.song.clone());
        if popular.len() < FOUND_MAX && !popular.iter().any(|there| What::Song(there.song.clone()).same(&song)) {
            popular.push(found);
        }
    }
    beside.popular = popular;
    beside.similar.truncate(FOUND_MAX);
    let taken = serde_json::to_string(&(&artist, &beside)).map_or(LIST_BYTES, |text| text.len());
    let albums = in_lists(albums, LISTED_MAX, LIST_BYTES.saturating_sub(taken)).into_iter().next().unwrap_or_default();
    Answer::Artist { artist, albums, beside }
}

/// The suggestions as an app keeps them between runs, with the account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Suggested {
    /// When the last ask ended, in seconds, answered or not.
    asked_s: Option<i64>,
    /// When the ask that is out began.
    #[serde(skip)]
    began_s: Option<i64>,
    unanswered: bool,
    artists: Vec<Suggestion>,
}

impl Suggested {
    /// Home is opened or drawn: whether to send [`super::Call::Suggest`] now. True once, and
    /// then not until that ask has ended, by [`Suggested::took`] or [`Suggested::failed`]. They
    /// are asked for once a day, and after an hour if there were none or no answer came.
    /// `offered`: as for [`Suggested::shown`].
    pub fn begin(&mut self, offered: bool, now_s: i64) -> bool {
        let within = |since: Option<i64>, wait| since.is_some_and(|since| (0..wait).contains(&now_s.saturating_sub(since)));
        let wait = if self.artists.is_empty() || self.unanswered { NONE_S } else { KEPT_S };
        // (Since a time to come: the clock was put right meanwhile.)
        let begins = offered && !within(self.began_s, LOST_S) && !within(self.asked_s, wait);
        if begins {
            self.began_s = Some(now_s);
        }
        begins
    }

    pub fn took(&mut self, artists: Vec<Suggestion>, now_s: i64) {
        *self = Self { asked_s: Some(now_s), began_s: None, unanswered: false, artists };
    }

    /// Those there were stay, unless this person has no requests any more.
    pub fn failed(&mut self, trouble: Trouble, now_s: i64) {
        match trouble {
            // It was the app that let go of it: asked for again as if it were lost.
            Trouble::Stopped => return,
            Trouble::Refused { reason: Refusal::SwitchedOff | Refusal::NotSetUp | Refusal::NotDealtWith } => self.artists.clear(),
            _ => {}
        }
        (self.asked_s, self.began_s, self.unanswered) = (Some(now_s), None, true);
    }

    /// The shelf: without the artists that are in the library by now. `have`: whether the app's
    /// own copy has an artist of this id. `offered`: the server there is now has suggestions
    /// (`Client::asks_more_supported`), and its last answer to `status` was that this person may
    /// ask for music. Those kept from before are no reason to show any.
    pub fn shown(&self, offered: bool, have: impl Fn(&str) -> bool) -> Vec<&Suggestion> {
        self.artists.iter().filter(|suggestion| offered && !have(&ids::of_artist(&suggestion.artist.artist_id))).take(SUGGESTED_SHOWN).collect()
    }
}

#[cfg(test)]
mod tests;
