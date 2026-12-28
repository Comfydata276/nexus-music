//! What a device keeps of an account's requests for the next time the app runs: which of them
//! it still waits to tell about, and which playlist waits for which song.
//!
//! The app keeps the file: one for each account on each server (and each time that server was
//! put back), as [`Kept::write`] gives it, written whenever that differs from what was written
//! last.

use super::{Arrivals, Known, Own, Row, State, Trouble, Went, What};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A song that never came is not waited for longer than this.
const WAITED_FOR_S: i64 = 90 * 24 * 60 * 60;

/// A song an imported playlist is to have once it is here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fill {
    pub what: What,
    /// Its id. Empty: none of its songs were found when it was imported, so it is not made yet,
    /// and goes by its name.
    pub playlist: String,
    pub name: String,
    /// When the song was put in the playlist it was imported from (0: not said), and when it
    /// was asked for, in seconds.
    pub added: i64,
    pub asked: i64,
}

impl Fill {
    /// Whether both are for the same playlist.
    pub(super) fn beside(&self, other: &Self) -> bool {
        self.is_for(&other.playlist, &other.name)
    }

    fn is_for(&self, playlist: &str, name: &str) -> bool {
        self.playlist == playlist && (!playlist.is_empty() || self.name == name)
    }
}

/// What one playlist is to be given now, with [`crate::playlists::sending`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Due {
    /// Empty: give them to the person's own playlist of this name, and make it if there is none.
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
    /// What playlists were given since the last import.
    #[serde(skip)]
    given: Vec<Fill>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Telling {
    arrivals: Arrivals,
    arrived: Vec<Row>,
    /// A library refresh must have started strictly after this generation.
    after_gen: u64,
    /// Monotonic clock (`at_ms`) when arrival was noticed; None when time is not tracked.
    since_ms: Option<u64>,
    /// Completed post-arrival refreshes that still saw something missing or short.
    looked: u8,
}

impl Kept {
    /// `file`: what is there, or None. One that cannot be read is an error: put it aside under
    /// another name, never write over it, and begin with an empty one.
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

    /// A file was imported, and has a report of its own: what playlists were given before it is no
    /// reason to leave any of its songs out.
    pub fn imported(&mut self) {
        self.given.clear();
    }

    /// An import's missing songs were asked for with a press: those of `fills` the playlists are
    /// still to have, for [`Kept::wait_for`]. All of them, also the ones that are on their way or
    /// here by now without the playlist having them; but not one it was given since the import:
    /// if it is not there, the person took it out.
    ///
    /// Then ask [`Kept::due`] at once, as some may be here, and also where nothing is left to
    /// ask for ([`super::Left::Songs`] with none).
    pub fn still_to_give(&self, fills: Vec<Fill>) -> Vec<Fill> {
        let given = |fill: &Fill| self.given.iter().any(|given| {
            // (The import knows a playlist that it did not make by its name alone.)
            let same_list = fill.beside(given) || fill.playlist.is_empty() && fill.name == given.name;
            same_list && fill.what.same(&given.what)
        });
        fills.into_iter().filter(|fill| !given(fill)).collect()
    }

    /// A list is about to be asked for, for a playlist: write the file, and only then send it,
    /// so that an app closed meanwhile still knows. The same song for the same playlist waits
    /// once.
    pub fn wait_for(&mut self, fills: impl IntoIterator<Item = Fill>) {
        for fill in fills {
            self.fills.retain(|held| !held.beside(&fill) || !held.what.same(&fill.what));
            self.fills.push(fill);
        }
    }

    /// How asking for them went. If the server turned all of them down, they are not waited for,
    /// but for those asked for before. (With no answer it may have taken them.)
    pub fn went(&mut self, went: &Went, fills: &[Fill], known: &Known) {
        if went.taken > 0 || !matches!(went.trouble, Some(Trouble::Refused { .. })) {
            return;
        }
        let refused: Vec<&Fill> = fills.iter()
            .filter(|fill| !known.rows().any(|row| row.state != State::TakenBack && row.what.same(&fill.what))).collect();
        self.fills.retain(|held| !refused.iter().any(|fill| fill.beside(held) && fill.what.same(&held.what)));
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
            let at = due.iter().position(|due| fill.is_for(&due.playlist, &due.name)).unwrap_or_else(|| {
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
    /// due again, and a song that is there already is not added twice.) `playlist`: its id now;
    /// one that was just made has the rest of its songs come to it by that, and is known by it from
    /// then on.
    pub fn filled(&mut self, done: &Due, playlist: &str) {
        self.given.extend(self.fills.iter().filter(|fill| fill.is_for(&done.playlist, &done.name) && done.fills.iter().any(|what| what.same(&fill.what))).cloned());
        self.fills.retain(|fill| !fill.is_for(&done.playlist, &done.name) || !done.fills.iter().any(|what| what.same(&fill.what)));
        for fill in self.fills.iter_mut().chain(&mut self.taken_off).chain(&mut self.given).filter(|fill| fill.playlist.is_empty() && fill.is_for(&done.playlist, &done.name)) {
            fill.playlist = playlist.to_owned();
        }
    }

    // ---- what arrives ----------------------------------------------------------------------------------

    /// A press was taken, or a row tried again: this is the row.
    pub fn asked(&mut self, row: &Row) {
        if row.state == State::Here {
            return;
        }
        self.told_of(row);
        let (back, off) = std::mem::take(&mut self.taken_off).into_iter().partition(|fill| fill.what.same(&row.what));
        self.taken_off = off;
        self.wait_for(Vec::from(back));
    }

    /// A row was taken off the list: no playlist gets it any more, unless that is undone.
    pub fn taken_off(&mut self, row: &Row) {
        // (It came before it could be taken off: the next look at the list tells that.)
        if row.state == State::Here {
            return;
        }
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
        !self.list_read_inner(known, 0, None).is_empty()
    }

    /// Like [`Kept::list_read`], also recording the library refresh generation and monotonic time
    /// so a pre-arrival refresh cannot release an arrived album's Play button and nothing waits
    /// past [`super::ALBUM_WAIT_MS`].
    pub fn list_read_after(&mut self, known: &Known, after_gen: u64, at_ms: u64) -> Vec<Row> {
        self.list_read_inner(known, after_gen, Some(at_ms))
    }

    fn list_read_inner(&mut self, known: &Known, after_gen: u64, since_ms: Option<u64>) -> Vec<Row> {
        if self.telling.is_some() {
            return Vec::new();
        }
        let mut arrivals = self.arrivals.clone();
        let arrived: Vec<Row> = arrivals.look(known.rows()).into_iter().cloned().collect();
        if known.ready() {
            arrivals.only(known.rows());
        }
        if arrived.is_empty() {
            self.arrivals = arrivals;
            return Vec::new();
        }
        let out = arrived.clone();
        self.telling = Some(Telling { arrivals, arrived, after_gen, since_ms, looked: 0 });
        out
    }

    /// The app's copy of the library is as new as it can be: after every look at it, whatever
    /// that was for. Gives what has come and is to be told now ([`super::Note::arrived`]), once
    /// [`Kept::due`] was seen to. None: that look may have begun before it came, so have the
    /// library looked at once more.
    pub fn library_read(&mut self, own: &dyn Own, now_s: i64) -> Option<Vec<Row>> {
        let next = self.telling.as_ref().map_or(1, |telling| telling.after_gen.saturating_add(1));
        self.library_read_after(next, own, now_s, 0)
    }

    /// Like [`Kept::library_read`], requiring a refresh that began strictly after the arrival
    /// (`refresh > after_gen`), checking album track totals ([`Row::ready_in`]), and ending the
    /// wait after [`super::ALBUM_WAIT_LOOKS`] post-arrival refreshes (or [`super::ALBUM_WAIT_MS`]
    /// when an album is pending).
    pub fn library_read_after(&mut self, refresh: u64, own: &dyn Own, now_s: i64, at_ms: u64) -> Option<Vec<Row>> {
        self.fills.retain(|fill| now_s.saturating_sub(fill.asked) < WAITED_FOR_S);
        let expired = self.has_expired_telling(at_ms);
        let Some(telling) = &mut self.telling else { return Some(Vec::new()) };
        if !expired {
            if refresh <= telling.after_gen {
                return None;
            }
            let all_there = telling.arrived.iter().all(|row| row.ready_in(own));
            if !all_there {
                telling.looked = telling.looked.saturating_add(1);
                if telling.looked < super::ALBUM_WAIT_LOOKS {
                    telling.after_gen = refresh;
                    return None;
                }
            }
        }
        let told = self.telling.take()?;
        self.arrivals = told.arrivals;
        Some(told.arrived)
    }

    /// Whether a pending album arrival announcement has reached [`super::ALBUM_WAIT_MS`].
    /// Song-only arrivals stay pending through the five-minute library read deferral so they are
    /// announced once, when this PC's copy can play them.
    pub fn has_expired_telling(&self, at_ms: u64) -> bool {
        self.telling_album()
            && self.telling.as_ref().is_some_and(|telling| telling.since_ms.is_some_and(|since| at_ms.saturating_sub(since) >= super::ALBUM_WAIT_MS))
    }

    /// Whether a pending arrival announcement includes an album.
    pub fn telling_album(&self) -> bool {
        self.telling.as_ref().is_some_and(|telling| telling.arrived.iter().any(|row| matches!(row.what, What::Album(_))))
    }

    /// Releases a pending arrival announcement if [`super::ALBUM_WAIT_MS`] has elapsed without a
    /// completing post-arrival library refresh.
    pub fn telling_expired(&mut self, at_ms: u64) -> Option<Vec<Row>> {
        if !self.has_expired_telling(at_ms) {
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
