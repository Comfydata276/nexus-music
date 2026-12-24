//! What this PC keeps of an account's requests, in the account's own folder: which of them it
//! still waits to tell about, and which playlist waits for which song.

use std::io;
use std::path::{Path, PathBuf};

use nexus_core::nexus::asks::{Arrivals, Row, State, What};
use serde::{Deserialize, Serialize};

use crate::app_nexus_calls::Context;

/// A song that never came is not waited for longer than this.
const WAITED_FOR_S: i64 = 90 * 24 * 60 * 60;

/// A song an imported playlist is to have once it is here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Fill {
    pub what: What,
    pub playlist: String,
    pub name: String,
    /// When the song was put in the playlist it was imported from (0: not said), and when it
    /// was asked for.
    pub added: i64,
    pub asked: i64,
}

/// What one playlist is to be given now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Due {
    pub playlist: String,
    pub name: String,
    /// The library's ids, with the dates of [`Fill::added`].
    pub songs: Vec<(String, i64)>,
    fills: Vec<What>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Kept {
    pub arrivals: Arrivals,
    pub fills: Vec<Fill>,
}

pub(crate) fn file(folder: &Path, context: Context) -> PathBuf {
    folder.join(format!("asks-{}-{}-{}.json", context.backend.to_hex(), context.account.get(), context.restore))
}

impl Kept {
    /// Nothing there is nothing kept. One that cannot be read is an error: it is not to be
    /// written over with nothing.
    pub fn read(file: &Path) -> io::Result<Self> {
        match std::fs::read(file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub fn write(&self, file: &Path) -> io::Result<()> {
        crate::config::write_surely(file, &serde_json::to_vec(self)?)
    }

    /// A list was asked for, for a playlist. The same song for the same playlist waits once.
    pub fn wait_for(&mut self, fills: impl IntoIterator<Item = Fill>) {
        for fill in fills {
            self.fills.retain(|held| held.playlist != fill.playlist || !held.what.same(&fill.what));
            self.fills.push(fill);
        }
    }

    /// Taken off the list: no playlist gets it any more.
    pub fn forget(&mut self, what: &What) {
        self.fills.retain(|fill| !fill.what.same(what));
    }

    pub fn tidy(&mut self, now: i64) {
        self.fills.retain(|fill| now.saturating_sub(fill.asked) < WAITED_FOR_S);
    }

    /// Which playlists can be given their songs now. `find` says where a song is in the
    /// library. A row that has arrived knows more of its song than the list that was imported
    /// (its recording), so it is asked by that.
    pub fn due<'a>(&self, rows: impl IntoIterator<Item = &'a Row>, find: impl Fn(&What) -> Option<String>) -> Vec<Due> {
        let here: Vec<&Row> = rows.into_iter().filter(|row| row.state == State::Here).collect();
        let mut due: Vec<Due> = Vec::new();
        for fill in &self.fills {
            let row = here.iter().find(|row| row.what.same(&fill.what));
            let Some(song) = row.and_then(|row| find(&row.what)).or_else(|| find(&fill.what)) else { continue };
            let at = due.iter().position(|due| due.playlist == fill.playlist).unwrap_or_else(|| {
                due.push(Due { playlist: fill.playlist.clone(), name: fill.name.clone(), songs: Vec::new(), fills: Vec::new() });
                due.len() - 1
            });
            due[at].fills.push(fill.what.clone());
            if !due[at].songs.iter().any(|(there, _)| nexus_core::ids::same(there, &song)) {
                due[at].songs.push((song, fill.added));
            }
        }
        due
    }

    /// The playlist has them. (Not before: if the app is closed meanwhile they are due again,
    /// and a song that is there already is not added twice.)
    pub fn filled(&mut self, done: &Due) {
        self.fills.retain(|fill| fill.playlist != done.playlist || !done.fills.iter().any(|what| what.same(&fill.what)));
    }
}

#[cfg(test)]
mod tests;
