//! What sound the library's files hold (`nexus_core::nexus::quality`): this PC's copy of the
//! server's list, beside its copy of the library, and the calls that keep it as new. When to
//! ask, and every word said of it, is core's; what is drawn from it is in `playback`
//! (`show_format`) and `actions` (Song details).

use std::path::{Path, PathBuf};
use std::rc::Rc;

use nexus_core::nexus::account;
use nexus_core::nexus::quality::{Answer, Book, Looks, PATH, Quality, Request};

use super::{Controller, asking::clock, post};
use crate::app_nexus_calls::{self as calls, Context};
use crate::config;
use crate::subsonic::Song;

#[derive(Default)]
pub(super) struct Sounds {
    /// Of the account that is signed in. None: nobody is.
    file: Option<PathBuf>,
    /// The file was read: before that nothing is asked for.
    read: bool,
    book: Book,
    looks: Looks,
}

fn ask(context: Context, request: &Request) -> Option<Answer> {
    let body = account::encode(request).ok()?;
    let reply = calls::post(context, PATH, body.bytes()).ok()?;
    (reply.status == 200).then(|| account::read(&reply.body).ok()).flatten()
}

impl Controller {
    /// What the server's list says of the song's file of this size.
    pub(crate) fn listed_quality(&self, song: &Song, size: u64) -> Option<Quality> {
        self.sounds.borrow().book.of(&song.id, size).cloned()
    }

    /// The song plays, or its details open. If nothing is known of it, it may be new.
    pub(crate) fn quality_wanted(&self, song: &Song) {
        let mut sounds = self.sounds.borrow_mut();
        // (Not read yet: whether it is known can't be told.)
        if !sounds.read { return; }
        let Sounds { book, looks, .. } = &mut *sounds;
        looks.shown(book, &song.id, song.size, clock());
    }

    pub(super) fn new_songs_may_be_there(&self) {
        self.sounds.borrow_mut().looks.library_read(clock());
    }

    /// Called four times a second while the window can be seen.
    pub(super) fn look_at_sounds(self: &Rc<Self>, now: u64) {
        let file = self.pages_dir().map(|dir| config::sounds_file(&dir));
        let another = self.sounds.borrow().file != file;
        if another { return self.open_sounds(file); }
        let Some(file) = file else { return };
        let due = {
            let sounds = self.sounds.borrow();
            sounds.read && sounds.looks.next_ms().is_some_and(|next| next <= now)
        };
        if !due || !crate::nexus::sounds_offered() { return; }
        let Some(context) = calls::current().filter(|now| now.verified && !now.offline) else { return };
        let Some((number, request)) = self.next_sounds(context, now) else { return };
        self.api_pool.spawn(move || {
            let answer = ask(context, &request);
            post(move |ctl| ctl.sounds_answered(&file, number, answer, clock()));
        });
    }

    fn next_sounds(&self, context: Context, now: u64) -> Option<(u64, Request)> {
        let mut sounds = self.sounds.borrow_mut();
        let Sounds { book, looks, .. } = &mut *sounds;
        looks.begin(book, context.head(), true, now)
    }

    /// Somebody else is signed in, or nobody: what is known goes, and theirs is read.
    fn open_sounds(self: &Rc<Self>, file: Option<PathBuf>) {
        self.sounds.replace(Sounds { file: file.clone(), ..Default::default() });
        self.sound_changed();
        let Some(file) = file else { return };
        // (After whatever is still to be written there.)
        self.saver.transaction(move || {
            let book = std::fs::read(&file).ok().and_then(|bytes| Book::read(&bytes)).unwrap_or_default();
            post(move |ctl| ctl.sounds_read(&file, book));
        });
    }

    fn sounds_read(&self, file: &Path, book: Book) {
        {
            let mut sounds = self.sounds.borrow_mut();
            if sounds.file.as_deref() != Some(file) { return; }
            (sounds.book, sounds.read) = (book, true);
        }
        self.sound_changed();
    }

    fn sounds_answered(&self, file: &Path, number: u64, answer: Option<Answer>, now: u64) {
        let book = {
            let mut sounds = self.sounds.borrow_mut();
            if sounds.file.as_deref() != Some(file) { return; }
            let Sounds { book, looks, .. } = &mut *sounds;
            if !looks.ended(book, number, answer, now) { return; }
            book.clone()
        };
        let place = file.to_path_buf();
        self.saver.write(place.clone(), move || {
            if let Some(folder) = place.parent() { let _ = std::fs::create_dir_all(folder); }
            Some(book.write())
        });
        self.sound_changed();
    }
}

#[cfg(test)]
mod tests;
