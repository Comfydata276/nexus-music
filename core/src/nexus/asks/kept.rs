//! What a device keeps of an account's requests for the next time the app runs: which of them
//! it still waits to tell about, and which playlist waits for which song.
//!
//! The app keeps the file: one for each account on each server (and each time that server was
//! put back), as [`Kept::write`] gives it, written whenever that differs from what was written
//! last.

use super::{Arrivals, Known, Own, Row, State, What};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A song that never came is not waited for longer than this.
const WAITED_FOR_S: i64 = 90 * 24 * 60 * 60;

/// A song an imported playlist is to have once it is here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fill {
    pub what: What,
    pub playlist: String,
    pub name: String,
    /// When the song was put in the playlist it was imported from (0: not said), and when it
    /// was asked for, in seconds.
    pub added: i64,
    pub asked: i64,
}

/// What one playlist is to be given now, with [`crate::playlists::sending`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Due {
    pub playlist: String,
    pub name: String,
    /// The library's ids, with the dates of [`Fill::added`].
    pub songs: Vec<(String, i64)>,
    fills: Vec<What>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    arrivals: Arrivals,
    fills: Vec<Fill>,
    /// What has come and is not told yet, and what is waited for once it is. Not in the file:
    /// if the app is closed before, it is found again.
    #[serde(skip)]
    telling: Option<Telling>,
    /// The playlists' songs whose request was just taken off, should that be undone.
    #[serde(skip)]
    taken_off: Vec<Fill>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Telling {
    arrivals: Arrivals,
    arrived: Vec<Row>,
    /// The library was looked at once and did not have all of it.
    looked: bool,
}

impl Kept {
    /// `file`: what is there, or None. One that cannot be read is an error: keep nothing then,
    /// and do not write over it.
    pub fn read(file: Option<&[u8]>) -> Result<Self, serde_json::Error> {
        file.map_or_else(|| Ok(Self::default()), serde_json::from_slice)
    }

    pub fn write(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// Something is on its way, and is to be told when it comes: for [`Known::look_in`].
    pub fn waiting(&self) -> bool {
        self.arrivals.waiting()
    }

    // ---- playlists that wait for songs ---------------------------------------------------------------

    /// A list was asked for, for a playlist. The same song for the same playlist waits once.
    pub fn wait_for(&mut self, fills: impl IntoIterator<Item = Fill>) {
        for fill in fills {
            self.fills.retain(|held| held.playlist != fill.playlist || !held.what.same(&fill.what));
            self.fills.push(fill);
        }
    }

    /// Which playlists can be given their songs now: asked each time the app has a new copy of
    /// the library. A row that has arrived knows more of its song than the list that was
    /// imported (its recording), so it is asked by that.
    pub fn due(&self, known: &Known, own: &dyn Own) -> Vec<Due> {
        if self.fills.is_empty() {
            return Vec::new();
        }
        let mut here: HashMap<_, Vec<&Row>> = HashMap::new();
        for row in known.rows().filter(|row| row.state == State::Here) {
            here.entry(names(&row.what)).or_default().push(row);
        }
        let mut due: Vec<Due> = Vec::new();
        for fill in &self.fills {
            let row = here.get(&names(&fill.what)).and_then(|rows| rows.iter().find(|row| row.what.same(&fill.what)));
            let Some(song) = row.and_then(|row| row.what.own(own)).or_else(|| fill.what.own(own)) else { continue };
            let at = due.iter().position(|due| due.playlist == fill.playlist).unwrap_or_else(|| {
                due.push(Due { playlist: fill.playlist.clone(), name: fill.name.clone(), songs: Vec::new(), fills: Vec::new() });
                due.len() - 1
            });
            due[at].fills.push(fill.what.clone());
            if !due[at].songs.iter().any(|(there, _)| crate::ids::same(there, &song)) {
                due[at].songs.push((song, fill.added));
            }
        }
        due
    }

    /// The playlist has them, or is gone. (Not before: if the app is closed meanwhile they are
    /// due again, and a song that is there already is not added twice.)
    pub fn filled(&mut self, done: &Due) {
        self.fills.retain(|fill| fill.playlist != done.playlist || !done.fills.iter().any(|what| what.same(&fill.what)));
    }

    // ---- what arrives ----------------------------------------------------------------------------------

    /// A press was taken, or a row tried again: this is the row.
    pub fn asked(&mut self, row: &Row) {
        self.told_of(row);
        let (back, off) = std::mem::take(&mut self.taken_off).into_iter().partition(|fill| fill.what.same(&row.what));
        self.taken_off = off;
        self.wait_for(Vec::from(back));
    }

    /// A row was taken off the list: no playlist gets it any more, unless that is undone.
    pub fn taken_off(&mut self, row: &Row) {
        self.told_of(row);
        let (off, stay) = std::mem::take(&mut self.fills).into_iter().partition(|fill| fill.what.same(&row.what));
        (self.taken_off, self.fills) = (off, stay);
    }

    fn told_of(&mut self, row: &Row) {
        self.arrivals.look([row]);
        if let Some(telling) = &mut self.telling {
            telling.arrivals.look([row]);
        }
    }

    /// A look at the list has ended ([`Known::took`] gave no further one). True: something has
    /// come. Have the library looked at now, and then ask [`Kept::library_read`].
    pub fn list_read(&mut self, known: &Known) -> bool {
        if self.telling.is_some() {
            return false;
        }
        let mut arrivals = self.arrivals.clone();
        let arrived: Vec<Row> = arrivals.look(known.rows()).into_iter().cloned().collect();
        if known.ready() {
            arrivals.only(known.rows());
        }
        if arrived.is_empty() {
            self.arrivals = arrivals;
            return false;
        }
        self.telling = Some(Telling { arrivals, arrived, looked: false });
        true
    }

    /// The app's copy of the library is as new as it can be: after every look at it, whatever
    /// that was for. Gives what has come and is to be told now ([`super::Note::arrived`]), once
    /// [`Kept::due`] was seen to. None: that look may have begun before it came, so have the
    /// library looked at once more.
    pub fn library_read(&mut self, own: &dyn Own, now_s: i64) -> Option<Vec<Row>> {
        self.fills.retain(|fill| now_s.saturating_sub(fill.asked) < WAITED_FOR_S);
        let Some(telling) = &mut self.telling else { return Some(Vec::new()) };
        let all_there = telling.arrived.iter().all(|row| row.what.own(own).is_some());
        if !all_there && !std::mem::replace(&mut telling.looked, true) {
            return None;
        }
        let told = self.telling.take()?;
        self.arrivals = told.arrivals;
        Some(told.arrived)
    }
}

/// The songs a list is short of, each once, though several playlists wait for it.
pub fn wants(fills: &[Fill]) -> Vec<What> {
    let mut seen: HashMap<_, Vec<&What>> = HashMap::new();
    let mut wants = Vec::new();
    for fill in fills {
        let there = seen.entry(names(&fill.what)).or_default();
        if !there.iter().any(|what| what.same(&fill.what)) {
            there.push(&fill.what);
            wants.push(fill.what.clone());
        }
    }
    wants
}

fn names(what: &What) -> (String, String) {
    (what.title().to_lowercase(), what.artist().to_lowercase())
}

#[cfg(test)]
mod tests;
