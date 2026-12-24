//! The fresh start of 1.x. What a 0.x server made is refused with its own words and is left
//! byte for byte as it was, wherever it turns up; and a form after 100 is come to by the same
//! machinery as ever: a copy first, then every step or none.

use super::*;
use rusqlite::Connection;

const FROM: u64 = T0 + 5 * MINUTE;

const DEPLOYED_SQL: &str = include_str!("../fixtures/form-4-714c8cc.sql");
const DEPLOYED_APART: &[u8] = include_bytes!("../fixtures/form-4-714c8cc.apart.txt");

fn form_four(root: &Root) -> Ids {
    let path = data::place(&root.data());
    let db = Connection::open(path).unwrap();
    db.execute_batch(DEPLOYED_SQL).unwrap();
    let backend: String = db.query_row("SELECT lower(hex(backend)) FROM meta", [], |row| row.get(0)).unwrap();
    db.close().unwrap();
    fs::write(root.state().join("id"), backend).unwrap();
    fs::write(apart::place(&root.state()), DEPLOYED_APART).unwrap();
    fs::write(root.path.join("ids"), "1 2 3 4").unwrap();
    Ids::of(root)
}

/// Everything under `path`, and the folder itself: by its name there, when it was last written
/// (a file made and taken away again shows in its folder's time), and a file's bytes.
fn everything(path: &std::path::Path) -> Vec<(PathBuf, std::time::SystemTime, Option<Vec<u8>>)> {
    let written = |place: &std::path::Path| fs::metadata(place).unwrap().modified().unwrap();
    let mut found = vec![(PathBuf::new(), written(path), None)];
    let mut folders = vec![path.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let place = entry.unwrap().path();
            let bytes = if place.is_dir() { None } else { Some(fs::read(&place).unwrap()) };
            found.push((place.strip_prefix(path).unwrap().to_path_buf(), written(&place), bytes));
            if place.is_dir() { folders.push(place); }
        }
    }
    found.sort();
    found
}

/// The deployed world of form 4, or said to be `form` with the store's head of its time: what a
/// refusal may read is the same for each. With `ahead`, some of it is still in the file SQLite
/// writes ahead in, as a server that was killed leaves it.
fn older(root: &Root, form: i64, store: u32, ahead: bool) {
    form_four(root);
    let text = String::from_utf8(DEPLOYED_APART.to_vec()).unwrap();
    let (head, rest) = text.split_once('\n').unwrap();
    assert!(head.starts_with("nexus-music-server store kept apart "), "{head}");
    fs::write(apart::place(&root.state()), format!("nexus-music-server store kept apart {store}\n{rest}")).unwrap();
    let place = data::place(&root.data());
    let db = Connection::open(&place).unwrap();
    db.pragma_update(None, "user_version", form).unwrap();
    if ahead {
        let mode: String = db.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0)).unwrap();
        assert_eq!(mode, "wal");
        db.execute("UPDATE meta SET changes = changes + 1", []).unwrap();
        let wal = root.data().join("nexus.db-wal");
        let (file, written) = (fs::read(&place).unwrap(), fs::read(&wal).unwrap());
        assert!(!written.is_empty());
        drop(db);
        fs::write(&place, file).unwrap();
        fs::write(&wal, written).unwrap();
    }
}

/// Every way in there is, each refused with the words for it and nothing in either folder
/// changed, added or taken away.
fn refused_and_untouched(root: &Root, what: &str) {
    let before = (everything(&root.data()), everything(&root.state()));
    let copy = root.path.join("a-1.x-copy.db");
    let ways: [(&str, Result<(), String>); 3] = [
        ("a start", unlocked(|| Keeper::open(&root.state(), &root.data(), FROM)).map(|_| ()).map_err(|why| why.0)),
        ("a put-back", unlocked(|| keeper::put_back(&root.state(), &root.data(), &copy, FROM)).map(|_| ()).map_err(|why| why.0)),
        ("take-as-is", unlocked(|| keeper::take_as_is(&root.state(), &root.data(), FROM)).map(|_| ()).map_err(|why| why.0)),
    ];
    for (way, done) in ways {
        let why = done.err().unwrap_or_else(|| panic!("{what}, {way}: served"));
        assert!(why.contains("older than 1.0") && why.contains("starts afresh") && why.contains("two new, empty folders"), "{what}, {way}: {why}");
    }
    assert!((everything(&root.data()), everything(&root.state())) == before, "{what}: a folder was changed");
}

#[test]
fn an_older_servers_folders_are_refused_and_left_byte_for_byte() {
    // A copy of a 1.x server's, so that the put-back's refusal is of the folders.
    let ours = Root::new("fresh-ours");
    world(&ours);
    for (form, store, ahead) in [(4, 4, false), (11, 6, false), (11, 6, true), (1, 1, true)] {
        let what = format!("form {form}, store {store}, ahead {ahead}");
        let both = Root::new(&format!("fresh-both-{form}-{ahead}"));
        older(&both, form, store, ahead);
        fs::copy(data::place(&ours.data()), both.path.join("a-1.x-copy.db")).unwrap();
        refused_and_untouched(&both, &what);

        // One old folder and one new: the old one alone is enough.
        let data_only = both.copied(&format!("fresh-data-{form}-{ahead}"));
        fs::remove_file(apart::place(&data_only.state())).unwrap();
        fs::remove_file(data_only.state().join("id")).unwrap();
        refused_and_untouched(&data_only, &format!("{what}, its data alone"));
        let store_only = both.copied(&format!("fresh-store-{form}-{ahead}"));
        for file in ["nexus.db", "nexus.db-wal", "nexus.db-shm"] {
            let _ = fs::remove_file(store_only.data().join(file));
        }
        refused_and_untouched(&store_only, &format!("{what}, its store alone"));

        // Its nightly copies alone: a new server would thin them out as its own.
        let copies_only = Root::new(&format!("fresh-copies-{form}-{ahead}"));
        fs::create_dir_all(copies::folder(&copies_only.data())).unwrap();
        fs::copy(data::place(&both.data()), copies::folder(&copies_only.data()).join(format!("nightly-000007-{T0}.db"))).unwrap();
        fs::copy(data::place(&ours.data()), copies_only.path.join("a-1.x-copy.db")).unwrap();
        refused_and_untouched(&copies_only, &format!("{what}, its copies alone"));
    }
    // What is left of one once its data and its store were moved out: any one file is enough.
    let whole = Root::new("fresh-parts");
    older(&whole, 11, 6, false);
    for (name, state) in [("id", true), ("lyrics-index.db", false), ("nexus.db.incoming", false)] {
        let part = Root::new(&format!("fresh-part-{name}"));
        let from = if state { whole.state().join("id") } else { data::place(&whole.data()) };
        fs::copy(from, if state { part.state() } else { part.data() }.join(name)).unwrap();
        fs::copy(data::place(&ours.data()), part.path.join("a-1.x-copy.db")).unwrap();
        refused_and_untouched(&part, &format!("{name} alone"));
    }
    // And beside a 1.x server's own store or data, where one folder of two is the old one.
    let mixed = Root::new("fresh-mixed");
    world(&mixed);
    fs::copy(data::place(&ours.data()), mixed.path.join("a-1.x-copy.db")).unwrap();
    fs::write(mixed.data().join("lyrics-index.db"), b"made up").unwrap();
    refused_and_untouched(&mixed, "an old index beside a new server's data");
    // Anything else there is somebody's: no new server is made around it.
    for state in [false, true] {
        let used = Root::new(&format!("fresh-used-{state}"));
        fs::create_dir(if state { used.state() } else { used.data() }.join("somebody's")).unwrap();
        let before = (everything(&used.data()), everything(&used.state()));
        let why = unlocked(|| Keeper::open(&used.state(), &used.data(), FROM)).err().unwrap().0;
        assert!(why.contains("somebody's is there already") && why.contains("two new, empty folders"), "{why}");
        assert!((everything(&used.data()), everything(&used.state())) == before);
    }
    // A 1.x server's copies with nothing else: no new server is made among them either.
    let left = Root::new("fresh-copies-ours");
    fs::create_dir_all(copies::folder(&left.data())).unwrap();
    fs::copy(data::place(&ours.data()), copies::folder(&left.data()).join(format!("nightly-000007-{T0}.db"))).unwrap();
    let before = (everything(&left.data()), everything(&left.state()));
    let why = unlocked(|| Keeper::open(&left.state(), &left.data(), FROM)).err().unwrap().0;
    assert!(why.contains("holds copies") && why.contains("two new, empty folders"), "{why}");
    assert!((everything(&left.data()), everything(&left.state())) == before);
}

/// An old copy given to a 1.x server: refused, the copy and the server's own data as they were.
#[test]
fn an_older_servers_copy_is_not_put_back() {
    let root = Root::new("fresh-put-back");
    world(&root);
    let old = Root::new("fresh-put-back-old");
    older(&old, 11, 6, false);
    let copy = root.path.join("old-copy.db");
    fs::copy(data::place(&old.data()), &copy).unwrap();
    let before = (everything(&root.data()), everything(&root.state()), fs::read(&copy).unwrap());
    let why = unlocked(|| keeper::put_back(&root.state(), &root.data(), &copy, FROM)).err().unwrap().0;
    assert!(why.contains("The copy") && why.contains("older than 1.0"), "{why}");
    assert!((everything(&root.data()), everything(&root.state()), fs::read(&copy).unwrap()) == before, "something was changed");
    // And a copy of a form this program does not know yet, as before.
    let newer = root.path.join("newer-copy.db");
    fs::copy(data::place(&root.data()), &newer).unwrap();
    Connection::open(&newer).unwrap().pragma_update(None, "user_version", data::FORM + 1).unwrap();
    // (Its own folders are this server's, so it may make the places it keeps copies in.)
    let kept = || (fs::read(data::place(&root.data())).unwrap(), fs::read(apart::place(&root.state())).unwrap());
    let before = kept();
    let why = unlocked(|| keeper::put_back(&root.state(), &root.data(), &newer, FROM)).err().unwrap().0;
    assert!(why.contains("newer Nexus server") && why.contains("Nothing was changed"), "{why}");
    assert!(kept() == before, "something was changed");
}

/// The step after 100, of more than one statement: cut after each it changes nothing; a full
/// disk is said with the room it needs; whole, it leaves one copy of before, and the program of
/// before refuses the file and touches nothing.
#[test]
fn a_step_after_100_is_whole_or_nothing_and_the_program_before_it_refuses_the_file() {
    const STEP: &str = "CREATE TABLE a_test_list (n INTEGER PRIMARY KEY, words TEXT NOT NULL) STRICT;\nCREATE INDEX a_test_index ON a_test_list (words);\nALTER TABLE devices ADD COLUMN a_test_note TEXT;\n";
    let root = Root::new("fresh-step");
    world(&root);
    let mut keeper = opened(&root, T0 + 4 * MINUTE);
    an_event(&mut keeper, ALICE, Ids::of(&root).a1, 1, T0 + 4 * MINUTE).unwrap();
    keeper.close();
    let (dir, path) = (root.data(), data::place(&root.data()));
    let was = shape(&Connection::open(&path).unwrap());
    let next = data::FORM + 1;
    let known = |sql: String| data::MIGRATIONS.iter().copied().chain([Migration { form: next, sql: sql.leak() }]).collect::<Vec<_>>();
    let unchanged = || {
        assert_eq!((form_of(&root), shape(&Connection::open(&path).unwrap())), (data::FORM, was.clone()));
        fs::remove_dir_all(copies::folder(&dir)).unwrap();
    };

    for (n, (at, _)) in STEP.match_indices(";\n").enumerate() {
        let cut = known(format!("{}\nINSERT INTO missing_table VALUES (1);", &STEP[..at + 1]));
        let why = Data::open_with(&dir, FROM + n as u64, &cut).err().unwrap();
        assert!(why.contains(&format!("from form {} to form {next}", data::FORM)) && why.contains("a copy made before is") && !why.contains("MB free"), "{why}");
        unchanged();
    }
    // With room for the copy and none for the change, it is said how much there must be: the
    // next start makes another copy first.
    let why = Data::open_with(&dir, FROM, &known(format!("PRAGMA max_page_count = 1;\n{STEP}"))).err().unwrap();
    let most = fs::metadata(&path).unwrap().len() as i64 * 2 / 1_000_000 + 1;
    assert!(why.contains("the disk is full. That step changed nothing") && why.contains(&format!("It needs {most} MB free at {}: the next start makes another copy", dir.display())), "{why}");
    unchanged();

    // (What a start cut in its copy left goes before this one's is made: it is room that it needs.)
    let left = ["", "-journal"].map(|end| copies::folder(&dir).join(format!(".making-7-before-form-{next}-{}-1.db{end}", data::FORM)));
    fs::create_dir_all(copies::folder(&dir)).unwrap();
    left.iter().for_each(|left| fs::write(left, [0; 4096]).unwrap());
    let data::Opened::Open(new) = Data::open_with(&dir, FROM, &known(STEP.into())).unwrap() else { panic!("no data") };
    assert!(left.iter().all(|left| !left.exists()));
    assert_eq!(new.form().unwrap(), next);
    new.close();
    assert_eq!(before_form_copies(&root), 1);
    let copy = Connection::open(copies::folder(&dir).join(format!("before-form-{next}-{}-{FROM}.db", data::FORM))).unwrap();
    assert_eq!(copy.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), data::FORM);
    assert_eq!(copy.query_row("SELECT count(*) FROM listening_events", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    drop(copy);
    // The program of before says it is newer, and touches nothing.
    let bytes = fs::read(&path).unwrap();
    let why = Data::open_with(&dir, FROM + MINUTE, data::MIGRATIONS).err().unwrap();
    assert!(why.contains(&format!("in form {next}")) && why.contains(&format!("knows form {}", data::FORM)), "{why}");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(before_form_copies(&root), 1);
}

/// The copy that is made first can't be written: the form is not changed. This is no full disk
/// (the program may write no more to one file), so no room is asked for. Then it goes on,
/// whatever a start cut in its copy left behind.
#[test]
fn a_change_of_form_whose_copy_fails_changes_nothing() {
    let root = Root::new("fresh-no-room");
    world(&root);
    let size = fs::metadata(data::place(&root.data())).unwrap().len();
    assert!(size > 64 * 512, "{size}");
    let before = fs::read(data::place(&root.data())).unwrap();
    child("a change of form", &root, 0, 0, Some(64));
    let outcome = fs::read_to_string(root.path.join("outcome")).unwrap();
    assert!(outcome.contains("form was not changed") && outcome.contains("the disk failed to read or write") && !outcome.contains("MB free"), "{outcome}");
    assert_eq!((form_of(&root), before_form_copies(&root)), (data::FORM, 0));
    // All but the file's own first 100 bytes, which say how it is written to (its journal).
    assert!(fs::read(data::place(&root.data())).unwrap()[100..] == before[100..], "the file was changed");

    let folder = copies::folder(&root.data());
    let there: Vec<_> = fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert!(there.is_empty(), "left on a disk that is full: {there:?}");
    let left = folder.join(".making-cut-1.db");
    fs::write(&left, [0; 4096]).unwrap();
    child("a change of form", &root, 0, 0, None);
    assert_eq!((form_of(&root), before_form_copies(&root), left.exists()), (data::FORM + 1, 1, false));
}

#[test]
fn the_nightly_job_expires_the_copies_of_a_change_of_form_at_seven_nights_on_the_test_clock() {
    let root = Root::new("fresh-copy-age");
    let data_dir = root.data();
    Data::create_with(&data_dir, &BackendId::from_bytes([12; 16]), T0, data::MIGRATIONS).unwrap().close();
    let changed_at = T0 + MINUTE;
    let known: Vec<Migration> = data::MIGRATIONS.iter().copied().chain([NEXT_FORM]).collect();
    let data::Opened::Open(changed) = Data::open_with(&data_dir, changed_at, &known).unwrap() else { panic!("missing store") };
    changed.close();
    // The night's own copy is made by this program, which does not know the made-up form.
    Connection::open(data::place(&data_dir)).unwrap().pragma_update(None, "user_version", data::FORM).unwrap();

    let copy_dir = copies::folder(&data_dir);
    let (old, new) = (data::FORM, data::FORM + 1);
    let rollback = copy_dir.join(format!("before-form-{new}-{old}-{changed_at}.db"));
    let former = copy_dir.join(format!("before-form-{old}-{}-{T0}.db", old - 1));
    let other = copy_dir.join(format!("replaced-1-{T0}.db"));
    let unknown = copy_dir.join(format!("before-form-{new}-{}-{T0}.db", old - 1));
    for path in [&former, &other, &unknown] {
        fs::copy(&rollback, path).unwrap();
    }

    let expires = changed_at + 7 * copies::EVERY_MS;
    copies::nightly(&data_dir, T0).unwrap();
    assert!(rollback.exists(), "a clock moving backwards must keep the rollback copy");
    copies::nightly(&data_dir, expires - 1).unwrap();
    assert!(rollback.exists(), "the only rollback copy remains until seven full nights");
    assert!(!former.exists(), "older copies are retired too");
    copies::nightly(&data_dir, expires).unwrap();
    assert!(!rollback.exists(), "exactly seven nights is enough to retire the copy");
    assert!(other.exists() && unknown.exists());
}

/// Room in the file for the largest record edit and saved queue the shared library sends
/// (IDs are up to 1,024 bytes): a limit of its own that is less would refuse them late.
#[test]
fn the_tables_hold_the_largest_the_shared_library_sends() {
    use nexus_core::nexus::{queue::SAVE_BYTES, record::MAX_ITEM_BYTES};
    let most = |column: &str| -> usize {
        let line = data::MIGRATIONS[0].sql.lines().find(|line| line.trim_start().starts_with(&format!("{column} BLOB"))).unwrap();
        line.split("BETWEEN 1 AND ").nth(1).unwrap().trim_end_matches([')', ',']).parse().unwrap()
    };
    assert!(MAX_ITEM_BYTES <= most("key"));
    assert!(MAX_ITEM_BYTES + 128 <= most("version"));
    assert!(SAVE_BYTES <= most("saved") && SAVE_BYTES <= most("outcome"));
}
