use super::*;
use nexus_core::nexus::{
    account::{self, NotSignedIn, Refusal, RequestHead},
    line,
    proto::SPEAKS,
    queue,
    record::{self, Cursor, Edit, Item, WriteRequest},
    write::{Numbered, RECEIPT_SECONDS, Scope},
};
use nexus_music_server::accounts::desk::Desk;
use nexus_music_server::settings::DATA_BUDGET_DEFAULT;
use nexus_music_server::store::sharing::{Sharing, Written, revisions};
use rusqlite::{Connection, types::Value};
use std::num::NonZeroU64;
use std::sync::{Arc, Barrier};

const FROM: u64 = T0 + 5 * MINUTE;
const DAY_MS: u64 = 24 * 60 * MINUTE;

fn request_head(restore: u64) -> RequestHead {
    RequestHead { speaks: SPEAKS, restore }
}

fn scope(keeper: &Keeper, account: u64, device: u64) -> Scope {
    Scope { backend: keeper.backend(), account: AccountId::new(account).unwrap(), device: dev(device), restore: keeper.restore() }
}

fn pin(owner: Scope, number: u64, now: u64, key: &str, rank: Option<u32>) -> WriteRequest {
    WriteRequest {
        head: request_head(owner.restore),
        write: Numbered {
            scope: owner,
            number: NonZeroU64::new(number).unwrap(),
            payload: Edit::new((now / 1000) as i64, Item::Pin { key: key.into(), rank }).unwrap(),
        },
        sent_at: (now / 1000) as i64,
    }
}

fn queue_save(owner: Scope, number: u64, press: u64, at: u64, revision: u64, queue: &queue::Queue, sounding: bool) -> queue::SaveRequest {
    let body = serde_json::json!({
        "head": request_head(owner.restore),
        "write": {"scope": owner, "number": number, "payload": {
            "queue": queue, "observed_revision": revision, "claimed_at": press / 1000,
            "captured_at": at / 1000, "sounding": sounding, "place": null
        }},
        "sent_at": at / 1000,
        "clock": {"min_offset": 0, "max_offset": 0, "age_seconds": 0}
    });
    account::read(&serde_json::to_vec(&body).unwrap()).unwrap()
}

fn tracks(name: &str) -> queue::Queue {
    queue::Queue::new(vec![name.into()], name.into(), 0, 650, 0, "An album".into()).unwrap()
}

fn edit(keeper: &mut Keeper, session: u8, at: u64, request: &WriteRequest) -> Result<Written<record::WriteAnswer>, Refusal> {
    Sharing::open(keeper, &request.head, &fp(session), at)?.write_record(request, DATA_BUDGET_DEFAULT)
}

fn save(keeper: &mut Keeper, session: u8, at: u64, request: &queue::SaveRequest) -> Written<queue::SaveAnswer> {
    Sharing::open(keeper, &request.head, &fp(session), at).unwrap().save_queue(request, at, u64::MAX, |_| None).unwrap()
}

fn row_count(keeper: &Keeper, table: &str) -> u64 {
    keeper.data().connection().query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get::<_, i64>(0)).unwrap() as u64
}

fn from_device(keeper: &mut Keeper, session: u8, at: u64) -> Sharing<'_> {
    Sharing::open(keeper, &request_head(keeper.restore()), &fp(session), at).unwrap()
}

pub(super) fn fault_write(keeper: &mut Keeper, ids: &Ids, scenario: &str, now: u64) -> Result<(), String> {
    let owner = scope(keeper, ALICE, ids.a1);
    let mut turn = Sharing::open(keeper, &request_head(owner.restore), &fp(1), now).unwrap();
    if scenario == "a record edit" {
        turn.write_record(&pin(owner, 7, now, "heron", Some(0)), DATA_BUDGET_DEFAULT).map(|_| ())
    } else {
        let request = queue_save(owner, 7, now, now, 0, &tracks("heron"), true);
        turn.save_queue(&request, now, u64::MAX, |_| None).map(|_| ())
    }.map_err(|why| format!("{why:?}"))
}

#[test]
fn sharing_receipt_and_domain_state_are_atomic_at_both_commit_points() {
    let setup = Root::new("sharing-faults");
    let ids = world(&setup);
    for scenario in ["a record edit", "a queue save"] {
        let whole = setup.copied("sharing-whole");
        let (points, ended) = child(scenario, &whole, 0, 0, None);
        assert!(ended);
        assert_eq!(fs::read_to_string(whole.path.join("outcome")).unwrap(), "Ok(())");
        for (name, committed) in [("data: before commit", false), ("data: committed", true)] {
            let point = points.iter().position(|p| p == name).unwrap() + 1;
            for kill in [false, true] {
                let cut = setup.copied("sharing-cut");
                let (_, ended) = if kill {
                    child(scenario, &cut, point, 0, None)
                } else {
                    child(scenario, &cut, 0, point, None)
                };
                assert_eq!(ended, !kill);
                if !kill {
                    assert_eq!(fs::read_to_string(cut.path.join("outcome")).unwrap(), "Err(\"NotDealtWith\")");
                }
                let mut keeper = opened(&cut, FROM + 1000);
                let owner = scope(&keeper, ALICE, ids.a1);
                let (record, queue) = revisions(&keeper, owner.account).unwrap();
                assert_eq!((record, queue), if !committed { (0, 0) } else if scenario == "a record edit" { (1, 0) } else { (0, 1) });
                assert_eq!(row_count(&keeper, "sharing_receipts"), u64::from(committed));
                assert_eq!(row_count(&keeper, "sharing_floors"), u64::from(committed));
                let was_new = if scenario == "a record edit" {
                    let written = edit(&mut keeper, 1, FROM + 1000, &pin(owner, 7, FROM, "heron", Some(0))).unwrap();
                    assert_eq!((written.answer.floor, written.answer.revision), (7, 1));
                    written.notice.is_some()
                } else {
                    let written = save(&mut keeper, 1, FROM + 1000, &queue_save(owner, 7, FROM, FROM, 0, &tracks("heron"), true));
                    assert_eq!((written.answer.floor, written.answer.revision), (7, 1));
                    written.notice.is_some()
                };
                assert_eq!(was_new, !committed);
                assert_eq!(row_count(&keeper, "sharing_receipts"), 1);
                assert_eq!(row_count(&keeper, "sharing_floors"), 1);
                keeper.close();
            }
        }
    }
}

#[test]
fn sharing_simultaneous_identical_or_conflicting_writes_have_one_commit() {
    let root = Root::new("sharing-race");
    let ids = world(&root);
    let keeper = opened(&root, FROM);
    let owner = scope(&keeper, ALICE, ids.a1);
    let desk = Desk::open(keeper, Arc::new(|| FROM)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    for (number, keys) in [(1, ["birch", "birch"]), (2, ["lark", "tern"])] {
        let barrier = Barrier::new(2);
        let submit = |key| {
            let request = pin(owner, number, FROM, key, Some(0));
            barrier.wait();
            runtime.block_on(desk.ask(move |keeper| edit(keeper, 1, FROM, &request))).unwrap().unwrap()
        };
        let [first, second] = std::thread::scope(|threads| {
            let first = threads.spawn(|| submit(keys[0]));
            let second = submit(keys[1]);
            [first.join().unwrap(), second]
        });
        assert_ne!(first.notice.is_some(), second.notice.is_some());
        assert_eq!((first.answer.floor, second.answer.floor), (number, number));
        assert_eq!((first.answer.revision, second.answer.revision), (number, number));
        if number == 1 {
            assert_eq!(first.answer, second.answer);
        } else {
            let loser = if first.notice.is_none() { first } else { second };
            assert_eq!(loser.answer.outcome, record::Outcome::Refused(record::Refused::ConflictingReuse));
        }
    }
    let keeper = desk.close().unwrap();
    assert_eq!(row_count(&keeper, "sharing_receipts"), 2);
    assert_eq!(row_count(&keeper, "record_items"), 2);
    keeper.close();
}

#[test]
fn sharing_replays_original_clock_refusal_and_burns_gaps_across_operations() {
    let root = Root::new("sharing-shared-floor");
    let ids = world(&root);
    let mut keeper = opened(&root, FROM);
    let owner = scope(&keeper, ALICE, ids.a1);
    let number = u64::MAX - 1;
    let mut wrong_clock = pin(owner, number, FROM, "birch", Some(0));
    wrong_clock.sent_at -= 301;
    let first = edit(&mut keeper, 1, FROM, &wrong_clock).unwrap();
    assert_eq!(first.answer.outcome, record::Outcome::Refused(record::Refused::Clock));
    assert!(first.notice.is_none());
    wrong_clock.sent_at += 301;
    assert_eq!(edit(&mut keeper, 1, FROM, &wrong_clock).unwrap().answer, first.answer);
    let queue = queue_save(owner, number, FROM, FROM, 0, &tracks("birch"), true);
    let used = save(&mut keeper, 1, FROM, &queue);
    assert_eq!(used.answer.outcome, queue::Outcome::Refused(queue::Refused::ConflictingReuse));
    assert_eq!(used.answer.floor, number);
    let skipped = edit(&mut keeper, 1, FROM, &pin(owner, number - 1, FROM, "birch", Some(0))).unwrap();
    assert_eq!(skipped.answer.outcome, record::Outcome::Refused(record::Refused::TooOld));
    assert_eq!(skipped.answer.floor, number);
    let last = edit(&mut keeper, 1, FROM, &pin(owner, u64::MAX, FROM, "birch", Some(0))).unwrap();
    assert_eq!(last.answer.floor, u64::MAX);
    assert_eq!(last.notice.unwrap().revision, 1);
    assert_eq!(row_count(&keeper, "sharing_receipts"), 2);
    keeper.close();
}

#[test]
fn sharing_expired_receipt_stays_too_old_after_cleanup_and_restart() {
    let root = Root::new("sharing-receipt-expiry");
    let ids = world(&root);
    let mut keeper = opened(&root, FROM);
    let owner = scope(&keeper, ALICE, ids.a1);
    let original = pin(owner, 2, FROM, "lark", Some(0));
    let first = edit(&mut keeper, 1, FROM, &original).unwrap().answer;
    let cutoff = FROM + RECEIPT_SECONDS * 1000;
    keeper.close();
    let mut keeper = opened(&root, cutoff - 1000);
    assert_eq!(edit(&mut keeper, 1, cutoff - 1000, &original).unwrap().answer, first);
    let last_used: i64 = keeper.data().connection()
        .query_row("SELECT last_used FROM sessions WHERE device = ?1", [ids.a1 as i64], |row| row.get(0)).unwrap();
    assert_eq!(last_used, (cutoff - 1000) as i64);
    let expired = edit(&mut keeper, 1, cutoff, &original).unwrap();
    assert_eq!(expired.answer.outcome, record::Outcome::Refused(record::Refused::TooOld));
    assert_eq!((expired.answer.floor, expired.answer.revision), (2, 1));
    assert_eq!(row_count(&keeper, "sharing_receipts"), 1);
    keeper.idle(cutoff).unwrap();
    assert_eq!(row_count(&keeper, "sharing_receipts"), 0);
    assert_eq!(row_count(&keeper, "sharing_floors"), 1);
    keeper.close();
    let mut keeper = opened(&root, cutoff + 1000);
    let refused = edit(&mut keeper, 1, cutoff + 1000, &original).unwrap();
    assert_eq!(refused.answer, expired.answer);
    assert!(refused.notice.is_none());
    assert_eq!(row_count(&keeper, "record_items"), 1);
    keeper.close();
}

#[test]
fn sharing_record_pages_survive_interleaving_and_purge_forces_full_snapshot() {
    let root = Root::new("sharing-record-pages");
    let ids = world(&root);
    let mut keeper = opened(&root, FROM);
    let owner = scope(&keeper, ALICE, ids.a1);
    let rows = record::PAGE_ROWS as u64;
    let expires = FROM + nexus_core::notes::KEEP_REMOVED as u64 * 1000;
    let expired = expires + DAY_MS;
    edit(&mut keeper, 1, FROM, &pin(owner, 1, FROM, "removed", None)).unwrap();
    for i in 0..rows {
        edit(&mut keeper, 1, FROM, &pin(owner, i + 2, FROM, &format!("pin-{i}"), Some(i as u32))).unwrap();
    }
    let first = from_device(&mut keeper, 1, FROM).record_page(Cursor::Start(None)).unwrap();
    assert!(first.more);
    assert_eq!(first.rows.len(), rows as usize);
    let following = Cursor::Continue(record::Window { after: first.rows.last().unwrap().revision.get(), ..first.window });
    let last = rows + 2;
    edit(&mut keeper, 1, FROM, &pin(owner, last, FROM, "pin-0", Some(8))).unwrap();
    let page = from_device(&mut keeper, 1, FROM).record_page(following).unwrap();
    assert!(!page.more);
    assert_eq!(page.window.through, last);
    assert_eq!(page.rows.last().unwrap().revision.get(), last);
    assert!(from_device(&mut keeper, 1, expires - 1000).purge_record().unwrap().is_none());
    let mut before = from_device(&mut keeper, 1, expired - 1000);
    assert!(before.purge_record().unwrap().is_none());
    let mut due = from_device(&mut keeper, 1, expired);
    let removed = due.purge_record().unwrap().unwrap();
    assert_eq!((removed.kind, removed.revision), (line::Kind::Record, last + 1));
    let old = due.record_page(Cursor::Start(Some(last))).unwrap();
    assert_eq!((old.window.since, old.window.through), (None, last + 1));
    assert_eq!(old.rows.len(), rows as usize);
    assert!(old.rows.iter().all(|row| !row.version.edit.item().gone()));
    let mut stale = pin(owner, last + 1, FROM, "removed", Some(1));
    stale.sent_at = (expired / 1000) as i64;
    let refused = due.write_record(&stale, DATA_BUDGET_DEFAULT).unwrap();
    assert_eq!(refused.answer.outcome, record::Outcome::Refused(record::Refused::BeforeHorizon));
    assert!(refused.notice.is_none());
    keeper.close();
}

#[test]
fn sharing_purges_one_daily_tombstone_cohort_per_account() {
    let root = Root::new("sharing-daily-purge");
    let ids = world(&root);
    let mut keeper = opened(&root, FROM);
    let owner = scope(&keeper, ALICE, ids.a1);
    let hour = 60 * MINUTE;
    for (number, delay, key) in [(1, 0, "first"), (2, 6 * hour, "same day"), (3, DAY_MS + hour, "next day")] {
        edit(&mut keeper, 1, FROM + delay, &pin(owner, number, FROM + delay, key, None)).unwrap();
    }
    let due = FROM + nexus_core::notes::KEEP_REMOVED as u64 * 1000 + DAY_MS;
    keeper.idle(due - 1000).unwrap();
    assert_eq!(revisions(&keeper, owner.account).unwrap().0, 3);
    keeper.idle(due).unwrap();
    assert_eq!(revisions(&keeper, owner.account).unwrap().0, 4);
    assert_eq!(row_count(&keeper, "record_items"), 1);
    keeper.idle(due + hour).unwrap();
    assert_eq!(revisions(&keeper, owner.account).unwrap().0, 4);
    keeper.idle(due + DAY_MS + hour).unwrap();
    assert_eq!(revisions(&keeper, owner.account).unwrap().0, 5);
    assert_eq!(row_count(&keeper, "record_items"), 0);
    keeper.close();
}

#[test]
fn sharing_queue_replays_compact_historic_authority_and_can_store_a_maximum_window() {
    let root = Root::new("sharing-queue");
    let ids = world(&root);
    let mut keeper = opened(&root, FROM);
    let alice = scope(&keeper, ALICE, ids.a1);
    let phone = scope(&keeper, ALICE, ids.a2);
    let id = "\\".repeat(queue::MAX_ID_BYTES);
    let largest = queue::Queue::new(vec![id.clone(); 500], id, 50, u64::MAX, 449, "🎵".repeat(80)).unwrap();
    let first = queue_save(alice, 1, FROM, FROM, 0, &largest, true);
    let winner = save(&mut keeper, 1, FROM, &first);
    assert!(matches!(winner.answer.outcome, queue::Outcome::Mine { .. }));
    assert_eq!(winner.notice.unwrap().revision, 1);
    let at = FROM + 1000;
    let mut lost = queue_save(phone, 1, at, at, 1, &tracks("fern"), false);
    let original = save(&mut keeper, 3, at, &lost).answer;
    assert_eq!(original.outcome, queue::Outcome::Other {
        device: alice.device,
        claimed_at: queue::TimeRange { earliest: (FROM / 1000) as i64, latest: (FROM / 1000) as i64 },
        saved_at: (FROM / 1000) as i64,
    });
    let bytes: i64 = keeper.data().connection().query_row(
        "SELECT length(outcome) FROM sharing_receipts WHERE device = ?1", [ids.a2 as i64], |row| row.get(0),
    ).unwrap();
    assert_eq!(bytes, 101);
    let current = from_device(&mut keeper, 3, at).queue(|_| None).unwrap().current;
    assert_eq!(current.authority.unwrap().queue, largest);
    assert_eq!(row_count(&keeper, "device_queues"), 2);
    let later = FROM + 91_000;
    let newer = queue_save(alice, 2, later, later, 1, &tracks("a different queue"), false);
    assert_eq!(save(&mut keeper, 1, later, &newer).notice.unwrap().revision, 2);
    let mut turn = from_device(&mut keeper, 3, later);
    lost.clock = None;
    lost.sent_at = 1;
    let replay = turn.save_queue(&lost, later, u64::MAX, |_| panic!("a replay looked for live sound")).unwrap();
    assert_eq!(replay.answer, original);
    assert!(replay.notice.is_none());
    let read = turn.queue(|_| None).unwrap().current;
    assert_eq!((read.revision, read.sound), (2, queue::Sound::Unknown));
    assert_eq!(read.authority.unwrap().queue.current(), "a different queue");
    keeper.close();
}

#[test]
fn sharing_deleted_account_loses_every_row_and_a_previously_live_bearer_cannot_reserve() {
    let root = Root::new("sharing-deleted");
    let ids = world(&root);
    let mut keeper = opened(&root, FROM);
    let bob = scope(&keeper, BOB, ids.b1);
    let admission = nexus_music_server::accounts::admit::Admission::open(&mut keeper, Arc::new(|| FROM)).unwrap();
    assert_eq!(admission.live(bob.restore, &fp(5)), nexus_music_server::accounts::admit::Live::Yes);
    drop(admission);
    assert_eq!(from_device(&mut keeper, 5, FROM).scope(), bob);
    edit(&mut keeper, 5, FROM, &pin(bob, 1, FROM, "fern", None)).unwrap();
    save(&mut keeper, 5, FROM, &queue_save(bob, 2, FROM, FROM, 0, &tracks("fern"), true));
    let copy = copies::nightly(&root.data(), FROM).unwrap();
    let alice = scope(&keeper, ALICE, ids.a1);
    assert!(matches!(edit(&mut keeper, 1, FROM, &pin(bob, 3, FROM, "fern", Some(0))), Err(Refusal::NotAllowed(_))));
    assert!(matches!(edit(&mut keeper, 30, FROM, &pin(alice, 1, FROM, "fern", Some(0))), Err(Refusal::NotAllowed(_))));
    // Delete after a request could have resolved on the cheap admission path.
    let remove = FROM + 1000;
    let grant = admin_leave(&mut keeper, AdminAction::DeleteAccount, BOB);
    leave(&mut keeper, ROOT, ids.root, 30, 32, grant, remove).unwrap();
    administer(&mut keeper, &ids, AdminAction::DeleteAccount, BOB, &[], remove).unwrap();
    assert!(matches!(edit(&mut keeper, 5, remove, &pin(bob, 3, remove, "fern", Some(0))), Err(Refusal::NotSignedIn(_))));
    let sharing_tables = ["sharing_receipts", "sharing_floors", "record_items", "record_state", "device_queues", "queue_state"];
    for table in sharing_tables {
        assert_eq!(row_count(&keeper, table), 0, "{table} retained a deleted account");
    }
    keeper.close();
    unlocked(|| keeper::put_back(&root.state(), &root.data(), &copy.path, remove + 1000)).unwrap();
    let keeper = opened(&root, remove + 1000);
    for table in sharing_tables {
        assert_eq!(row_count(&keeper, table), 0, "{table} restored a deleted account");
    }
    keeper.close();
}

#[test]
fn sharing_restore_fences_old_numbers_and_retains_item_versions_and_queue_without_sound() {
    let root = Root::new("sharing-restored");
    let ids = world(&root);
    let mut keeper = opened(&root, FROM);
    let old = scope(&keeper, ALICE, ids.a1);
    let item = pin(old, 1, FROM, "fern", Some(0));
    let queue = queue_save(old, 2, FROM, FROM, 0, &tracks("fern"), true);
    edit(&mut keeper, 1, FROM, &item).unwrap();
    save(&mut keeper, 1, FROM, &queue);
    let copy = copies::nightly(&root.data(), FROM).unwrap();
    edit(&mut keeper, 1, FROM, &pin(old, 3, FROM, "after copy", Some(0))).unwrap();
    keeper.close();
    let at = FROM + 1000;
    unlocked(|| keeper::put_back(&root.state(), &root.data(), &copy.path, at)).unwrap();
    let mut keeper = opened(&root, at);
    assert_eq!(keeper.restore(), old.restore + 1);
    assert!(matches!(edit(&mut keeper, 1, at, &item), Err(Refusal::NotSignedIn(NotSignedIn::DataPutBack))));
    // The backup held both outcomes. The restore fences them immediately even
    // while the old rows await ordinary retention cleanup.
    assert_eq!(row_count(&keeper, "sharing_floors"), 1);
    assert_eq!(row_count(&keeper, "sharing_receipts"), 2);
    let device = sign_in(&mut keeper, ALICE, 11, 12, 17, at).unwrap();
    assert_eq!(device, ids.a1);
    let fresh = scope(&keeper, ALICE, device);
    assert!(matches!(edit(&mut keeper, 17, at, &item), Err(Refusal::NotSignedIn(NotSignedIn::DataPutBack))));
    let mut turn = from_device(&mut keeper, 17, at);
    let record = turn.record_page(Cursor::Start(None)).unwrap();
    assert_eq!(record.rows.len(), 1);
    assert_eq!(record.rows[0].version.restore, old.restore);
    let queue = turn.queue(|_| None).unwrap().current;
    assert_eq!(queue.revision, 1);
    assert_eq!(queue.authority.unwrap().queue.current(), "fern");
    assert_eq!(queue.sound, queue::Sound::Unknown);
    let new = turn.write_record(&pin(fresh, 1, FROM, "fern", None), DATA_BUDGET_DEFAULT).unwrap();
    assert_eq!(new.notice.unwrap().revision, 2);
    let record::Outcome::Winner(version) = new.answer.outcome else { panic!("new scope has no winner"); };
    assert!(version.edit.item().gone());
    assert_eq!(version.restore, fresh.restore);
    assert_eq!(row_count(&keeper, "sharing_floors"), 2);
    keeper.close();
}

const DEPLOYED_SQL: &str = include_str!("../fixtures/form-4-714c8cc.sql");
const DEPLOYED_APART: &[u8] = include_bytes!("../fixtures/form-4-714c8cc.apart.txt");

fn form_four(root: &Root) -> Ids {
    let path = data::place(&root.data());
    let db = Connection::open(path).unwrap();
    db.execute_batch(DEPLOYED_SQL).unwrap();
    let backend: String = db.query_row("SELECT lower(hex(backend)) FROM meta", [], |row| row.get(0)).unwrap();
    db.close().unwrap();
    fs::write(root.state().join(identity::FILE), backend).unwrap();
    fs::write(apart::place(&root.state()), DEPLOYED_APART).unwrap();
    fs::write(root.path.join("ids"), "1 2 3 4").unwrap();
    Ids::of(root)
}

fn tables(db: &Connection) -> Vec<String> {
    let mut query = db.prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name").unwrap();
    query.query_map([], |row| row.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

fn table_rows(db: &Connection, table: &str, fields: &[String]) -> Vec<Vec<Value>> {
    let mut query = db.prepare(&format!("SELECT {} FROM {table}", fields.join(", "))).unwrap();
    query.query_map([], |row| (0..fields.len()).map(|column| row.get(column)).collect())
        .unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

fn equal_rows(expected: &Connection, found: &Connection, tables: impl IntoIterator<Item = String>) {
    for table in tables {
        // Compare exactly the old columns after a form adds new columns.
        let fields = expected.prepare(&format!("SELECT * FROM {table}")).unwrap()
            .column_names().into_iter().map(|name| format!("\"{name}\"")).collect::<Vec<_>>();
        assert_eq!(table_rows(expected, &table, &fields), table_rows(found, &table, &fields), "changed bytes in {table}");
    }
}

fn verify_form_four_contents(keeper: &mut Keeper) {
    assert_eq!(events(keeper, ALICE), 3);
    assert_eq!(events(keeper, BOB), 1);
    assert_eq!(lidarr_key(keeper).as_deref(), Some(LIDARR_KEY));
    assert!(!keeper.requests_switch(BOB).unwrap().enabled);
    for table in ["requests_jobs", "requests_lines", "requests_owners", "requests_way_back", "diagnostic_reports"] {
        assert_eq!(row_count(keeper, table), 1);
    }
    assert_eq!(row_count(keeper, "music_logins"), 2);
    assert_eq!(row_count(keeper, "listening_totals"), 2);
}

#[test]
fn sharing_migrates_the_deployed_form_four_and_keeps_every_existing_row_and_grant() {
    let root = Root::new("sharing-deployed-form-four");
    let ids = form_four(&root);
    let old = Connection::open_in_memory().unwrap();
    old.execute_batch(DEPLOYED_SQL).unwrap();
    assert_eq!(form_of(&root), 4);
    let (mut keeper, started) = open(&root, FROM);
    assert_eq!(started, Started::Ready);
    assert_eq!(form_of(&root), data::FORM);
    assert_eq!(before_form_copies(&root), 1);
    let original = Connection::open(copies::folder(&root.data()).join(format!("before-form-5-4-{FROM}.db"))).unwrap();
    assert_eq!(original.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), 4);
    assert_eq!(shape(&old), shape(&original));
    equal_rows(&old, &original, tables(&old));
    equal_rows(&old, keeper.data().connection(), tables(&old));
    assert_eq!(fs::read(apart::place(&root.state())).unwrap(), DEPLOYED_APART);
    assert_eq!(readers(&mut keeper, &ids, FROM), [30, 1, 3, 5]);
    assert_eq!(grant_kept(&keeper, &root, ALICE, ids.a2), (true, true));
    verify_form_four_contents(&mut keeper);
    keeper.close();

    // The same form list as the deployed build has. The release binary is
    // also exercised against an upgraded copy in the S15 migration walk.
    let unchanged = fs::read(data::place(&root.data())).unwrap();
    let why = Data::open_with(&root.data(), FROM, &data::MIGRATIONS[..4]).err().unwrap();
    assert!(why.contains(&format!("in form {}", data::FORM)) && why.contains("knows form 4"), "{why}");
    assert_eq!(fs::read(data::place(&root.data())).unwrap(), unchanged);
    assert_eq!(before_form_copies(&root), 1);
}

#[test]
fn sharing_restores_a_deployed_form_four_copy_and_ends_the_old_sessions_and_grants() {
    let root = Root::new("sharing-deployed-form-four-restore");
    let ids = form_four(&root);
    let backup = root.path.join("form-four-copy.db");
    fs::copy(data::place(&root.data()), &backup).unwrap();
    let original_bytes = fs::read(&backup).unwrap();
    opened(&root, FROM).close();
    unlocked(|| keeper::put_back(&root.state(), &root.data(), &backup, FROM + 1000)).unwrap();
    let mut keeper = opened(&root, FROM + 2000);
    assert_eq!(keeper.restore(), 1);
    assert_eq!(form_of(&root), data::FORM);
    assert_eq!(fs::read(&backup).unwrap(), original_bytes);
    let old = Connection::open(&backup).unwrap();
    equal_rows(&old, keeper.data().connection(), [
        "music_logins", "listening_events", "listening_totals", "diagnostic_reports",
        "requests_jobs", "requests_lines", "requests_owners", "requests_way_back",
    ].map(str::to_owned));
    assert!(readers(&mut keeper, &ids, FROM + 2000).is_empty());
    assert_eq!(grant_kept(&keeper, &root, ALICE, ids.a2), (false, false));
    verify_form_four_contents(&mut keeper);
    assert_eq!(sign_in(&mut keeper, ALICE, 11, 12, 17, FROM + 2000).unwrap(), ids.a1);
    keeper.close();
}

#[test]
fn sharing_populated_forms_two_and_three_also_migrate_through_the_whole_chain() {
    // Form 1 and all cuts between forms run in the earlier X2 fixture tests.
    for from in [2, 3] {
        let root = Root::new(&format!("sharing-form-{from}"));
        let ids = form_four(&root);
        let db = Connection::open(data::place(&root.data())).unwrap();
        db.execute_batch("ALTER TABLE meta DROP COLUMN lidarr_checked_seal").unwrap();
        if from == 2 {
            db.execute_batch("DROP INDEX listening_by_time").unwrap();
        }
        db.pragma_update(None, "user_version", from).unwrap();
        let expected = Root::new(&format!("sharing-expected-{from}"));
        Data::create_with(&expected.data(), &BackendId::from_bytes([1; 16]), T0, &data::MIGRATIONS[..from as usize]).unwrap().close();
        let expected = Connection::open(data::place(&expected.data())).unwrap();
        assert_eq!(shape(&db), shape(&expected));
        drop(db);
        let (mut keeper, started) = open(&root, FROM);
        assert_eq!(started, Started::Ready);
        assert_eq!(form_of(&root), data::FORM);
        assert_eq!(readers(&mut keeper, &ids, FROM), [30, 1, 3, 5]);
        assert_eq!(grant_kept(&keeper, &root, ALICE, ids.a2), (true, true));
        verify_form_four_contents(&mut keeper);
        keeper.close();
    }
}

#[test]
fn sharing_form_four_migration_recovers_from_every_existing_fault_point() {
    let setup = Root::new("sharing-form-four-faults");
    form_four(&setup);
    let old = Connection::open_in_memory().unwrap();
    old.execute_batch(DEPLOYED_SQL).unwrap();
    at_every_point("the form 4 upgrade", &setup, |root, _| {
        assert!((4..=data::FORM).contains(&form_of(root)));
        let (mut keeper, started) = open(root, FROM + 1000);
        assert_eq!(started, Started::Ready);
        assert_eq!(form_of(root), data::FORM);
        equal_rows(&old, keeper.data().connection(), tables(&old));
        assert_eq!(fs::read(apart::place(&root.state())).unwrap(), DEPLOYED_APART);
        verify_form_four_contents(&mut keeper);
        keeper.close();
    });
}
