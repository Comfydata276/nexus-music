//! An app's own copy of the list, kept beside its copy of the library, and when to ask for what
//! is new in it. So the facts are there offline, and for a song that another device plays.
//!
//! One [`Book`] and one [`Looks`] for each account. The app makes the calls, and saves the book
//! when it has changed.

use super::{Answer, Quality, Request, Song, valid_list};
use crate::ids;
use crate::nexus::account::RequestHead;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The file's own form. Another: it is made anew.
const FORM: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Book {
    list: Option<String>,
    upto: u64,
    kinds: Vec<Quality>,
    /// By recording, each file of it by its size, the smallest first.
    songs: HashMap<String, Vec<(u64, u32)>>,
}

#[derive(Serialize, Deserialize)]
struct Written {
    form: u32,
    list: Option<String>,
    upto: u64,
    kinds: Vec<Quality>,
    songs: Vec<Song>,
}

impl Book {
    /// What is known of a song's file. None: nothing, or only of a file of another size (it was
    /// replaced since, or it is another copy of the recording).
    ///
    /// `size`: **of the file that is spoken of**, in bytes. In a list, in a song's details and for
    /// a stream it is the size the music server gives. For a copy on this device that is played as
    /// it is, it is that copy's own: the server's file may have been replaced since by a better one.
    pub fn of(&self, song: &str, size: u64) -> Option<&Quality> {
        let (_, kind) = self.songs.get(&*ids::recording(song))?.iter().find(|(of, _)| *of == size)?;
        self.kinds.get(*kind as usize)
    }

    /// The book as it was saved. None: it cannot be read, or is of another form. Then begin with
    /// an empty one, which the server fills again.
    pub fn read(file: &[u8]) -> Option<Self> {
        let written: Written = serde_json::from_slice(file).ok()?;
        let fits = written.form == FORM && written.list.as_deref().is_none_or(valid_list) && written.kinds.iter().all(Quality::sound)
            && written.songs.iter().all(|Song(id, _, kind)| ids::ok(id) && (*kind as usize) < written.kinds.len());
        if !fits {
            return None;
        }
        let mut book = Self { list: written.list, upto: written.upto, ..Self::default() };
        book.put(written.kinds, written.songs);
        Some(book)
    }

    pub fn write(&self) -> Vec<u8> {
        let mut songs: Vec<Song> = self.songs.iter().flat_map(|(id, files)| files.iter().map(|(size, kind)| Song(id.clone(), *size, *kind))).collect();
        songs.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        serde_json::to_vec(&Written { form: FORM, list: self.list.clone(), upto: self.upto, kinds: self.kinds.clone(), songs }).unwrap_or_default()
    }

    fn put(&mut self, kinds: Vec<Quality>, songs: Vec<Song>) {
        // Each kind once, however many answers named it. None: nothing is known any more.
        let places: Vec<Option<u32>> = kinds.into_iter().map(|kind| {
            if kind == Quality::default() {
                return None;
            }
            let at = self.kinds.iter().position(|there| *there == kind).unwrap_or_else(|| {
                self.kinds.push(kind);
                self.kinds.len() - 1
            });
            Some(at as u32)
        }).collect();
        for Song(id, size, kind) in songs {
            let files = self.songs.entry(id).or_default();
            files.retain(|(of, _)| *of != size);
            files.extend(places.get(kind as usize).copied().flatten().map(|kind| (size, kind)));
            files.sort_unstable();
        }
        self.songs.retain(|_, files| !files.is_empty());
    }
}

/// By then the server has the facts of a new song, which it looks for every 5 minutes.
pub const NEW_SONG_MS: u64 = 7 * 60_000;
/// After an ask with no answer, twice as long each time.
const AGAIN_MS: u64 = 60_000;
const AGAIN_LONGEST_MS: u64 = 60 * 60_000;
/// An ask that has had no answer for this long is lost.
const LOST_MS: u64 = 60_000;

/// When to ask. `now_ms`: a clock that only goes on.
#[derive(Debug, Default)]
pub struct Looks {
    number: u64,
    out: Option<Out>,
    /// Not before this. None: nothing is wanted.
    due_ms: Option<u64>,
    /// It was asked in this run.
    begun: bool,
    failures: u32,
    /// The library was read since the last answer that said all there was.
    library_new: bool,
    /// The song that was last waited for.
    waited_for: String,
}

#[derive(Debug)]
struct Out {
    number: u64,
    at_ms: u64,
    list: Option<String>,
    after: u64,
    library_new: bool,
}

impl Looks {
    /// The app's copy of the library was fetched anew: there may be new songs. The list is asked
    /// for now, and once more a while after the answer: the server may not have read them yet, and
    /// their facts are wanted here before the app is offline.
    pub fn library_read(&mut self, now_ms: u64) {
        self.library_new = true;
        self.sooner(now_ms);
    }

    /// This song plays, or its details are open. With nothing known of it the list is asked for
    /// once more in a while, and not again for the same song.
    pub fn shown(&mut self, book: &Book, song: &str, size: u64, now_ms: u64) {
        let song = ids::recording(song);
        if size > 0 && self.waited_for != *song && book.of(&song, size).is_none() {
            self.waited_for = song.into_owned();
            self.sooner(now_ms.saturating_add(NEW_SONG_MS));
        }
    }

    fn sooner(&mut self, at_ms: u64) {
        // (While there are no answers, nothing is asked any sooner.)
        if self.failures == 0 || self.due_ms.is_none() {
            self.due_ms = Some(self.due_ms.map_or(at_ms, |due| due.min(at_ms)));
        }
    }

    /// When to call [`Looks::begin`] next. None: when something here has changed. To be asked only
    /// while the list is offered: until then nothing begins, and the first one is wanted at once.
    pub fn next_ms(&self) -> Option<u64> {
        match &self.out {
            Some(out) => Some(out.at_ms.saturating_add(LOST_MS)),
            None if !self.begun => Some(0),
            None => self.due_ms,
        }
    }

    /// What to ask now, if anything. `offered`: online, and the server's `hello` has
    /// [`super::CAPABILITY`]. Its number goes with the answer.
    pub fn begin(&mut self, book: &Book, head: RequestHead, offered: bool, now_ms: u64) -> Option<(u64, Request)> {
        if !offered || self.next_ms().is_none_or(|next| now_ms < next) {
            return None;
        }
        self.number += 1;
        (self.begun, self.due_ms) = (true, None);
        // (Of one that is lost, it is still to be done.)
        let library_new = std::mem::take(&mut self.library_new) || self.out.as_ref().is_some_and(|lost| lost.library_new);
        self.out = Some(Out { number: self.number, at_ms: now_ms, list: book.list.clone(), after: book.upto, library_new });
        Some((self.number, Request { head, list: book.list.clone(), after: book.upto }))
    }

    /// The answer, or None where there was none. Whether the book has changed: save it, and draw
    /// what shows a quality again. Then see [`Looks::next_ms`]: there may be more.
    pub fn ended(&mut self, book: &mut Book, number: u64, answer: Option<Answer>, now_ms: u64) -> bool {
        let Some(out) = self.out.take_if(|out| out.number == number) else { return false };
        // (The book is what was asked with: one ask at a time.)
        let Some(answer) = answer.filter(|_| (&out.list, out.after) == (&book.list, book.upto)) else {
            let wait = AGAIN_MS.saturating_mul(1 << self.failures.min(10)).min(AGAIN_LONGEST_MS);
            self.failures += 1;
            self.library_new |= out.library_new;
            self.due_ms = Some(now_ms.saturating_add(wait));
            return false;
        };
        self.failures = 0;
        let another = out.list.as_deref() != Some(&answer.list);
        // One that says there is more and gets no further would be asked for ever.
        if answer.more && (another || answer.upto > out.after) {
            self.due_ms = Some(now_ms);
            self.library_new |= out.library_new;
        } else if out.library_new {
            self.sooner(now_ms.saturating_add(NEW_SONG_MS));
        }
        if another {
            *book = Book { list: Some(answer.list), ..Book::default() };
        }
        let changed = another || answer.upto != book.upto || !answer.songs.is_empty();
        book.upto = answer.upto;
        book.put(answer.kinds, answer.songs);
        changed
    }
}

#[cfg(test)]
mod tests;
