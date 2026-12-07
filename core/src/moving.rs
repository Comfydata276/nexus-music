//! A move of one account's downloads to another folder, and what the next start does with one
//! that a close, a kill or a power cut stopped part-way (C57-3).
//!
//! The app writes a [`Record`] of the move, whole and on the disk, before the first file moves,
//! and moves the lists last. It removes the record only once the move is settled: the setting
//! names the folder the downloads are all in. A start that finds a record looks at where each
//! of its files is now ([`Found`]) and [`decide`]s: finish the move, put it back, or leave the
//! record (nothing can be done yet). Nothing here touches a file: the app does what the
//! decision says, and removes the record after.

use serde::{Deserialize, Serialize};

/// The record of a move under way, as the app keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The account the downloads belong to.
    pub account: String,
    /// The folder the downloads were in, and the one they go to, as the app named them.
    pub from: String,
    pub to: String,
    /// What the setting becomes once they are all there (the folder the person chose).
    pub chosen: String,
    /// The files of the move, by name, in the order they move: the songs, then the lists.
    pub names: Vec<String>,
}

/// Where one of the move's files is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// Only in the old folder: not moved yet.
    From,
    /// Only in the new folder: moved.
    To,
    /// In both. A copy across drives is given its name only once whole, and the first goes
    /// right after: the same length is that moment, one copy too many. Another length is a
    /// file of someone else's of the same name.
    Both { same_length: bool },
    /// In neither (removed by hand meanwhile): nothing to do for it.
    Neither,
}

/// Which folder the setting names now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    From,
    To,
    /// Neither: the record is from a move the setting has since left (chosen again elsewhere).
    Other,
}

/// What the start does with a move it finds stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Move `moves` into the new folder (in that order: the lists last), remove the old
    /// folder's copy of each of `drop_from` (whole in the new one), then the setting names the
    /// new folder, saved surely, then the record goes.
    Finish { moves: Vec<String>, drop_from: Vec<String> },
    /// Move `moves` back into the old folder (the lists last); the setting names the old
    /// folder (as it does); then the record goes. A name in both, of two lengths, is left as
    /// it is in both.
    PutBack { moves: Vec<String> },
    /// Nothing is to be done but the record go: it is a past one's (the setting has left
    /// both folders), or nothing had moved (each file is where the setting says).
    Forget,
    /// Nothing can be done now (a folder can't be read): the record stays for the next start.
    Wait,
}

/// Whether a name of the move is one of its lists (which go last).
pub fn is_list(name: &str) -> bool {
    (name.starts_with("index") || name.starts_with("collections")) && name.ends_with(".json")
}

/// The order a move takes: the songs as they are, then the lists. Until the lists arrive, the
/// old folder's list still names every song.
pub fn lists_last(mut names: Vec<String>) -> Vec<String> {
    names.sort_by_key(|name| is_list(name));
    names
}

/// The decision, from where each file of the record is now (in the record's order), which
/// folder the setting names, and whether both folders can be read.
pub fn decide(setting: Setting, folders_readable: bool, found: &[(String, Found)]) -> Decision {
    if setting == Setting::Other {
        return Decision::Forget;
    }
    if !folders_readable {
        return Decision::Wait;
    }
    let names = |want: &dyn Fn(Found) -> bool| -> Vec<String> {
        lists_last(found.iter().filter(|(_, at)| want(*at)).map(|(name, _)| name.clone()).collect())
    };
    let moved = found.iter().any(|(_, at)| matches!(at, Found::To | Found::Both { .. }));
    if setting == Setting::From && !moved {
        // Stopped before the first file, or put back whole: the old folder has them all, and
        // the setting names it. (Also a put-back whose record's removal a power cut lost:
        // never then moved after all.)
        return Decision::Forget;
    }
    let someone_elses = found.iter().any(|(_, at)| *at == Found::Both { same_length: false });
    if someone_elses && setting == Setting::From {
        return Decision::PutBack { moves: names(&|at| at == Found::To) };
    }
    Decision::Finish { moves: names(&|at| at == Found::From), drop_from: names(&|at| at == Found::Both { same_length: true }) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(list: &[(&str, Found)]) -> Vec<(String, Found)> {
        list.iter().map(|(name, found)| (name.to_string(), *found)).collect()
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn the_lists_go_last_and_the_songs_keep_their_order() {
        let names = strings(&["collections-a.json", "b.flac", "index-a.json", "a.mp3", "z.flac"]);
        assert_eq!(lists_last(names), strings(&["b.flac", "a.mp3", "z.flac", "collections-a.json", "index-a.json"]));
        assert!(is_list("index.json") && is_list("collections.json") && !is_list("indexer.flac") && !is_list("a.json"));
    }

    #[test]
    fn a_move_stopped_part_way_is_finished_with_the_lists_last() {
        let found = at(&[("a.flac", Found::To), ("index-a.json", Found::From), ("b.flac", Found::From)]);
        assert_eq!(decide(Setting::From, true, &found), Decision::Finish { moves: strings(&["b.flac", "index-a.json"]), drop_from: vec![] });
    }

    #[test]
    fn a_move_that_ended_before_its_setting_was_saved_only_sets_it() {
        // The close in C57-3's determination: all moved, the result never taken.
        let found = at(&[("a.flac", Found::To), ("index-a.json", Found::To)]);
        assert_eq!(decide(Setting::From, true, &found), Decision::Finish { moves: vec![], drop_from: vec![] });
    }

    #[test]
    fn a_copy_cut_between_its_naming_and_the_first_going_drops_the_first() {
        let found = at(&[("a.flac", Found::Both { same_length: true }), ("b.flac", Found::From)]);
        assert_eq!(decide(Setting::From, true, &found), Decision::Finish { moves: strings(&["b.flac"]), drop_from: strings(&["a.flac"]) });
    }

    #[test]
    fn someone_elses_file_of_the_same_name_puts_the_move_back() {
        let found = at(&[("a.flac", Found::To), ("b.flac", Found::Both { same_length: false }), ("index-a.json", Found::To)]);
        assert_eq!(decide(Setting::From, true, &found), Decision::PutBack { moves: strings(&["a.flac", "index-a.json"]) });
    }

    #[test]
    fn a_setting_already_at_the_new_folder_is_finished_forward() {
        let found = at(&[("a.flac", Found::From), ("b.flac", Found::Both { same_length: false })]);
        assert_eq!(decide(Setting::To, true, &found), Decision::Finish { moves: strings(&["a.flac"]), drop_from: vec![] });
    }

    #[test]
    fn nothing_moved_is_not_moved_after_all() {
        // Stopped before the first file; or put back, and the record's removal lost.
        let found = at(&[("a.flac", Found::From), ("gone.flac", Found::Neither), ("index-a.json", Found::From)]);
        assert_eq!(decide(Setting::From, true, &found), Decision::Forget);
        assert_eq!(decide(Setting::From, true, &[]), Decision::Forget);
    }

    #[test]
    fn a_record_the_setting_has_left_is_forgotten_and_one_that_cant_be_read_waits() {
        assert_eq!(decide(Setting::Other, true, &at(&[("a.flac", Found::To)])), Decision::Forget);
        assert_eq!(decide(Setting::Other, false, &[]), Decision::Forget);
        assert_eq!(decide(Setting::From, false, &at(&[("a.flac", Found::To)])), Decision::Wait);
    }

    #[test]
    fn the_record_reads_back_as_written() {
        let record = Record { account: "x".into(), from: "/a".into(), to: "/b/x".into(), chosen: "/b".into(), names: strings(&["a.flac", "index-x.json"]) };
        let text = serde_json::to_string(&record).unwrap();
        assert_eq!(serde_json::from_str::<Record>(&text).unwrap(), record);
    }
}
