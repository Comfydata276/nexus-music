//! A download keeps to its file when the music server gives that file another id (the contract,
//! 1.2.1): a song Aurral has matched meanwhile, or the copy of a recording on another album when the
//! first album went. Core says which (`renamed`); here is what is done with its answer.
//!
//! Asked once for each copy of the library that is whole and as the server has it now, and before
//! anything is fetched because a list has it. **All in one step, on the window's thread:** two
//! downloads may exchange their ids, and there is no order in which that can be done one by one. No
//! file is moved or renamed for it: a file belongs to the download that names it, and can have the
//! name another id would give it (`free_name`).
//!
//! A fetch under one of these ids is stopped in the same step. It need not have ended first: what
//! a stopped one still brings is never listed (`download_finished` goes by the attempt), and its
//! file goes only if no download names it (`drop_unwanted`).
//!
//! The queue keeps the ids it has. Where the library no longer has such an id, the download that
//! had it goes on playing for it until the app is closed (`Downloads::own`).

use super::*;
use nexus_core::renamed::{self, NewIds};

impl Downloads {
    /// The download this id means: its own; or the one that had it before, while the library has no
    /// song under it.
    pub(super) fn own(&self, id: &str) -> Option<&str> {
        let kept = |id: &str| self.files.get_key_value(id).map(|(own, _)| own.as_str());
        kept(id).or_else(|| kept(self.former.get(id)?.as_str()))
    }

    /// The new ids that `library` gives these downloads, and the song to save with each from now
    /// on, by the id it had.
    fn new_ids(&self, library: &crate::search::Library) -> (NewIds, HashMap<String, Song>) {
        if self.entries.is_empty() {
            return Default::default();
        }
        let answer = renamed::renamed(self.entries.iter().map(|entry| &entry.song), &library.songs);
        let songs = answer.iter().filter_map(|one| Some((one.old.to_owned(), one.to_save(&self.entry(one.old)?.song)))).collect();
        (NewIds::of(&answer), songs)
    }

    /// Carries the answer out, on the disk first: false, and all is as it was, if that couldn't be.
    fn take_new_ids(&mut self, ids: &NewIds, songs: &HashMap<String, Song>) -> bool {
        let entries = self.entries.iter().map(|entry| match songs.get(&entry.song.id) {
            Some(song) => Entry { song: song.clone(), ..entry.clone() },
            None => entry.clone(),
        }).collect();
        let files = self.files.iter().map(|(id, file)| (ids.now(id).to_owned(), file.clone())).collect();
        let arrived = self.arrived.iter().map(|(id, at)| (ids.now(id).to_owned(), *at)).collect();
        let before = (std::mem::replace(&mut self.entries, entries), std::mem::replace(&mut self.files, files), std::mem::replace(&mut self.arrived, arrived));
        self.unsaved = true;
        self.save(crate::config::Durable::Flushed);
        if self.unsaved {
            (self.entries, self.files, self.arrived) = before;
            return false;
        }
        self.stand_ins.take();
        true
    }

    /// Which download an id means that no song of `library` has: those of before go along, and
    /// `songs` gave theirs up now.
    fn know_former_ids(&mut self, ids: &NewIds, songs: &HashMap<String, Song>, library: &crate::search::Library) {
        if self.former.is_empty() && songs.is_empty() {
            return;
        }
        let here: HashSet<&str> = library.songs.iter().map(|song| song.id.as_str()).collect();
        for now in self.former.values_mut() {
            *now = ids.now(now).to_owned();
        }
        self.former.extend(songs.iter().map(|(old, song)| (old.clone(), song.id.clone())));
        self.former.retain(|old, now| !here.contains(old.as_str()) && *old != *now);
    }

    /// `wanted` without the songs that look like the file of a download, or of a song that was taken
    /// out (`taken_out`): it is about to get their id, as this PC's copy of the library doesn't know
    /// them yet. They wait until the library has been read again (`looked_at`), and are fetched if
    /// they are not here then, and not out.
    pub(super) fn set_apart(&mut self, wanted: Vec<Song>) -> (Vec<Song>, bool) {
        if wanted.is_empty() || self.entries.is_empty() && self.cancelled.is_empty() {
            return (wanted, false);
        }
        // A copy the downloads were not given their ids by (it was read while the library changed, or
        // the list waits for a move) may have this very file under its new id: it counts for none.
        let index = crate::search::numbered().filter(|(number, _)| *number == self.followed).map(|(_, index)| index);
        let known = |id: &str| index.as_ref()?.library.songs.iter().find(|song| song.id == id);
        let had = || self.entries.iter().map(|entry| &entry.song).chain(self.cancelled.songs());
        // (Core goes through all of these for each song: only for those as large as one.)
        let sizes: HashSet<u64> = had().map(|song| song.size).collect();
        let (later, now): (Vec<Song>, Vec<Song>) = wanted.into_iter().partition(|song| {
            let read_since = self.awaited.get(&song.id) == Some(&true);
            sizes.contains(&song.size) && renamed::may_be_here(song, had(), known, read_since)
        });
        for song in &now {
            self.awaited.remove(&song.id);
        }
        let some = !later.is_empty();
        for song in later {
            self.awaited.entry(song.id.clone()).or_insert(false);
            if !self.held.iter().any(|held| held.id == song.id) {
                self.held.push(song);
            }
        }
        (now, some)
    }

    /// Whether the queue's `song` looks like the file of a download that is about to get its id: the
    /// queue follows its list, and can have the id before this PC's copy of the library does. Then it
    /// isn't fetched ahead of its turn, until the library was looked at. (A song that was taken out
    /// isn't here to play from: it is fetched as any other.)
    pub(crate) fn may_be_one(&self, song: &Song) -> bool {
        let alike: Vec<&Song> = self.entries.iter().map(|entry| &entry.song).filter(|had| had.size == song.size).collect();
        if alike.is_empty() {
            return false;
        }
        let index = crate::search::numbered().filter(|(number, _)| *number == self.followed).map(|(_, index)| index);
        let known = |id: &str| index.as_ref()?.library.songs.iter().find(|song| song.id == id);
        renamed::may_be_here(song, alike, known, self.left.get(&song.id) == Some(&true))
    }

    /// These were not fetched ahead (`may_be_one`). Says whether any is new here: then the library is
    /// to be looked at.
    pub(crate) fn leave_for_library(&mut self, ids: Vec<String>) -> bool {
        let before = self.left.len();
        for id in ids { self.left.entry(id).or_insert(false); }
        self.left.len() > before
    }

    /// Those that wait for that look, and aren't here by now.
    pub(crate) fn left_for_library(&self) -> Vec<String> {
        self.left.iter().filter(|(id, looked)| !**looked && !self.has(id)).map(|(id, _)| id.clone()).collect()
    }

    /// The library has been looked at since these were asked for, or left. Says whether any was
    /// asked for.
    fn library_read_for(&mut self, waited: &[String]) -> bool {
        let mut asked = false;
        for id in waited {
            if let Some(read) = self.awaited.get_mut(id) { (*read, asked) = (true, true); }
            if let Some(looked) = self.left.get_mut(id) { *looked = true; }
        }
        asked
    }

    /// The songs that wait for the library to be read again.
    pub(crate) fn wait_for_library(&self) -> Vec<String> {
        self.awaited.iter().filter(|(id, read)| !**read && self.held.iter().any(|held| held.id == **id)).map(|(id, _)| id.clone()).collect()
    }
}

impl Controller {
    /// The library was looked at. `current`: this PC's copy is whole, and as the server has it.
    /// `waited`: the songs it was read anew for (`Downloads::wait_for_library`), if it was, and those
    /// it was looked at for (`Downloads::left_for_library`).
    pub(crate) fn downloads_after_library(self: &Rc<Self>, current: bool, waited: &[String]) {
        // (If they couldn't be given their ids, what waits may still be one of them.)
        if current && self.follow_new_ids() {
            let asked = self.downloads.borrow_mut().library_read_for(waited);
            if asked { self.ask_waiting(); }
        }
        // (Asked for while that look was under way. Else it is tried again as time goes by.)
        let waiting = { let downloads = self.downloads.borrow(); [downloads.wait_for_library(), downloads.left_for_library()].concat() };
        let more = waiting.iter().any(|id| !waited.contains(id));
        if more { self.load_library(); }
    }

    /// Gives the downloads the ids their files have in the copy of the library in use, once for
    /// each copy. If the list can't be written, or waits for a move of the folder, at the next look.
    /// Says whether they have them now.
    fn follow_new_ids(self: &Rc<Self>) -> bool {
        let Some((number, index)) = crate::search::numbered() else { return false };
        if self.downloads.borrow().followed == number {
            return true;
        }
        if self.downloads_held(Asked::Download, true) {
            return false;
        }
        let library = &index.library;
        let (ids, songs) = self.downloads.borrow().new_ids(library);
        if !songs.is_empty() && !self.carry_out(&ids, &songs) {
            diagnostics::fault(FaultPlace::Downloads, FaultShape::Write);
            return false;
        }
        let mut downloads = self.downloads.borrow_mut();
        downloads.followed = number;
        downloads.know_former_ids(&ids, &songs, library);
        drop(downloads);
        self.follow_taken_out(library);
        if songs.is_empty() {
            return true;
        }
        for (old, song) in &songs {
            self.mark_download(old);
            self.mark_download(&song.id);
        }
        self.sync_downloads();
        self.sync_collections();
        true
    }

    /// The downloads and all that goes by their ids, in one step.
    fn carry_out(self: &Rc<Self>, ids: &NewIds, songs: &HashMap<String, Song>) -> bool {
        let stopped: Vec<String> = {
            let mut downloads = self.downloads.borrow_mut();
            let stopped: Vec<String> = downloads.jobs.iter().map(|job| &job.song).chain(&downloads.held).chain(downloads.failed.iter().map(|(song, _)| song))
                .filter(|song| ids.stops(&song.id)).map(|song| song.id.clone()).collect();
            // The note of a flow's song must never stand beside a song that is wanted, not after a
            // kill between the two files either: it goes before, and comes again after.
            let notes = downloads.flows.under_new_ids(ids, &stopped);
            let before = notes.is_some().then(|| self.take_notes_off(&mut downloads, ids));
            let taken = downloads.take_new_ids(ids, songs);
            if let Some(notes) = if taken { notes } else { before } {
                self.put_notes(&mut downloads, notes);
            }
            if !taken {
                return false;
            }
            // What the kept lists said so far they said of the old ids; and with the connection gone
            // they aren't read again now.
            downloads.flows.look_begins();
            stopped
        };
        self.playback.borrow_mut().downloads_have_new_ids(ids);
        if let Some(dir) = self.lyrics_dir() {
            let ids: Vec<_> = songs.iter().map(|(old, song)| (old.clone(), song.id.clone())).collect();
            self.api_pool.spawn(move || crate::lyrics::also_under(&dir, &ids));
        }
        if !stopped.is_empty() { self.stop_downloads(&stopped); }
        true
    }
}
