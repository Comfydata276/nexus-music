//! A move of one account's downloads to another folder, and what the next start does with one
//! that a close, a kill or a power cut stopped part-way (C57-3).
//!
//! The app writes a [`Record`] of the move, whole and on the disk, before the first file moves,
//! and moves the lists last. It removes the record only once the move is settled: the setting
//! names the folder the downloads are all in. A start that finds a record looks at where each
//! of its files is now ([`Found`]) and [`decide`]s: finish the move, put it back, or leave the
//! record (nothing can be done yet). **A move is finished only when the list it carries has
//! been found**: no list anywhere is never taken for nothing to carry. While a record is not
//! settled, the account's downloads [`Standing`] holds back what would change their list, and
//! the person may [`give_up`] the move instead of waiting. Nothing here touches a file: the
//! app does what the decision says, and removes the record after.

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
    /// length each had as the move began. (What the person has been told is kept beside it,
    /// by reason: [`Why::key`].)
    pub files: Vec<Moving>,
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
/// which folders can't be read (none, one or both); and where each file is now, in the
/// record's order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    pub setting: Setting,
    pub agrees: bool,
    pub unreadable: Vec<Side>,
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
    /// Nothing is to be done but the record go: nothing had moved (each file is where the
    /// setting says, the lists among them).
    Forget,
    /// The record's folders aren't the ones the settings make, or the setting names neither
    /// (the settings lost meanwhile): nothing is moved or removed, and the record is set aside
    /// (said once).
    Disagrees,
    /// A folder can't be read (a drive not plugged in), or the list the move carries is in
    /// neither folder (the old folder made again empty, or its drive letter now another
    /// card's): the record stays for the next start. The side named is the one to wait for.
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
    if look.setting == Setting::Other || !look.agrees {
        return Decision::Disagrees;
    }
    if let Some(side) = look.unreadable.first() {
        return Decision::Wait(*side);
    }
    // The list the move carries goes last: until it arrives it is in the old folder. In
    // neither, the old folder isn't the one the move left (C57-3 X1): nothing is finished,
    // put back or forgotten on it.
    if look.found.iter().any(|(name, at)| is_list(name) && *at == Found::Neither) {
        return Decision::Wait(Side::From);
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
    /// Neither folder (as the person chose them) can be read.
    NeitherReachable { from: String, to: String },
    /// Both folders can be read, and the move's list is in neither.
    ListMissing { from: String, to: String },
    /// So many of its files couldn't be moved: forward, or back into `folder`.
    Stuck { back: Option<String>, count: usize },
    /// Every file is in the new folder, but the setting naming it couldn't be saved.
    Unsaved,
    /// The record is there and can't be read (cut short, or held by another program): which
    /// move it is isn't known.
    RecordUnread,
}

impl Why {
    /// What the person was told, kept beside the record: told once for each reason, and again
    /// only when the reason changes (C57-3 X3). The count of stuck files isn't a new reason.
    pub fn key(&self) -> String {
        match self {
            Why::Unreachable { folder } => format!("unreachable {folder}"),
            Why::NeitherReachable { .. } => "unreachable both".into(),
            Why::ListMissing { .. } => "list missing".into(),
            Why::Stuck { back: None, .. } => "stuck forward".into(),
            Why::Stuck { back: Some(_), .. } => "stuck back".into(),
            Why::Unsaved => "unsaved".into(),
            Why::RecordUnread => "record unread".into(),
        }
    }

    /// Why a stopped move waits, `side` the folder `decide` waits for: named as the person
    /// chose it (`from_shown`, `chosen`), and both named when neither can be read.
    pub fn waiting(look: &Look, side: Side, from_shown: &str, chosen: &str) -> Why {
        if look.unreadable.contains(&Side::From) && look.unreadable.contains(&Side::To) {
            return Why::NeitherReachable { from: from_shown.into(), to: chosen.into() };
        }
        if look.unreadable.is_empty() {
            return Why::ListMissing { from: from_shown.into(), to: chosen.into() };
        }
        let folder = match side {
            Side::From => from_shown,
            Side::To => chosen,
        };
        Why::Unreachable { folder: folder.into() }
    }

    /// Whether to tell it, `told` the key of what was told last (if anything).
    pub fn to_tell(&self, told: Option<&str>) -> bool {
        told != Some(self.key().as_str())
    }
}

/// Whether a start that goes to finish (or put back) a stopped move says so: not when what was
/// told last is that its files stick (or its setting can't be saved), which this start most
/// likely meets again. Then nothing is said unless it ends otherwise: finished, or stuck
/// for another reason.
pub fn says_finishing(told: Option<&str>) -> bool {
    !matches!(told, Some(key) if key.starts_with("stuck") || key == "unsaved")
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
    /// record. (Another move asked for while one is unsettled is offered the way out instead,
    /// `give_up`, when it can be taken.)
    pub fn refuses(&self, asked: Asked) -> Option<String> {
        match (self, asked) {
            (Standing::Settled, _) => None,
            (Standing::Finishing { chosen }, Asked::Move) => {
                Some(format!("Your downloads are still being moved to {chosen}. Choose the folder again when that's done."))
            }
            (Standing::Finishing { chosen }, _) => Some(format!("Your downloads are being moved to {chosen}. Try again when that's done.")),
            (Standing::Unsettled { why: Why::RecordUnread, .. }, Asked::Move) => Some(
                "The note of an unfinished move of your downloads can't be read, so nothing was moved. It is tried again when the app next starts.".into(),
            ),
            (Standing::Unsettled { why: Why::RecordUnread, .. }, _) => Some(
                "Downloading and removing downloads wait: the note of an unfinished move of your downloads can't be read. It can be given up under Settings, Storage.".into(),
            ),
            (Standing::Unsettled { chosen, why }, Asked::Move) => Some(format!(
                "An earlier move of your downloads to {chosen} isn't finished yet, so nothing was moved. {}",
                why.when()
            )),
            (Standing::Unsettled { chosen, .. }, _) => Some(format!(
                "Downloading and removing downloads wait until your downloads' move to {chosen} is finished, or given up under Settings, Storage."
            )),
        }
    }

    /// Whether the list of downloads may be written: only when no move is unsettled.
    pub fn may_write_list(&self) -> bool {
        *self == Standing::Settled
    }

    /// What the person is told, once for each reason, of a move the start couldn't settle.
    /// Short enough for a toast's three lines with folders of a usual length: what is the
    /// matter, and when the move is settled (what waits meanwhile is said when it is asked
    /// for, and the way out on Settings, Storage).
    pub fn told(&self) -> Option<String> {
        let Standing::Unsettled { chosen, why } = self else { return None };
        Some(match why {
            Why::Unreachable { folder } => format!(
                "Your downloads' move to {chosen}, stopped part-way, isn't finished: {folder} can't be reached now. It will be when the app next starts with {folder} there."
            ),
            Why::NeitherReachable { from, to } => format!(
                "Your downloads' move to {chosen}, stopped part-way, isn't finished: neither {from} nor {to} can be reached now. It will be when the app next starts with both there."
            ),
            Why::ListMissing { from, to } => format!(
                "Your downloads' move to {chosen}, stopped part-way, isn't finished: its list of your downloads is in neither {from} nor {to}. It can be given up under Settings, Storage."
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
            Why::RecordUnread => {
                "The note of an unfinished move of your downloads can't be read, so downloading and removing downloads wait. It is tried again when the app next starts.".into()
            }
        })
    }

    /// Settings, Storage's line for the downloads (C57-3 X5), `shown` what the list in hand
    /// comes to ("9 songs, 30 MB", or empty for none): while a move is unfinished, said with
    /// it, never a bare "Nothing downloaded". `None`: the plain line.
    pub fn storage(&self, shown: &str) -> Option<String> {
        let (shown, lead) = if shown.is_empty() { ("none shown", "None shown") } else { (shown, shown) };
        match self {
            Standing::Settled => None,
            Standing::Finishing { chosen } => Some(format!("Being moved to {chosen}: {shown} so far")),
            Standing::Unsettled { why: Why::RecordUnread, .. } => {
                Some(format!("{lead} while the note of an unfinished move can't be read (Change gives the move up)"))
            }
            Standing::Unsettled { chosen, .. } => {
                Some(format!("{lead} while the move to {chosen} is unfinished (Change gives it up)"))
            }
        }
    }
}

impl Why {
    /// When it is tried again: at a start, not before.
    fn when(&self) -> String {
        match self {
            Why::Unreachable { folder } => format!("The move is finished when the app next starts with {folder} there."),
            Why::NeitherReachable { from, to } => format!("The move is finished when the app next starts with {from} and {to} there."),
            Why::Stuck { .. } | Why::Unsaved | Why::RecordUnread | Why::ListMissing { .. } => "It is tried again when the app next starts.".to_string(),
        }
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

/// What giving up an unsettled move leaves (C57-3 X2, Y1): the folder the downloads are kept
/// in from then on, and where each of the move's songs then is. `listed`: in the kept folder
/// and on its list, so listed as downloaded. The rest are no longer listed (never deleted, and
/// downloadable again): `here` have their file in the kept folder but its list isn't there;
/// `there` have it in the other folder (or are in a folder that can't be read, where the move
/// left them); `nowhere` are in neither folder (removed by hand meanwhile).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GivingUp {
    pub keep: Side,
    pub listed: usize,
    pub here: usize,
    pub there: usize,
    pub nowhere: usize,
}

/// What giving up `look`'s move leaves, or `None` when neither folder can be read (there is
/// nowhere to keep them; the person is told the move waits). Kept: the folder the list is
/// found in (the old first); with no list found, the new folder if it can be read (the moved
/// songs are there), else the old.
pub fn give_up(look: &Look) -> Option<GivingUp> {
    let readable = |side: Side| !look.unreadable.contains(&side);
    let is_index = |name: &str| is_list(name) && name.starts_with("index");
    // A file of that name in that folder (in the new one, of any length: the app lists a song
    // whose file is there).
    let in_folder = |at: &Found, side: Side| match side {
        Side::From => matches!(at, Found::From | Found::Both { .. }),
        Side::To => matches!(at, Found::To | Found::Both { .. } | Found::Theirs),
    };
    let list_at = |side: Side| look.found.iter().any(|(name, at)| is_index(name) && in_folder(at, side));
    let keep = if readable(Side::From) && list_at(Side::From) {
        Side::From
    } else if readable(Side::To) && list_at(Side::To) {
        Side::To
    } else if readable(Side::To) {
        Side::To
    } else if readable(Side::From) {
        Side::From
    } else {
        return None;
    };
    let other = if keep == Side::From { Side::To } else { Side::From };
    let mut left = GivingUp { keep, listed: 0, here: 0, there: 0, nowhere: 0 };
    for (_, at) in look.found.iter().filter(|(name, _)| !is_list(name)) {
        if in_folder(at, keep) {
            if list_at(keep) { left.listed += 1 } else { left.here += 1 }
        } else if (in_folder(at, other) && *at != Found::Theirs) || (*at == Found::Neither && !readable(other)) {
            // In the other folder, or not seen and that folder can't be read: where it was left.
            left.there += 1;
        } else {
            left.nowhere += 1;
        }
    }
    Some(left)
}

/// "1 song", "2 songs".
fn songs(count: usize) -> String {
    if count == 1 { "1 song".into() } else { format!("{count} songs") }
}

impl GivingUp {
    /// What will then be true, in the confirmation, from the counts (built from what the app
    /// does): `from` and `chosen` the move's folders as the person had and chose them.
    pub fn said(&self, from: &str, chosen: &str) -> String {
        let (kept, other) = match self.keep {
            Side::From => (from, chosen),
            Side::To => (chosen, from),
        };
        let mut said = match self.listed {
            0 => format!("Your downloads are kept in {kept}, and no song stays listed as downloaded."),
            n => format!("Your downloads are kept in {kept}, and the {} there stay listed as downloaded.", songs(n)),
        };
        let here = if self.keep == Side::To { format!("already moved to {kept}") } else { format!("still in {kept}") };
        let there = if self.keep == Side::To { format!("still in {other}") } else { format!("already moved to {other}") };
        if self.here > 0 {
            said += &format!(" The {} {here} stay there and are not deleted, but are no longer listed as downloaded.", songs(self.here));
        }
        if self.there > 0 {
            said += &format!(" The {} {there} are left there and not deleted, but are no longer listed as downloaded.", songs(self.there));
        }
        if self.nowhere > 0 {
            said += &format!(" The {} in neither folder are no longer listed as downloaded.", songs(self.nowhere));
        }
        if self.here + self.there + self.nowhere > 0 {
            said += " Songs no longer listed can be downloaded again.";
        }
        said
    }
}

/// Y2: when the folders were what the move waited for and both can be reached again, what
/// starting the app again does now (said in the give-up confirmation: giving up isn't needed).
pub fn on_restart(why: &Why, look: &Look, from: &str, chosen: &str) -> Option<String> {
    if !matches!(why, Why::Unreachable { .. } | Why::NeitherReachable { .. }) || !look.unreadable.is_empty() {
        return None;
    }
    let does = match decide(look) {
        Decision::Finish { .. } => format!("finishes the move to {chosen} whole"),
        Decision::PutBack { .. } => format!("puts your downloads back in {from} whole"),
        Decision::Forget => format!("leaves your downloads in {from}, where they all still are"),
        Decision::Disagrees | Decision::Wait(_) => return None,
    };
    Some(format!("Both its folders can be reached again: starting the app again now {does}, so giving up isn't needed."))
}

/// The same for a record that can't be read: the downloads stay in `kept` (the folder the
/// setting names), the `listed` songs found there stay listed, and any the move had taken
/// elsewhere aren't known by name.
pub fn give_up_unread(listed: usize, kept: &str) -> String {
    let listed = match listed {
        0 => format!("Your downloads are kept in {kept}, and no song stays listed as downloaded."),
        n => format!("Your downloads are kept in {kept}, and the {} there stay listed as downloaded.", songs(n)),
    };
    format!("{listed} Any the move had already taken to another folder are left there and not deleted, but are no longer listed as downloaded (you can download them again).")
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
        Look { setting, agrees: true, unreadable: vec![], found: at(found) }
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

    /// NOTE-6: a setting that names neither folder (the settings lost meanwhile) is said, as a
    /// record that disagrees is, never forgotten in silence; a folder that can't be read waits.
    #[test]
    fn a_record_the_setting_names_neither_folder_of_is_set_aside_and_one_that_cant_be_read_waits() {
        assert_eq!(decide(&look(Setting::Other, &[("a.flac", Found::To)])), Decision::Disagrees);
        let mut wait = look(Setting::From, &[("a.flac", Found::To)]);
        wait.unreadable = vec![Side::To];
        assert_eq!(decide(&wait), Decision::Wait(Side::To));
        wait.unreadable = vec![Side::From];
        assert_eq!(decide(&wait), Decision::Wait(Side::From));
        wait.unreadable = vec![Side::From, Side::To];
        assert_eq!(decide(&wait), Decision::Wait(Side::From));
    }

    /// X1 (MUST-1): the old folder made again empty, or another card at its drive letter: the
    /// songs moved are in the new folder, the rest and the list in neither. Nothing is finished
    /// (or forgotten) on that: the move waits for the old folder.
    #[test]
    fn a_move_whose_list_is_in_neither_folder_waits_for_the_old_one() {
        let found = [("a.flac", Found::To), ("b.flac", Found::Neither), ("collections-a.json", Found::Neither), ("index-a.json", Found::Neither)];
        assert_eq!(decide(&look(Setting::From, &found)), Decision::Wait(Side::From));
        // Nothing moved and no list either: not forgotten.
        let none = [("b.flac", Found::Neither), ("index-a.json", Found::Neither)];
        assert_eq!(decide(&look(Setting::From, &none)), Decision::Wait(Side::From));
        // The list found (in the new folder: all moved, the setting not saved): finished.
        let moved = [("a.flac", Found::To), ("index-a.json", Found::To)];
        assert_eq!(decide(&look(Setting::From, &moved)), Decision::Finish { moves: vec![], drop_from: vec![] });
    }

    /// X3 (SHOULD-2): told once for each reason, again only when the reason changes; a start
    /// that has told the files stick doesn't say "Finishing" each time.
    #[test]
    fn told_once_for_each_reason() {
        let gone = Why::Unreachable { folder: "E:\\Music".into() };
        assert!(gone.to_tell(None));
        assert!(!gone.to_tell(Some(&gone.key())), "never again for the same reason");
        let stuck = Why::Stuck { back: None, count: 2 };
        assert!(stuck.to_tell(Some(&gone.key())), "the drive came back and a file stuck: said");
        assert!(!Why::Stuck { back: None, count: 3 }.to_tell(Some(&stuck.key())), "the count isn't a new reason");
        assert!(Why::Unreachable { folder: "D:\\Old".into() }.to_tell(Some(&gone.key())), "the other folder now: said");
        assert!(Why::Stuck { back: Some("D:\\Old".into()), count: 1 }.to_tell(Some(&stuck.key())));
        assert!(says_finishing(None) && says_finishing(Some(&gone.key())));
        // Both folders gone: both named; one of them back, the other is said.
        let mut both = look(Setting::From, &[("a.flac", Found::Neither), ("index-a.json", Found::Neither)]);
        both.unreadable = vec![Side::From, Side::To];
        let Decision::Wait(side) = decide(&both) else { panic!("{:?}", decide(&both)) };
        let neither = Why::waiting(&both, side, "D:\\Old", "E:\\Music");
        assert_eq!(neither, Why::NeitherReachable { from: "D:\\Old".into(), to: "E:\\Music".into() });
        let said = Standing::Unsettled { chosen: "E:\\Music".into(), why: neither.clone() }.told().unwrap();
        assert!(said.contains("neither D:\\Old nor E:\\Music can be reached"), "{said}");
        both.unreadable = vec![Side::To];
        let one = Why::waiting(&both, Side::To, "D:\\Old", "E:\\Music");
        assert_eq!(one, Why::Unreachable { folder: "E:\\Music".into() });
        assert!(one.to_tell(Some(&neither.key())), "one of them back: the other is said");
        assert!(says_finishing(Some(&neither.key())));
        assert!(!says_finishing(Some(&stuck.key())) && !says_finishing(Some(&Why::Unsaved.key())));
    }

    /// X2 (SHOULD-1): giving up keeps the folder the list is in, lists the songs whose files
    /// are there and says how many aren't; nowhere to keep them, it isn't offered.
    #[test]
    fn giving_up_keeps_the_folder_the_list_is_in_and_says_what_stays_listed() {
        let gone = |found: &[(&str, Found)], unreadable: &[Side]| Look { unreadable: unreadable.to_vec(), ..look(Setting::From, found) };
        let left = |kept: Side, listed, here, there, nowhere| GivingUp { keep: kept, listed, here, there, nowhere };
        // The new folder gone, stopped part-way: the old folder, with its list, is kept; the 2
        // moved songs are left in the new one.
        let new_gone = give_up(&gone(&[("a.flac", Found::Neither), ("b.flac", Found::Neither), ("c.flac", Found::From), ("index-a.json", Found::From)], &[Side::To])).unwrap();
        assert_eq!(new_gone, left(Side::From, 1, 0, 2, 0));
        let said = new_gone.said("C:\\Downloads", "E:\\Music");
        assert_eq!(said, "Your downloads are kept in C:\\Downloads, and the 1 song there stay listed as downloaded. The 2 songs already moved to E:\\Music are left there and not deleted, but are no longer listed as downloaded. Songs no longer listed can be downloaded again.");
        // The new folder gone after the lists had moved: the old folder kept, none listed.
        let lists_moved = give_up(&gone(&[("a.flac", Found::Neither), ("index-a.json", Found::Neither)], &[Side::To])).unwrap();
        assert_eq!(lists_moved, left(Side::From, 0, 0, 1, 0));
        assert!(lists_moved.said("C:\\Downloads", "E:\\Music").contains("no song stays listed as downloaded. The 1 song already moved to E:\\Music are left there"));
        // Y1. The old folder gone, stopped part-way: the new folder is kept, and no list is
        // there; the moved song is in the kept folder, unlisted; the other is in the old one.
        let old_gone = give_up(&gone(&[("a.flac", Found::To), ("b.flac", Found::Neither), ("index-a.json", Found::Neither)], &[Side::From])).unwrap();
        assert_eq!(old_gone, left(Side::To, 0, 1, 1, 0));
        assert_eq!(old_gone.said("C:\\Downloads", "E:\\Music"), "Your downloads are kept in E:\\Music, and no song stays listed as downloaded. The 1 song already moved to E:\\Music stay there and are not deleted, but are no longer listed as downloaded. The 1 song still in C:\\Downloads are left there and not deleted, but are no longer listed as downloaded. Songs no longer listed can be downloaded again.");
        // The old folder gone, every song moved but not the lists: all in the kept folder.
        let songs_moved = give_up(&gone(&[("a.flac", Found::To), ("b.flac", Found::To), ("index-a.json", Found::Neither)], &[Side::From])).unwrap();
        assert_eq!(songs_moved, left(Side::To, 0, 2, 0, 0));
        let said = songs_moved.said("C:\\Downloads", "E:\\Music");
        assert!(said.contains("The 2 songs already moved to E:\\Music stay there") && !said.contains("C:\\Downloads"), "{said}");
        // The old folder gone, the lists moved too: the new folder kept, everything listed.
        let all_moved = give_up(&gone(&[("a.flac", Found::To), ("index-a.json", Found::To)], &[Side::From])).unwrap();
        assert_eq!(all_moved, left(Side::To, 1, 0, 0, 0));
        assert_eq!(all_moved.said("C:\\Downloads", "E:\\Music"), "Your downloads are kept in E:\\Music, and the 1 song there stay listed as downloaded.");
        // Before the first file, the old folder gone: nothing is in the kept folder.
        let unbegun = give_up(&gone(&[("a.flac", Found::Neither), ("index-a.json", Found::Neither)], &[Side::From])).unwrap();
        assert_eq!(unbegun, left(Side::To, 0, 0, 1, 0));
        assert!(unbegun.said("C:\\Downloads", "E:\\Music").contains("The 1 song still in C:\\Downloads are left there"));
        // Both gone: not offered.
        assert_eq!(give_up(&gone(&[("a.flac", Found::Neither), ("index-a.json", Found::Neither)], &[Side::From, Side::To])), None);
        // The list in neither folder, both readable: the new folder kept; the moved song is
        // there unlisted, the other still in the old folder, and one is in neither.
        let no_list = give_up(&gone(&[("a.flac", Found::To), ("b.flac", Found::From), ("c.flac", Found::Neither), ("index-a.json", Found::Neither)], &[])).unwrap();
        assert_eq!(no_list, left(Side::To, 0, 1, 1, 1));
        let said = no_list.said("C:\\Downloads", "E:\\Music");
        assert!(said.contains("The 1 song already moved to E:\\Music stay there") && said.contains("The 1 song still in C:\\Downloads are left there") && said.contains("The 1 song in neither folder"), "{said}");
        // All moved, the setting not saved: the new folder, everything listed.
        let unsaved = look(Setting::From, &[("a.flac", Found::To), ("index-a.json", Found::To)]);
        assert_eq!(give_up(&unsaved), Some(left(Side::To, 1, 0, 0, 0)));
        assert!(give_up_unread(3, "C:\\Downloads").contains("the 3 songs there stay listed"));
    }

    /// Y2: the folder back while the app runs, the confirmation says starting again settles it;
    /// not while one can't be read, nor for a reason that isn't a folder. NOTE-1: a list in
    /// neither folder, both readable, is said as that.
    #[test]
    fn the_folders_back_giving_up_says_a_start_settles_it() {
        let away = Why::Unreachable { folder: "C:\\Downloads".into() };
        let back = look(Setting::From, &[("a.flac", Found::To), ("b.flac", Found::From), ("index-a.json", Found::From)]);
        let said = on_restart(&away, &back, "C:\\Downloads", "E:\\Music").unwrap();
        assert_eq!(said, "Both its folders can be reached again: starting the app again now finishes the move to E:\\Music whole, so giving up isn't needed.");
        let neither = Why::NeitherReachable { from: "C:\\Downloads".into(), to: "E:\\Music".into() };
        assert!(on_restart(&neither, &back, "C:\\Downloads", "E:\\Music").is_some());
        let still = Look { unreadable: vec![Side::To], ..back.clone() };
        assert_eq!(on_restart(&away, &still, "C:\\Downloads", "E:\\Music"), None);
        assert_eq!(on_restart(&Why::Stuck { back: None, count: 1 }, &back, "C:\\Downloads", "E:\\Music"), None);
        let unbegun = look(Setting::From, &[("a.flac", Found::From), ("index-a.json", Found::From)]);
        assert!(on_restart(&away, &unbegun, "C:\\Downloads", "E:\\Music").unwrap().contains("leaves your downloads in C:\\Downloads"));
        // The list in neither, both readable: waits, said as a missing list, not as a folder.
        let lost = look(Setting::From, &[("a.flac", Found::To), ("index-a.json", Found::Neither)]);
        let Decision::Wait(side) = decide(&lost) else { panic!("{:?}", decide(&lost)) };
        let why = Why::waiting(&lost, side, "C:\\Downloads", "E:\\Music");
        assert_eq!(on_restart(&away, &lost, "C:\\Downloads", "E:\\Music"), None);
        let told = Standing::Unsettled { chosen: "E:\\Music".into(), why }.told().unwrap();
        assert!(told.contains("its list of your downloads is in neither C:\\Downloads nor E:\\Music") && !told.contains("can't be reached"), "{told}");
    }

    /// X4, X5: a record that can't be read holds as an unreachable folder does, said once;
    /// Storage never says a bare "Nothing downloaded" while a move is unfinished.
    #[test]
    fn an_unread_record_holds_and_storage_says_the_move_is_unfinished() {
        let unread = Standing::Unsettled { chosen: String::new(), why: Why::RecordUnread };
        assert!(!unread.may_write_list());
        for asked in [Asked::Download, Asked::Removal, Asked::Keep, Asked::Move] {
            assert!(unread.refuses(asked).unwrap().contains("can't be read"), "{asked:?}");
        }
        assert!(unread.told().unwrap().contains("can't be read"));
        let wait = Standing::Unsettled { chosen: "E:\\Music".into(), why: Why::Unreachable { folder: "E:\\Music".into() } };
        let line = wait.storage("").unwrap();
        assert!(line.starts_with("None shown while the move to E:\\Music is unfinished") && !line.contains("Nothing downloaded"), "{line}");
        assert!(wait.storage("9 songs, 30 MB").unwrap().starts_with("9 songs, 30 MB while"));
        assert_eq!(Standing::Settled.storage("9 songs, 30 MB"), None);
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
        // Each fits a toast's three lines with folders of a usual length, and names the way out.
        let said = stuck.refuses(Asked::Download).unwrap();
        assert!(said.len() < 200 && said.contains("given up under Settings, Storage"), "{said}");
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
            files: vec![Moving { name: "a.flac".into(), length: 3 }],
        };
        let text = serde_json::to_string(&record).unwrap();
        assert_eq!(serde_json::from_str::<Record>(&text).unwrap(), record);
    }
}
