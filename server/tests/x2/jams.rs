//! The histories of Jams: what goes with what, and what comes back with a copy.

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
