//! Form 10, the histories of Jams: how the file comes to it, what goes with what, and what
//! comes back with a copy.

use super::*;
use rusqlite::{Connection, params};

const FROM: u64 = T0 + 5 * MINUTE;

/// One Jam of this account, with two people and three things done.
fn a_jam(keeper: &mut Keeper, account: u64, jam: u8) {
    let life = state(keeper, account).unwrap().life as i64;
    let (account, jam) = (account as i64, [jam; 16]);
    keeper.write_data(FROM, |tx| {
        tx.execute("INSERT INTO jams (account, jam, life, notice, started_ms, ended_ms, ended, complete) VALUES (?1, ?2, ?3, 1, 1, 9, 'ended', 1)", params![account, jam.as_slice(), life])?;
        for who in 1..=2 {
            tx.execute("INSERT INTO jam_people (account, jam, participant, name, joined_ms) VALUES (?1, ?2, ?3, 'Sam', 2)", params![account, jam.as_slice(), who])?;
        }
        for n in 1..=3 {
            tx.execute("INSERT INTO jam_events (account, jam, n, at_ms, what) VALUES (?1, ?2, ?3, 3, 'played')", params![account, jam.as_slice(), n])?;
        }
        Ok(((), true))
    }).unwrap();
}

/// Rows of this account's in each of the three.
fn kept(keeper: &Keeper, account: u64) -> [i64; 3] {
    ["jams", "jam_people", "jam_events"].map(|table| count(keeper, &format!("SELECT count(*) FROM {table} WHERE account = ?1"), account))
}

#[test]
fn form_10_is_atomic_at_each_step_and_refused_by_the_form_9_opener() {
    let root = Root::new("jams-form");
    world(&root);
    // Back to a file as form 9 left it, with listening in it.
    let mut keeper = opened(&root, T0 + 4 * MINUTE);
    an_event(&mut keeper, ALICE, Ids::of(&root).a1, 1, T0 + 4 * MINUTE).unwrap();
    keeper.close();
    let (dir, path) = (root.data(), data::place(&root.data()));
    let db = Connection::open(&path).unwrap();
    db.execute_batch(include_str!("../fixtures/remove-form-11-test-schema.sql")).unwrap();
    db.execute_batch(include_str!("../fixtures/remove-form-10-test-schema.sql")).unwrap();
    db.execute_batch("PRAGMA user_version = 9; PRAGMA journal_mode = DELETE; VACUUM;").unwrap();
    let nine = shape(&db);
    drop(db);
    let (old, step) = (&data::MIGRATIONS[..9], data::MIGRATIONS[9]);
    assert_eq!(step.form, 10);
    let fresh = Root::new("jams-form-fresh");
    Data::create_with(&fresh.data(), &BackendId::from_bytes([1; 16]), T0, old).unwrap().close();
    assert_eq!(nine, shape(&Connection::open(data::place(&fresh.data())).unwrap()), "the fixture does not give form 9");

    let ends: Vec<_> = step.sql.match_indices(";\n").map(|(at, _)| at + 1)
        .filter(|&end| !step.sql[..end].contains("BEGIN") || step.sql[..end].contains("END;")).collect();
    assert!(ends.len() >= 5, "{ends:?}");
    for (n, end) in ends.into_iter().enumerate() {
        let cut = format!("{}\nINSERT INTO missing_table VALUES (1);", &step.sql[..end]);
        let mut known = old.to_vec();
        known.push(Migration { form: 10, sql: cut.leak() });
        let why = Data::open_with(&dir, FROM + n as u64, &known).err().unwrap();
        assert!(why.contains("from form 9 to form 10") && why.contains("a copy made before is") && !why.contains("MB free"), "{why}");
        let db = Connection::open(&path).unwrap();
        assert_eq!((db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), shape(&db)), (9, nine.clone()));
        drop(db);
        fs::remove_dir_all(copies::folder(&dir)).unwrap();
    }

    // With room for the copy and none for the change, it is said how much there must be: the next
    // start makes another copy first.
    let mut known = old.to_vec();
    known.push(Migration { form: 10, sql: format!("PRAGMA max_page_count = 1;\n{}", step.sql).leak() });
    let why = Data::open_with(&dir, FROM, &known).err().unwrap();
    let most = fs::metadata(&path).unwrap().len() as i64 * 2 / 1_000_000 + 1;
    assert!(why.contains("the disk is full. That step changed nothing") && why.contains(&format!("It needs {most} MB free at {}: the next start makes another copy", dir.display())), "{why}");
    let db = Connection::open(&path).unwrap();
    assert_eq!((form_of(&root), shape(&db)), (9, nine.clone()));
    drop(db);
    fs::remove_dir_all(copies::folder(&dir)).unwrap();

    // (What a start cut in its copy left goes before this one's is made: it is room that it needs.)
    let left = [".making-7-before-form-10-9-1.db", ".making-7-before-form-10-9-1.db-journal"].map(|name| copies::folder(&dir).join(name));
    fs::create_dir_all(copies::folder(&dir)).unwrap();
    left.iter().for_each(|left| fs::write(left, [0; 4096]).unwrap());
    let data::Opened::Open(new) = Data::open_with(&dir, FROM, &data::MIGRATIONS[..10]).unwrap() else { panic!("no data") };
    assert!(left.iter().all(|left| !left.exists()));
    assert_eq!(new.form().unwrap(), 10);
    new.close();
    assert_eq!(before_form_copies(&root), 1);
    let copy = Connection::open(copies::folder(&dir).join(format!("before-form-10-9-{FROM}.db"))).unwrap();
    assert_eq!(copy.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), 9);
    assert_eq!(copy.query_row("SELECT count(*) FROM listening_events", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    drop(copy);
    // The program of before says it is newer, and touches nothing.
    let bytes = fs::read(&path).unwrap();
    let why = Data::open_with(&dir, FROM + MINUTE, old).err().unwrap();
    assert!(why.contains("in form 10") && why.contains("knows form 9"), "{why}");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(before_form_copies(&root), 1);
}

/// The copy that is made first can't be written: the form is not changed. This is no full disk
/// (the program may write no more to one file), so no room is asked for; what is said of a full
/// one is `copies`' own test and `walks/jam/form.py`'s. Then it goes on, whatever a start cut in
/// its copy left behind.
#[test]
fn a_change_of_form_whose_copy_fails_changes_nothing() {
    let root = Root::new("jams-no-room");
    a_deployed_world(&root);
    let size = fs::metadata(data::place(&root.data())).unwrap().len();
    assert!(size > 64 * 512, "{size}");
    let before = fs::read(data::place(&root.data())).unwrap();
    child("the form brought forward", &root, 0, 0, Some(64));
    let outcome = fs::read_to_string(root.path.join("outcome")).unwrap();
    assert!(outcome.contains("form was not changed") && outcome.contains("the disk failed to read or write") && !outcome.contains("MB free"), "{outcome}");
    assert_eq!((form_of(&root), before_form_copies(&root)), (1, 0));
    // All but the file's own first 100 bytes, which say how it is written to (its journal).
    assert!(fs::read(data::place(&root.data())).unwrap()[100..] == before[100..], "the file was changed");

    let folder = copies::folder(&root.data());
    let there: Vec<_> = fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert!(there.is_empty(), "left on a disk that is full: {there:?}");
    let left = folder.join(".making-cut-1.db");
    fs::write(&left, [0; 4096]).unwrap();
    settled(&root, T0 + 20 * MINUTE).0.close();
    assert_eq!((form_of(&root), before_form_copies(&root), left.exists()), (data::FORM, 1, false));
}

#[test]
fn a_jam_goes_with_the_listening_data_and_no_put_back_returns_it() {
    let root = Root::new("jams-life");
    let ids = world(&root);
    let mut keeper = opened(&root, FROM);
    for (account, jam) in [(BOB, 1), (BOB, 2), (ALICE, 1)] {
        a_jam(&mut keeper, account, jam);
    }
    let copy = copies::nightly(&root.data(), FROM).unwrap();
    let later = FROM + MINUTE;
    leave(&mut keeper, BOB, ids.b1, 5, 22, LeaveFor::DeleteHistory, later).unwrap();
    let held = fp(5);
    decide(&mut keeper, BOB, later, &[], |turn| turn.delete_history(bearer(ids.b1, &held))).unwrap().unwrap();
    assert_eq!((kept(&keeper, BOB), kept(&keeper, ALICE)), ([0, 0, 0], [1, 2, 3]));
    keeper.close();
    // The copy has them; each has the life it was started in, and that one is over.
    unlocked(|| keeper::put_back(&root.state(), &root.data(), &copy.path, later + MINUTE)).unwrap();
    let mut keeper = opened(&root, later + 2 * MINUTE);
    assert!(state(&mut keeper, BOB).unwrap().history_held, "what was listened to is held");
    assert_eq!((kept(&keeper, BOB), kept(&keeper, ALICE)), ([0, 0, 0], [1, 2, 3]));
    keeper.close();
}

/// The trigger alone does it too, in the words of form 3's and form 9's.
#[test]
fn a_life_that_moves_on_takes_its_jams_unless_they_are_held() {
    let root = Root::new("jams-trigger");
    world(&root);
    let mut keeper = opened(&root, FROM);
    for account in [ALICE, BOB] {
        a_jam(&mut keeper, account, 1);
    }
    let moved = |keeper: &mut Keeper, set: &'static str| {
        keeper.write_data(FROM, |tx| tx.execute(&format!("UPDATE accounts SET {set} WHERE number = ?1"), [ALICE as i64]).map(|_| ((), true))).unwrap();
        kept(keeper, ALICE)
    };
    assert_eq!(moved(&mut keeper, "life = life, revision = revision + 1"), [1, 2, 3]);
    assert_eq!(moved(&mut keeper, "life = life + 1, history_held = 1"), [1, 2, 3]);
    assert_eq!(moved(&mut keeper, "life = life + 1, history_held = 0"), [0, 0, 0]);
    assert_eq!(kept(&keeper, BOB), [1, 2, 3]);
    keeper.close();
}

#[test]
fn an_account_removed_leaves_nothing_of_its_jams() {
    let root = Root::new("jams-removed");
    let ids = world(&root);
    let mut keeper = opened(&root, FROM);
    for account in [ALICE, BOB] {
        a_jam(&mut keeper, account, 1);
    }
    let copy = copies::nightly(&root.data(), FROM).unwrap();
    let later = FROM + MINUTE;
    let grant = admin_leave(&mut keeper, AdminAction::DeleteAccount, BOB);
    leave(&mut keeper, ROOT, ids.root, 30, 32, grant, later).unwrap();
    administer(&mut keeper, &ids, AdminAction::DeleteAccount, BOB, &[], later).unwrap();
    let removed = |keeper: &Keeper| keeper.data().connection().query_row("SELECT count(*) FROM removed_plays", [], |row| row.get::<_, i64>(0)).unwrap();
    assert_eq!((kept(&keeper, BOB), kept(&keeper, ALICE), removed(&keeper)), ([0, 0, 0], [1, 2, 3], 0));
    keeper.close();
    unlocked(|| keeper::put_back(&root.state(), &root.data(), &copy.path, later + MINUTE)).unwrap();
    let keeper = opened(&root, later + 2 * MINUTE);
    assert_eq!((kept(&keeper, BOB), removed(&keeper)), ([0, 0, 0], 0), "a copy does not bring them back");
    keeper.close();
}

/// Twenty thousand things done, gone with no file but the data's own.
#[test]
fn many_jams_are_deleted_with_no_temporary_storage() {
    let (root, _) = world_with_plays("jams-no-temp", 10);
    let mut keeper = opened(&root, FROM);
    keeper.write_data(FROM, |tx| {
        for jam in 0..5u8 {
            tx.execute("INSERT INTO jams (account, jam, life, notice, started_ms) VALUES (?1, ?2, 0, 1, 1)", params![ALICE as i64, [jam; 16].as_slice()])?;
            for n in 1..=4_000 {
                tx.execute("INSERT INTO jam_events (account, jam, n, at_ms, what, title) VALUES (?1, ?2, ?3, 3, 'played', ?4)", params![ALICE as i64, [jam; 16].as_slice(), n, "t".repeat(60)])?;
            }
        }
        Ok(((), true))
    }).unwrap();
    assert_eq!(kept(&keeper, ALICE), [5, 0, 20_000]);
    keeper.close();
    let outcome = without_temp("listening data deleted and looked at", &root);
    assert!(outcome.contains("done; held=Some(false) life=Some(1) events=0"), "{outcome}");
    let (keeper, _) = settled(&root, T0 + 20 * MINUTE);
    assert_eq!(kept(&keeper, ALICE), [0, 0, 0]);
    keeper.close();
}
