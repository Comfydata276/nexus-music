use std::path::PathBuf;

use super::*;
use crate::quality::facts::quality;

pub(in crate::quality) struct Rig(pub PathBuf);

impl Rig {
    pub(in crate::quality) fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("quality-{:x}", u128::from_ne_bytes(*random().unwrap())));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    pub(in crate::quality) fn table(&self) -> Table { Table::open(&self.0, "fixture").unwrap() }

    pub(in crate::quality) fn all(&self) -> Answer { after(&self.0, "fixture", None, 0).unwrap() }

    /// As an app has it that took every answer in.
    pub(in crate::quality) fn known(&self) -> Vec<(String, u64, Quality)> {
        let all = self.all();
        all.songs.into_iter().map(|Song(id, size, kind)| (id, size, all.kinds[kind as usize].clone())).collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
}

fn flac(hz: u32) -> Quality { quality("FLAC", Some(hz), Some(16), Some(true)) }

fn file(name: &str, size: u64, mark: &str, fact: Fact) -> File {
    File { recording: format!("song:recording:{name}"), size, album: 4, mark: mark.into(), fact }
}

fn stamp(count: u64) -> Stamp { Stamp { count, changed_ms: 5 } }

#[test]
fn an_app_asks_only_for_what_is_new_to_it() {
    let rig = Rig::new();
    let mut table = rig.table();
    let page = [file("a", 10, "1", Fact::Known(flac(44_100))), file("b", 20, "1", Fact::Known(flac(44_100))), file("c", 30, "1", Fact::Nothing)];
    assert_eq!(table.take(&page).unwrap(), 3);
    assert_eq!(table.take(&page).unwrap(), 0, "nothing new");
    let first = rig.all();
    assert_eq!((first.songs.len(), first.kinds.len(), first.more), (2, 1, false), "nothing is said of what isn't known");
    let next = |list: &str, upto| after(&rig.0, "fixture", Some(list), upto).unwrap();
    assert!(next(&first.list, first.upto).songs.is_empty());
    assert_eq!(next(&first.list, first.upto).upto, first.upto);
    // Another file in the place of one, and a new one.
    table.take(&[file("d", 40, "1", Fact::Known(flac(96_000))), file("b", 20, "2", Fact::Known(flac(48_000))), file("a", 10, "2", Fact::Known(flac(44_100)))]).unwrap();
    let news = next(&first.list, first.upto);
    assert_eq!(news.songs.iter().map(|song| (song.0.as_str(), news.kinds[song.2 as usize].hz)).collect::<Vec<_>>(),
        [("song:recording:d", Some(96_000)), ("song:recording:b", Some(48_000))], "a only got another mark");
    // The name of a list that is not this one: all of it.
    assert_eq!(next("0123456789abcdef", first.upto).songs.len(), 3);
    drop(table);
    assert_eq!(rig.table().take(&page[..1]).unwrap(), 1);
    assert_eq!(next(&first.list, news.upto).songs.len(), 0, "it is as it was, and the numbers go on after a restart");
}

#[test]
fn what_is_no_longer_true_is_taken_back() {
    let rig = Rig::new();
    let mut table = rig.table();
    table.take(&[file("a", 10, "1", Fact::Known(flac(44_100)))]).unwrap();
    let before = rig.all();
    table.take(&[file("a", 10, "2", Fact::Nothing)]).unwrap();
    let news = after(&rig.0, "fixture", Some(&before.list), before.upto).unwrap();
    assert_eq!((news.songs.len(), &news.kinds[0]), (1, &Quality::default()));
}

#[test]
fn a_header_is_read_once_and_again_only_when_the_file_has_changed() {
    let rig = Rig::new();
    let mut table = rig.table();
    let known = quality("ALAC", Some(96_000), Some(24), Some(true));
    table.take(&[file("a", 10, "1", Fact::Header), file("b", 20, "1", Fact::Header)]).unwrap();
    assert!(rig.known().is_empty());
    let due = table.next(100).unwrap().unwrap();
    assert_eq!(due, Due { recording: "song:recording:a".into(), size: 10, album: 4, tries: 0 });
    // It can't be had now: the other first.
    table.later(&due, 500).unwrap();
    let other = table.next(100).unwrap().unwrap();
    assert_eq!(other.recording, "song:recording:b");
    table.read(&other, None).unwrap();
    assert_eq!((table.next(499).unwrap(), table.next_due().unwrap()), (None, Some(500)));
    let due = table.next(500).unwrap().unwrap();
    assert_eq!(due.tries, 1);
    table.read(&due, Some(&known)).unwrap();
    assert_eq!((table.next(u64::MAX / 4).unwrap(), table.next_due().unwrap()), (None, None), "one that says nothing isn't asked again either");
    assert_eq!(rig.known(), [("song:recording:a".to_string(), 10, known.clone())]);
    assert_eq!(table.counts().unwrap(), Counts { files: 2, known: 1, waiting: 0 });
    // The same list again changes nothing. A changed file keeps its facts until it was read.
    table.take(&[file("a", 10, "1", Fact::Header)]).unwrap();
    assert_eq!(table.next(600).unwrap(), None);
    table.take(&[file("a", 10, "2", Fact::Header)]).unwrap();
    assert_eq!(rig.known().len(), 1);
    let told = rig.all().upto;
    table.read(&table.next(600).unwrap().unwrap(), Some(&known)).unwrap();
    assert_eq!(rig.all().upto, told, "nothing new to say");
}

#[test]
fn what_the_whole_list_has_not_twice_running_is_gone() {
    let rig = Rig::new();
    let mut table = rig.table();
    let (a, b) = (file("a", 10, "1", Fact::Known(flac(44_100))), file("b", 20, "1", Fact::Known(flac(44_100))));
    let mut whole = |files: &[File]| {
        table.begin_whole().unwrap();
        table.take(files).unwrap();
        table.done(stamp(2), 1000, true).unwrap();
        rig.known().len()
    };
    assert_eq!(whole(&[a.clone(), b.clone()]), 2);
    assert_eq!(whole(std::slice::from_ref(&a)), 2, "it may have moved from page to page");
    assert_eq!(whole(&[a.clone(), b.clone()]), 2);
    assert_eq!(whole(std::slice::from_ref(&a)), 2);
    assert_eq!(whole(std::slice::from_ref(&a)), 1);
    // A part of the list says nothing of the rest.
    for _ in 0..3 {
        table.take(std::slice::from_ref(&b)).unwrap();
        table.done(stamp(3), 2000, false).unwrap();
    }
    assert_eq!(rig.known().len(), 2);
    assert_eq!(table.listed().unwrap(), Listed { stamp: stamp(3), at: 2000, whole_at: 1000 });
}

#[test]
fn a_large_library_comes_in_answers_of_a_size_that_can_be_sent() {
    let rig = Rig::new();
    let mut table = rig.table();
    // Long names, and more different qualities than one answer holds.
    let files: Vec<File> = (0..5_000u32).map(|at| {
        let name = if at < 300 { format!("{at}-{}", "%E3%81%82".repeat(110)) } else { at.to_string() };
        file(&name, 10, "1", Fact::Known(flac(if at >= 4_000 { 8_000 + at } else { 44_100 })))
    }).collect();
    table.take(&files).unwrap();
    let (mut list, mut upto, mut met, mut answers) = (None, 0, std::collections::BTreeSet::new(), 0);
    loop {
        let answer = after(&rig.0, "fixture", list.as_deref(), upto).unwrap();
        assert!(nexus_core::nexus::wire::encode(&answer).is_ok(), "it keeps to the form and to its size");
        met.extend(answer.songs.iter().map(|song| song.0.clone()));
        answers += 1;
        (list, upto) = (Some(answer.list), answer.upto);
        if !answer.more { break; }
    }
    assert_eq!(met.len(), 5_000);
    assert!((4..12).contains(&answers), "{answers}");
}

#[test]
fn another_library_or_another_version_starts_a_new_list() {
    let rig = Rig::new();
    let mut table = rig.table();
    table.take(&[file("a", 10, "1", Fact::Known(flac(44_100)))]).unwrap();
    let first = rig.all();
    drop(table);
    assert_eq!(rig.table().listed().unwrap(), Listed::default());
    assert_eq!(rig.all(), first, "opened again it is the same");
    drop(Table::open(&rig.0, "another").unwrap());
    assert!(after(&rig.0, "fixture", None, 0).is_err());
    let other = after(&rig.0, "another", Some(&first.list), first.upto).unwrap();
    assert!(other.list != first.list && other.songs.is_empty() && other.upto == 0);
    let db = Connection::open(rig.0.join(FILE)).unwrap();
    db.pragma_update(None, "user_version", VERSION + 1).unwrap();
    drop(db);
    assert!(after(&rig.0, "another", None, 0).is_err());
    drop(Table::open(&rig.0, "another").unwrap());
    assert_ne!(after(&rig.0, "another", None, 0).unwrap().list, other.list);
}

#[test]
fn a_file_that_is_something_else_is_not_touched_and_a_damaged_one_goes_out_of_the_way() {
    let rig = Rig::new();
    std::fs::write(rig.0.join(FILE), b"something else").unwrap();
    assert!(Table::open(&rig.0, "fixture").is_err());
    assert_eq!(std::fs::read(rig.0.join(FILE)).unwrap(), b"something else");
    cache::set_aside(&rig.0, FILE).unwrap();
    drop(rig.table());
    assert_eq!(std::fs::read(rig.0.join("song-quality.db.damaged")).unwrap(), b"something else");
}
