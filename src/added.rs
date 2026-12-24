//! When songs were added to playlists.
//!
//! The server doesn't record this, so the app keeps its own note. The first time it sees a
//! playlist, the songs already in it have no known date. From then on, a song the person
//! adds here is dated to when it was added, and the dated notes are shared with the app on
//! other devices (see `sync`). A song that only turns up in the playlist (added on another
//! device, or in another app) is shown as first seen then, on this PC alone: what is merely
//! noticed is never dated for the other devices, who may know the real date.
//!
//! What a note means, and when one gets a date, is the library's (`nexus_core::notes`), the
//! same for every app. They are kept with the account's other choices (`sync::profile`);
//! this is what the pages read them from.

use std::collections::HashMap;

use crate::subsonic::Song;

use nexus_core::notes::{Kept, Note};
pub use nexus_core::time::parse_time;

#[derive(Default)]
pub struct Added {
    kept: Kept,
}

#[derive(Clone, Copy)]
pub struct UndoDate {
    time: i64,
    shared: bool,
}

fn ids(songs: &[Song]) -> Vec<&str> {
    songs.iter().map(|song| song.id.as_str()).collect()
}

impl Added {
    pub(crate) fn into_kept(self) -> Kept {
        self.kept
    }

    pub(crate) fn kept(&self) -> &Kept {
        &self.kept
    }

    pub(crate) fn of(kept: Kept) -> Self {
        Self { kept }
    }

    /// Notes what a playlist holds, as just read from the server, for this PC's own "Date
    /// added". Nothing it notes is shared.
    pub fn notice(&mut self, playlist: &str, songs: &[Song], now: i64) {
        self.notice_ids(playlist, &ids(songs), now);
    }

    pub(crate) fn notice_ids(&mut self, playlist: &str, ids: &[&str], now: i64) {
        self.kept.notice(playlist, ids, now);
    }

    /// Songs the person has just added to a playlist here, and the server has taken.
    pub fn record(&mut self, playlist: &str, ids: &[String], now: i64) {
        self.kept.added(playlist, ids, now);
    }

    /// A change the person has just made to a playlist here, and the server has taken:
    /// `before` is the playlist as the change was worked out from.
    pub fn edited(&mut self, playlist: &str, before: &[String], edit: &crate::playlists::Edit, now: i64) {
        self.kept.edited(playlist, before, edit, now);
    }

    /// Notes songs added to a playlist at known times, as when a playlist is brought over
    /// from somewhere that kept them. `fresh` says the app has just made the playlist, with
    /// nothing else in it.
    pub fn record_at(&mut self, playlist: &str, songs: &[(String, i64)], fresh: bool, now: i64) {
        self.kept.added_at(playlist, songs, fresh, now);
    }

    /// Notes a playlist the app has just created with these songs in it.
    pub fn create(&mut self, playlist: &str, ids: &[String], now: i64) {
        self.kept.create(playlist, ids, now);
    }

    pub fn forget(&mut self, playlist: &str) {
        self.kept.forget(playlist);
    }

    /// The time each of these songs was added to the playlist, in the same order; 0 where
    /// it isn't known.
    pub fn dates(&self, playlist: &str, songs: &[Song]) -> Vec<i64> {
        self.kept.dates(playlist, &ids(songs))
    }

    pub fn undo_dates(&self, playlist: &str, songs: &[Song], places: &[usize]) -> Vec<UndoDate> {
        let dates = self.dates(playlist, songs);
        let notes = self.kept.lists.get(playlist);
        places.iter().map(|&place| UndoDate {
            time: dates[place],
            shared: notes.and_then(|notes| notes.get(&songs[place].id)).is_some_and(|note| note.at != 0),
        }).collect()
    }

    /// Reinsert occurrence dates using the same anchors as the playlist edit. Other copies,
    /// including ones added on another device, retain their dates.
    pub fn restored(&mut self, playlist: &str, before: &[String], edit: &crate::playlists::Edit, dates: &[UndoDate], now: i64) {
        let crate::playlists::Edit::Insert(songs) = edit else { return };
        let mut order = before.to_vec();
        let mut times = self.kept.dates(playlist, &before.iter().map(String::as_str).collect::<Vec<_>>());
        let notes = self.kept.lists.entry(playlist.to_string()).or_default();
        let mut restored: HashMap<&str, bool> = HashMap::new();
        for ((id, after), date) in songs.iter().zip(dates) {
            let index = after.as_ref().map_or(0, |spot| {
                nexus_core::playlists::positions(&order, std::slice::from_ref(spot)).first()
                    .map_or(order.len(), |&index| index + 1)
            });
            order.insert(index, id.clone());
            times.insert(index, date.time);
            let shared = date.shared || before.contains(id) && notes.get(id).is_some_and(|note| note.at != 0);
            *restored.entry(id).or_default() |= shared;
        }
        for (id, publish) in restored {
            let times = order.iter().zip(&times).filter_map(|(song, &time)| (song == id).then_some(time)).collect();
            notes.insert(id.to_string(), Note { times, at: if publish { now } else { 0 } });
        }
    }
}

/// A date for the "Date added" column.
pub fn date_label(at: i64) -> String {
    use chrono::TimeZone;
    if at <= 0 {
        return String::new();
    }
    let Some(then) = crate::local_time::Here.timestamp_opt(at, 0).single() else { return String::new() };
    match (crate::local_time::now().date_naive() - then.date_naive()).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => then.format("%-d %b %Y").to_string(),
    }
}

/// The start of the day a time falls on, here. Used to treat songs that joined the library
/// on the same day as equally old, so they keep the order the playlist has them in.
pub fn day_start(at: i64) -> i64 {
    use chrono::TimeZone;
    if at <= 0 {
        return 0;
    }
    crate::local_time::Here
        .timestamp_opt(at, 0)
        .single()
        .and_then(|then| then.date_naive().and_hms_opt(0, 0, 0))
        .and_then(|midnight| crate::local_time::Here.from_local_datetime(&midnight).earliest())
        .map(|midnight| midnight.timestamp())
        .unwrap_or(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn songs(ids: &[&str]) -> Vec<Song> {
        ids.iter().map(|id| Song { id: id.to_string(), ..Default::default() }).collect()
    }

    #[test]
    fn undo_removal_restores_each_occurrence_date_and_preserves_another_edit() {
        use nexus_core::playlists::{Edit, apply, restoring, spot};

        let mut added = Added::default();
        let before = songs(&["a", "b", "a", "c"]);
        let order = ["a", "b", "a", "c"].map(str::to_string);
        added.record_at("list", &[("a".into(), 10), ("b".into(), 20), ("a".into(), 30), ("c".into(), 40)], true, 50);
        let places = [0, 3];
        let dates = added.undo_dates("list", &before, &places);
        let remove = Edit::Remove(places.iter().map(|&place| spot(&order, place).unwrap()).collect());
        added.edited("list", &order, &remove, 60);
        added.record_at("list", &[("d".into(), 65)], false, 65);
        let current = ["b", "a", "d"].map(str::to_string);
        let restore = restoring(&order, &places);
        added.restored("list", &current, &restore, &dates, 70);
        assert!(added.kept().shared(None)["list"].values().any(|note| note.at == 70));
        assert_eq!(apply(&current, &restore), ["a", "b", "a", "c", "d"].map(str::to_string));
        assert_eq!(added.dates("list", &songs(&["a", "b", "a", "c", "d"])), [10, 20, 30, 40, 65]);
    }

    #[test]
    fn only_what_the_person_added_here_is_dated_for_other_devices() {
        let mut added = Added::default();
        // Songs already there on the first look have no date, and nothing to share.
        added.notice("p", &songs(&["a", "b"]), 100);
        assert_eq!(added.dates("p", &songs(&["a", "b"])), [0, 0]);
        // One that turns up later is shown as first seen then, here; it is not shared.
        added.notice("p", &songs(&["a", "b", "c"]), 200);
        assert_eq!(added.dates("p", &songs(&["a", "b", "c"])), [0, 0, 200]);
        assert!(added.kept().shared(None).is_empty());
        // Songs the person adds here are dated at once, and shared; so is one taken out.
        added.record("p", &["d".to_string()], 300);
        let list: Vec<String> = ["a", "b", "c", "d"].iter().map(|id| id.to_string()).collect();
        added.edited("p", &list, &crate::playlists::Edit::Remove(vec![crate::playlists::spot(&list, 3).unwrap()]), 400);
        assert_eq!(added.kept().shared(None)["p"]["d"], Note { times: vec![], at: 400 });
    }

    #[test]
    fn a_time_nobody_knows_has_no_label() {
        assert_eq!(date_label(0), "");
    }
}
