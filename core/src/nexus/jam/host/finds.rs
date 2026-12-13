//! Searches a guest asked for, answered from the host's library: what may be found at all, and
//! the handles one member may add by for a minute. A library's own identifiers stay here.

use crate::model::Song;
use crate::nexus::jam::Time;
use crate::nexus::jam::app;
use crate::nexus::jam::form::Upto;
use crate::nexus::jam::ids::Handle;
use crate::nexus::jam::limits::{FOUND_MAX, SETS_KEPT, SET_FOR_MS};
use crate::nexus::jam::text::{Query, Shown};
use std::collections::{BTreeMap, VecDeque};

struct Set {
    query: u64,
    library: u64,
    until: Time,
    songs: Vec<(Handle, Song)>,
}

/// Each member's last answers, by its participant number.
#[derive(Default)]
pub(super) struct Finds(BTreeMap<u64, VecDeque<Set>>);

const AUDIO: [&str; 14] = ["mp3", "flac", "ogg", "opus", "m4a", "aac", "wav", "wma", "aif", "aiff", "ape", "alac", "wv", "mp4"];

/// Text that is an address, a path or the name of a file, and no title.
fn no_title(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    let ending = lower.rsplit_once('.').map_or("", |(_, ending)| ending);
    lower.is_empty() || lower.contains("://") || lower.starts_with("www.") || lower.starts_with('/') || lower.contains(":\\") || AUDIO.contains(&ending)
}

/// Whether a guest may find this, and add it: a song of the library, known by its title.
pub fn may_be_found(song: &Song) -> bool {
    !song.id.is_empty() && song.radio_url.is_empty() && !no_title(&song.title) && (song.artist_label().is_empty() || !no_title(song.artist_label()))
}

impl Finds {
    /// The first ten of `songs`, best first, that a guest may find, each under a handle of its
    /// own. None: there was no randomness to be had.
    pub(super) fn answer(
        &mut self, (participant, query, library): (u64, u64, u64), text: &Query, songs: Vec<Song>, now: Time, mut handle: impl FnMut() -> Option<Handle>,
    ) -> Option<Upto<app::Song, FOUND_MAX>> {
        let exact = |song: &Song| song.title.trim().to_lowercase() == text.as_str().to_lowercase();
        let found = songs.into_iter().filter(|song| may_be_found(song) && (!text.whole_title_only() || exact(song)));
        let songs = found.take(FOUND_MAX).map(|song| Some((handle()?, song))).collect::<Option<Vec<_>>>()?;
        // Ten of the longest that can be shown are well within `FOUND_BYTES`.
        let shown = songs.iter()
            .map(|(handle, song)| app::Song { handle: *handle, title: Shown::new(&song.title), artist: Shown::new(song.artist_label()) })
            .collect();
        let sets = self.0.entry(participant).or_default();
        sets.push_back(Set { query, library, until: now + SET_FOR_MS, songs });
        while sets.len() > SETS_KEPT {
            sets.pop_front();
        }
        Upto::new(shown)
    }

    /// The song this member was given this handle for, by that search of this library.
    pub(super) fn song(&mut self, participant: u64, add: &app::AddSong, now: Time) -> Option<Song> {
        let sets = self.0.get_mut(&participant)?;
        sets.retain(|set| now < set.until);
        let set = sets.iter().find(|set| set.query == add.query && set.library == add.library)?;
        set.songs.iter().find(|(handle, _)| *handle == add.handle).map(|(_, song)| song.clone())
    }

    /// Keep only what those still in the Jam were given.
    pub(super) fn only(&mut self, here: impl Fn(u64) -> bool) {
        self.0.retain(|participant, _| here(*participant));
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}
