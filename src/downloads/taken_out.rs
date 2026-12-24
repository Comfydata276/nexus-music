//! The songs a person took out of the downloads while a playlist (or Liked songs) is kept downloaded:
//! removed or stopped by hand, one that such a list names isn't fetched again for it. It stays out
//! as long as a kept list names it, **under whatever id its file has** (the contract, 1.2.3): Aurral
//! gives a song another id when it has matched it. So the whole song is kept, as core tells by that
//! whether it is the same file, and the ids it had before stay taken out beside the one it has.
//!
//! An id is one song's here, and never a download's. When in doubt a song is fetched: one too many
//! can be removed again, one held back without a word isn't noticed.

use super::*;
use nexus_core::renamed;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct One {
    /// As it was when it was taken out; then as the library has it under its new id.
    song: Song,
    /// The ids it had before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    also: Vec<String>,
}

impl One {
    fn ids(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.song.id.as_str()).chain(self.also.iter().map(String::as_str))
    }
}

/// `downloads-cancelled-<account>.json` is the list of them.
#[derive(Default)]
pub(super) struct TakenOut {
    all: Vec<One>,
    /// Every id of every one.
    ids: HashSet<String>,
}

/// Whether both are one file of the music server's, whatever their ids.
fn same_file(a: &Song, b: &Song) -> bool {
    renamed::may_be_here(a, [b], |_| None, false)
}

fn by_size<'a>(songs: impl Iterator<Item = &'a Song>) -> HashMap<u64, Vec<&'a Song>> {
    let mut all: HashMap<u64, Vec<&Song>> = HashMap::new();
    for song in songs { all.entry(song.size).or_default().push(song); }
    all
}

impl TakenOut {
    /// What the file says. One that isn't such a list is none: so is a list of mere ids, which only
    /// builds of 1.x from before 1.0.0 wrote.
    pub(super) fn of(file: &Path) -> TakenOut {
        let all: Vec<One> = fs::read(file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        let mut found = TakenOut { all, ids: HashSet::new() };
        found.index();
        found
    }

    /// For the file.
    fn list(&self) -> Vec<One> {
        self.all.clone()
    }

    fn index(&mut self) {
        self.ids = self.all.iter().flat_map(One::ids).map(str::to_owned).collect();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
    }

    pub(super) fn songs(&self) -> impl Iterator<Item = &Song> {
        self.all.iter().map(|one| &one.song)
    }

    /// Says whether it is new here. `also`: the ids it had before.
    fn add(&mut self, song: Song, also: Vec<String>) -> bool {
        if !self.ids.insert(song.id.clone()) { return false; }
        let also: Vec<String> = also.into_iter().filter(|id| self.ids.insert(id.clone())).collect();
        self.all.push(One { song, also });
        true
    }

    /// Those with any of these ids are out no more, under none of theirs. Says whether there were any.
    fn let_go(&mut self, ids: &HashSet<&str>) -> bool {
        self.keep(|one| !one.ids().any(|id| ids.contains(id)))
    }

    fn keep(&mut self, stays: impl Fn(&One) -> bool) -> bool {
        let before = self.all.len();
        self.all.retain(stays);
        if self.all.len() == before { return false; }
        self.index();
        true
    }

    /// The person asked for these. (By the file too: one can have a new id that is not known yet to
    /// be that of a song taken out. `known`: whether the downloads' copy of the library has the song.)
    fn asked_for(&mut self, songs: &[Song], known: impl Fn(&Song) -> bool) -> bool {
        if self.is_empty() { return false; }
        let ids: HashSet<&str> = songs.iter().map(|song| song.id.as_str()).collect();
        let sizes = by_size(songs.iter());
        let looks_like = |one: &One| sizes.get(&one.song.size).into_iter().flatten().any(|song| same_file(song, &one.song) && !known(song));
        self.keep(|one| !one.ids().any(|id| ids.contains(id)) && !looks_like(one))
    }

    /// An id that a download has is not taken out. Says whether one was.
    pub(super) fn downloads_first(&mut self, has: impl Fn(&str) -> bool) -> bool {
        if !self.ids.iter().any(|id| has(id)) { return false; }
        self.all.retain(|one| !has(&one.song.id));
        for one in &mut self.all { one.also.retain(|id| !has(id)); }
        self.index();
        true
    }

    /// Their files' new ids in `library` are taken out too: which those are. Asked by itself, never with
    /// the downloads: of two that could be one file neither gets its id, and a download would lose
    /// its own by it. `has`: what a download has by now is that.
    pub(super) fn follow(&mut self, library: &crate::search::Library, has: impl Fn(&str) -> bool) -> Vec<String> {
        if self.is_empty() { return Vec::new(); }
        let mut now: HashMap<String, Song> = renamed::renamed(self.songs(), &library.songs).into_iter()
            .filter_map(|one| Some((one.old.to_owned(), one.song?.clone()))).filter(|(_, song)| !has(&song.id)).collect();
        if now.is_empty() { return Vec::new(); }
        let given: HashSet<String> = now.values().map(|song| song.id.clone()).collect();
        // One whose id is another's now, and whose own file is gone: nothing names that any more.
        self.all.retain_mut(|one| match now.remove(&one.song.id) {
            Some(song) => {
                let old = std::mem::replace(&mut one.song, song).id;
                one.also.push(old);
                true
            }
            None => !given.contains(&one.song.id),
        });
        for one in &mut self.all { one.also.retain(|id| !given.contains(id)); }
        self.index();
        given.into_iter().collect()
    }

    /// Which of them a kept list names: by any of its ids; or by one that the downloads' copy of the
    /// library doesn't have (`known`), so that it may be the new one.
    fn named(&self, list: &[Song], known: impl Fn(&Song) -> bool) -> HashSet<String> {
        let sizes = by_size(self.songs());
        let mut named = HashSet::new();
        for song in list {
            if self.contains(&song.id) {
                named.insert(song.id.clone());
            } else {
                let mut alike = sizes.get(&song.size).into_iter().flatten().filter(|out| same_file(song, out)).peekable();
                if alike.peek().is_some() && !known(song) { named.extend(alike.map(|out| out.id.clone())); }
            }
        }
        named
    }
}

impl Downloads {
    /// Whether the copy of the library by which the downloads have their ids has this very song. One
    /// they were not given their ids by yet counts for none.
    fn known(&self) -> impl Fn(&Song) -> bool + use<> {
        let index = crate::search::numbered().filter(|(number, _)| *number == self.followed).map(|(_, index)| index);
        move |song| index.as_ref().is_some_and(|index| index.library.songs.iter().any(|known| known.id == song.id && known.size == song.size))
    }

    /// The person took these out: no kept list has them fetched again. What the lists are known to
    /// name was read before that. Says whether any is new.
    fn take_out(&mut self, songs: Vec<Song>) -> bool {
        let mut before: HashMap<String, Vec<String>> = HashMap::new();
        for (old, now) in &self.former { before.entry(now.clone()).or_default().push(old.clone()); }
        let mut added = Vec::new();
        for song in songs {
            let (id, also) = (song.id.clone(), before.remove(&song.id).unwrap_or_default());
            if self.cancelled.add(song, also) { added.push(id); }
        }
        if added.is_empty() { return false; }
        self.checked.clear();
        self.collection_pass = Arc::default();
        // One that the library in use doesn't have may have another id there already.
        if let Some(index) = crate::search::current() {
            let there: HashSet<&str> = index.library.songs.iter().map(|song| song.id.as_str()).collect();
            if added.iter().any(|id| !there.contains(id.as_str())) { self.followed = 0; }
        }
        true
    }
}

impl Controller {
    pub(super) fn save_cancellations(&self, downloads: &Downloads) {
        if downloads.account.is_empty() { return; }
        let file = cancelled_file(&self.paths.settings, &downloads.account);
        if downloads.cancelled.is_empty() {
            self.saver.remove(file);
        } else {
            let all = downloads.cancelled.list();
            self.saver.write_durable(file, move || serde_json::to_vec(&all).ok());
        }
    }

    /// Those a kept list would have fetched stay out from now on. Says whether any is new.
    pub(super) fn take_out(&self, downloads: &mut Downloads, songs: Vec<Song>) -> bool {
        let new = !downloads.collections.is_empty() && downloads.take_out(songs);
        if new { self.save_cancellations(downloads); }
        new
    }

    /// The person asked for these songs: none of them is out any more, under any of its ids.
    pub(super) fn no_longer_out(&self, downloads: &mut Downloads, songs: &[Song]) {
        let known = downloads.known();
        if downloads.cancelled.asked_for(songs, known) { self.save_cancellations(downloads); }
    }

    /// The same for what the person said by ids.
    pub(super) fn ids_no_longer_out(&self, downloads: &mut Downloads, ids: &[String]) {
        if downloads.cancelled.let_go(&ids.iter().map(String::as_str).collect()) { self.save_cancellations(downloads); }
    }

    /// Use accepted server answers only, never a cached page or a pending local edit.
    pub(crate) fn checked_collection(&self, id: &str, songs: &[Song]) {
        let mut downloads = self.downloads.borrow_mut();
        if downloads.cancelled.is_empty() || !downloads.collections.iter().any(|kept| kept == id) { return; }
        let named = downloads.cancelled.named(songs, downloads.known());
        downloads.checked.insert(id.to_string(), named);
        self.retire_cancellations(&mut downloads);
    }

    /// One that no kept list names under any of its ids is forgotten, once each has been read.
    pub(super) fn retire_cancellations(&self, downloads: &mut Downloads) {
        let Downloads { cancelled, collections, checked, .. } = downloads;
        if cancelled.is_empty() || collections.iter().any(|id| !checked.contains_key(id)) { return; }
        if cancelled.keep(|one| checked.values().any(|named| one.ids().any(|id| named.contains(id)))) { self.save_cancellations(downloads); }
    }

    /// The library was looked at, and the downloads have their ids by it: those taken out get theirs.
    pub(super) fn follow_taken_out(self: &Rc<Self>, library: &crate::search::Library) {
        let given = {
            let mut downloads = self.downloads.borrow_mut();
            let Downloads { files, cancelled, .. } = &mut *downloads;
            let given = cancelled.follow(library, |id| files.contains_key(id));
            if cancelled.downloads_first(|id| files.contains_key(id)) || !given.is_empty() { self.save_cancellations(&downloads); }
            given
        };
        // (One may wait, as it looked like a song that is out.)
        if !given.is_empty() { self.stop_downloads(&given); }
    }
}
