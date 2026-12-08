//! Likes and unlikes of songs made here, on their way to the music server.
//!
//! The heart shows the person's last press at once. The presses for one song reach the server
//! in the order they were made, one write at a time, so the last press is what the server ends
//! with, as on screen:
//!
//! * a press made while a write for the song is out waits; when that write is answered, the
//!   newest press is sent if the server does not have it already, and the ones in between are
//!   never sent;
//! * a refusal of an older press never undoes a newer one: only when the server refuses the
//!   write made for the newest press does the heart go back, and the person is told;
//! * a write whose result is not known (no answer, the server out of reach) is settled against
//!   the server before anything more is sent or claimed: the song's like is read back, and the
//!   newest press sent only if the server does not have it;
//! * offline, the newest press for each song is held, and sent the same way when the server is
//!   there again; the server being there again frees every song, a write still out included,
//!   so the newest press goes out when that write is answered, in whichever order the two come;
//! * each read-back has a number, and only the newest for a song settles it; a press made while
//!   one is out waits for it; one that fails is asked again after a back-off (as the lists',
//!   [`crate::own_lists::backoff_ms`]), so no heart is left waiting for good;
//! * what must survive a restart is on disk: the newest press of a song is written down
//!   whenever it replaces a press written down, whenever its result is not known, offline, and
//!   for every song not yet known to be on the server when the app ends ([`Likes::exit`]); and a
//!   press settled leaves nothing written down that a restart could send again
//!   ([`Act::Save`]).
//!
//! Until the server has the newest press the song is [`Likes::pending`], and the app shows a
//! quiet sign of it.
//!
//! A song's heart is one fact wherever it is drawn (the player bar, the mini player, the
//! taskbar, every row), with one source ([`Likes::liked`]): the person's own press while the
//! server does not have it yet; else what the server is known to have said of the song since
//! Liked songs was last taken (a write's answer, a read-back); else whether the server's Liked
//! songs, as last taken, has it ([`Likes::took_list`]); else, before any of that, what the song
//! itself says. A song followed from another device says nothing of its like: until Liked
//! songs is known its heart is not known ([`Likes::liked_known`]).

use std::collections::{HashMap, HashSet};

/// How a write came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The server did it.
    Done,
    /// The server answered and said no.
    Refused,
    /// No answer that says either: no connection, a time-out, something else answering.
    Unknown,
}

/// What the app is to do for a song.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// Send this write (like or unlike), and hand its result back with its number.
    Send { id: String, write: u64, liked: bool },
    /// Read the song's like from the server and hand it back with this check's number
    /// ([`Likes::checked`]).
    Check { id: String, check: u64 },
    /// A read-back failed: ask [`Likes::retry_check`] for `id` after `after_ms` (while online; the
    /// server being there again asks it anyway).
    CheckLater { id: String, after_ms: u64 },
    /// The server refused the newest press: draw the song's heart, and every list, back to
    /// `liked`, and tell the person.
    Back { id: String, liked: bool },
    /// The server has the newest press: the song is no longer pending.
    Settled { id: String, liked: bool },
    /// Write the file of what waits again, with [`Likes::written`]: a press written down was
    /// replaced or settled, or a newest press is to be written down.
    Save,
}

#[derive(Debug, Clone)]
struct Song {
    /// The newest press, and its number.
    wanted: bool,
    pressed: u64,
    /// What the server is known to have, if known.
    server: Option<bool>,
    /// The write out: its number, what it asks, and the press it was made for.
    out: Option<(u64, bool, u64)>,
    /// A write's result is not known: the server is to be asked before anything else.
    unknown: bool,
    /// The read-back out, by its number.
    check: Option<u64>,
    /// Read-backs failed in a row, and whether one waits for [`Likes::retry_check`].
    check_failures: u32,
    check_waiting: bool,
    /// Waiting for the server to be there (offline).
    held: bool,
    /// The newest press is written down in the file of what waits.
    written: bool,
}

/// The songs with presses not yet known to be on the server, for one account.
/// Which hearts a reading of Liked songs changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hearts {
    /// None.
    Same,
    /// Those of these songs.
    These(Vec<String>),
    /// Any of them may have.
    Any,
}

impl Hearts {
    pub fn changed(&self) -> bool {
        *self != Hearts::Same
    }
}

#[derive(Debug, Clone, Default)]
pub struct Likes {
    serial: u64,
    songs: HashMap<String, Song>,
    /// The server's Liked songs as last taken (None: not yet, for this account).
    list: Option<HashSet<String>>,
    /// Liked songs in the order last taken, to tell what a new reading changed without
    /// making the list again (it is thousands of songs: C59 B6).
    order: Vec<String>,
    /// What the server is known to have said of a song since then (a write's answer, a
    /// read-back): newer than the list.
    heard: HashMap<String, bool>,
}

impl Likes {
    pub fn new() -> Self {
        Self::default()
    }

    fn number(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    /// The person pressed the heart of `id`: `liked` is what they asked for. `offline`: the
    /// server can't be reached now. (What the heart showed before is not taken to be what the
    /// server has: the first write for a song is always sent.)
    pub fn press(&mut self, id: &str, liked: bool, offline: bool) -> Vec<Act> {
        let pressed = self.number();
        let song = self.songs.entry(id.to_string()).or_insert(Song {
            wanted: liked, pressed, server: None, out: None, unknown: false, check: None, check_failures: 0,
            check_waiting: false, held: false, written: false,
        });
        song.wanted = liked;
        song.pressed = pressed;
        let mut acts = Vec::new();
        if offline {
            song.held = true;
            song.written = true;
        }
        // The press replaces one written down (or is held): the newest is written down now.
        if song.written {
            acts.push(Act::Save);
        }
        if offline || song.out.is_some() || song.check.is_some() {
            // It goes when the server is there, or when the write or read-back out is in.
            return acts;
        }
        acts.extend(self.next(id));
        acts
    }

    /// What follows for `id` with nothing out.
    fn next(&mut self, id: &str) -> Vec<Act> {
        let number = self.serial + 1;
        let Some(song) = self.songs.get_mut(id) else { return Vec::new() };
        if song.held || song.out.is_some() || song.check.is_some() {
            return Vec::new();
        }
        if song.unknown {
            if song.check_waiting {
                return Vec::new();
            }
            song.check = Some(number);
            self.serial = number;
            return vec![Act::Check { id: id.to_string(), check: number }];
        }
        if song.server == Some(song.wanted) {
            let liked = song.wanted;
            let written = song.written;
            self.songs.remove(id);
            let mut acts = vec![Act::Settled { id: id.to_string(), liked }];
            if written {
                acts.push(Act::Save);
            }
            return acts;
        }
        song.out = Some((number, song.wanted, song.pressed));
        self.serial = number;
        vec![Act::Send { id: id.to_string(), write: number, liked: song.wanted }]
    }

    /// The write numbered `write` for `id` came out as `outcome`.
    pub fn result(&mut self, id: &str, write: u64, outcome: Outcome) -> Vec<Act> {
        let Some(song) = self.songs.get_mut(id) else { return Vec::new() };
        let Some((_, liked, press)) = song.out.filter(|(number, ..)| *number == write) else { return Vec::new() };
        song.out = None;
        match outcome {
            Outcome::Done => {
                song.server = Some(liked);
                self.heard.insert(id.to_string(), liked);
            }
            Outcome::Refused => {
                // The server has what it had: not what this write asked.
                song.server = Some(!liked);
                self.heard.insert(id.to_string(), !liked);
                if song.pressed == press {
                    // The write was for the newest press, and refused: the heart goes back.
                    let written = song.written;
                    self.songs.remove(id);
                    let mut acts = vec![Act::Back { id: id.to_string(), liked: !liked }];
                    if written {
                        acts.push(Act::Save);
                    }
                    return acts;
                }
                // An older press was refused: never undoes a newer one, which is sent in its
                // own right (and only its own refusal puts the heart back).
            }
            Outcome::Unknown => {
                song.server = None;
                song.unknown = true;
                // Not known to be on the server: written down until it is settled.
                if !song.written {
                    song.written = true;
                    let mut acts = vec![Act::Save];
                    acts.extend(self.next(id));
                    return acts;
                }
            }
        }
        self.next(id)
    }

    /// The server's like of `id`, read for the read-back numbered `check` (None: it could not be
    /// read). Only the newest read-back for the song settles it; one that failed is asked again
    /// after a back-off.
    pub fn checked(&mut self, id: &str, check: u64, server: Option<bool>) -> Vec<Act> {
        let Some(song) = self.songs.get_mut(id) else { return Vec::new() };
        if song.check != Some(check) {
            return Vec::new();
        }
        song.check = None;
        let Some(server) = server else {
            song.check_failures += 1;
            song.check_waiting = true;
            return vec![Act::CheckLater { id: id.to_string(), after_ms: crate::own_lists::backoff_ms(song.check_failures) }];
        };
        song.unknown = false;
        song.check_failures = 0;
        song.server = Some(server);
        self.heard.insert(id.to_string(), server);
        self.next(id)
    }

    /// The back-off after a failed read-back of `id` is over: it is asked again (unless the
    /// server being there again asked it already).
    pub fn retry_check(&mut self, id: &str) -> Vec<Act> {
        let Some(song) = self.songs.get_mut(id) else { return Vec::new() };
        if !song.check_waiting {
            return Vec::new();
        }
        song.check_waiting = false;
        self.next(id)
    }

    /// The server is there again: every song is free to go on, a write or read-back still out
    /// included (its newest press goes when that is in); what was held is sent, and what was not
    /// known is asked.
    pub fn reconnected(&mut self) -> Vec<Act> {
        let mut ids: Vec<String> = self.songs.keys().cloned().collect();
        ids.sort();
        let mut acts = Vec::new();
        for id in ids {
            if let Some(song) = self.songs.get_mut(&id) {
                song.held = false;
                song.check_waiting = false;
            }
            acts.extend(self.next(&id));
        }
        acts
    }

    /// A press written down earlier and not yet known to be on the server (read back at
    /// start-up): held until the server is there, and settled against the server then.
    pub fn restore(&mut self, id: &str, liked: bool) {
        let pressed = self.number();
        self.songs.insert(id.to_string(), Song {
            wanted: liked, pressed, server: None, out: None, unknown: true, check: None, check_failures: 0,
            check_waiting: false, held: true, written: true,
        });
    }

    /// The app is ending: every song not yet known to be on the server is to be written down
    /// (its newest press). Returns whether anything is, to write the file of what waits.
    pub fn exit(&mut self) -> bool {
        for song in self.songs.values_mut() {
            song.written = true;
        }
        !self.songs.is_empty()
    }

    /// The presses to write down in the file of what waits, newest per song.
    pub fn written(&self) -> Vec<(String, bool)> {
        let mut written: Vec<(String, bool)> =
            self.songs.iter().filter(|(_, song)| song.written).map(|(id, song)| (id.clone(), song.wanted)).collect();
        written.sort();
        written
    }

    /// Whether the newest press for `id` is written down.
    pub fn is_written(&self, id: &str) -> bool {
        self.songs.get(id).is_some_and(|song| song.written)
    }

    /// Whether the server is not yet known to have the newest press for `id`.
    pub fn pending(&self, id: &str) -> bool {
        self.songs.contains_key(id)
    }

    /// The newest press for `id`, while it is pending: it is what the heart shows.
    pub fn shown(&self, id: &str) -> Option<bool> {
        self.songs.get(id).map(|song| song.wanted)
    }

    /// Every pending song's newest press.
    pub fn owed(&self) -> Vec<(String, bool)> {
        let mut owed: Vec<(String, bool)> = self.songs.iter().map(|(id, song)| (id.clone(), song.wanted)).collect();
        owed.sort();
        owed
    }

    /// Pending songs, counted.
    pub fn count(&self) -> usize {
        self.songs.len()
    }

    /// Another account's turn: nothing of the last one's (it was written down under it).
    pub fn forget(&mut self) {
        self.songs.clear();
        self.list = None;
        self.order.clear();
        self.heard.clear();
    }

    /// A reading of Liked songs was taken, as the server sent it (before the presses not yet on
    /// the server are put over it): every heart follows it. (A reading asked before a write
    /// reached the server is never taken, so it is newer than every answer heard.) Returns
    /// whether any heart may have changed.
    pub fn took_list<I: IntoIterator<Item = S>, S: AsRef<str>>(&mut self, ids: I) -> bool {
        self.take_list(ids).changed()
    }

    /// As `took_list`, saying which hearts may have changed (B6: only those are drawn again).
    pub fn take_list<I: IntoIterator<Item = S>, S: AsRef<str>>(&mut self, ids: I) -> Hearts {
        let ids: Vec<S> = ids.into_iter().collect();
        let heard = std::mem::take(&mut self.heard);
        let hearts = self.take_order(&ids);
        let list = self.list.as_ref().expect("taken");
        let mut differ: Vec<String> = heard.into_iter().filter(|(id, liked)| list.contains(id) != *liked).map(|(id, _)| id).collect();
        match hearts {
            Hearts::Any => Hearts::Any,
            Hearts::These(mut these) => {
                these.append(&mut differ);
                Hearts::These(these)
            }
            Hearts::Same if differ.is_empty() => Hearts::Same,
            Hearts::Same => Hearts::These(differ),
        }
    }

    /// Makes `ids` the list, changing only what differs from the order last taken where that
    /// is a short run together (a song or two liked or unliked). Returns which songs are in it
    /// now and were not, or the other way round.
    fn take_order<S: AsRef<str>>(&mut self, ids: &[S]) -> Hearts {
        const MOST: usize = 64;
        let Some(list) = self.list.as_mut() else {
            self.order = ids.iter().map(|id| id.as_ref().to_string()).collect();
            self.list = Some(self.order.iter().cloned().collect());
            return Hearts::Any;
        };
        let old = &self.order;
        let both = old.len().min(ids.len());
        let first = (0..both).find(|&at| old[at] != ids[at].as_ref()).unwrap_or(both);
        let last = (0..both - first).find(|&back| old[old.len() - 1 - back] != ids[ids.len() - 1 - back].as_ref()).unwrap_or(both - first);
        let (gone, came) = (first..old.len() - last, first..ids.len() - last);
        if gone.is_empty() && came.is_empty() {
            return Hearts::Same;
        }
        if gone.len() + came.len() > MOST {
            let before = std::mem::take(list);
            self.order = ids.iter().map(|id| id.as_ref().to_string()).collect();
            let list = self.list.insert(self.order.iter().cloned().collect());
            return if *list == before { Hearts::Same } else { Hearts::Any };
        }
        let mut changed = Vec::new();
        for id in &old[gone.clone()] {
            // (A song in the list twice stays while a copy of it does.)
            if !ids.iter().any(|other| other.as_ref() == id.as_str()) && list.remove(id.as_str()) {
                changed.push(id.clone());
            }
        }
        for id in &ids[came.clone()] {
            if list.insert(id.as_ref().to_string()) {
                changed.push(id.as_ref().to_string());
            }
        }
        self.order.splice(gone, ids[came].iter().map(|id| id.as_ref().to_string()));
        if changed.is_empty() { Hearts::Same } else { Hearts::These(changed) }
    }

    /// A copy of Liked songs kept on this PC (memory or disk), with the presses made here put
    /// into it: taken as the list only while no reading of the server's is known. Returns
    /// whether it was.
    pub fn took_kept<I: IntoIterator<Item = S>, S: AsRef<str>>(&mut self, ids: I) -> bool {
        if self.list.is_some() {
            return false;
        }
        self.order = ids.into_iter().map(|id| id.as_ref().to_string()).collect();
        self.list = Some(self.order.iter().cloned().collect());
        true
    }

    /// Whether Liked songs is known (a reading, or a kept copy), for this account.
    pub fn list_known(&self) -> bool {
        self.list.is_some()
    }

    /// The heart of `id` where it is known without the song: the person's own press while it is
    /// pending, else what the server said of it since Liked songs was taken, else whether Liked
    /// songs has it. None while Liked songs is not known and nothing was heard.
    pub fn liked_known(&self, id: &str) -> Option<bool> {
        self.shown(id)
            .or_else(|| self.heard.get(id).copied())
            .or_else(|| self.list.as_ref().map(|list| list.contains(id)))
    }

    /// The heart of `id`: [`Likes::liked_known`], else what the song itself says (`field`).
    pub fn liked(&self, id: &str, field: bool) -> bool {
        self.liked_known(id).unwrap_or(field)
    }
}

#[cfg(test)]
mod tests;
