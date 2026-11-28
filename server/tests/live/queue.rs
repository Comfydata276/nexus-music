//! Queue sharing over the real HTTP and WebSocket listener, against real SQLite.

use super::*;
use std::sync::{Mutex, atomic::{AtomicU64, Ordering}};

use nexus_core::nexus::{
    account::Receipt,
    queue::{Outcome, ReadAnswer, ReadRequest, SaveAnswer, Sound, TimeRange, View},
    write::Scope,
};
use nexus_music_server::store::crash;
use serde_json::{Value, json};

const READ: &str = line::SharingPost::Read(Kind::Queue).path();
const SAVE: &str = line::SharingPost::QueueSave.path();
const AT: i64 = (NOW / 1000) as i64;

fn clock() -> (Arc<AtomicU64>, Clock) {
    let time = Arc::new(AtomicU64::new(NOW));
    let reading = time.clone();
    (time, Arc::new(move || reading.load(Ordering::SeqCst)))
}

fn advance(time: &AtomicU64, seconds: u64) {
    time.store(NOW + seconds * 1000, Ordering::SeqCst);
}

fn read_body() -> account::WireBody {
    account::encode(&ReadRequest { head: request_head(), clock: None }).unwrap()
}

async fn current(rig: &Rig, index: usize) -> View {
    let (head, body) = rig.post(READ, Some(&rig.devices[index].bearer), read_body().bytes()).await;
    let Reply::Done { result, receipt } = account::read_reply::<ReadAnswer>(head.status, &body).unwrap()
        else { panic!("expected a stamped queue read") };
    assert_eq!(receipt.stamp.account, rig.devices[index].account);
    result.current
}

struct Save<'a> {
    rig: &'a Rig,
    sender: usize,
    body: Value,
}

impl<'a> Save<'a> {
    fn new(rig: &'a Rig, sender: usize, number: u64, observed_revision: u64, second: i64) -> Self {
        let device = &rig.devices[sender];
        let scope = Scope { backend: rig.accounts.backend, account: device.account, device: device.device, restore: 0 };
        let song = format!("fern-{sender}-{number}");
        let body = json!({
            "head": request_head(), "write": {"scope": scope, "number": number, "payload": {
                "queue": {"ids": [song], "current": song, "index": 0, "position_ms": 0, "queued": 0, "context": "Fixture"},
                "observed_revision": observed_revision, "claimed_at": AT + second, "captured_at": AT + second,
                "sounding": false, "place": null
            }},
            "sent_at": AT + second, "clock": {"min_offset": 0, "max_offset": 0, "age_seconds": 0}
        });
        Self { rig, sender, body }
    }

    fn sounded(mut self, place: Option<PlaceId>) -> Self {
        self.body["write"]["payload"]["sounding"] = json!(true);
        self.body["write"]["payload"]["place"] = json!(place);
        self
    }

    fn claimed(mut self, second: i64) -> Self {
        self.body["write"]["payload"]["claimed_at"] = json!(AT + second);
        self
    }

    fn bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&self.body).unwrap()
    }

    async fn run(&self) -> SaveAnswer {
        let (head, body) = self.rig.post(SAVE, Some(&self.rig.devices[self.sender].bearer), &self.bytes()).await;
        let (result, receipt) = saved(&head, &body);
        assert_eq!(receipt.stamp.account, self.rig.devices[self.sender].account);
        let request: queue::SaveRequest = account::read(&self.bytes()).unwrap();
        assert_eq!(result.identity, request.write.identity().unwrap());
        assert_eq!(result.floor, result.identity.number.get());
        result
    }
}

fn saved(head: &HttpHead, body: &[u8]) -> (SaveAnswer, Receipt) {
    let Reply::Done { result, receipt } = account::read_reply::<SaveAnswer>(head.status, body).unwrap()
        else { panic!("expected a stamped save disposition") };
    (result, receipt)
}

fn say(rig: &Rig, result: &SaveAnswer, winner: usize, revision: u64) {
    assert_eq!(result.authority_device(), Some(rig.devices[winner].device));
    assert_eq!(result.revision, revision);
}

#[tokio::test]
async fn five_authority_rows_three_devices_and_a_minute_late_capture() {
    let (time, read_clock) = clock();
    let rig = Rig::with_clock("queue-table", Some(3), &[3], false, read_clock).await;
    let (_line_a, a) = rig.open(0).await;
    let (_line_b, b) = rig.open(1).await;

    say(&rig, &Save::new(&rig, 2, 1, 0, 0).run().await, 2, 1);
    advance(&time, 1);
    // Row 1: a lone sounding device takes over even with an earlier revision.
    say(&rig, &Save::new(&rig, 0, 1, 0, 1).sounded(Some(a.place)).run().await, 0, 2);
    advance(&time, 2);
    // Row 2: a newer sounding choice takes over while the first still sounds.
    say(&rig, &Save::new(&rig, 1, 1, 0, 2).sounded(Some(b.place)).run().await, 1, 3);
    advance(&time, 3);
    let older = Save::new(&rig, 0, 2, 3, 3).claimed(1).sounded(Some(a.place)).run().await;
    say(&rig, &older, 1, 3);
    let tied = Save::new(&rig, 0, 3, 3, 3).claimed(2).sounded(Some(a.place)).run().await;
    say(&rig, &tied, 1, 3);

    advance(&time, 4);
    // Row 3: a fresh quiet choice loses even after seeing the current revision.
    let lost = Save::new(&rig, 2, 2, 3, 4).run().await;
    assert_eq!(lost.outcome, Outcome::Other {
        device: rig.devices[1].device,
        claimed_at: TimeRange { earliest: AT + 2, latest: AT + 2 },
        saved_at: AT + 2,
    });
    say(&rig, &lost, 1, 3);
    let pulled = current(&rig, 2).await;
    assert_eq!(pulled.revision, lost.revision);
    assert_eq!(pulled.sound, Sound::Now);
    assert_eq!(pulled.authority.unwrap().queue.current(), "fern-1-1");

    advance(&time, 5);
    say(&rig, &Save::new(&rig, 1, 2, 3, 5).claimed(2).run().await, 1, 4);
    assert_eq!(current(&rig, 2).await.sound, Sound::Unknown);
    // Row 4: a quiet choice that saw the quiet authority wins, even with an older claim time.
    advance(&time, 6);
    say(&rig, &Save::new(&rig, 2, 3, 4, 6).claimed(1).run().await, 2, 5);

    advance(&time, 7);
    // Row 5: a stale choice ties the authority and loses. A definitely later
    // quiet choice wins, though it still carries the revision seen at its press.
    say(&rig, &Save::new(&rig, 0, 4, 4, 7).claimed(1).run().await, 2, 5);
    say(&rig, &Save::new(&rig, 1, 3, 4, 7).claimed(3).run().await, 1, 6);
    say(&rig, &Save::new(&rig, 2, 4, 4, 7).claimed(2).run().await, 1, 6);

    advance(&time, 70);
    let mut late = Save::new(&rig, 0, 5, 5, 10).sounded(Some(a.place));
    late.body["sent_at"] = json!(AT + 70);
    assert_eq!(late.run().await.outcome, Outcome::Refused(queue::Refused::Late));
    let view = current(&rig, 2).await;
    assert_eq!(view.revision, 6);
    assert_eq!(view.authority.unwrap().queue.current(), "fern-1-3");
}

#[tokio::test]
async fn http_only_sound_expires_at_ninety_seconds_and_a_replay_does_not_refresh_it() {
    let (time, read_clock) = clock();
    let rig = Rig::with_clock("queue-http-only", Some(2), &[3], false, read_clock).await;
    let mut original = Save::new(&rig, 0, 1, 0, 0).sounded(None);
    let accepted = original.run().await;
    say(&rig, &accepted, 0, 1);
    advance(&time, 89);
    original.body["clock"] = Value::Null;
    original.body["sent_at"] = json!(AT + 89);
    assert_eq!(original.run().await, accepted);
    let last_fresh_second = current(&rig, 2).await;
    assert_eq!(last_fresh_second.sound, Sound::Now);
    assert_eq!(last_fresh_second.authority.unwrap().saved_at, AT);
    say(&rig, &Save::new(&rig, 1, 1, 1, 89).run().await, 0, 1);

    advance(&time, 90);
    let expired = current(&rig, 2).await;
    assert_eq!((expired.revision, expired.sound), (1, Sound::WasSounding));
    say(&rig, &Save::new(&rig, 1, 2, 1, 90).run().await, 1, 2);
    assert_eq!(current(&rig, 2).await.authority.unwrap().device, rig.devices[1].device);
}

#[tokio::test]
async fn a_backward_wall_clock_step_does_not_drop_fresh_sound() {
    let (time, read_clock) = clock();
    let rig = Rig::with_clock("queue-clock-back", Some(2), &[3], false, read_clock).await;
    advance(&time, 120);
    assert_eq!(current(&rig, 2).await.revision, 0);

    advance(&time, 0);
    let (head, _) = rig.post(READ, Some(&rig.devices[0].bearer), read_body().bytes()).await;
    assert_eq!(response_time(&head), Some(NOW + 120_000));
    let report = json!({"min_offset": 120, "max_offset": 120, "age_seconds": 0});
    let mut sounding = Save::new(&rig, 0, 1, 0, 0).sounded(None);
    sounding.body["clock"] = report.clone();
    let saved = sounding.run().await;
    say(&rig, &saved, 0, 1);
    let view = current(&rig, 2).await;
    assert_eq!(view.sound, Sound::Now);
    assert_eq!(view.authority.unwrap().saved_at, AT + 120);

    let mut quiet = Save::new(&rig, 1, 1, 1, 0);
    quiet.body["clock"] = report;
    say(&rig, &quiet.run().await, 0, 1);
}

#[tokio::test]
async fn placed_sound_needs_the_current_place_and_ends_on_close_or_replacement() {
    let rig = Rig::new("queue-places", 2, &[2], false).await;
    say(&rig, &Save::new(&rig, 0, 1, 0, 0).sounded(None).run().await, 0, 1);
    let (_old, old) = rig.open(0).await;
    let opened = current(&rig, 1).await;
    assert_eq!((opened.revision, opened.sound), (1, Sound::WasSounding));
    Save::new(&rig, 0, 2, 1, 0).sounded(None).run().await;
    assert_eq!(current(&rig, 1).await.sound, Sound::Unknown);
    Save::new(&rig, 0, 3, 2, 0).sounded(Some(old.place)).run().await;
    assert_eq!(current(&rig, 1).await.sound, Sound::Now);

    let (mut replacement, live) = rig.open(0).await;
    assert_ne!(old.place, live.place);
    assert_eq!(current(&rig, 1).await.sound, Sound::WasSounding);
    Save::new(&rig, 0, 4, 3, 0).sounded(Some(old.place)).run().await;
    assert_eq!(current(&rig, 1).await.sound, Sound::Unknown);
    Save::new(&rig, 0, 5, 4, 0).sounded(Some(live.place)).run().await;
    assert_eq!(current(&rig, 1).await.sound, Sound::Now);
    replacement.masked(0x88, &[]).await.unwrap();
    timeout(WAIT, async {
        while rig.registry().is_current(rig.devices[0].account, rig.devices[0].device, live.place) {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let closed = current(&rig, 1).await;
    assert_eq!((closed.revision, closed.sound), (5, Sound::WasSounding));
}

#[tokio::test]
async fn one_queue_save_per_session_allows_other_sessions_and_later_receipt_replay() {
    let rig = Rig::new("queue-concurrent", 2, &[2, 1], false).await;
    let (mut observer, _) = rig.open(1).await;
    let original = Save::new(&rig, 0, 1, 0, 0);
    let body = original.bytes();
    let mut first = admitted_body(&rig, 0, body.len()).await;
    // Refuse the competing save before it sends a body, even on the same number.
    let mut second = Wire::connect(rig.at, None).await;
    let head = second.request(&post_head(SAVE, &rig.devices[0].bearer, body.len())).await;
    let refused = second.body(&head).await;
    assert_eq!(account::read_reply::<SaveAnswer>(head.status, &refused).unwrap(),
        Reply::Refused(Refusal::Busy { retry_after_seconds: None }));
    say(&rig, &Save::new(&rig, 2, 1, 0, 0).run().await, 2, 1);

    first.send(&body).await.unwrap();
    let head = first.head().await;
    let (accepted, _) = saved(&head, &first.body(&head).await);
    assert_eq!(original.run().await, accepted);
    say(&rig, &accepted, 0, 1);
    assert!(matches!(observer.frame().await, Some(ServerFrame::Notice(n)) if n.kind == Kind::Queue && n.revision == 1));
    let mut different = Save::new(&rig, 0, 1, 0, 0);
    different.body["write"]["payload"]["queue"]["position_ms"] = json!(123);
    assert_eq!(different.run().await.outcome, Outcome::Refused(queue::Refused::ConflictingReuse));
    assert!(observer.frame_within(NO_FRAME).await.is_err());
    assert_eq!(current(&rig, 1).await.authority.unwrap().queue.position_ms(), 0);
    let account = i64::try_from(rig.devices[0].account.get()).unwrap();
    rig.accounts.desk.ask(move |keeper| {
        let row_count: i64 = keeper.data().connection().query_row(
            "SELECT count(*) FROM sharing_receipts WHERE account = ?1", [account], |row| row.get(0),
        ).unwrap();
        assert_eq!(row_count, 1);
    }).await.unwrap();
}

#[tokio::test]
async fn capture_age_and_saved_time_use_complete_body_ingress_even_with_a_wait_for_the_writer() {
    let time = Arc::new(AtomicU64::new(NOW));
    let (sampled, mut sample) = tokio::sync::mpsc::unbounded_channel();
    let read_clock: Clock = {
        let time = time.clone();
        Arc::new(move || {
            let now = time.load(Ordering::SeqCst);
            if std::thread::current().name() != Some("nexus-writer") {
                let _ = sampled.send(now);
            }
            now
        })
    };
    let rig = Rig::with_clock("queue-ingress", Some(2), &[2], false, read_clock).await;
    let (entered, held) = tokio::sync::oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let accounts = rig.accounts.clone();
    let blocker = tokio::spawn(async move {
        accounts.desk.ask(move |_| {
            entered.send(()).unwrap();
            resume.recv_timeout(WAIT).unwrap();
        }).await.unwrap();
    });
    timeout(WAIT, held).await.unwrap().unwrap();
    let request = Save::new(&rig, 0, 1, 0, 0).bytes();
    let mut wire = admitted_body(&rig, 0, request.len()).await;
    advance(&time, 20);
    wire.send(&request).await.unwrap();
    assert_eq!(timeout(WAIT, sample.recv()).await.unwrap(), Some(NOW + 20_000));
    advance(&time, 70);
    release.send(()).unwrap();
    blocker.await.unwrap();
    let head = wire.head().await;
    let bytes = wire.body(&head).await;
    let (result, _) = saved(&head, &bytes);
    assert!(matches!(result.outcome, Outcome::Mine { saved_at, .. } if saved_at == AT + 20));
    assert_eq!(current(&rig, 1).await.authority.unwrap().saved_at, AT + 20);
}

fn post_head(path: &str, bearer: &Session, length: usize) -> String {
    format!("POST {path} HTTP/1.1\r\nHost: fixture.invalid\r\nX-Nexus-Scheme: https\r\nAuthorization: {}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n", bearer.authorization().as_str())
}

async fn admitted_body(rig: &Rig, sender: usize, length: usize) -> Wire {
    let wait_for_slots = |count| async move {
        timeout(WAIT, async {
            while rig.shell.serving() != count {
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
    };
    wait_for_slots(0).await;
    let mut wire = Wire::connect(rig.at, None).await;
    let head = post_head(SAVE, &rig.devices[sender].bearer, length);
    wire.send(head.as_bytes()).await.unwrap();
    // The listener has checked admission and taken a work slot for this head.
    wait_for_slots(1).await;
    wire
}

#[tokio::test]
async fn other_accounts_page_sessions_and_ended_sessions_cannot_read_or_save() {
    let rig = Rig::new("queue-auth", 5, &[4, 1], false).await;
    say(&rig, &Save::new(&rig, 0, 1, 0, 0).run().await, 0, 1);
    let other = current(&rig, 4).await;
    assert_eq!((other.revision, other.authority), (0, None));
    // Try binding the caller's bearer to another account's exact stored identity.
    let (head, body) = rig.post(SAVE, Some(&rig.devices[4].bearer), &Save::new(&rig, 0, 2, 1, 0).bytes()).await;
    assert_eq!(account::read_reply::<SaveAnswer>(head.status, &body).unwrap(), Reply::Refused(Refusal::NotAllowed(NotAllowed::Denied)));
    // queue-read has no selector for a device or an account.
    let forged = serde_json::to_vec(&json!({"head": request_head(), "clock": null, "account": rig.devices[0].account})).unwrap();
    let (head, body) = rig.post(READ, Some(&rig.devices[4].bearer), &forged).await;
    assert_eq!(account::read_reply::<ReadAnswer>(head.status, &body).unwrap(), Reply::Refused(Refusal::Malformed));

    for path in [READ, SAVE] {
        let mut line = Wire::connect(rig.at, None).await;
        let denied = line.request(&post_head(path, &rig.devices[3].bearer, 1)).await;
        let body = line.body(&denied).await;
        assert_eq!(account::read_reply::<ReadAnswer>(denied.status, &body).unwrap(), Reply::Refused(Refusal::NotAllowed(NotAllowed::Denied)));
    }

    let request = Save::new(&rig, 1, 1, 1, 0).bytes();
    let mut connection = admitted_body(&rig, 1, request.len()).await;
    rig.force_out(2, 1).await;
    connection.send(&request).await.unwrap();
    let head = connection.head().await;
    let bytes = connection.body(&head).await;
    assert_eq!(account::read_reply::<SaveAnswer>(head.status, &bytes).unwrap(), Reply::Refused(Refusal::NotSignedIn(NotSignedIn::SessionEnded)));
    assert_eq!(current(&rig, 2).await.revision, 1);
}

#[tokio::test]
async fn notices_only_follow_commits_including_when_the_commit_loses_its_answer() {
    let rig = Rig::new("queue-commit", 3, &[2, 1], false).await;
    let (mut observer, ready) = rig.open(1).await;
    let (mut outsider, _) = rig.open(2).await;
    assert_eq!(ready.revisions.queue, 0);
    let writer = rig.accounts.desk.ask(|_| std::thread::current().id()).await.unwrap();
    let (reached, mut waiting) = tokio::sync::mpsc::unbounded_channel();
    let (release, resumed) = std::sync::mpsc::channel();
    let resumed = Mutex::new(resumed);
    assert!(crash::set(Box::new(move |point| {
        if std::thread::current().id() == writer && matches!(point, "data: before commit" | "data: committed")
            && reached.send(point).is_ok()
        {
            return resumed.lock().unwrap().recv_timeout(WAIT).unwrap();
        }
        false
    })));

    let request = Save::new(&rig, 0, 1, 0, 0);
    let body = request.bytes();
    let mut attempt = admitted_body(&rig, 0, body.len()).await;
    attempt.send(&body).await.unwrap();
    assert_eq!(timeout(WAIT, waiting.recv()).await.unwrap(), Some("data: before commit"));
    assert!(observer.frame_within(NO_FRAME).await.is_err());
    let database = data::open_to_read(&data::place(&rig.root.join("data")), "queue fixture").unwrap();
    let committed_rows = || database.query_row("SELECT count(*) FROM queue_state", [], |row| row.get::<_, i64>(0)).unwrap();
    assert_eq!(committed_rows(), 0);
    release.send(true).unwrap(); // Fail before commit.
    let rejected = attempt.head().await;
    let body_received = attempt.body(&rejected).await;
    assert_eq!(account::read_reply::<SaveAnswer>(rejected.status, &body_received).unwrap(), Reply::Refused(Refusal::NotDealtWith));
    assert!(observer.frame_within(NO_FRAME).await.is_err());
    assert_eq!(committed_rows(), 0);

    let mut attempt = admitted_body(&rig, 0, body.len()).await;
    attempt.send(&body).await.unwrap();
    assert_eq!(timeout(WAIT, waiting.recv()).await.unwrap(), Some("data: before commit"));
    release.send(false).unwrap();
    assert_eq!(timeout(WAIT, waiting.recv()).await.unwrap(), Some("data: committed"));
    assert_eq!(committed_rows(), 1);
    drop(attempt); // The app receives no answer after the write committed.
    release.send(true).unwrap(); // Simulate the keeper returning an error after commit as well.
    assert!(matches!(observer.frame().await, Some(ServerFrame::Notice(n)) if n.kind == Kind::Queue && n.revision == 1));
    assert!(outsider.frame_within(NO_FRAME).await.is_err());
    let mut replay = request;
    replay.body["clock"] = Value::Null;
    assert_eq!(replay.run().await.outcome, Outcome::Mine {
        claimed_at: TimeRange { earliest: AT, latest: AT }, saved_at: AT,
    });
    assert_eq!(current(&rig, 1).await.revision, 1);
    assert!(observer.frame_within(NO_FRAME).await.is_err());
}

#[tokio::test]
async fn removing_the_authority_notifies_and_http_read_sees_the_committed_empty_queue() {
    let rig = Rig::new("queue-removal", 2, &[3], false).await;
    say(&rig, &Save::new(&rig, 0, 1, 0, 0).run().await, 0, 1);
    let (mut observer, ready) = rig.open(1).await;
    assert_eq!(ready.revisions.queue, 1);
    rig.force_out(1, 0).await;
    assert!(matches!(observer.frame().await, Some(ServerFrame::Notice(n)) if n.kind == Kind::Queue && n.revision == 2));
    let after = current(&rig, 2).await;
    assert_eq!((after.revision, after.authority, after.sound), (2, None, Sound::Unknown));
}

fn response_time(head: &HttpHead) -> Option<u64> {
    let mut values = head.text.lines().filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("x-nexus-time"))
        .map(|(_, value)| value.trim());
    let value = values.next()?;
    assert!(values.next().is_none());
    let millis: u64 = value.parse().expect("unsigned decimal Unix milliseconds");
    assert_eq!(value, millis.to_string());
    Some(millis)
}

#[tokio::test]
async fn queue_routes_and_hello_capability_follow_the_live_switch() {
    for (name, cap) in [("queue-gate-off", None), ("queue-gate-on", Some(2))] {
        let rig = Rig::with_clock(name, cap, &[2], false, Arc::new(|| NOW)).await;
        let mut wire = Wire::connect(rig.at, None).await;
        let head = wire.request("GET /nexus/api/hello HTTP/1.1\r\nHost: fixture.invalid\r\nX-Nexus-Scheme: https\r\n\r\n").await;
        assert_eq!(head.status, 200);
        let hello: Value = serde_json::from_slice(&wire.body(&head).await).unwrap();
        assert_eq!(hello["has"].as_array().unwrap().iter().any(|has| has == line::HAS_LIVE), cap.is_some());

        let save = Save::new(&rig, 0, 1, 0, 0);
        if cap.is_some() {
            say(&rig, &save.run().await, 0, 1);
            assert_eq!(current(&rig, 1).await.revision, 1);
            let (_line, ready) = rig.open(1).await;
            assert_eq!(ready.revisions.queue, 1);
        } else {
            let bearer = Some(&rig.devices[0].bearer);
            let (unknown, blank) = rig.post("/nexus/api/missing", bearer, b"{}").await;
            for (path, bytes) in [(READ, read_body().bytes().to_vec()), (SAVE, save.bytes())] {
                let (head, body) = rig.post(path, bearer, &bytes).await;
                assert_eq!((head.status, body), (unknown.status, blank.clone()));
            }
            let mut wire = Wire::connect(rig.at, None).await;
            assert_eq!(wire.request(&opening(&rig.devices[1].bearer)).await.status, 404);
        }
    }
}

#[tokio::test]
async fn a_full_data_budget_blocks_fresh_queue_numbers_but_preserves_replays() {
    const BUDGET: u64 = 1024 * 1024;
    let rig = Rig::configured("queue-budget", &[2], false, Arc::new(|| NOW), Some((2, revisions)), BUDGET).await;
    let first = Save::new(&rig, 0, 1, 0, 0);
    let saved = first.run().await;
    say(&rig, &saved, 0, 1);
    let fresh = Save::new(&rig, 0, 2, 1, 0);
    let (mut observer, _) = rig.open(1).await;

    rig.accounts.desk.ask(|keeper| {
        keeper.write_data(NOW, |tx| {
            tx.execute_batch("CREATE TABLE queue_budget_fixture (padding BLOB);
                INSERT INTO queue_budget_fixture VALUES (zeroblob(1048576));")?;
            assert!(nexus_music_server::events::data_bytes(tx)? >= BUDGET);
            Ok(((), true))
        }).unwrap();
    }).await.unwrap();
    let (head, body) = rig.post(SAVE, Some(&rig.devices[0].bearer), &fresh.bytes()).await;
    assert_eq!(account::read_reply::<SaveAnswer>(head.status, &body).unwrap(), Reply::Refused(Refusal::NotDealtWith));
    assert_eq!(first.run().await, saved);
    assert_eq!(current(&rig, 1).await.revision, 1);
    assert!(observer.frame_within(NO_FRAME).await.is_err());

    rig.accounts.desk.ask(|keeper| {
        keeper.write_data(NOW, |tx| {
            tx.execute_batch("DROP TABLE queue_budget_fixture")?;
            assert!(nexus_music_server::events::data_bytes(tx)? < BUDGET);
            Ok(((), true))
        }).unwrap();
    }).await.unwrap();
    say(&rig, &fresh.run().await, 0, 2);
    assert!(matches!(observer.frame().await, Some(ServerFrame::Notice(n)) if n.kind == Kind::Queue && n.revision == 2));
}

#[tokio::test]
async fn authenticated_replies_and_ready_opening_carry_the_server_clock_in_milliseconds() {
    let (now, clock) = clock();
    let rig = Rig::with_clock("queue-server-time", Some(2), &[2], false, clock).await;
    now.store(NOW + 123, Ordering::SeqCst);
    let mut socket = Wire::connect(rig.at, None).await;
    let head = socket.request(&opening(&rig.devices[1].bearer)).await;
    assert_eq!(head.status, 101);
    assert_eq!(response_time(&head), Some(NOW + 123));
    assert!(matches!(socket.frame().await, Some(ServerFrame::Ready(_))));

    now.store(NOW + 789, Ordering::SeqCst);
    let (head, _) = rig.post(READ, Some(&rig.devices[0].bearer), read_body().bytes()).await;
    assert_eq!(head.status, 200);
    assert_eq!(response_time(&head), Some(NOW + 789));

    let body = account::encode(&ListDevices { head: request_head(), after: None }).unwrap();
    let (head, _) = rig.post(account::LIST_DEVICES, Some(&rig.devices[0].bearer), body.bytes()).await;
    assert_eq!(head.status, 200);
    assert_eq!(response_time(&head), Some(NOW + 789));

    let (head, _) = rig.post(READ, None, read_body().bytes()).await;
    assert_eq!(head.status, 401);
    assert_eq!(response_time(&head), None);
}

#[tokio::test]
async fn bounds_strict_reading_and_stamps() {
    let rig = Rig::new("queue-wire", 2, &[2], false).await;
    let stamp_key = rig.accounts.desk.ask(|keeper| keeper.stamp_key()).await.unwrap();
    let (head, bytes) = rig.post(READ, Some(&rig.devices[0].bearer), read_body().bytes()).await;
    let Reply::Done { result, receipt } = account::read_reply::<ReadAnswer>(head.status, &bytes).unwrap()
        else { panic!("null clock can bootstrap a read") };
    assert_eq!(result.current.revision, 0);
    assert!(line::authentic_receipt(&stamp_key, &receipt));
    let stale_report = serde_json::to_vec(&json!({
        "head": request_head(), "clock": {"min_offset": -400, "max_offset": 400, "age_seconds": 400}
    })).unwrap();
    let (head, bytes) = rig.post(READ, Some(&rig.devices[0].bearer), &stale_report).await;
    assert!(matches!(account::read_reply::<ReadAnswer>(head.status, &bytes).unwrap(), Reply::Done { .. }));
    for malformed in [
        br#"{"head":{"speaks":[1,1],"restore":0},"clock":null,"clock":null}"#.as_slice(),
        b"\xff",
    ] {
        let (head, bytes) = rig.post(READ, Some(&rig.devices[0].bearer), malformed).await;
        assert_eq!(account::read_reply::<ReadAnswer>(head.status, &bytes).unwrap(), Reply::Refused(Refusal::Malformed));
    }
    for (path, ceiling) in [(READ, queue::READ_BYTES), (SAVE, queue::SAVE_BYTES)] {
        let mut wire = Wire::connect(rig.at, None).await;
        let head = wire.request(&post_head(path, &rig.devices[0].bearer, ceiling + 1)).await;
        assert_eq!((head.status, head.length), (413, 0));
    }
    let mut save = Save::new(&rig, 0, 1, 0, -3);
    save.body["clock"] = json!({"min_offset": 1, "max_offset": 3, "age_seconds": 5});
    let track = "\"".repeat(queue::MAX_ID_BYTES);
    save.body["write"]["payload"]["queue"] = json!({
        "ids": vec![track.clone(); 500], "current": track, "index": 50,
        "position_ms": 0, "queued": 449, "context": "Fixture"
    });
    assert!(save.bytes().len() < queue::SAVE_BYTES);
    let (head, bytes) = rig.post(SAVE, Some(&rig.devices[0].bearer), &save.bytes()).await;
    let (answer, receipt) = saved(&head, &bytes);
    assert!(bytes.len() < 1024);
    assert!(line::authentic_receipt(&stamp_key, &receipt));
    say(&rig, &answer, 0, 1);
    assert_eq!(answer.outcome, Outcome::Mine {
        claimed_at: TimeRange { earliest: AT - 2, latest: AT }, saved_at: AT,
    });
    let (head, bytes) = rig.post(READ, Some(&rig.devices[1].bearer), read_body().bytes()).await;
    assert!(bytes.len() > 250_000 && bytes.len() <= line::SharingPost::Read(Kind::Queue).reply_limit());
    let Reply::Done { result, receipt } = account::read_reply::<ReadAnswer>(head.status, &bytes).unwrap()
        else { panic!("maximum queue fits the read reply") };
    assert!(line::authentic_receipt(&stamp_key, &receipt));
    assert_eq!(result.current.authority.unwrap().queue.ids().len(), 500);
    let kept_bytes: i64 = rig.accounts.desk.ask(|keeper| {
        keeper.data().connection().query_row("SELECT length(saved) FROM device_queues", [], |row| row.get(0)).unwrap()
    }).await.unwrap();
    assert!(kept_bytes <= queue::SAVE_BYTES as i64);
    let mut no_sample = Save::new(&rig, 0, 2, 1, 0);
    no_sample.body["clock"] = Value::Null;
    assert_eq!(no_sample.run().await.outcome, Outcome::Refused(queue::Refused::Clock));
    assert_eq!(current(&rig, 1).await.revision, 1);
}
