use super::*;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use nexus_core::nexus::{
    account::{DeleteListeningData, DeleteListeningDataTarget, GrantSecret, Receipt, SignedOut},
    events::{self, Began, EventId, Placed, PlayedFrom, Sound},
    kept::{Bearer, GrantIntent, LeaveFor, Status},
    record::{CatchUp, Cursor, Edit, Item, Key, Outbox, Outcome, PAGE_ROWS, Page, ReadRequest, RecentPage,
        RecentRequest, Refused, Replica, Start, WriteAnswer, WriteRequest},
    write::{Numbered, Scope},
};
use nexus_core::notes::KEEP_REMOVED;
use serde_json::{Value, json};

const READ: &str = line::SharingPost::Read(Kind::Record).path();
const WRITE: &str = line::SharingPost::RecordWrite.path();
const RECENT: &str = line::SharingPost::Read(Kind::Recent).path();
const SECOND: i64 = (NOW / 1000) as i64;
const DAY_MS: u64 = 86_400_000;

async fn rig(name: &str, groups: &[usize]) -> (Rig, Arc<AtomicU64>) {
    let clock = Arc::new(AtomicU64::new(NOW));
    let time = clock.clone();
    let rig = Rig::configured(name, groups, false, Arc::new(move || time.load(Ordering::Relaxed)),
        Some((8, nexus_music_server::record::revisions)), DATA_BUDGET_DEFAULT).await;
    (rig, clock)
}

fn scope(rig: &Rig, index: usize) -> Scope {
    let who = &rig.devices[index];
    Scope { backend: rig.accounts.backend, account: who.account, device: who.device, restore: 0 }
}

fn pin(key: &str, rank: Option<u32>) -> Item {
    Item::Pin { key: key.into(), rank }
}

fn write(scope: Scope, number: u64, changed_at: i64, item: Item) -> WriteRequest {
    WriteRequest {
        head: request_head(),
        write: Numbered {
            scope,
            number: NonZeroU64::new(number).unwrap(),
            payload: Edit::new(changed_at, item).unwrap(),
        },
        sent_at: SECOND,
    }
}

async fn post(rig: &Rig, who: usize, path: &str, bytes: &[u8]) -> (u16, Vec<u8>) {
    let (head, body) = rig.post(path, Some(&rig.devices[who].bearer), bytes).await;
    assert!(body.len() <= line::SharingPost::RecordWrite.reply_limit());
    (head.status, body)
}

fn done<T: std::fmt::Debug>(reply: Reply<T>) -> (T, Receipt) {
    match reply {
        Reply::Done { result, receipt } => (result, receipt),
        other => panic!("expected done, got {other:?}"),
    }
}

async fn submit(rig: &Rig, who: usize, write: &WriteRequest) -> WriteAnswer {
    let request = account::encode(write).unwrap();
    let (status, body) = post(rig, who, WRITE, request.bytes()).await;
    assert!(body.len() <= 4096);
    let (answer, receipt): (WriteAnswer, _) = done(account::read_reply(status, &body).unwrap());
    assert_eq!(answer.identity, write.write.identity().unwrap());
    assert_eq!(receipt.stamp.account, scope(rig, who).account);
    answer
}

async fn read(rig: &Rig, who: usize, cursor: Cursor) -> Page {
    let request = account::encode(&ReadRequest { head: request_head(), cursor }).unwrap();
    let (status, body) = post(rig, who, READ, request.bytes()).await;
    let (page, receipt) = done(account::read_reply(status, &body).unwrap());
    assert_eq!(receipt.stamp.account, scope(rig, who).account);
    page
}

async fn recent(rig: &Rig, who: usize, cursor: Option<u64>) -> (RecentPage, Receipt) {
    let request = account::encode(&RecentRequest { head: request_head(), cursor }).unwrap();
    let (status, body) = post(rig, who, RECENT, request.bytes()).await;
    let (page, receipt): (RecentPage, _) = done(account::read_reply(status, &body).unwrap());
    assert_eq!(receipt.stamp.account, scope(rig, who).account);
    assert_eq!(page.revision, receipt.stamp.change);
    (page, receipt)
}

async fn post_head(rig: &Rig, who: usize, path: &str, length: usize) -> Wire {
    let mut wire = Wire::connect(rig.at, None).await;
    let bearer = rig.devices[who].bearer.authorization();
    let head = format!("POST {path} HTTP/1.1\r\nHost: fixture.invalid\r\nX-Nexus-Scheme: https\r\nAuthorization: {}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n", bearer.as_str());
    wire.send(head.as_bytes()).await.unwrap();
    wire
}

#[tokio::test]
async fn offline_edits_converge_and_the_losing_device_gets_the_winner() {
    let (rig, _) = rig("record-offline", &[2, 1]).await;
    let a = scope(&rig, 0);
    let b = scope(&rig, 1);
    assert!(a.device < b.device);
    let edit = |scope, number, key, rank| write(scope, number, SECOND - 1000, pin(key, rank));
    let first = edit(a, 1, "railway", Some(1));
    let second = edit(b, 1, "garden", Some(2));
    let (one, two) = tokio::join!(submit(&rig, 0, &first), submit(&rig, 1, &second));
    assert_ne!(one.revision, two.revision);
    let winning = submit(&rig, 1, &edit(b, 2, "garden", None)).await;
    let losing = submit(&rig, 0, &edit(a, 2, "garden", Some(4))).await;
    assert_eq!(losing.outcome, winning.outcome);
    assert_eq!(losing.revision, winning.revision);
    let both = read(&rig, 0, Cursor::Start(None)).await;
    assert_eq!(both.rows.len(), 2);
    assert_eq!(both, read(&rig, 1, Cursor::Start(None)).await);
    assert!(read(&rig, 2, Cursor::Start(None)).await.rows.is_empty());
    let forged = account::encode(&edit(a, 50, "injected", Some(1))).unwrap();
    let (status, body) = post(&rig, 2, WRITE, forged.bytes()).await;
    assert!(matches!(account::read_reply::<WriteAnswer>(status, &body).unwrap(),
        Reply::Refused(_)));
    assert_eq!(read(&rig, 0, Cursor::Start(None)).await, both);
}

#[tokio::test]
async fn a_lost_seed_answer_concurrent_repeats_conflicts_and_expiry_preserve_the_floor() {
    let (rig, clock) = rig("record-replays", &[2]).await;
    let a = scope(&rig, 0);
    let seed = write(a, 1, SECOND - 50_000, pin("seed", Some(1)));
    let request = account::encode(&seed).unwrap();
    let mut gone = post_head(&rig, 0, WRITE, request.bytes().len()).await;
    gone.send(request.bytes()).await.unwrap();
    // See the HTTP result start, then discard the rest as if the app closed
    // before its durable reservation could be retired.
    assert_eq!(gone.head().await.status, 200);
    drop(gone);
    let original = submit(&rig, 0, &seed).await;
    assert_eq!((original.floor, original.revision), (1, 1));

    let same = write(a, 2, SECOND, pin("second", Some(2)));
    let (one, two) = tokio::join!(submit(&rig, 0, &same), submit(&rig, 0, &same));
    assert_eq!(one, two);
    assert_eq!((one.floor, one.revision), (2, 2));

    let left = write(a, 3, SECOND, pin("left", Some(1)));
    let right = write(a, 3, SECOND, pin("right", Some(1)));
    let (one, two) = tokio::join!(submit(&rig, 0, &left), submit(&rig, 0, &right));
    let conflict = |answer: &WriteAnswer| answer.outcome == Outcome::Refused(Refused::ConflictingReuse);
    assert_ne!(conflict(&one), conflict(&two));
    assert_eq!((one.floor, one.revision), (3, 3));
    assert_eq!((two.floor, two.revision), (3, 3));
    assert_eq!(read(&rig, 1, Cursor::Start(None)).await.rows.len(), 3);
    assert_eq!(submit(&rig, 0, &seed).await, original);

    clock.fetch_add(31 * DAY_MS, Ordering::Relaxed);
    let expired = submit(&rig, 0, &seed).await;
    assert_eq!(expired.outcome, Outcome::Refused(Refused::TooOld));
    assert_eq!((expired.floor, expired.revision), (3, 3));
}

#[tokio::test]
async fn app_admission_strict_bodies_and_revocation_between_head_and_write() {
    let (rig, _) = rig("record-auth", &[3]).await;
    let app = scope(&rig, 0);
    let other = scope(&rig, 2);
    let write = write(app, 1, SECOND, pin("never-written", Some(0)));
    let mut bytes = Vec::new();
    let base = serde_json::to_value(&write).unwrap();
    for path in ["/outside", "/head/outside", "/write/outside", "/write/scope/outside",
                 "/write/payload/outside", "/write/payload/item/outside"] {
        let (parent, name) = path.rsplit_once('/').unwrap();
        let mut bad = base.clone();
        bad.pointer_mut(parent).unwrap()[name] = Value::Bool(true);
        bytes.push(serde_json::to_vec(&bad).unwrap());
    }
    for body in bytes {
        let (status, body) = post(&rig, 0, WRITE, &body).await;
        assert!(matches!(account::read_reply::<WriteAnswer>(status, &body).unwrap(),
            Reply::Refused(Refusal::Malformed)));
    }
    for (path, limit) in [(READ, 1024), (WRITE, 4096), (RECENT, 1024)] {
        let mut page = post_head(&rig, 1, path, 1).await;
        assert_eq!(page.head().await.status, 403, "page denied before body");
        let mut oversize = post_head(&rig, 0, path, limit + 1).await;
        assert_eq!(oversize.head().await.status, 413);
    }
    for path in [READ, RECENT] {
        for field in ["account", "unknown"] {
            let body = serde_json::to_vec(&json!({"head": request_head(), "cursor": null, (field): other.account})).unwrap();
            assert_eq!(post(&rig, 0, path, &body).await.0, 400);
        }
    }

    let request = account::encode(&write).unwrap();
    timeout(WAIT, async {
        while rig.shell.serving() != 0 {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let mut held = post_head(&rig, 0, WRITE, request.bytes().len()).await;
    timeout(WAIT, async {
        while rig.shell.serving() == 0 {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    rig.force_out(2, 0).await;
    held.send(request.bytes()).await.unwrap();
    let head = held.head().await;
    let body = held.body(&head).await;
    assert!(matches!(account::read_reply::<WriteAnswer>(head.status, &body).unwrap(),
        Reply::Refused(Refusal::NotSignedIn(NotSignedIn::SessionEnded))));
    assert!(read(&rig, 2, Cursor::Start(None)).await.rows.is_empty());
}

async fn fill(rig: &Rig, who: usize, count: usize) {
    let scope = scope(rig, who);
    rig.accounts.desk.ask(move |keeper| {
        keeper.write_data(NOW, |tx| {
            let account = scope.account.get() as i64;
            let device = scope.device.get() as i64;
            tx.execute("INSERT INTO record_state(account, revision) VALUES (?1, ?2)",
                rusqlite::params![account, count as i64])?;
            let mut insert = tx.prepare(
                "INSERT INTO record_items(account, key, revision, version, changed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for number in 1..=count {
                let key = format!("pin-{number:05}");
                let version = json!({
                    "device": device, "restore": 0, "number": number,
                    "edit": {"changed_at": SECOND - 1, "item": pin(&key, Some(0))},
                });
                insert.execute(rusqlite::params![
                    account, serde_json::to_vec(&(0, key)).unwrap(), number as i64,
                    serde_json::to_vec(&version).unwrap(), SECOND - 1,
                ])?;
            }
            Ok(((), true))
        }).unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn an_expired_cursor_restarts_a_full_paged_snapshot_even_with_intervening_edits() {
    let (rig, clock) = rig("record-cursor", &[2]).await;
    fill(&rig, 0, PAGE_ROWS + 2).await;
    let a = scope(&rig, 0);
    let b = scope(&rig, 1);
    let gone = submit(&rig, 0, &write(a, 1, SECOND, pin("pin-00001", None))).await;
    let mut replica = Replica::new(b);
    let mut catch_up = CatchUp::new(&replica);
    while !catch_up.take(read(&rig, 1, catch_up.cursor()).await, &mut replica).unwrap() {}
    assert_eq!(replica.revision, Some(gone.revision));

    let lifetime_ms = KEEP_REMOVED as u64 * 1000;
    clock.fetch_add(lifetime_ms / 2, Ordering::Relaxed);
    let pre_purge = read(&rig, 0, Cursor::Start(Some(gone.revision))).await;
    assert_eq!(pre_purge.window.since, Some(gone.revision));
    read(&rig, 1, Cursor::Start(Some(gone.revision))).await;
    clock.fetch_add(lifetime_ms / 2 + 2 * DAY_MS, Ordering::Relaxed);
    let mut catch_up = CatchUp::new(&replica);
    let page = read(&rig, 1, catch_up.cursor()).await;
    assert_eq!(page.window.since, None);
    assert_eq!(page.rows.len(), PAGE_ROWS);
    assert!(!catch_up.take(page, &mut replica).unwrap());
    let now = (clock.load(Ordering::Relaxed) / 1000) as i64;
    let local = pin("pin-00002", Some(3));
    let mut outbox = Outbox::new(b);
    outbox.push(Edit::new(now + 1, local.clone()).unwrap());
    let mut remove = write(a, 2, now, pin("pin-00002", None));
    remove.sent_at = now;
    let removal = submit(&rig, 0, &remove).await;
    let rest = read(&rig, 1, catch_up.cursor()).await;
    assert_eq!(rest.window.through, removal.revision);
    assert!(catch_up.take(rest, &mut replica).unwrap());
    assert!(!replica.items.contains_key(&Key::Pin("pin-00001".into())));
    let key = Key::Pin("pin-00002".into());
    let confirmed = &replica.items[&key];
    assert!(confirmed.edit.item().gone());
    assert_eq!(outbox.visible(&key, Some(confirmed)), Some(&local));
}

#[tokio::test]
async fn skew_and_quota_are_terminal_but_a_full_account_can_change_an_existing_item() {
    let (rig, _) = rig("record-quota", &[1]).await;
    fill(&rig, 0, nexus_core::nexus::record::MAX_ITEMS).await;
    let a = scope(&rig, 0);
    let mut skew = write(a, 1, SECOND, pin("pin-00001", Some(1)));
    skew.sent_at += 301;
    let answer = submit(&rig, 0, &skew).await;
    assert_eq!(answer.outcome, Outcome::Refused(Refused::Clock));
    skew.sent_at = SECOND;
    assert_eq!(submit(&rig, 0, &skew).await, answer);
    let full = submit(&rig, 0, &write(a, 2, SECOND, pin("overflow", Some(1)))).await;
    assert_eq!(full.outcome, Outcome::Refused(Refused::AccountFull));
    assert_eq!(full.revision, answer.revision);
    let existing = submit(&rig, 0, &write(a, 3, SECOND, pin("pin-00001", Some(1)))).await;
    assert!(matches!(existing.outcome, Outcome::Winner(_)));
    assert_eq!(existing.revision, full.revision + 1);
}

#[tokio::test]
async fn record_notice_waits_for_commit_and_a_rollback_or_replay_is_silent() {
    let (rig, _) = rig("record-notice", &[2, 1]).await;
    let (mut observer, ready) = rig.open(1).await;
    let (mut stranger, _) = rig.open(2).await;
    assert_eq!(ready.revisions.record, 0);

    let desk = rig.accounts.desk.ask(|_| std::thread::current().id()).await.unwrap();
    let arrived = Arc::new(tokio::sync::Notify::new());
    let paused = arrived.clone();
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let intercept = armed.clone();
    let (resume, released) = std::sync::mpsc::channel();
    let released = std::sync::Mutex::new(released);
    let _probe = CommitProbe::register(desk, Box::new(move |point| {
        if point == "data: before commit" && intercept.swap(false, Ordering::Relaxed) {
            paused.notify_one();
            return released.lock().unwrap().recv_timeout(WAIT).unwrap_or(true);
        }
        false
    }));

    let request = write(scope(&rig, 0), 1, SECOND, pin("after-commit", Some(0)));
    let bytes = account::encode(&request).unwrap();
    let mut socket = post_head(&rig, 0, WRITE, bytes.bytes().len()).await;
    armed.store(true, Ordering::Relaxed);
    socket.send(bytes.bytes()).await.unwrap();
    timeout(WAIT, arrived.notified()).await.unwrap();
    assert!(observer.frame_within(NO_FRAME).await.is_err());
    let read = rusqlite::Connection::open(rig.root.join("data").join(data::FILE)).unwrap();
    let count = || read.query_row("SELECT count(*) FROM record_items", [], |row| row.get::<_, i64>(0)).unwrap();
    assert_eq!(count(), 0);
    resume.send(false).unwrap();
    let Some(ServerFrame::Notice(notice)) = observer.frame().await else { panic!("record notice") };
    assert_eq!((notice.kind, notice.revision), (Kind::Record, 1));
    assert_eq!(count(), 1);
    assert_eq!(socket.head().await.status, 200);
    assert!(stranger.frame_within(NO_FRAME).await.is_err());
    assert_eq!(submit(&rig, 0, &request).await.revision, 1);
    assert!(observer.frame_within(NO_FRAME).await.is_err());

    let request = write(scope(&rig, 0), 2, SECOND, pin("rolled-back", Some(0)));
    let bytes = account::encode(&request).unwrap();
    let mut socket = post_head(&rig, 0, WRITE, bytes.bytes().len()).await;
    armed.store(true, Ordering::Relaxed);
    socket.send(bytes.bytes()).await.unwrap();
    timeout(WAIT, arrived.notified()).await.unwrap();
    resume.send(true).unwrap();
    assert_eq!(socket.head().await.status, 503);
    assert!(observer.frame_within(NO_FRAME).await.is_err());
    assert_eq!(count(), 1);
    assert_eq!(submit(&rig, 0, &request).await.revision, 2);
    assert!(matches!(observer.frame().await, Some(ServerFrame::Notice(n)) if n.revision == 2));
}

fn start(id: u16, song: &str, at_ms: u64) -> Placed {
    let mut bytes = [0; 16];
    bytes[..2].copy_from_slice(&id.to_be_bytes());
    events::Record::new(EventId::from_bytes(bytes), at_ms, events::Kind::Start {
        genres: Vec::new(),
        song_id: song.into(), title: "A made-up title".into(), artist: "A made-up artist".into(),
        album: "A made-up album".into(), from: PlayedFrom::Album { id: "fixture".into() },
        began: Began::PressedHere, sound: Sound::Streamed, position_ms: 0,
    }).unwrap().place(u64::from(id)).unwrap()
}

async fn send_events(rig: &Rig, who: usize, life: u64, events: &[Placed]) -> (events::BatchAnswer, Receipt) {
    let batch = events::Batch::prefix(request_head(), life, events, events::BATCH_BYTES).unwrap();
    assert_eq!(batch.events().len(), events.len());
    let bytes = batch.write().unwrap();
    let (status, body) = post(rig, who, events::SEND_PATH, bytes.bytes()).await;
    done(account::read_reply(status, &body).unwrap())
}

async fn history_grant(rig: &Rig, who: usize, request_id: RequestId) -> DeleteListeningData {
    let who = &rig.devices[who];
    let (id, device) = (who.account, who.device);
    let hash = Fingerprint::of(who.bearer.expose_bytes());
    rig.accounts.desk.ask(move |keeper| {
        let mut account = keeper.load(id.get()).unwrap();
        let target_revision = account.state().revision;
        let bearer = Bearer { device, hash: &hash, grant: None };
        let expected = Fingerprint::from_bytes([23; 32]);
        let intent = GrantIntent { change: LeaveFor::DeleteHistory, request_id };
        let checked = account.request(0, keeper.clock(NOW), |turn| {
            turn.check_leave(bearer, intent, expected.clone())
        }).apply(|effects| keeper.persist(effects, &[], NOW)).unwrap().unwrap();
        let checked = checked.check(expected, keeper.clock(NOW)).unwrap();
        let grant = GrantSecret::from_bytes([17; 32]);
        account.request(0, keeper.clock(NOW), |turn| turn.grant_leave(checked, &grant))
            .apply(|effects| keeper.persist(effects, &[], NOW)).unwrap().unwrap();
        DeleteListeningData {
            head: request_head(), request_id, change: DeleteListeningDataTarget { account: id, target_revision }, grant,
        }
    }).await.unwrap()
}

async fn change_account(rig: &Rig, who: usize, change: impl FnOnce(&mut nexus_core::nexus::kept::AccountState) + Send + 'static) {
    let id = rig.devices[who].account;
    rig.accounts.desk.ask(move |keeper| {
        let loaded = keeper.load(id.get()).unwrap();
        let mut rows = loaded.rows();
        let mut apart = loaded.apart();
        change(&mut rows.account);
        apart.account = rows.account.clone();
        let effects = Effects {
            high_water: NOW,
            updates: vec![Update { apart_first: apart.clone(), data: rows, change: DataChange::Keep,
                music: None, apart_last: apart }],
        };
        keeper.persist(&effects, &[], NOW).unwrap();
    }).await.unwrap();
}

async fn recent_notice(line: &mut Wire, revision: u64) {
    assert!(matches!(line.frame().await, Some(ServerFrame::Notice(n))
        if n.kind == Kind::Recent && n.revision == revision));
}

#[tokio::test]
async fn recent_is_current_life_only_and_projects_committed_starts_across_devices() {
    let (rig, clock) = rig("record-recent", &[2, 1]).await;
    let (mut observer, ready) = rig.open(0).await;
    let (mut stranger, _) = rig.open(2).await;
    let (empty, _) = recent(&rig, 0, None).await;
    assert!(empty.starts.is_empty());
    assert_eq!(empty.revision, ready.revisions.recent);

    let (accepted, receipt) = send_events(&rig, 0, 0, &[
        start(1, "railway", NOW - 3),
        start(2, "zenith", NOW - 2),
        start(3, "alder", NOW - 2),
        start(4, "railway", NOW),
    ]).await;
    assert!(accepted.answers().iter().all(|a| a.outcome == events::Outcome::Taken));
    recent_notice(&mut observer, receipt.stamp.change).await;

    let repeats: Vec<_> = (10..140).map(|n| start(n, "railway", NOW + u64::from(n))).collect();
    let (_, receipt) = send_events(&rig, 1, 0, &repeats).await;
    recent_notice(&mut observer, receipt.stamp.change).await;
    send_events(&rig, 1, 0, &repeats).await;
    assert!(observer.frame_within(NO_FRAME).await.is_err());

    let (view, _) = recent(&rig, 1, None).await;
    let expected = [
        ("railway", NOW + 139), ("alder", NOW - 2), ("zenith", NOW - 2), ("railway", NOW - 3),
    ].map(|(song, at_ms)| Start { song: song.into(), at_ms });
    assert_eq!(view.starts, expected);
    assert_eq!(recent(&rig, 0, Some(view.revision)).await.0, view);
    assert!(recent(&rig, 2, Some(view.revision)).await.0.starts.is_empty());
    assert!(stranger.frame_within(NO_FRAME).await.is_err());

    // A fresh read checks the session but leaves SQLite unchanged even when the
    // session would be due for its normal hourly activity touch.
    let db = rusqlite::Connection::open(rig.root.join("data").join(data::FILE)).unwrap();
    let changes = || db.query_row("SELECT changes FROM meta", [], |row| row.get::<_, i64>(0)).unwrap();
    let starts = || db.query_row("SELECT count(*) FROM listening_events", [], |row| row.get::<_, i64>(0)).unwrap();
    let before = changes();
    clock.fetch_add(2 * 60 * 60 * 1000, Ordering::Relaxed);
    assert_eq!(recent(&rig, 1, None).await.0.revision, u64::try_from(before).unwrap());
    assert_eq!(changes(), before);
    clock.store(NOW, Ordering::Relaxed);

    let request = history_grant(&rig, 0, RequestId::new(30).unwrap()).await;
    let (status, bytes) = post(&rig, 0, account::DELETE_LISTENING_DATA, account::encode(&request).unwrap().bytes()).await;
    let (_, deleted): (SignedOut, _) = done(account::read_reply(status, &bytes).unwrap());
    assert_eq!(deleted.stamp.life, 1);
    recent_notice(&mut observer, deleted.stamp.change).await;
    // S22: the earlier life's rows go in bounded turns after the answer (reads already show
    // none of them, below); within moments they are gone.
    let gone = std::time::Instant::now();
    while starts() != 0 && gone.elapsed() < std::time::Duration::from_secs(5) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(starts(), 0);
    let (empty, stamp) = recent(&rig, 1, Some(view.revision)).await;
    assert!(empty.starts.is_empty());
    assert_eq!(stamp.stamp.life, 1);

    let (late, stamp) = send_events(&rig, 1, 0, &[start(150, "late", NOW + 140)]).await;
    assert!(late.answers().is_empty());
    assert_eq!(stamp.stamp.life, 1);
    assert!(observer.frame_within(NO_FRAME).await.is_err());
    let new: Vec<_> = (160..270).map(|n| start(n, &format!("fresh-{n}"), NOW + u64::from(n))).collect();
    let (_, receipt) = send_events(&rig, 1, 1, &new).await;
    recent_notice(&mut observer, receipt.stamp.change).await;
    let (fresh, stamp) = recent(&rig, 0, Some(empty.revision)).await;
    assert_eq!(fresh.starts.len(), 100);
    assert_eq!(fresh.starts.first().unwrap().song, "fresh-269");
    assert_eq!(fresh.starts.last().unwrap().song, "fresh-170");
    assert_eq!(stamp.stamp.life, 1);

    let req = account::encode(&RecentRequest { head: request_head(), cursor: None }).unwrap();
    change_account(&rig, 0, |account| account.history_held = true).await;
    let (status, body) = post(&rig, 0, RECENT, req.bytes()).await;
    assert!(matches!(account::read_reply::<RecentPage>(status, &body).unwrap(),
        Reply::Refused(Refusal::NotAllowed(NotAllowed::Denied))));
    change_account(&rig, 0, |account| {
        account.history_held = false;
        account.status = Status::Off;
    }).await;
    let (status, body) = post(&rig, 0, RECENT, req.bytes()).await;
    assert!(matches!(account::read_reply::<RecentPage>(status, &body).unwrap(), Reply::Refused(_)));
    assert!(starts() > 0);
}

#[tokio::test]
async fn sharing_routes_and_capability_follow_the_live_switch() {
    for (name, config) in [
        ("sharing-off", None),
        ("sharing-on", Some((8, nexus_music_server::record::revisions as nexus_music_server::live::ReadRevisions))),
    ] {
        let rig = Rig::configured(name, &[1], false, Arc::new(|| NOW), config, DATA_BUDGET_DEFAULT).await;
        let mut socket = Wire::connect(rig.at, None).await;
        let head = socket.request("GET /nexus/api/hello HTTP/1.1\r\nHost: fixture.invalid\r\nX-Nexus-Scheme: https\r\nConnection: close\r\n\r\n").await;
        assert_eq!(head.status, 200);
        let body: Value = serde_json::from_slice(&socket.body(&head).await).unwrap();
        assert_eq!(body["has"].as_array().unwrap().iter().any(|has| has == line::HAS_LIVE), config.is_some());

        if config.is_some() {
            let (_line, _) = rig.open(0).await;
            let answer = submit(&rig, 0, &write(scope(&rig, 0), 1, SECOND, pin("after-cut", Some(0)))).await;
            assert!(matches!(answer.outcome, Outcome::Winner(_)));
            assert_eq!(read(&rig, 0, Cursor::Start(None)).await.rows.len(), 1);
            assert!(recent(&rig, 0, None).await.0.starts.is_empty());
        } else {
            let (unknown, unknown_body) = rig.post("/nexus/api/missing", Some(&rig.devices[0].bearer), b"{}").await;
            assert_eq!(unknown.status, 405);
            for path in [READ, WRITE, RECENT] {
                let (answer, body) = rig.post(path, Some(&rig.devices[0].bearer), b"{}").await;
                assert_eq!((answer.status, body), (unknown.status, unknown_body.clone()));
            }
            let mut socket = Wire::connect(rig.at, None).await;
            assert_eq!(socket.request(&opening(&rig.devices[0].bearer)).await.status, 404);
        }
    }
}

#[tokio::test]
async fn a_full_data_budget_blocks_fresh_numbers_and_preserves_saved_answers() {
    const BUDGET: u64 = 1024 * 1024;
    let rig = Rig::configured("record-budget", &[1], false, Arc::new(|| NOW),
        Some((8, nexus_music_server::record::revisions)), BUDGET).await;
    let scope = scope(&rig, 0);
    let first = write(scope, 1, SECOND, pin("kept", Some(1)));
    let saved = submit(&rig, 0, &first).await;
    let fresh = write(scope, 2, SECOND, pin("waiting", Some(2)));
    let mut skewed = write(scope, 3, SECOND, pin("skewed", Some(3)));
    skewed.sent_at += 301;

    rig.accounts.desk.ask(|keeper| {
        keeper.write_data(NOW, |tx| {
            tx.execute_batch(
                "CREATE TABLE budget_fixture (padding BLOB);
                 INSERT INTO budget_fixture VALUES (zeroblob(1048576));",
            )?;
            assert!(nexus_music_server::events::data_bytes(tx)? >= BUDGET);
            Ok(((), true))
        }).unwrap();
    }).await.unwrap();

    for request in [&fresh, &skewed] {
        let bytes = account::encode(request).unwrap();
        let (status, body) = post(&rig, 0, WRITE, bytes.bytes()).await;
        assert!(matches!(account::read_reply::<WriteAnswer>(status, &body).unwrap(),
            Reply::Refused(Refusal::NotDealtWith)));
    }
    assert_eq!(submit(&rig, 0, &first).await, saved);
    let conflict = submit(&rig, 0, &write(scope, 1, SECOND, pin("conflict", Some(1)))).await;
    assert_eq!(conflict.outcome, Outcome::Refused(Refused::ConflictingReuse));
    assert_eq!((conflict.floor, conflict.revision), (1, 1));
    assert_eq!(read(&rig, 0, Cursor::Start(None)).await.rows.len(), 1);

    rig.accounts.desk.ask(|keeper| {
        keeper.write_data(NOW, |tx| {
            tx.execute_batch("DROP TABLE budget_fixture")?;
            assert!(nexus_music_server::events::data_bytes(tx)? < BUDGET);
            Ok(((), true))
        }).unwrap();
    }).await.unwrap();

    let written = submit(&rig, 0, &fresh).await;
    assert!(matches!(written.outcome, Outcome::Winner(_)));
    assert_eq!((written.floor, written.revision), (2, 2));
}

#[tokio::test]
async fn recent_limits_the_rows_before_collapsing_a_large_repeat_run() {
    let (rig, _) = rig("recent-scan-bound", &[1]).await;
    let owner = scope(&rig, 0);
    let repeats = 10_100;
    rig.accounts.desk.ask(move |keeper| {
        keeper.write_data(NOW, |tx| {
            let mut insert = tx.prepare(
                "INSERT INTO listening_events(account, device, event_id, at_ms, is_start, line)
                 VALUES (?1, ?2, ?3, ?4, 1, ?5)",
            )?;
            for id in 1..=repeats + 1 {
                let (song, time) = if id == 1 { ("older", NOW - 1) } else { ("repeat", NOW) };
                let event = start(id, song, time);
                insert.execute(rusqlite::params![
                    owner.account.get() as i64, owner.device.get() as i64,
                    event.record().id().to_hex(), time as i64,
                    String::from_utf8(event.line().unwrap()).unwrap(),
                ])?;
            }
            Ok(((), true))
        }).unwrap();
    }).await.unwrap();
    assert_eq!(recent(&rig, 0, None).await.0.starts, [Start { song: "repeat".into(), at_ms: NOW }]);

    send_events(&rig, 0, 0, &[start(repeats + 2, "newest", NOW + 1)]).await;
    assert_eq!(recent(&rig, 0, None).await.0.starts, [
        Start { song: "newest".into(), at_ms: NOW + 1 },
        Start { song: "repeat".into(), at_ms: NOW },
    ]);
}
