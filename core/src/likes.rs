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

use std::collections::HashMap;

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
#[derive(Debug, Clone, Default)]
pub struct Likes {
    serial: u64,
    songs: HashMap<String, Song>,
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
            Outcome::Done => song.server = Some(liked),
            Outcome::Refused => {
                // The server has what it had: not what this write asked.
                song.server = Some(!liked);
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
    }
}

#[cfg(test)]
mod tests;
