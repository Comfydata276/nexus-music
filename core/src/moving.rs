//! A move of one account's downloads to another folder, and what the next start does with one
//! that a close, a kill or a power cut stopped part-way (C57-3).
//!
//! The app writes a [`Record`] of the move, whole and on the disk, before the first file moves,
//! and moves the lists last. It removes the record only once the move is settled: the setting
//! names the folder the downloads are all in. A start that finds a record looks at where each
//! of its files is now ([`Found`]) and [`decide`]s: finish the move, put it back, or leave the
//! record (nothing can be done yet). While a record is not settled, the account's downloads
//! [`Standing`] holds back what would change their list. Nothing here touches a file: the app
//! does what the decision says, and removes the record after.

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
    /// What the setting was before (none: the PC's or the app's own place), to check `from`
    /// against, and the folder that came to as the person had it, to name it to them.
    pub previous: Option<String>,
    pub previous_shown: String,
    /// The files of the move, in the order they move (the songs, then the lists), with the
    /// length each had as the move began.
    pub files: Vec<Moving>,
    /// The person has been told the move couldn't be settled (said once).
    #[serde(default)]
    pub told: bool,
}

/// One file of a move.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moving {
    pub name: String,
    pub length: u64,
}

/// Where one of the move's files is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// In the old folder only: not moved yet.
    From,
    /// In the new folder only, of the length the record has: moved.
    To,
    /// In both. A copy across drives is given its name only once whole, and the first goes
    /// right after: the new one of the record's length (`ours`) is that moment, one copy too
    /// many. Any other is a file of someone else's of the same name.
    Both { ours: bool },
    /// In the new folder only, of another length than the record's: not the app's.
    Theirs,
    /// In neither (removed by hand meanwhile): nothing to do for it.
    Neither,
}

/// Where a file is, from its length in each folder (none: not a file there) and the length the
/// record has for it. Only a file of the record's length in the new folder is the app's own.
pub fn found(old: Option<u64>, new: Option<u64>, recorded: u64) -> Found {
    match (old, new) {
        (Some(_), Some(new)) => Found::Both { ours: new == recorded },
        (Some(_), None) => Found::From,
        (None, Some(new)) if new == recorded => Found::To,
        (None, Some(_)) => Found::Theirs,
        (None, None) => Found::Neither,
    }
}

/// Which folder the setting names now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    From,
    To,
    /// Neither: the record is from a move the setting has since left (chosen again elsewhere).
    Other,
}

/// One of the move's two folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    From,
    To,
}

/// What a start knows of a record: which folder the setting names; whether the record's
/// folders are the ones its settings make (`to` the chosen folder's, `from` the one before's);
/// which folder can't be read, if one can't; and where each file is now, in the record's order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub setting: Setting,
    pub agrees: bool,
    pub unreadable: Option<Side>,
    pub found: Vec<(String, Found)>,
}

/// Why a move is put back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Because {
    /// The account's own list was written again in the old folder meanwhile.
    OwnList,
    /// A file of someone else's has one of the names in the new folder.
    Theirs,
}

/// What the start does with a move it finds stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Move `moves` into the new folder (in that order: the lists last), remove the old
    /// folder's copy of each of `drop_from` (the app's own, whole in the new one), then the
    /// setting names the new folder, saved surely, then the record goes.
    Finish { moves: Vec<String>, drop_from: Vec<String> },
    /// Move `moves` back into the old folder (the lists last); the setting names the old
    /// folder (as it does); then the record goes. What isn't the app's is left as it is.
    PutBack { moves: Vec<String>, because: Because },
    /// Nothing is to be done but the record go: it is a past one's (the setting has left
    /// both folders), or nothing had moved (each file is where the setting says).
    Forget,
    /// The record's folders aren't the ones the settings make: nothing is moved or removed,
    /// and the record is set aside (said once).
    Disagrees,
    /// A folder can't be read (a drive not plugged in): the record stays for the next start.
    Wait(Side),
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

/// The decision, from what the start knows of the record.
pub fn decide(look: &Look) -> Decision {
    if look.setting == Setting::Other {
        return Decision::Forget;
    }
    if !look.agrees {
        return Decision::Disagrees;
    }
    if let Some(side) = look.unreadable {
        return Decision::Wait(side);
    }
    let names = |want: &dyn Fn(Found) -> bool| -> Vec<String> {
        lists_last(look.found.iter().filter(|(_, at)| want(*at)).map(|(name, _)| name.clone()).collect())
    };
    let moved = look.found.iter().any(|(_, at)| matches!(at, Found::To | Found::Both { ours: true }));
    if look.setting == Setting::From && !moved {
        // Stopped before the first file, or put back whole: the old folder has them all, and
        // the setting names it. (Also a put-back whose record's removal a power cut lost:
        // never then moved after all.)
        return Decision::Forget;
    }
    let not_ours: Vec<&String> = look.found.iter().filter(|(_, at)| matches!(at, Found::Both { ours: false } | Found::Theirs)).map(|(name, _)| name).collect();
    if !not_ours.is_empty() && look.setting == Setting::From {
        let because = if not_ours.iter().all(|name| is_list(name)) { Because::OwnList } else { Because::Theirs };
        return Decision::PutBack { moves: names(&|at| at == Found::To), because };
    }
    Decision::Finish { moves: names(&|at| at == Found::From), drop_from: names(&|at| at == Found::Both { ours: true }) }
}

/// Moves `names` in their order with `step` (true: that one moved), **stopping at the first
/// that can't be**: its place in `names`, or `None` when all moved. The lists are last, so a
/// list never moves ahead of a song that didn't.
pub fn carry(names: &[String], mut step: impl FnMut(&str) -> bool) -> Option<usize> {
    names.iter().position(|name| !step(name))
}

/// How an account's downloads stand with a move of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Standing {
    /// No move of them is unsettled.
    #[default]
    Settled,
    /// A stopped move is being finished (or put back) by the start.
    Finishing { chosen: String },
    /// A stopped move the start couldn't settle: its record stays, for the next start.
    Unsettled { chosen: String, why: Why },
}

/// Why a stopped move couldn't be settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// That folder (as the person chose it) can't be read.
    Unreachable { folder: String },
    /// So many of its files couldn't be moved: forward, or back into `folder`.
    Stuck { back: Option<String>, count: usize },
    /// Every file is in the new folder, but the setting naming it couldn't be saved.
    Unsaved,
}

/// What is asked of the downloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// Another move.
    Move,
    /// A song downloaded, by a press or a playlist kept downloaded.
    Download,
    /// A download removed.
    Removal,
    /// A playlist kept downloaded, or no longer.
    Keep,
}

impl Standing {
    /// The words a refusal says, or `None` when it may go ahead. While a move is unsettled
    /// or being finished, nothing that would write the list goes ahead: the list in the
    /// folder the setting names may be the shorter one, and the songs already moved would
    /// lose their entries (or be downloaded again). And a move never begins over another's
    /// record.
    pub fn refuses(&self, asked: Asked) -> Option<String> {
        match (self, asked) {
            (Standing::Settled, _) => None,
            (Standing::Finishing { chosen }, Asked::Move) => {
                Some(format!("Your downloads are still being moved to {chosen}. Choose the folder again when that's done."))
            }
            (Standing::Finishing { chosen }, _) => Some(format!("Your downloads are being moved to {chosen}. Try again when that's done.")),
            (Standing::Unsettled { chosen, why }, Asked::Move) => Some(format!(
                "An earlier move of your downloads to {chosen} isn't finished yet, so nothing was moved. {}",
                why.when()
            )),
            (Standing::Unsettled { chosen, why }, _) => Some(format!(
                "Downloading and removing downloads wait until the earlier move of your downloads to {chosen} is finished. {}",
                why.when()
            )),
        }
    }

    /// Whether the list of downloads may be written: only when no move is unsettled.
    pub fn may_write_list(&self) -> bool {
        *self == Standing::Settled
    }

    /// What the person is told, once, of a move the start couldn't settle. Short enough for a
    /// toast's three lines with folders of a usual length: what is the matter, and when the
    /// move is settled (what waits meanwhile is said when it is asked for).
    pub fn told(&self) -> Option<String> {
        let Standing::Unsettled { chosen, why } = self else { return None };
        Some(match why {
            Why::Unreachable { folder } => format!(
                "Your downloads' move to {chosen}, stopped part-way, isn't finished: {folder} can't be reached now. It will be when the app next starts with {folder} there."
            ),
            Why::Stuck { back: None, count } => format!(
                "Your downloads' move to {chosen}, stopped part-way, isn't finished: {count} of its files couldn't be moved. {}",
                why.when()
            ),
            Why::Stuck { back: Some(folder), count } => format!(
                "Your downloads' move to {chosen}, stopped part-way, couldn't be put back: {count} files couldn't be moved back to {folder}. {}",
                why.when()
            ),
            Why::Unsaved => format!(
                "Your downloads are all in {chosen}, but the setting that keeps them there couldn't be saved. {}",
                why.when()
            ),
        })
    }
}

impl Because {
    /// What the person is told of a stopped move put back whole: `back` the folder it went
    /// back to, as they had it.
    pub fn said(self, chosen: &str, back: &str) -> String {
        match self {
            Because::OwnList => format!(
                "Your downloads' move to {chosen}, stopped part-way, was put back in {back}: their list had been saved again since it began. Choose the folder again to move them."
            ),
            Because::Theirs => format!(
                "Your downloads' move to {chosen}, stopped part-way, was put back in {back}: a file that isn't the app's has one of their names in the new folder."
            ),
        }
    }
}

impl Why {
    /// When it is tried again: at a start, not before.
    fn when(&self) -> String {
        match self {
            Why::Unreachable { folder } => format!("The move is finished when the app next starts with {folder} there."),
            Why::Stuck { .. } | Why::Unsaved => "It is tried again when the app next starts.".to_string(),
        }
    }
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

    fn look(setting: Setting, found: &[(&str, Found)]) -> Look {
        Look { setting, agrees: true, unreadable: None, found: at(found) }
    }

    #[test]
    fn the_lists_go_last_and_the_songs_keep_their_order() {
        let names = strings(&["collections-a.json", "b.flac", "index-a.json", "a.mp3", "z.flac"]);
        assert_eq!(lists_last(names), strings(&["b.flac", "a.mp3", "z.flac", "collections-a.json", "index-a.json"]));
        assert!(is_list("index.json") && is_list("collections.json") && !is_list("indexer.flac") && !is_list("a.json"));
    }

    #[test]
    fn a_move_stopped_part_way_is_finished_with_the_lists_last() {
        let found = [("a.flac", Found::To), ("index-a.json", Found::From), ("b.flac", Found::From)];
        assert_eq!(decide(&look(Setting::From, &found)), Decision::Finish { moves: strings(&["b.flac", "index-a.json"]), drop_from: vec![] });
    }

    #[test]
    fn a_move_that_ended_before_its_setting_was_saved_only_sets_it() {
        // The close in C57-3's determination: all moved, the result never taken.
        let found = [("a.flac", Found::To), ("index-a.json", Found::To)];
        assert_eq!(decide(&look(Setting::From, &found)), Decision::Finish { moves: vec![], drop_from: vec![] });
    }

    /// W3 (NOTE-1): only a file of the record's length is the app's own copy; one of another
    /// length, though as long as the old file is now, is someone else's.
    #[test]
    fn a_file_is_the_apps_own_only_at_the_records_length() {
        assert_eq!(found(Some(5), Some(5), 5), Found::Both { ours: true });
        assert_eq!(found(Some(7), Some(7), 5), Found::Both { ours: false }, "the old file's length now is not the test");
        assert_eq!(found(None, Some(5), 5), Found::To);
        assert_eq!(found(None, Some(6), 5), Found::Theirs);
        assert_eq!(found(Some(5), None, 5), Found::From);
        assert_eq!(found(None, None, 5), Found::Neither);
        // The app's own whole copy in both: the old one goes.
        let both = [("a.flac", Found::Both { ours: true }), ("b.flac", Found::From)];
        assert_eq!(decide(&look(Setting::From, &both)), Decision::Finish { moves: strings(&["b.flac"]), drop_from: strings(&["a.flac"]) });
        // Someone else's of the same name: nothing of the app's is removed, the move goes back.
        let theirs = [("a.flac", Found::To), ("b.flac", Found::Both { ours: false })];
        assert_eq!(decide(&look(Setting::From, &theirs)), Decision::PutBack { moves: strings(&["a.flac"]), because: Because::Theirs });
        let theirs_only = [("a.flac", Found::To), ("b.flac", Found::Theirs)];
        assert!(matches!(decide(&look(Setting::From, &theirs_only)), Decision::PutBack { because: Because::Theirs, .. }));
        // And nothing of the app's had moved: nothing to put back.
        assert_eq!(decide(&look(Setting::From, &[("b.flac", Found::Both { ours: false })])), Decision::Forget);
    }

    /// W3 (NOTE-4): the app's own list written again in the old folder is said as that.
    #[test]
    fn a_put_back_for_the_apps_own_list_is_said_as_that() {
        let found = [("a.flac", Found::To), ("index-a.json", Found::Both { ours: false })];
        assert_eq!(decide(&look(Setting::From, &found)), Decision::PutBack { moves: strings(&["a.flac"]), because: Because::OwnList });
        let own = Because::OwnList.said("E:\\Music", "C:\\Downloads");
        assert!(own.contains("put back in C:\\Downloads") && own.contains("their list had been saved again") && !own.contains("appeared"), "{own}");
        let theirs = Because::Theirs.said("E:\\Music", "C:\\Downloads");
        assert!(theirs.contains("a file that isn't the app's"), "{theirs}");
    }

    #[test]
    fn a_setting_already_at_the_new_folder_is_finished_forward() {
        let found = [("a.flac", Found::From), ("b.flac", Found::Both { ours: false })];
        assert_eq!(decide(&look(Setting::To, &found)), Decision::Finish { moves: strings(&["a.flac"]), drop_from: vec![] });
    }

    #[test]
    fn nothing_moved_is_not_moved_after_all() {
        // Stopped before the first file; or put back, and the record's removal lost.
        let found = [("a.flac", Found::From), ("gone.flac", Found::Neither), ("index-a.json", Found::From)];
        assert_eq!(decide(&look(Setting::From, &found)), Decision::Forget);
        assert_eq!(decide(&look(Setting::From, &[])), Decision::Forget);
    }

    /// W3 (NOTE-2): a record whose folders aren't the ones its settings make moves and
    /// removes nothing, wherever its files are.
    #[test]
    fn a_record_that_disagrees_with_the_settings_moves_nothing() {
        let mut both = look(Setting::To, &[("a.flac", Found::Both { ours: true }), ("b.flac", Found::From)]);
        both.agrees = false;
        assert_eq!(decide(&both), Decision::Disagrees);
        both.setting = Setting::From;
        assert_eq!(decide(&both), Decision::Disagrees);
    }

    #[test]
    fn a_record_the_setting_has_left_is_forgotten_and_one_that_cant_be_read_waits() {
        assert_eq!(decide(&look(Setting::Other, &[("a.flac", Found::To)])), Decision::Forget);
        let mut wait = look(Setting::From, &[("a.flac", Found::To)]);
        wait.unreadable = Some(Side::To);
        assert_eq!(decide(&wait), Decision::Wait(Side::To));
        wait.unreadable = Some(Side::From);
        assert_eq!(decide(&wait), Decision::Wait(Side::From));
    }

    /// W3 (NOTE-3): the forward loop stops at the first file that can't move; the lists,
    /// last, never go ahead of it.
    #[test]
    fn carrying_stops_at_the_first_file_that_cant_move() {
        let names = lists_last(strings(&["index-a.json", "a.flac", "b.flac", "c.flac"]));
        let mut tried = Vec::new();
        let stuck = carry(&names, |name| {
            tried.push(name.to_string());
            name != "b.flac"
        });
        assert_eq!(stuck, Some(1));
        assert_eq!(tried, strings(&["a.flac", "b.flac"]), "nothing after the stuck one, the list least of all");
        assert_eq!(carry(&names, |_| true), None);
    }

    /// W1a: while a move is unsettled or being finished, another move is refused, saying
    /// where the earlier one goes.
    #[test]
    fn a_new_move_is_refused_while_another_is_unsettled() {
        let wait = Standing::Unsettled { chosen: "E:\\Music".into(), why: Why::Unreachable { folder: "E:\\Music".into() } };
        let said = wait.refuses(Asked::Move).expect("refused");
        assert!(said.contains("An earlier move of your downloads to E:\\Music isn't finished"), "{said}");
        assert!(said.contains("when the app next starts with E:\\Music there"), "{said}");
        let finishing = Standing::Finishing { chosen: "E:\\Music".into() };
        assert!(finishing.refuses(Asked::Move).is_some());
        assert_eq!(Standing::Settled.refuses(Asked::Move), None);
    }

    /// W1b, W2: while a move is unsettled or being finished, nothing writes the list: no
    /// download (a playlist kept downloaded among them, so no song is fetched again that is in
    /// the other folder), no removal, no playlist kept or let go.
    #[test]
    fn nothing_writes_the_list_while_a_move_is_unsettled_or_being_finished() {
        let stuck = Standing::Unsettled { chosen: "E:\\Music".into(), why: Why::Stuck { back: None, count: 2 } };
        let finishing = Standing::Finishing { chosen: "E:\\Music".into() };
        for standing in [&stuck, &finishing] {
            assert!(!standing.may_write_list());
            for asked in [Asked::Download, Asked::Removal, Asked::Keep] {
                assert!(standing.refuses(asked).is_some(), "{standing:?} {asked:?}");
            }
        }
        assert!(Standing::Settled.may_write_list());
        for asked in [Asked::Download, Asked::Removal, Asked::Keep, Asked::Move] {
            assert_eq!(Standing::Settled.refuses(asked), None);
        }
    }

    /// W1c: told once, truthfully: which folder can't be reached, as the person chose it, and
    /// that the move is finished at a start (not before); a put-back that stuck is not said as
    /// finishing.
    #[test]
    fn what_the_person_is_told_of_an_unsettled_move() {
        let wait = Standing::Unsettled { chosen: "E:\\Music".into(), why: Why::Unreachable { folder: "E:\\Music".into() } };
        let said = wait.told().unwrap();
        assert!(said.contains("E:\\Music can't be reached now") && said.contains("isn't finished") && said.contains("when the app next starts with E:\\Music there"), "{said}");
        let back = Standing::Unsettled { chosen: "E:\\Music".into(), why: Why::Stuck { back: Some("C:\\Downloads".into()), count: 2 } };
        let said = back.told().unwrap();
        assert!(said.contains("couldn't be put back") && said.contains("couldn't be moved back to C:\\Downloads") && !said.contains("isn't finished"), "{said}");
        // Each fits a toast's three lines (about 210 letters) with folders of a usual length.
        for told in [wait.told(), back.told(), Standing::Unsettled { chosen: "E:\\Music".into(), why: Why::Stuck { back: None, count: 2 } }.told()] {
            assert!(told.as_ref().unwrap().len() < 200, "{told:?}");
        }
        assert_eq!(Standing::Settled.told(), None);
        let unsaved = Standing::Unsettled { chosen: "E:\\Music".into(), why: Why::Unsaved };
        assert!(!unsaved.may_write_list() && unsaved.told().unwrap().contains("couldn't be saved"));
    }

    #[test]
    fn the_record_reads_back_as_written() {
        let record = Record {
            account: "x".into(), from: "/a".into(), to: "/b/x".into(), chosen: "/b".into(), previous: None, previous_shown: "/a".into(),
            files: vec![Moving { name: "a.flac".into(), length: 3 }], told: false,
        };
        let text = serde_json::to_string(&record).unwrap();
        assert_eq!(serde_json::from_str::<Record>(&text).unwrap(), record);
    }
}
