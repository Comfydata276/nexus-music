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
//!   there again.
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
    /// Read the song's like from the server and hand it back ([`Likes::checked`]).
    Check { id: String },
    /// Offline: write the song's newest press down, to be sent when the server is there.
    Hold { id: String, liked: bool },
    /// The server refused the newest press: draw the song's heart, and every list, back to
    /// `liked`, and tell the person.
    Back { id: String, liked: bool },
    /// The server has the newest press: the song is no longer pending.
    Settled { id: String, liked: bool },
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
    /// Waiting for the server to be there (offline).
    held: bool,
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

    /// The person pressed the heart of `id`: `liked` is what they asked for. `offline`: the
    /// server can't be reached now. (What the heart showed before is not taken to be what the
    /// server has: the first write for a song is always sent.)
    pub fn press(&mut self, id: &str, liked: bool, offline: bool) -> Vec<Act> {
        self.serial += 1;
        let pressed = self.serial;
        let song = self.songs.entry(id.to_string()).or_insert(Song {
            wanted: liked, pressed, server: None, out: None, unknown: false, held: false,
        });
        song.wanted = liked;
        song.pressed = pressed;
        if offline {
            song.held = true;
            return vec![Act::Hold { id: id.to_string(), liked }];
        }
        if song.out.is_some() {
            // It goes when the write out is answered.
            return Vec::new();
        }
        self.next(id)
    }

    /// What follows for `id` with no write out.
    fn next(&mut self, id: &str) -> Vec<Act> {
        let Some(song) = self.songs.get_mut(id) else { return Vec::new() };
        if song.unknown {
            return vec![Act::Check { id: id.to_string() }];
        }
        if song.held {
            return Vec::new();
        }
        if song.server == Some(song.wanted) {
            let liked = song.wanted;
            self.songs.remove(id);
            return vec![Act::Settled { id: id.to_string(), liked }];
        }
        self.serial += 1;
        song.out = Some((self.serial, song.wanted, song.pressed));
        vec![Act::Send { id: id.to_string(), write: self.serial, liked: song.wanted }]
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
                    self.songs.remove(id);
                    return vec![Act::Back { id: id.to_string(), liked: !liked }];
                }
                // An older press was refused: never undoes a newer one, which is sent in its
                // own right (and only its own refusal puts the heart back).
            }
            Outcome::Unknown => {
                song.server = None;
                song.unknown = true;
            }
        }
        self.next(id)
    }

    /// The server's like of `id`, read after a write whose result was not known (None: it could
    /// not be read either; asked again when the server is there).
    pub fn checked(&mut self, id: &str, server: Option<bool>) -> Vec<Act> {
        let Some(song) = self.songs.get_mut(id) else { return Vec::new() };
        let Some(server) = server else { return Vec::new() };
        if song.out.is_some() {
            return Vec::new();
        }
        song.unknown = false;
        song.server = Some(server);
        self.next(id)
    }

    /// The server is there again: what was held is sent, and what was not known is asked.
    pub fn reconnected(&mut self) -> Vec<Act> {
        let mut ids: Vec<String> = self.songs.iter()
            .filter(|(_, song)| song.out.is_none() && (song.held || song.unknown))
            .map(|(id, _)| id.clone()).collect();
        ids.sort();
        let mut acts = Vec::new();
        for id in ids {
            if let Some(song) = self.songs.get_mut(&id) {
                song.held = false;
            }
            acts.extend(self.next(&id));
        }
        acts
    }

    /// A press written down earlier and not yet sent (read back at start-up): held until the
    /// server is there, and its result settled against the server then.
    pub fn restore(&mut self, id: &str, liked: bool) {
        self.serial += 1;
        let pressed = self.serial;
        self.songs.insert(id.to_string(), Song {
            wanted: liked, pressed, server: None, out: None, unknown: true, held: true,
        });
    }

    /// Whether the server is not yet known to have the newest press for `id`.
    pub fn pending(&self, id: &str) -> bool {
        self.songs.contains_key(id)
    }

    /// The newest press for `id`, while it is pending: it is what the heart shows.
    pub fn shown(&self, id: &str) -> Option<bool> {
        self.songs.get(id).map(|song| song.wanted)
    }

    /// Every pending song's newest press, to write down: what must reach the server.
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
