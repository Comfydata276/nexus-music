use super::*;
use std::cell::{Cell, RefCell};
use std::sync::Arc;

use nexus_core::nexus::account::{self, AccountId, NotAllowed, Reply, SessionId, Stamp, StampTag, Wait};
use nexus_core::nexus::asks::{Album, Song, State, Text};
use nexus_core::nexus::proto::BackendId;

fn context() -> Context {
    Context {
        generation: 3, backend: BackendId::from_bytes([3; 16]), account: AccountId::new(4).unwrap(), session: SessionId::new(8).unwrap(),
        restore: 2, life: 3, offline: false, verified: true, checking: false,
    }
}

fn answer(reply: &asks::Reply) -> Result<TransportReply, TransportError> {
    Ok(TransportReply { status: reply.status(), body: asks::write_reply(reply).unwrap().bytes().to_vec() })
}

fn done_for(result: Answer, account: u64, restore: u64) -> asks::Reply {
    let stamp = Stamp {
        backend: BackendId::from_bytes([3; 16]), restore, account: AccountId::new(account).unwrap(), life: 3, change: 1, tag: StampTag::from_bytes([7; 32]),
    };
    Reply::Done { result, receipt: Receipt { stamp, music_login_count: 1 } }
}

fn done(result: Answer) -> asks::Reply {
    done_for(result, 4, 2)
}

fn busy() -> asks::Reply {
    Reply::Refused(account::Refusal::Busy { retry_after_seconds: Wait::new(1) })
}

/// A client whose server gives these answers in turn, and what it was asked.
fn asked<T>(answers: Vec<Result<TransportReply, TransportError>>, call: impl FnOnce(&Client<'_>) -> Result<T, Trouble>) -> (Result<T, Trouble>, Vec<Call>) {
    let (answers, seen) = (RefCell::new(answers.into_iter()), RefCell::new(Vec::new()));
    let client = Client {
        context: context(),
        send: Box::new(|body| {
            let message = asks::read_call(body).unwrap();
            assert_eq!(message.head.restore, 2);
            seen.borrow_mut().push(message.call);
            answers.borrow_mut().next().expect("asked once more than it should be")
        }),
        wanted: None,
        pause: |_| {},
    };
    let result = call(&client);
    drop(client);
    assert_eq!(answers.into_inner().count(), 0, "an answer nobody asked for");
    (result, seen.into_inner())
}

fn mbid(n: u64) -> Mbid {
    Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}")).unwrap()
}

fn song(title: &str, artist: &str) -> Song {
    Song::named(Text::new(title).unwrap(), Text::new(artist).unwrap())
}

fn row_of(n: u64) -> Row {
    Row {
        row: RowId(n.try_into().unwrap()), what: What::Song(song("Isobar", "Brindle Hollow")), picture: None, asked_ms: 1, state: State::Asked, why: None,
        arrived_ms: None, here: 0, of: 1, percent: None, held: Vec::new(), may_decide: false, may_take_back: true, may_try_again: false,
    }
}

#[test]
fn a_read_waits_for_its_turn_and_a_press_does_not() {
    let found = Answer::Found { looked: false, songs: Vec::new(), albums: Vec::new(), artists: Vec::new() };
    let (result, calls) = asked(vec![answer(&busy()), answer(&busy()), answer(&done(found))], |client| client.find(Words::new("isobar").unwrap(), Kinds::All));
    assert_eq!((result, calls.len()), (Ok(Found::default()), 3), "couldn't look is not the same as nothing there");
    let id = RequestId::new(77).unwrap();
    let what = What::Song(song("Isobar", "Brindle Hollow"));
    let (result, calls) = asked(vec![answer(&busy())], |client| client.ask(id, what.clone()));
    assert_eq!(result, Err(Trouble::Busy { wait_ms: 1_000 }));
    assert!((Trouble::Busy { wait_ms: 1_000 }).may_have_been_taken(), "so it keeps its request id");
    assert_eq!(calls, [Call::Ask { request_id: id, what }]);
}

#[test]
fn a_server_that_stays_busy_is_not_asked_for_ever() {
    let answers: Vec<_> = (0..13).map(|_| answer(&busy())).collect();
    let words = || Words::new("isobar").unwrap();
    let (result, calls) = asked(answers, |client| client.find(words(), Kinds::All));
    assert_eq!((result, calls.len()), (Err(Trouble::Busy { wait_ms: 1_000 }), 13));
    let long = answer(&Reply::Refused(account::Refusal::Busy { retry_after_seconds: Wait::new(13) }));
    assert_eq!(asked(vec![long], |client| client.find(words(), Kinds::All)).1.len(), 1, "longer than anybody waits");
    // Core says when to look at the list again.
    assert_eq!(asked(vec![answer(&busy())], |client| client.mine(None)).0, Err(Trouble::Busy { wait_ms: 1_000 }));
}

#[test]
fn an_answer_that_says_nothing_is_not_a_refusal() {
    let page = Ok(TransportReply { status: 502, body: b"<html>".to_vec() });
    let other = answer(&done(Answer::Taken { count: 1 }));
    for unread in [Err(TransportError::Unreachable), Err(TransportError::Unconfirmed), page, other] {
        let (result, _) = asked(vec![unread], |client| client.ask(RequestId::new(1).unwrap(), row_of(1).what));
        assert_eq!(result, Err(Trouble::NoAnswer));
    }
    let refused = answer(&done(Answer::Refused { reason: Refusal::Busy }));
    let (result, _) = asked(vec![refused], |client| client.mine(None));
    assert_eq!(result, Err(Trouble::Refused { reason: Refusal::Busy }), "too many are open: waiting a second does not help");
    let refused = answer(&Reply::Refused(account::Refusal::NotAllowed(NotAllowed::Denied)));
    let (result, _) = asked(vec![refused], |client| client.mine(None));
    assert_eq!(result, Err(Trouble::Refused { reason: Refusal::SwitchedOff }));
}

#[test]
fn an_answer_for_another_account_or_an_older_server_is_none() {
    for (account, restore) in [(5, 2), (4, 1), (4, 3)] {
        let reply = done_for(Answer::Mine { rows: vec![row_of(1)], more: false }, account, restore);
        assert_eq!(asked(vec![answer(&reply)], |client| client.mine(None)).0, Err(Trouble::Stopped));
    }
}

#[test]
fn a_change_answered_with_another_row_is_no_answer() {
    let id = RowId(7.try_into().unwrap());
    let (result, _) = asked(vec![answer(&done(Answer::Row { row: row_of(8) }))], |client| client.take_back(id));
    assert_eq!(result, Err(Trouble::NoAnswer));
    let (result, calls) = asked(vec![answer(&done(Answer::Row { row: row_of(7) }))], |client| client.again(id));
    assert_eq!((result, calls), (Ok(row_of(7)), vec![Call::Again { row: id }]));
    let id = RequestId::new(1).unwrap();
    let (taken, _) = asked(vec![answer(&done(Answer::Taken { count: 9 }))], |client| client.ask_many(id, vec![row_of(1).what]));
    assert_eq!(taken, Ok(1), "never more than were sent");
}

#[test]
fn a_search_that_was_left_stops_asking() {
    let asked = Cell::new(0);
    let wanted = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let still = wanted.clone();
    let client = Client {
        context: context(),
        send: Box::new(|_| {
            asked.set(asked.get() + 1);
            wanted.store(false, std::sync::atomic::Ordering::Relaxed);
            answer(&busy())
        }),
        wanted: Some(Arc::new(move || still.load(std::sync::atomic::Ordering::Relaxed))),
        pause: |_| {},
    };
    assert_eq!(client.find(Words::new("isobar").unwrap(), Kinds::All), Err(Trouble::Stopped));
    assert_eq!(asked.get(), 1);
}

#[test]
fn what_arrived_is_found_by_its_recording_and_by_its_name_only_if_one_goes_by_it() {
    use crate::pages::{CardData, Kind};
    let there = |id: String, title: &str| crate::subsonic::Song { id, title: title.into(), artist: "Brindle Hollow".into(), ..Default::default() };
    let recording = |n: u64| format!("song:recording:{}", mbid(n).as_str());
    let index = crate::search::Index::new(crate::search::Library {
        songs: vec![
            there(recording(1), "Isobar"),
            there(format!("album-song:12:recording:{}", mbid(1).as_str()), "Isobar"),
            there(format!("album-song:12:recording:{}", mbid(2).as_str()), "Halfway Tram"),
            there(recording(3), "Tide"),
            there(recording(4), "Tide"),
        ],
        albums: vec![CardData { kind: Kind::Album, id: format!("album:release-group:{}", mbid(9).as_str()), title: "Cartography of Rain".into(), ..Default::default() }],
        ..Default::default()
    });
    let own = Here::of(Some(&index));
    let known = |n: u64, title: &str| Song { recording_id: Some(mbid(n)), ..song(title, "Brindle Hollow") };
    assert_eq!(known(1, "Another name for it").own(&own), Some(recording(1)));
    assert_eq!(known(2, "Halfway Tram").own(&own), Some(format!("album-song:12:recording:{}", mbid(2).as_str())));
    assert_eq!(known(8, "Isobar").own(&own), None, "a live version has the same title");
    assert_eq!(song("isobar", "BRINDLE HOLLOW").own(&own), Some(recording(1)), "one recording, on two albums");
    assert_eq!(song("Tide", "Brindle Hollow").own(&own), None, "two go by it");
    let album = |n| Album { album_id: mbid(n), artist_id: mbid(1), title: Text::new("Cartography of Rain").unwrap(), artist: Text::new("Brindle Hollow").unwrap() };
    assert!(album(9).own(&own).is_some());
    assert_eq!(album(8).own(&own), None);
}

#[test]
fn a_file_that_cannot_be_read_is_put_aside_and_never_written_over() {
    let dir = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-asks-kept")));
    std::fs::create_dir_all(&dir).unwrap();
    let file = kept_file(&dir, context());
    assert_eq!(read_kept(&file), Some(Kept::default()), "nothing there is nothing kept");
    std::fs::write(&file, "{").unwrap();
    assert_eq!(read_kept(&file), Some(Kept::default()));
    let there: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert!(there.len() == 1 && there[0].to_string_lossy().contains(".damaged-") && std::fs::read(&there[0]).unwrap() == b"{", "{there:?}");
    std::fs::create_dir(&file).unwrap();
    assert_eq!(read_kept(&file), None, "neither read nor moved");
    let _ = std::fs::remove_dir_all(&dir);
}
