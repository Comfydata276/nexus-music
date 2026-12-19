//! The history of a Jam, as the server keeps it and as its host reads it (`docs/JAMS.md`, "The
//! history"), over the real line, the real writer and the host's own calls.

use std::sync::atomic::{AtomicU64, Ordering};

use nexus_core::nexus::account::{DeleteListeningData, SignedOut};
use nexus_core::nexus::jam::app::{Note, Noted, Record};
use nexus_core::nexus::jam::history::past::{
    DELETE_PATH, Delete, Deleted, EVENTS_PAGE, JAMS_PAGE, LIST_PATH, List, ONE_PATH, One, PATHS, PEOPLE_PAGE, Past, Pasts, Told,
};
use nexus_core::nexus::jam::history::{Did, Gone, NOTICE};
use nexus_core::nexus::jam::ids::JamId;
use rusqlite::params;

use super::super::record::{change_account, history_grant};
use super::*;

const LINE: &str = "<p id=\"kept\" class=\"soft\">";

async fn rig(name: &str, groups: &[usize], budget: u64) -> (Rig, Arc<AtomicU64>) {
    let clock = Arc::new(AtomicU64::new(NOW));
    let time = clock.clone();
    let config = Config::with_jams(groups.iter().sum(), revisions, ORIGIN).unwrap();
    let rig = Rig::with_config(name, groups, false, Arc::new(move || time.load(Ordering::Relaxed)), Some(config), budget).await;
    (rig, clock)
}

/// A Jam that keeps a history, and its host.
async fn recorded(rig: &Rig, index: usize) -> (JamHost, Started) {
    let mut host = rig.open_jam(index).await;
    host.record = Some(NOTICE);
    let started = host.start().await;
    (host, started)
}

async fn called(rig: &Rig, who: usize, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let (head, body) = rig.post(path, Some(&rig.devices[who].bearer), body).await;
    (head.status, body)
}

fn done<T: std::fmt::Debug>(reply: Reply<T>) -> T {
    match reply {
        Reply::Done { result, .. } => result,
        other => panic!("expected done, not {other:?}"),
    }
}

async fn list(rig: &Rig, who: usize) -> Vec<Past> {
    let (mut all, mut after) = (Vec::new(), None);
    loop {
        let (status, body) = called(rig, who, LIST_PATH, account::encode(&List { head: request_head(), after }).unwrap().bytes()).await;
        let page: Pasts = done(account::read_reply(status, &body).unwrap());
        all.extend(page.jams.to_vec());
        after = page.next;
        if after.is_none() {
            return all;
        }
    }
}

async fn one(rig: &Rig, who: usize, jam: JamId, people: u64, events: u64) -> Told {
    let (status, body) = called(rig, who, ONE_PATH, account::encode(&One { head: request_head(), jam, people, events }).unwrap().bytes()).await;
    done(account::read_reply(status, &body).unwrap())
}

async fn delete(rig: &Rig, who: usize, jam: JamId) {
    let (status, body) = called(rig, who, DELETE_PATH, account::encode(&Delete { head: request_head(), jam }).unwrap().bytes()).await;
    let Deleted {} = done(account::read_reply(status, &body).unwrap());
}

/// The newest Jam once the writer has it as wanted.
async fn newest(rig: &Rig, who: usize, wanted: impl Fn(&Told) -> bool) -> Told {
    timeout(WAIT, async {
        loop {
            if let Some(past) = list(rig, who).await.first() {
                let told = one(rig, who, past.jam, 0, 0).await;
                if wanted(&told) {
                    return told;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("written")
}

/// How many rows there are in each of the three tables.
async fn rows(rig: &Rig) -> [i64; 3] {
    rig.accounts.desk.ask(|keeper| ["jams", "jam_people", "jam_events"].map(|table| {
        keeper.data().connection().query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0)).unwrap()
    })).await.unwrap()
}

/// All that was put before the writer by now is dealt with.
async fn written(rig: &Rig) {
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        rig.accounts.desk.ask(|_| ()).await.unwrap();
    }
}

fn note(what: Noted, number: u8, by: Option<u64>) -> Note {
    Note { what, pick: SongId::from_bytes([number; 16]), song: None, title: shown("River"), artist: shown("A band"), by, actor: None, before: None, after: None }
}

async fn notes(host: &mut JamHost, n: u64, notes: Vec<Note>) {
    let run = host.run();
    host.say(&FromHost::Record(Record { run, n, notes: Upto::new(notes).unwrap() })).await;
}

/// The host ends it, having noted so many things.
async fn end(host: &mut JamHost, noted: u64) {
    let run = host.run();
    assert!(matches!(host.ask(FromHost::End(EndRun { ask: 70, run, record: None, last: Some(noted) })).await, ToHost::Done(_)));
}

async fn page(rig: &Rig, run: &Started) -> String {
    let answer = raw(rig, &format!("GET /jam/{} HTTP/1.1\r\nHost: fixture.invalid:8443\r\nX-Nexus-Scheme: https\r\nConnection: close\r\n\r\n", run.link.invitation().to_hex())).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{}", answer.lines().next().unwrap());
    answer
}

#[tokio::test]
async fn an_evening_is_kept_and_its_host_reads_it() {
    let (rig, clock) = rig("jam-history", &[2, 1], DATA_BUDGET_DEFAULT).await;
    let (mut host, started) = recorded(&rig, 0).await;
    assert!(page(&rig, &started).await.contains(LINE));
    let on = newest(&rig, 0, |_| true).await.past.unwrap();
    assert_eq!((on.on, on.whole, on.started_ms, on.until_ms, on.people), (true, false, NOW, NOW, 0));

    // Each thing is put before the writer as it happens, with the server's clock and not the
    // host's: a minute apart here.
    let minute = |n: u64| clock.store(NOW + n * 60_000, Ordering::Relaxed);
    minute(1);
    let (sam, ann) = (Guest::join(&rig, &started, "Sam").await, Guest::join(&rig, &started, "Ann").await);
    minute(2);
    let apply = sam.ask_for(&mut host, 1, 5).await;
    applied(&mut host, &apply, 5).await;
    sam.view(|view| view.later.len() == 1).await;
    minute(3);
    notes(&mut host, 1, vec![Note { song: None, ..note(Noted::Played, 5, Some(1)) }]).await;
    newest(&rig, 0, |told| told.events.len() == 2).await;
    minute(4);
    sam.line.say(FromGuest::Leave(Default::default()));
    newest(&rig, 0, |told| told.people[0].gone.is_some()).await;
    minute(65);
    end(&mut host, 1).await;
    assert_eq!(ann.closed().await, Closing::Ended);

    // The other of the account's apps reads it too.
    let told = newest(&rig, 1, |told| told.past.as_ref().is_some_and(|past| past.whole)).await;
    let past = told.past.unwrap();
    assert_eq!((past.on, past.started_ms, past.until_ms, past.people, past.songs), (false, NOW, NOW + 65 * 60_000, 2, 1));
    let people: Vec<_> = told.people.iter().map(|one| (one.participant, one.name.as_str(), one.joined_ms - NOW, one.gone_ms.unwrap() - NOW, one.gone.unwrap())).collect();
    assert_eq!(people, [(1, "Sam", 60_000, 240_000, Gone::Left), (2, "Ann", 60_000, 65 * 60_000, Gone::Ended)]);
    let events: Vec<_> = told.events.iter().map(|done| (done.n, done.at_ms - NOW, done.what, done.actor, done.name.as_ref().map(|name| name.as_str().to_owned()), done.title.as_ref().unwrap().as_str().to_owned())).collect();
    assert_eq!(events, [
        (1, 120_000, Did::Added, Some(1), Some("Sam".into()), "River".into()),
        (2, 180_000, Did::Played, None, Some("Sam".into()), "River".into()),
    ]);
    assert!(!told.more);

    // Nobody else does: not another account, nor one that is not signed in.
    assert!(list(&rig, 2).await.is_empty());
    assert_eq!(one(&rig, 2, past.jam, 0, 0).await, Told { past: None, people: Upto::none(), events: Upto::none(), more: false });
    delete(&rig, 2, past.jam).await;
    assert_eq!(rows(&rig).await, [1, 2, 2]);
    for path in PATHS {
        assert_eq!(rig.post(path, None, b"{}").await.0.status, 401, "{path}");
        assert_eq!(rig.post(path, Some(&rig.devices[0].bearer), b"{}").await.0.status, 400, "{path}");
    }

    // And none of it is listening: no play is counted, and the recap has nothing of it.
    let listened: [i64; 2] = rig.accounts.desk.ask(|keeper| ["listening_events", "listening_totals"].map(|table| {
        keeper.data().connection().query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0)).unwrap()
    })).await.unwrap();
    assert_eq!(listened, [0, 0]);

    // Words that only a newer server knows, left by one that was gone back from: the rest of the
    // page is read as it was.
    rig.accounts.desk.ask(|keeper| keeper.write_data(NOW, |tx| {
        tx.execute("UPDATE jam_people SET gone = 'carried_off' WHERE participant = 1", params![])?;
        tx.execute("UPDATE jam_events SET what = 'danced' WHERE n = 1", params![])?;
        Ok(((), true))
    }).unwrap()).await.unwrap();
    let told = one(&rig, 0, past.jam, 0, 0).await;
    assert_eq!(told.people.iter().map(|one| one.gone.unwrap()).collect::<Vec<_>>(), [Gone::Other, Gone::Ended]);
    assert_eq!(told.events.iter().map(|done| done.what).collect::<Vec<_>>(), [Did::Other, Did::Played]);

    delete(&rig, 0, past.jam).await;
    delete(&rig, 0, past.jam).await;
    assert!(list(&rig, 0).await.is_empty());
    assert_eq!(rows(&rig).await, [0, 0, 0]);
}

/// J6 (the lead's rulings on `jams3`, 16 Dec): what a guest steered is written in the table
/// release 1 made, under that guest, with its count or setting in the places a move has; the store
/// stays in the form it was in (10), and its host reads all nine words back.
#[tokio::test]
async fn a_guests_steering_is_written_in_the_form_there_was() {
    let (rig, _) = rig("jam-history-steered", &[1], DATA_BUDGET_DEFAULT).await;
    let (mut host, started) = recorded(&rig, 0).await;
    let sam = Guest::join(&rig, &started, "Sam").await;
    let sam_is = sam.welcome.participant;
    let did = |what, before, after| Note { actor: Some(sam_is), before, after, ..note(what, 4, None) };
    // (Eight go in one record at most.)
    notes(&mut host, 1, vec![
        did(Noted::Removed, None, None), did(Noted::Jumped, None, None), did(Noted::WentBack, None, None),
        did(Noted::Cleared, Some(3), None), did(Noted::Paused, None, None), did(Noted::Resumed, None, None),
        did(Noted::Seeked, None, None), did(Noted::Shuffle, None, Some(1)),
    ]).await;
    notes(&mut host, 9, vec![did(Noted::Repeat, None, Some(2))]).await;
    let told = newest(&rig, 0, |told| told.events.len() == 9).await;
    // (`actor` is the guest who did it, among the people by that number; `participant` and `name`
    // stay those of who asked for the song, none here.)
    let events: Vec<_> = told.events.iter().map(|done| (done.what, done.actor, done.participant, done.before, done.after)).collect();
    let sam = Some(sam_is);
    assert_eq!(events, [
        (Did::Removed, sam, None, None, None), (Did::Jumped, sam, None, None, None), (Did::WentBack, sam, None, None, None),
        (Did::Cleared, sam, None, Some(3), None), (Did::Paused, sam, None, None, None), (Did::Resumed, sam, None, None, None),
        (Did::Seeked, sam, None, None, None), (Did::Shuffle, sam, None, None, Some(1)), (Did::Repeat, sam, None, None, Some(2)),
    ]);
    assert_eq!(told.people.iter().map(|one| (one.participant, one.name.as_str())).collect::<Vec<_>>(), [(sam_is, "Sam")]);
    end(&mut host, 9).await;
    written(&rig).await;
    // Nothing new is stored for it: the same form, and its words in the column release 1 made.
    let (form, words): (i64, Vec<String>) = rig.accounts.desk.ask(|keeper| {
        let db = keeper.data().connection();
        let form = db.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
        let mut query = db.prepare("SELECT what FROM jam_events ORDER BY n").unwrap();
        (form, query.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect())
    }).await.unwrap();
    assert_eq!((form, nexus_music_server::store::data::FORM), (11, 11), "form 11 is A2's recap facts, nothing of Jams");
    assert_eq!(words, ["removed", "jumped", "went_back", "cleared", "paused", "resumed", "seeked", "shuffle", "repeat"]);
}

#[tokio::test]
async fn one_that_keeps_none_writes_nothing_and_its_page_does_not_say_so() {
    let (rig, _) = rig("jam-history-none", &[1], DATA_BUDGET_DEFAULT).await;
    let before = changes(&rig).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    assert!(!page(&rig, &started).await.contains(LINE));
    let sam = Guest::join(&rig, &started, "Sam").await;
    let apply = sam.ask_for(&mut host, 1, 5).await;
    applied(&mut host, &apply, 5).await;
    sam.view(|view| view.later.len() == 1).await;
    notes(&mut host, 1, vec![note(Noted::Played, 5, Some(1))]).await;
    end(&mut host, 0).await;
    assert_eq!(sam.closed().await, Closing::Ended);
    written(&rig).await;
    assert_eq!((rows(&rig).await, changes(&rig).await), ([0, 0, 0], before));
    assert!(list(&rig, 0).await.is_empty());
}

async fn changes(rig: &Rig) -> u64 {
    rig.accounts.desk.ask(|keeper| keeper.data().meta().unwrap().changes).await.unwrap()
}

/// With Jams off, the three addresses are ones there are not.
#[tokio::test]
async fn off_there_is_no_history_to_ask_for() {
    let rig = Rig::new("jam-history-off", 1, &[1], false).await;
    let bearer = &rig.devices[0].bearer;
    let body = account::encode(&List { head: request_head(), after: None }).unwrap();
    let request = |path: &str| format!(
        "POST {path} HTTP/1.1\r\nHost: fixture.invalid\r\nX-Nexus-Scheme: https\r\nAuthorization: {}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
        bearer.authorization().as_str(), body.bytes().len(), String::from_utf8_lossy(body.bytes()),
    );
    let unknown = raw(&rig, &request("/nexus/api/pams/list")).await;
    for path in PATHS {
        assert_eq!(raw(&rig, &request(path)).await, unknown, "{path}");
        let get = |path: &str| request(path).replacen("POST", "GET", 1);
        assert_eq!(raw(&rig, &get(path)).await, raw(&rig, &get("/nexus/api/pams/list")).await, "{path}");
    }
}

/// The deletion holds the one writer while somebody joins and asks: none of it is written after.
#[tokio::test]
async fn deleting_the_listening_data_ends_the_jam_and_refuses_what_is_on_its_way() {
    let (rig, clock) = rig("jam-history-erased", &[2, 1], DATA_BUDGET_DEFAULT).await;
    // One of another account, which nothing here touches.
    let (mut beside, others) = recorded(&rig, 2).await;
    Guest::join(&rig, &others, "Zoe").await;
    let (mut host, started) = recorded(&rig, 0).await;
    let sam = Guest::join(&rig, &started, "Sam").await;
    end(&mut host, 0).await;
    assert_eq!(sam.closed().await, Closing::Ended);
    clock.store(NOW + 1, Ordering::Relaxed);
    let (mut host, started) = { (host.view.revision, host.asks) = (1, host.asks + 2); let started = host.start().await; (host, started) };
    let sam = Guest::join(&rig, &started, "Sam").await;
    newest(&rig, 0, |told| told.people.len() == 1 && told.past.as_ref().is_some_and(|past| past.on)).await;
    newest(&rig, 2, |told| told.people.len() == 1).await;
    assert_eq!(rows(&rig).await, [3, 3, 0]);

    let request: DeleteListeningData = history_grant(&rig, 0, RequestId::new(30).unwrap()).await;
    let (hold, held) = std::sync::mpsc::channel::<()>();
    let (at_work, working) = tokio::sync::oneshot::channel();
    let accounts = rig.accounts.clone();
    let writer = tokio::spawn(async move {
        accounts.desk.ask(move |_| { let _ = at_work.send(()); held.recv().unwrap() }).await.unwrap();
    });
    working.await.unwrap();
    let body = account::encode(&request).unwrap();
    let asked = rig.post(account::DELETE_LISTENING_DATA, Some(&rig.devices[0].bearer), body.bytes());
    let meanwhile = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let ann = Guest::join(&rig, &started, "Ann").await;
        notes(&mut host, 1, vec![note(Noted::Played, 5, None)]).await;
        assert!(host.has_one().await);
        hold.send(()).unwrap();
        ann
    };
    let ((head, bytes), ann) = tokio::join!(asked, meanwhile);
    writer.await.unwrap();
    let Reply::Done { receipt, .. } = account::read_reply::<SignedOut>(head.status, &bytes).unwrap() else { panic!("refused") };
    assert_eq!(receipt.stamp.life, 1);
    assert_eq!(host.over().await, Ending::Erased);
    for guest in [&sam, &ann] {
        assert_eq!(guest.closed().await, Closing::Ended, "and a guest is not told why");
    }
    written(&rig).await;
    assert!(list(&rig, 0).await.is_empty());
    assert_eq!(rows(&rig).await, [1, 1, 0], "only the other account's");
    assert!(beside.has_one().await);

    // The next one is of the new life, and is kept.
    (host.view.revision, host.asks) = (1, host.asks + 2);
    let started = host.start().await;
    Guest::join(&rig, &started, "Lee").await;
    newest(&rig, 0, |told| told.people.len() == 1).await;
    end(&mut host, 0).await;
    newest(&rig, 0, |told| told.past.as_ref().is_some_and(|past| past.whole)).await;
}

/// One that keeps no history goes on when the listening data is deleted.
#[tokio::test]
async fn deleting_the_listening_data_leaves_a_jam_that_keeps_none() {
    let (rig, _) = rig("jam-history-apart", &[1], DATA_BUDGET_DEFAULT).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let request = history_grant(&rig, 0, RequestId::new(30).unwrap()).await;
    let (head, _) = rig.post(account::DELETE_LISTENING_DATA, Some(&rig.devices[0].bearer), account::encode(&request).unwrap().bytes()).await;
    assert_eq!(head.status, 200);
    assert!(host.has_one().await);
    Guest::join(&rig, &started, "Sam").await;
}

/// The history held by a restore is neither read nor added to.
#[tokio::test]
async fn a_history_that_is_held_is_not_read_and_takes_nothing_more() {
    let (rig, _) = rig("jam-history-held", &[1], DATA_BUDGET_DEFAULT).await;
    let (mut host, started) = recorded(&rig, 0).await;
    Guest::join(&rig, &started, "Sam").await;
    let jam = newest(&rig, 0, |told| told.people.len() == 1).await.past.unwrap().jam;
    change_account(&rig, 0, |account| (account.history_held, account.life) = (true, account.life + 1)).await;
    let ann = Guest::join(&rig, &started, "Ann").await;
    notes(&mut host, 1, vec![note(Noted::Played, 5, None)]).await;
    written(&rig).await;
    assert_eq!(rows(&rig).await, [1, 1, 0], "kept as it was");
    for (path, body) in [
        (LIST_PATH, account::encode(&List { head: request_head(), after: None }).unwrap()),
        (ONE_PATH, account::encode(&One { head: request_head(), jam, people: 0, events: 0 }).unwrap()),
    ] {
        let (head, body) = rig.post(path, Some(&rig.devices[0].bearer), body.bytes()).await;
        assert!(matches!(account::read_reply::<Told>(head.status, &body).unwrap(), Reply::Refused(Refusal::NotAllowed(NotAllowed::Denied))), "{path}");
    }
    // The Jam itself goes on.
    assert!(host.has_one().await);
    assert!(ann.line.closed().is_none());
    // Held no more: nothing of a Jam from before the life it has now is added to either.
    change_account(&rig, 0, |account| account.history_held = false).await;
    let told = newest(&rig, 0, |_| true).await;
    assert_eq!((told.people.len(), told.events.len(), told.past.unwrap().whole), (1, 0, false));
    end(&mut host, 0).await;
    written(&rig).await;
    assert_eq!(rows(&rig).await, [1, 1, 0]);
}

/// Held, and of the same life, as it is when data was put back; and the reverse.
#[tokio::test]
async fn neither_a_history_that_is_held_nor_one_of_another_life_is_added_to() {
    for (name, held) in [("jam-history-held-only", true), ("jam-history-life-only", false)] {
        let (rig, _) = rig(name, &[1], DATA_BUDGET_DEFAULT).await;
        let (mut host, started) = recorded(&rig, 0).await;
        Guest::join(&rig, &started, "Sam").await;
        newest(&rig, 0, |told| told.people.len() == 1).await;
        change_account(&rig, 0, |account| (account.history_held, account.life) = (true, account.life + 1)).await;
        change_account(&rig, 0, move |account| if held { account.life -= 1 } else { account.history_held = false }).await;
        Guest::join(&rig, &started, "Ann").await;
        written(&rig).await;
        assert_eq!(rows(&rig).await, [1, 1, 0], "{name}");
        // One that is started now: not while it is held.
        end(&mut host, 0).await;
        (host.view.revision, host.asks) = (1, host.asks + 2);
        host.start().await;
        written(&rig).await;
        assert_eq!(rows(&rig).await, [if held { 1 } else { 2 }, 1, 0], "{name}");
    }
}

/// The admin's page is signed in to an account too, and has no Jams.
#[tokio::test]
async fn only_an_app_is_told_of_the_jams() {
    let (rig, _) = rig("jam-history-auth", &[2], DATA_BUDGET_DEFAULT).await;
    let (_host, _) = recorded(&rig, 0).await;
    let jam = newest(&rig, 0, |_| true).await.past.unwrap().jam;
    for (path, body) in [
        (LIST_PATH, account::encode(&List { head: request_head(), after: None }).unwrap()),
        (ONE_PATH, account::encode(&One { head: request_head(), jam, people: 0, events: 0 }).unwrap()),
        (DELETE_PATH, account::encode(&Delete { head: request_head(), jam }).unwrap()),
    ] {
        let (head, body) = rig.post(path, Some(&rig.devices[1].bearer), body.bytes()).await;
        assert!(matches!(account::read_reply::<Told>(head.status, &body).unwrap(), Reply::Refused(Refusal::NotAllowed(NotAllowed::Denied))), "{path}");
    }
    assert_eq!(rows(&rig).await, [1, 0, 0]);
}

#[tokio::test]
async fn one_deleted_while_it_is_on_is_gone_and_stays_so() {
    let (rig, _) = rig("jam-history-deleted", &[1], DATA_BUDGET_DEFAULT).await;
    let (mut host, started) = recorded(&rig, 0).await;
    Guest::join(&rig, &started, "Sam").await;
    let jam = newest(&rig, 0, |told| told.people.len() == 1).await.past.unwrap().jam;
    delete(&rig, 0, jam).await;
    Guest::join(&rig, &started, "Ann").await;
    notes(&mut host, 1, vec![note(Noted::Played, 5, None)]).await;
    written(&rig).await;
    assert_eq!(rows(&rig).await, [0, 0, 0]);
    // It is not said to be incomplete: it is not there at all.
    assert!(host.has_one().await);
    end(&mut host, 0).await;
    written(&rig).await;
    assert_eq!(rows(&rig).await, [0, 0, 0]);
}

/// The server's limit for data (`NEXUS_DATA_BUDGET`), and a disk that will take no more: the
/// history stops, its host is told once, and the Jam does not stop.
#[tokio::test]
async fn what_there_is_no_room_for_is_not_kept_and_the_jam_goes_on() {
    const BUDGET: u64 = 1024 * 1024;
    for (name, full) in [
        ("budget", "CREATE TABLE fixture (padding BLOB); INSERT INTO fixture VALUES (zeroblob(1048576));"),
        ("failed", "CREATE TRIGGER fixture BEFORE INSERT ON jam_people BEGIN SELECT RAISE(ABORT, 'no room'); END;"),
    ] {
        let (rig, _) = rig(&format!("jam-history-{name}"), &[1], BUDGET).await;
        let (mut host, started) = recorded(&rig, 0).await;
        newest(&rig, 0, |_| true).await;
        rig.accounts.desk.ask(move |keeper| keeper.write_data(NOW, |tx| tx.execute_batch(full).map(|()| ((), true))).unwrap()).await.unwrap();
        let sam = Guest::join(&rig, &started, "Sam").await;
        while !matches!(host.told().await, ToHost::Incomplete(_)) {}
        // Room again, and more to write: nothing is tried again, and nothing more is said.
        rig.accounts.desk.ask(move |keeper| keeper.write_data(NOW, |tx| {
            tx.execute_batch(if full.contains("TRIGGER") { "DROP TRIGGER fixture" } else { "DROP TABLE fixture" }).map(|()| ((), true))
        }).unwrap()).await.unwrap();
        let ann = Guest::join(&rig, &started, "Ann").await;
        let apply = ann.ask_for(&mut host, 1, 5).await;
        applied(&mut host, &apply, 5).await;
        sam.view(|view| view.later.len() == 1).await;
        let run = host.run();
        host.say(&FromHost::End(EndRun { ask: 70, run, record: None, last: Some(0) })).await;
        loop {
            match host.told().await {
                ToHost::Incomplete(_) => panic!("said twice"),
                ToHost::Done(_) => break,
                _ => {}
            }
        }
        written(&rig).await;
        assert_eq!(rows(&rig).await, [1, 0, 0], "{name}");
        let past = list(&rig, 0).await[0];
        // Its end was never written, as nothing after the refusal is: the app says "Incomplete" (J5b).
        assert_eq!((past.on, past.whole, past.until_ms, past.ended), (false, false, NOW, None), "{name}");
    }
}

/// In the file too: the host's own end with all it noted, and neither one that knows of more nor
/// the server's when the host is gone.
#[tokio::test]
async fn a_history_is_whole_only_by_its_hosts_own_end() {
    for (name, noted, whole, ended) in [("all", Some(1), true, Ending::Ended), ("more", Some(2), false, Ending::Ended), ("gone", None, false, Ending::HostLost)] {
        let (rig, _) = rig(&format!("jam-history-whole-{name}"), &[2], DATA_BUDGET_DEFAULT).await;
        let (mut host, started) = recorded(&rig, 0).await;
        Guest::join(&rig, &started, "Sam").await;
        notes(&mut host, 1, vec![note(Noted::Played, 5, None)]).await;
        newest(&rig, 1, |told| told.events.len() == 1 && told.people.len() == 1).await;
        rig.jams().stop_the_clock();
        match noted {
            Some(noted) => end(&mut host, noted).await,
            None => drop(host),
        }
        let told = newest(&rig, 1, |told| {
            if noted.is_none() {
                rig.jams().later(1_000);
            }
            told.past.as_ref().is_some_and(|past| !past.on)
        }).await;
        assert_eq!((told.past.unwrap().whole, told.events.len()), (whole, 1), "{name}");
        // What ended it, as written (J5b), in the list as in the one.
        assert_eq!(told.past.unwrap().ended, Some(ended), "{name}");
        assert_eq!(list(&rig, 1).await[0].ended, Some(ended), "{name}");
    }
}

/// More than fits one answer, of each.
#[tokio::test]
async fn the_lists_come_a_page_at_a_time() {
    let (rig, _) = rig("jam-history-pages", &[1], DATA_BUDGET_DEFAULT).await;
    let jams = JAMS_PAGE as i64 * 2 + 3;
    let (people, events) = (PEOPLE_PAGE as i64 + 7, EVENTS_PAGE as i64 * 2 + 1);
    let account = rig.devices[0].account.get() as i64;
    rig.accounts.desk.ask(move |keeper| keeper.write_data(NOW, |tx| {
        for jam in 0..jams {
            // Two at a time began in the same millisecond.
            tx.execute("INSERT INTO jams (account, jam, life, notice, started_ms) VALUES (?1, ?2, 0, 1, ?3)", params![account, [jam as u8; 16].as_slice(), NOW as i64 + jam / 2])?;
        }
        let jam = [9u8; 16];
        // The widest there can be: every character is written as two.
        let (name, title) = ("\"".repeat(limits::NAME_BYTES.min(32)), "\\".repeat(limits::SHOWN_BYTES));
        for n in 1..=people {
            tx.execute("INSERT INTO jam_people (account, jam, participant, name, joined_ms) VALUES (?1, ?2, ?3, ?4, ?5)", params![account, jam.as_slice(), n, name, NOW as i64])?;
        }
        for n in 1..=events {
            tx.execute("INSERT INTO jam_events (account, jam, n, at_ms, what, actor, participant, title, artist, place_before, place_after) VALUES (?1, ?2, ?3, ?4, 'moved', 0, 1, ?5, ?5, 9, 8)",
                params![account, jam.as_slice(), n, NOW as i64 + n, title])?;
        }
        Ok(((), true))
    }).unwrap()).await.unwrap();
    let all = list(&rig, 0).await;
    let firsts: Vec<u8> = all.iter().map(|past| past.jam.as_bytes()[0]).collect();
    assert_eq!(firsts, (0..jams as u8).rev().collect::<Vec<_>>());

    let jam = JamId::from_bytes([9; 16]);
    let (mut who, mut what, mut after) = (Vec::new(), Vec::new(), (0, 0));
    loop {
        let told = one(&rig, 0, jam, after.0, after.1).await;
        who.extend(told.people.iter().map(|one| one.participant as i64));
        what.extend(told.events.iter().map(|done| done.n as i64));
        // The last thing heard of it stands for its end, which was never said.
        assert_eq!(told.past.unwrap().until_ms, NOW + events as u64);
        if !told.more {
            break;
        }
        after = (who.last().copied().unwrap_or(0) as u64, what.last().copied().unwrap_or(0) as u64);
    }
    assert_eq!((who, what), ((1..=people).collect(), (1..=events).collect()));
}
