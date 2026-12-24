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
//!
//! The song on the player bar is asked about by itself while the window is shown ([`BarHeart`],
//! C65): a like or unlike made on another device reaches its heart within about
//! [`BAR_HEART_EVERY_MS`], whatever page is open, and within a reading's time of the song coming
//! to the bar. What such a reading says is taken as the server's word heard of the song
//! ([`Likes::read_song`]), never over a press, a write's answer or a read-back of the song, nor
//! over a reading of Liked songs, taken since it was asked.
//!
//! A song on several albums has one heart: every id given is taken as [`ids::recording`] says, and
//! every id handed back in an [`Act`] or in [`Hearts`] is that one. An app that keeps something
//! of its own for a press keeps it by `ids::recording` too.

use crate::ids;
use std::borrow::Cow;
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
    /// read-back, a reading of the song): newer than the list.
    heard: HashMap<String, bool>,
    /// When each song was last pressed, or had a write answered or a read-back or reading taken
    /// (by the serial): a reading of the song asked before then is not taken.
    touched: HashMap<String, u64>,
    /// When Liked songs was last taken (by the serial).
    list_mark: u64,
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
        let id = &*ids::recording(id);
        let pressed = self.number();
        let song = self.songs.entry(id.to_string()).or_insert(Song {
            wanted: liked, pressed, server: None, out: None, unknown: false, check: None, check_failures: 0,
            check_waiting: false, held: false, written: false,
        });
        song.wanted = liked;
        song.pressed = pressed;
        self.touched.insert(id.to_string(), pressed);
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
        let id = &*ids::recording(id);
        if self.songs.get(id).and_then(|song| song.out).is_some_and(|(number, ..)| number == write) {
            let mark = self.number();
            self.touched.insert(id.to_string(), mark);
        }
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
        let id = &*ids::recording(id);
        if self.songs.get(id).is_some_and(|song| song.check == Some(check)) {
            let mark = self.number();
            self.touched.insert(id.to_string(), mark);
        }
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
        let id = &*ids::recording(id);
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
        let id = &*ids::recording(id);
        let pressed = self.number();
        self.touched.insert(id.to_string(), pressed);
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
        self.songs.get(&*ids::recording(id)).is_some_and(|song| song.written)
    }

    /// Whether the server is not yet known to have the newest press for `id`.
    pub fn pending(&self, id: &str) -> bool {
        self.songs.contains_key(&*ids::recording(id))
    }

    /// The newest press for `id`, while it is pending: it is what the heart shows.
    pub fn shown(&self, id: &str) -> Option<bool> {
        self.songs.get(&*ids::recording(id)).map(|song| song.wanted)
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
        self.touched.clear();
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
        let given: Vec<S> = ids.into_iter().collect();
        let ids: Vec<Cow<'_, str>> = given.iter().map(|id| ids::recording(id.as_ref())).collect();
        self.list_mark = self.number();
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
        self.order = ids.into_iter().map(|id| ids::recording(id.as_ref()).into_owned()).collect();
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
        let id = &*ids::recording(id);
        self.shown(id)
            .or_else(|| self.heard.get(id).copied())
            .or_else(|| self.list.as_ref().map(|list| list.contains(id)))
    }

    /// The heart of `id`: [`Likes::liked_known`], else what the song itself says (`field`).
    pub fn liked(&self, id: &str, field: bool) -> bool {
        self.liked_known(id).unwrap_or(field)
    }

    /// Where things stand now, to hand back with a reading of one song asked now
    /// ([`Likes::read_song`]).
    pub fn mark(&self) -> u64 {
        self.serial
    }

    /// A reading of the song `id`, asked at `asked` ([`Likes::mark`]), says the server has it
    /// `liked`. Taken as the server's word heard of the song, unless a press for it is pending
    /// or something newer of it was taken since the reading was asked: a press, a write's
    /// answer, a read-back, another reading, or a reading of Liked songs. (A press wins over
    /// any reading; an older reading never turns a heart back.) Returns whether the heart is
    /// now other than it was.
    pub fn read_song(&mut self, id: &str, liked: bool, asked: u64) -> bool {
        self.read_song_outcome(id, liked, asked) == ReadSong::Turned
    }

    /// As [`Likes::read_song`], distinguishing a reading refused as older than a concurrent reading (`Stale`).
    pub fn read_song_outcome(&mut self, id: &str, liked: bool, asked: u64) -> ReadSong {
        let id = &*ids::recording(id);
        if self.songs.contains_key(id) { return ReadSong::Same; }
        if self.list_mark > asked || self.touched.get(id).is_some_and(|&at| at > asked) { return ReadSong::Stale; }
        let before = self.liked_known(id);
        self.heard.insert(id.to_string(), liked);
        let mark = self.number();
        self.touched.insert(id.to_string(), mark);
        if before != Some(liked) { ReadSong::Turned } else { ReadSong::Same }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadSong { Turned, Same, Stale }

/// The song on the player bar is asked about at most this often, by itself (C65): its heart is
/// no more than about this far behind the server.
pub const BAR_HEART_EVERY_MS: u64 = crate::own_lists::LOOK_EVERY_MS;

/// A song that leaves the bar this long or more after its last reading was asked is read once
/// more (C66): a like made elsewhere while it was there (a phone's heart pressed just after
/// Next, after the song's first reading) is not lost with it. One on the bar less long than
/// this (songs skipped through) is not.
pub const LEFT_AFTER_MS: u64 = 2_000;

/// A reading of one song asked for the bar's heart: hand its number back with the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongAsk {
    pub number: u64,
    pub id: String,
}

/// When to read the song on the player bar for its heart (C65), under the lists' rules
/// ([`crate::own_lists`]):
///
/// * a song coming to the bar (played here, or started by another device and followed) is read
///   at once; while it stays, at most every [`BAR_HEART_EVERY_MS`], whatever page is open;
/// * nothing is asked while the window is hidden, minimised or in the tray, or offline; shown
///   again, the song is read once the pace allows (never twice inside it); back online, at once;
/// * one reading out at a time; one with no answer after [`crate::own_lists::ASK_LOST_MS`] is
///   taken to be lost; a failed one backs off as the lists' do ([`crate::own_lists::backoff_ms`]);
/// * an answer is taken only for the reading out, while its song is still on the bar: one for a
///   song gone from the bar, asked before Offline mode was switched on, or under another account
///   ([`BarHeart::forget`]) changes nothing. (Whether it may turn the heart is
///   [`Likes::read_song`]'s to say.)
/// * the song that last left the bar [`LEFT_AFTER_MS`] or more after its last reading is read
///   once more, after the bar's own (C66); its answer is taken for it, wherever it is drawn. A
///   reading of it that fails is asked again after the back-off.
#[derive(Debug, Clone, Default)]
pub struct BarHeart {
    serial: u64,
    /// The song on the bar.
    song: Option<String>,
    /// When it was last asked about since it came to the bar.
    asked_ms: Option<u64>,
    /// The reading out: its number, its song, when it was asked, and whether it is the reading
    /// of a song that left the bar.
    out: Option<(u64, String, u64, bool)>,
    /// The song that left the bar owed one more reading (C66).
    left: Option<String>,
    failures: u32,
    backoff_until_ms: Option<u64>,
    offline: bool,
}

impl BarHeart {
    pub fn new() -> Self {
        Self::default()
    }

    /// How things stand at `now_ms`: the song on the bar, whether the window is shown, and
    /// whether the app is offline. Returns the reading to ask now, if one is due.
    pub fn look(&mut self, now_ms: u64, song: Option<&str>, shown: bool, offline: bool) -> Option<SongAsk> {
        if self.song.as_deref() != song {
            let old = std::mem::replace(&mut self.song, song.map(str::to_string));
            if old.is_some() && self.asked_ms.is_some_and(|at| now_ms.saturating_sub(at) >= LEFT_AFTER_MS) {
                self.left = old;
            }
            self.asked_ms = None;
        }
        if self.left.is_some() && self.left == self.song {
            self.left = None;
        }
        if offline && !self.offline {
            // No answer to a reading asked before now is taken.
            self.out = None;
        } else if !offline && self.offline {
            self.asked_ms = None;
        }
        self.offline = offline;
        if offline || !shown {
            return None;
        }
        if let Some((_, _, at, _)) = self.out {
            if now_ms.saturating_sub(at) < crate::own_lists::ASK_LOST_MS {
                return None;
            }
            self.out = None;
        }
        if self.backoff_until_ms.is_some_and(|until| now_ms < until) {
            return None;
        }
        let due = self.asked_ms.is_none_or(|at| now_ms.saturating_sub(at) >= BAR_HEART_EVERY_MS);
        let (id, leaving) = match self.song.clone().filter(|_| due) {
            Some(id) => {
                self.asked_ms = Some(now_ms);
                (id, false)
            }
            None => (self.left.take()?, true),
        };
        self.serial += 1;
        self.out = Some((self.serial, id.clone(), now_ms, leaving));
        Some(SongAsk { number: self.serial, id })
    }

    /// The reading numbered `number` came back at `now_ms`: the song's like (None: it could not
    /// be read). Returns the song and its like to take, if the reading is the one out and its
    /// song is still on the bar, or it was the reading of a song that left the bar.
    pub fn answered(&mut self, now_ms: u64, number: u64, liked: Option<bool>) -> Option<(String, bool)> {
        if self.out.as_ref().is_none_or(|(out, ..)| *out != number) {
            return None;
        }
        let (_, id, _, leaving) = self.out.take()?;
        let Some(liked) = liked else {
            // (A song that left the bar is still owed its reading, after the back-off, unless
            // another has left since or it is back on the bar.)
            if leaving && self.left.is_none() && self.song.as_deref() != Some(id.as_str()) {
                self.left = Some(id);
            }
            self.failures += 1;
            self.backoff_until_ms = Some(now_ms.saturating_add(crate::own_lists::backoff_ms(self.failures)));
            return None;
        };
        self.failures = 0;
        self.backoff_until_ms = None;
        (leaving || self.song.as_deref() == Some(id.as_str())).then_some((id, liked))
    }

    /// When the app is next to [`BarHeart::look`], if at all: never with no song on the bar, the
    /// window not shown, or offline.
    pub fn next_ms(&self, now_ms: u64, shown: bool, offline: bool) -> Option<u64> {
        if (self.song.is_none() && self.left.is_none()) || !shown || offline {
            return None;
        }
        let mut at = match (&self.out, self.asked_ms) {
            (Some((_, _, asked, _)), _) => asked.saturating_add(crate::own_lists::ASK_LOST_MS),
            // (A song that left the bar is read as soon as nothing is out.)
            (None, _) if self.left.is_some() => now_ms,
            (None, Some(asked)) => asked.saturating_add(BAR_HEART_EVERY_MS),
            (None, None) => now_ms,
        };
        if let Some(until) = self.backoff_until_ms {
            at = at.max(until);
        }
        Some(at.max(now_ms))
    }

    /// A peer bulk hint says likes changed: let the next [`BarHeart::look`] read the bar's song at once.
    pub fn wake(&mut self) { self.asked_ms = None; }

    pub fn reading(&self, now_ms: u64) -> bool {
        self.out.as_ref().is_some_and(|(_, _, at, _)| now_ms.saturating_sub(*at) < crate::own_lists::ASK_LOST_MS)
    }

    /// Another account's turn (a sign-out): nothing asked under the last one is taken.
    pub fn forget(&mut self) {
        let serial = self.serial;
        *self = Self { serial, ..Self::default() };
    }
}

pub const LIKE_COALESCE_MS: u64 = 150;
pub const LIKE_PACE_MS: u64 = 500;
pub const LIKE_EXPIRE_MS: u64 = 3_000;
pub const BULK_HINT_PACE_MS: u64 = crate::own_lists::FRESH_MS;
pub const MAX_HINT_OUT: usize = 2;
pub const MAX_HINT_TRACKED: usize = 5;

/// Coalesces and paces outgoing like hints after the music server confirms writes (C70).
#[derive(Debug, Clone, Default)]
pub struct LikeOutbox { pending: Option<crate::link::message::LikeHint>, since_ms: u64, sent: [Option<u64>; 2] }

impl LikeOutbox {
    pub fn note(&mut self, id: &str, now_ms: u64) {
        let id = &*ids::recording(id);
        let next = if ids::ok(id) { crate::link::message::LikeHint::Songs(vec![id.to_string()]) } else { crate::link::message::LikeHint::All };
        self.pending = Some(match self.pending.take() {
            None => { self.since_ms = now_ms; next }
            Some(old) => old.merge(next),
        });
    }

    fn ready_ms(&self) -> u64 {
        let mut at = self.since_ms.saturating_add(LIKE_COALESCE_MS);
        if let Some(last) = self.sent[1] { at = at.max(last.saturating_add(LIKE_PACE_MS)); }
        if let Some(older) = self.sent[0] { at = at.max(older.saturating_add(1_000)); }
        at
    }

    pub fn take(&mut self, now_ms: u64, peer_count: usize) -> Option<crate::link::message::LikeHint> {
        self.pending.as_ref()?;
        if peer_count == 0 || now_ms.saturating_sub(self.since_ms) > LIKE_EXPIRE_MS { self.pending = None; return None; }
        if now_ms < self.ready_ms() { return None; }
        self.sent = [self.sent[1], Some(now_ms)];
        self.pending.take()
    }

    pub fn next_ms(&self, now_ms: u64) -> Option<u64> { self.pending.as_ref().map(|_| self.ready_ms().max(now_ms)) }
    pub fn clear(&mut self) { self.pending = None; }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HintWork { ReadSong(String), ReadList, ReadBar }

/// Deduplicates, caps (at [`MAX_HINT_OUT`]), and paces music-server reads triggered by peer like hints (C70).
#[derive(Debug, Clone, Default)]
pub struct LikeInbox {
    inflight: HashMap<String, bool>,
    waiting: std::collections::VecDeque<String>,
    list_out: bool, list_owed: bool, last_list_ms: Option<u64>,
    bar_out: bool, bar_owed: bool,
}

impl LikeInbox {
    fn active_out(&self) -> usize { self.inflight.len() + usize::from(self.list_out) + usize::from(self.bar_out) }

    pub fn receive(&mut self, hint: crate::link::message::LikeHint, shown: bool, offline: bool, pending: &dyn Fn(&str) -> bool) {
        if offline || !shown { return; }
        let crate::link::message::LikeHint::Songs(ids) = hint else {
            self.clear_pending(); self.list_owed = true; self.bar_owed = true; return;
        };
        let mut add = Vec::new();
        for id in ids {
            if pending(&id) { continue; }
            if let Some(again) = self.inflight.get_mut(&id) { *again = true; }
            else if !self.waiting.iter().any(|w| w == &id) && !add.contains(&id) { add.push(id); }
        }
        if self.inflight.len() + self.waiting.len() + add.len() > MAX_HINT_TRACKED {
            self.clear_pending(); self.list_owed = true; self.bar_owed = true;
        } else {
            self.waiting.extend(add);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn drain(
        &mut self, now_ms: u64, shown: bool, offline: bool, list_busy: bool, list_wanted: bool,
        bar_busy: bool, bar_song: Option<&str>, pending: &dyn Fn(&str) -> bool,
    ) -> Vec<HintWork> {
        if offline || !shown { self.clear_pending(); return Vec::new(); }
        if !list_wanted { self.list_owed = false; }
        if bar_song.is_none_or(pending) { self.bar_owed = false; }
        let mut work = Vec::new();
        if self.active_out() < MAX_HINT_OUT && self.list_owed && !self.list_out && !list_busy
            && self.last_list_ms.is_none_or(|at| now_ms.saturating_sub(at) >= BULK_HINT_PACE_MS)
        {
            self.list_owed = false; self.list_out = true; self.last_list_ms = Some(now_ms);
            work.push(HintWork::ReadList);
        }
        if self.active_out() < MAX_HINT_OUT && self.bar_owed && !self.bar_out && !bar_busy {
            self.bar_owed = false; self.bar_out = true;
            work.push(HintWork::ReadBar);
        }
        while self.active_out() < MAX_HINT_OUT {
            let Some(id) = self.waiting.pop_front() else { break };
            if pending(&id) || self.inflight.contains_key(&id) { continue; }
            self.inflight.insert(id.clone(), false);
            work.push(HintWork::ReadSong(id));
        }
        work
    }

    pub fn song_done(&mut self, id: &str, can_follow: bool) {
        if self.inflight.remove(id).unwrap_or(false) && can_follow && !self.waiting.iter().any(|w| w == id) {
            self.waiting.push_front(id.to_string());
        }
    }

    pub fn list_done(&mut self) { self.list_out = false; }
    pub fn bar_done(&mut self) { self.bar_out = false; }
    pub fn has_owed(&self) -> bool { self.list_owed || self.bar_owed || !self.waiting.is_empty() }
    pub fn clear_pending(&mut self) {
        self.waiting.clear(); self.list_owed = false; self.bar_owed = false;
        for again in self.inflight.values_mut() { *again = false; }
    }
    pub fn forget(&mut self) { *self = Self::default(); }
}

#[cfg(test)]
mod tests;
