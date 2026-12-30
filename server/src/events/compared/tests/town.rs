//! A made-up town for the tests of comparisons: a [`House`] whose people are accounts of a real
//! server, on the bench's clock, and whose plays were sent to it by its own calls. Everything
//! is asked over HTTP through the whole listener, as the proxy does. Made-up names only.

use std::collections::BTreeMap;
use std::io::{BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nexus_core::nexus::account::{
    self, AccountId, DeleteListeningData, DeleteListeningDataTarget, GrantChange, GrantIssued, GrantRequest, Password, Refusal, Reply, RequestHead,
    RequestId, Session, SignedIn, SignedOut,
};
use nexus_core::nexus::admin;
use nexus_core::nexus::events::compared::{self as rules, Answer, Cards};
use nexus_core::nexus::events::recap::{self, Choice, Credit, LocalTime, NoticeRequest, NoticeStatus, RecapChoice, RecapState, ResultOfUpload, StartFacts, Upload};
use nexus_core::nexus::events::{self, Began, EventId, Kind, Outcome, PlayedFrom, Record, Sound, Stopped};
use rusqlite::OpenFlags;

use super::super::Comparisons;
use super::house::{House, HousePlay};
use crate::accounts::bench::{self, Bench};
use crate::serve::{self, Shell};
use crate::store::data;

pub const PASSWORD: &str = "a good password for the town";
pub const ORIGIN: &str = "https://nexus.example.org";

pub struct Town {
    pub bench: Bench,
    address: SocketAddr,
    people: BTreeMap<String, Citizen>,
    /// The first of the house, at the admin's page.
    staff: SignedIn,
    requests: AtomicU64,
}

type ReadReply<T> = fn(u16, &[u8]) -> Result<Reply<T>, account::BadMessage>;

struct Citizen {
    number: u64,
    who: SignedIn,
    life: u64,
    /// Events sent so far, which number the next.
    sent: AtomicU64,
}

/// One cell of the data: its table, whose device the row is of if it says, its column, its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub table: String,
    pub row: usize,
    pub device: Option<String>,
    pub column: String,
    pub value: String,
}

impl Town {
    /// The house as the file has it: told, sent, and then left or switched off. Comparisons are
    /// there if `comparisons` is.
    pub fn new(name: &str, house: &House, comparisons: Option<Arc<Comparisons>>) -> Town {
        let mut residents = house.people.clone();
        residents.sort_by_key(|person| person.account);
        let mut emails: Vec<(&'static str, bool)> = Vec::new();
        for person in &residents {
            let email: &'static str = person.email.clone().leak();
            emails.push((email, emails.is_empty()));
        }
        let (bench, made) = Bench::new(&format!("compared-{name}"), &emails);
        assert!(made.windows(2).all(|two| two[0].number < two[1].number), "the older account has the lower number");

        let mut people = BTreeMap::new();
        for (at, (person, made)) in residents.iter().zip(&made).enumerate() {
            // (Ten codes a second at most, and this clock stands still.)
            bench.advance(1_000);
            let answer = bench.sign_in(bench::with_code(&made.code, PASSWORD), at as u8 + 1);
            let Reply::Done { result: who, receipt } = account::read_reply::<SignedIn>(answer.status, answer.body.bytes()).unwrap() else {
                panic!("not signed in")
            };
            people.insert(person.key.clone(), Citizen { number: made.number, who, life: receipt.stamp.life, sent: AtomicU64::new(0) });
        }
        let staff = bench::signed_in(&bench.sign_in_at_the_page(bench::with_password(emails[0].0, PASSWORD), 200));

        let hello = crate::hello(bench.accounts.backend);
        let shell = Shell::with_reader(
            IpAddr::V4(Ipv4Addr::LOCALHOST), &hello, bench.accounts.clone(), Some(ORIGIN), crate::settings::DATA_BUDGET_DEFAULT,
            recap::ALLOWANCE_DEFAULT, None, (crate::lyrics::Lyrics::disabled(), crate::quality::Quality::disabled()), comparisons,
        );
        let address = bench.runtime.block_on(async {
            let listener = serve::listen(([127, 0, 0, 1], 0).into()).unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(serve::serve(listener, shell, false));
            address
        });

        let town = Town { bench, address, people, staff, requests: AtomicU64::new(1) };
        for person in &residents {
            let (key, shown) = (person.key.as_str(), person.shown.clone());
            town.by_hand(key, move |tx, number| tx.execute("UPDATE accounts SET shown = ?2 WHERE number = ?1", rusqlite::params![number, shown]).map(|_| ()));
            assert!(person.switched_on && !person.held, "switch it off, or hold it, once it is there");
            match person.recording.as_str() {
                "accepted" | "off" => town.accept(key),
                "on" => _ = town.choose(key, Choice::Shown),
                "not_told" => {}
                other => panic!("no such recording: {other}"),
            }
            let plays: Vec<HousePlay> = house.plays.iter().filter(|play| play.person == key).cloned().collect();
            town.send(house, &plays);
            if person.recording == "off" {
                town.choose(key, Choice::Off);
            }
            if !person.in_comparisons {
                town.choose(key, Choice::LeaveComparisons);
            }
        }
        town
    }

    fn citizen(&self, key: &str) -> &Citizen {
        &self.people[key]
    }

    pub fn device(&self, key: &str) -> u64 {
        self.citizen(key).who.device.get()
    }

    fn head(&self, key: &str) -> RequestHead {
        bench::head(self.citizen(key).who.restore)
    }

    // ---- Asking -------------------------------------------------------------------------------

    pub fn post(&self, path: &str, key: Option<&str>, body: &[u8]) -> (u16, Vec<u8>) {
        let mut socket = TcpStream::connect(self.address).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        write!(socket, "POST {path} HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", body.len()).unwrap();
        if let Some(key) = key {
            write!(socket, "Authorization: {}\r\n", self.citizen(key).who.session.authorization().as_str()).unwrap();
        }
        write!(socket, "Connection: close\r\n\r\n").unwrap();
        socket.write_all(body).unwrap();
        let mut from = BufReader::new(socket);
        let head = crate::probe::read_head(&mut from).unwrap().expect("an HTTP answer");
        let mut bytes = Vec::new();
        crate::probe::body(&head, from).unwrap().read_to_end(&mut bytes).unwrap();
        (head.status, bytes)
    }

    fn done<T>(&self, read: ReadReply<T>, path: &str, key: &str, body: &account::WireBody) -> T {
        let (status, answer) = self.post(path, Some(key), body.bytes());
        match read(status, &answer) {
            Ok(Reply::Done { result, .. }) => result,
            _ => panic!("{path} refused {key}: {status}, {}", String::from_utf8_lossy(&answer)),
        }
    }

    /// What is asked for a person's comparisons.
    pub fn question(&self, key: &str) -> Vec<u8> {
        rules::write_request(self.head(key), rules::Period::December2026).unwrap().bytes().to_vec()
    }

    /// The whole answer to a person who asks for their comparisons.
    pub fn compared(&self, key: &str) -> (u16, Vec<u8>) {
        self.post(rules::PATH, Some(key), &self.question(key))
    }

    /// The answer itself, letter for letter, without the receipt that goes with it.
    pub fn text(&self, key: &str) -> String {
        text(self.compared(key))
    }

    /// The person's cards; `None` if they get none.
    pub fn cards(&self, key: &str) -> Option<Cards> {
        let (status, body) = self.compared(key);
        match rules::read_reply(status, &body) {
            Ok(Reply::Done { result: Answer::Ready(cards), .. }) => Some(*cards),
            Ok(Reply::Done { result: Answer::None, .. }) => None,
            _ => panic!("{key}: {status}, {}", String::from_utf8_lossy(&body)),
        }
    }

    pub fn refusal(&self, key: &str) -> Refusal {
        refusal(self.compared(key))
    }

    // ---- What people do -------------------------------------------------------------------------

    fn accept(&self, key: &str) {
        let ask = account::encode(&NoticeRequest { head: self.head(key), version: Some(recap::NOTICE_VERSION) }).unwrap();
        let NoticeStatus { version, .. } = self.done(account::read_reply, recap::NOTICE_PATH, key, &ask);
        assert_eq!(version, recap::NOTICE_VERSION);
    }

    /// One press of the person's switches, by the app's own call.
    pub fn choose(&self, key: &str, choice: Choice) -> RecapState {
        self.bench.advance(1_000);
        let ask = account::encode(&RecapChoice { head: self.head(key), choice: Some(choice) }).unwrap();
        self.done(account::read_reply, recap::CHOICE_PATH, key, &ask)
    }

    /// Sends plays of the house for whoever each is of, all of one person's.
    pub fn send(&self, house: &House, plays: &[HousePlay]) {
        let Some(first) = plays.first() else { return };
        let key = first.person.as_str();
        let citizen = self.citizen(key);
        let mut rows = Vec::new();
        for play in plays {
            assert_eq!(play.person, key);
            let song = house.song(&play.song);
            let number = || citizen.sent.fetch_add(1, Ordering::SeqCst) + 1;
            let mut artists = Vec::new();
            if !play.old_form {
                artists.extend(song.artists.iter().map(|artist| Credit { id: Some(artist.id.clone()), name: artist.name.clone(), mbid: None }));
            }
            let facts = StartFacts {
                local: LocalTime { offset_min: play.offset_min, zone: None },
                artists,
                recording_mbid: song.recording_id.clone(),
                ..StartFacts::default()
            };
            let start = number();
            let began = Kind::Start {
                song_id: song.id.clone(),
                title: song.title.clone(),
                artist: song.artist.clone(),
                album: song.album.clone(),
                genres: Vec::new(),
                from: PlayedFrom::Queue,
                began: Began::PressedHere,
                sound: Sound::Streamed,
                position_ms: 0,
            };
            let began = Record::new(event(start), play.start_ms, began).unwrap().place(start).unwrap();
            rows.push(recap::Row::start(&began, facts).unwrap());
            if let Some(heard_ms) = play.heard_ms {
                let stop = number();
                let ended = Kind::Stop {
                    start: event(start),
                    position_ms: Some(heard_ms),
                    duration_ms: Some(heard_ms.max(240_000)),
                    heard_ms: Some(heard_ms),
                    why: Stopped::Finished,
                };
                let ended = Record::new(event(stop), play.start_ms + u64::from(heard_ms), ended).unwrap().place(stop).unwrap();
                rows.push(recap::Row::read(&serde_json::to_vec(&ended).unwrap()).unwrap());
            }
        }
        let mut rest = &rows[..];
        while !rest.is_empty() {
            let upload = Upload::prefix(self.head(key), citizen.life, rest).unwrap();
            let ResultOfUpload::Events { result } = self.done(account::read_reply, recap::PATH, key, &upload.write().unwrap()) else { panic!("{key}'s plays are not taken") };
            assert!(result.answers().iter().all(|event| event.outcome == Outcome::Taken), "{key}");
            rest = &rest[result.answers().len()..];
        }
    }

    fn request(&self) -> RequestId {
        RequestId::new(self.requests.fetch_add(1, Ordering::SeqCst)).unwrap()
    }

    /// The person deletes their listening history, by the app's own calls.
    pub fn delete_history(&self, key: &str) {
        let head = || self.head(key);
        let (status, page) = self.post(events::STATS_PATH, Some(key), account::encode(&events::StatsRequest::summary(head())).unwrap().bytes());
        let Ok(Reply::Done { result: page, .. }) = events::read_stats_reply(status, &page) else { panic!("no stats for {key}: {status}") };
        let account = AccountId::new(self.citizen(key).number).unwrap();
        let (target_revision, request_id) = (page.account_revision.unwrap(), self.request());
        let change = GrantChange::DeleteListeningData { account, target_revision, request_id };
        let ask = account::encode(&GrantRequest { head: head(), change, password: Password::presented(PASSWORD).unwrap() }).unwrap();
        let GrantIssued { grant } = self.done(account::read_reply, account::GRANT, key, &ask);
        let change = DeleteListeningDataTarget { account, target_revision };
        let ask = account::encode(&DeleteListeningData { head: head(), request_id, change, grant }).unwrap();
        let SignedOut {} = self.done(account::read_reply, account::DELETE_LISTENING_DATA, key, &ask);
    }

    /// The admin switches the person's account off or on, by the page's own call.
    pub fn switch(&self, key: &str, enabled: bool) {
        let change = || admin::AccountEnabled { account: AccountId::new(self.citizen(key).number).unwrap(), enabled };
        let (request_id, grant) = self.grant(admin::Action::SetAccountEnabled(change()));
        let request = admin::SetAccountEnabled { request_id, grant, head: bench::head(self.staff.restore), change: change() };
        let answer = self.bench.runtime.block_on(self.bench.accounts.set_enabled_with_aurral(self.staff(), request));
        assert_eq!(answer.status, 200, "{key}: {}", String::from_utf8_lossy(answer.body.bytes()));
    }

    /// The admin deletes the person's account.
    pub fn remove(&self, key: &str) {
        let account = AccountId::new(self.citizen(key).number).unwrap();
        let (request_id, grant) = self.grant(admin::Action::DeleteAccount(account));
        let request = admin::DeleteAccount { request_id, grant, head: bench::head(self.staff.restore), change: admin::DeleteTarget { account } };
        let answer = self.bench.runtime.block_on(self.bench.accounts.delete_without_aurral(self.staff(), request));
        assert_eq!(answer.status, 200, "{key}: {}", String::from_utf8_lossy(answer.body.bytes()));
    }

    fn staff(&self) -> Session {
        Session::from_bytes(*self.staff.session.expose_bytes())
    }

    fn grant(&self, action: admin::Action) -> (RequestId, account::GrantSecret) {
        let request_id = self.request();
        let request = admin::RequestGrant {
            head: bench::head(self.staff.restore),
            change: admin::NamedChange { request_id, action },
            password: Password::presented(PASSWORD).unwrap(),
        };
        let answer = self.bench.runtime.block_on(self.bench.accounts.admin_grant(self.staff(), request));
        let Ok(admin::Reply::Done(GrantIssued { grant })) = admin::read_reply(answer.status, answer.body.bytes()) else {
            panic!("no leave for the admin: {}", answer.status)
        };
        (request_id, grant)
    }

    /// A change no call makes, written to the person's row by the thread that writes.
    pub fn by_hand(&self, key: &str, change: impl FnOnce(&rusqlite::Transaction<'_>, i64) -> rusqlite::Result<()> + Send + 'static) {
        let (number, now) = (self.citizen(key).number as i64, self.bench.now.load(Ordering::SeqCst));
        let written = self.bench.accounts.desk.ask(move |keeper| keeper.write_data(now, |tx| change(tx, number).map(|()| ((), true))));
        self.bench.runtime.block_on(written).unwrap().unwrap();
    }

    /// Held, as after a copy was put back, or not.
    pub fn hold(&self, key: &str, held: bool) {
        self.by_hand(key, move |tx, number| tx.execute("UPDATE accounts SET history_held = ?2 WHERE number = ?1", rusqlite::params![number, held]).map(|_| ()));
    }

    /// Every cell of every table there is.
    pub fn everything_kept(&self) -> Vec<Cell> {
        let place = data::place(&self.bench.root().join("data"));
        let db = data::connect(&place, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).unwrap();
        let tables: Vec<String> = db
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(tables.iter().any(|table| table == "listening_events"));
        let mut cells = Vec::new();
        for table in tables {
            let mut all = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns: Vec<String> = all.column_names().into_iter().map(str::to_owned).collect();
            let mut rows = all.query([]).unwrap();
            let mut at = 0;
            while let Some(row) = rows.next().unwrap() {
                let value = |column: usize| format!("{:?}", row.get_ref(column).unwrap());
                let of = if table == "devices" { "id" } else { "device" };
                let device = columns.iter().position(|column| column == of).map(value);
                for (column, name) in columns.iter().enumerate() {
                    cells.push(Cell { table: table.clone(), row: at, device: device.clone(), column: name.clone(), value: value(column) });
                }
                at += 1;
            }
        }
        cells
    }
}

/// The answer in a whole one, letter for letter.
pub fn text((status, body): (u16, Vec<u8>)) -> String {
    let body = String::from_utf8(body).unwrap();
    assert_eq!(status, 200, "{body}");
    let answer = body.strip_prefix(r#"{"done":{"result":"#).and_then(|rest| rest.rsplit_once(r#","receipt":"#));
    answer.unwrap_or_else(|| panic!("{body}")).0.to_owned()
}

pub fn refusal((status, body): (u16, Vec<u8>)) -> Refusal {
    match rules::read_reply(status, &body) {
        Ok(Reply::Refused(why)) => why,
        _ => panic!("not refused: {status}, {}", String::from_utf8_lossy(&body)),
    }
}

fn event(number: u64) -> EventId {
    let mut bytes = [0; 16];
    bytes[8..].copy_from_slice(&number.to_be_bytes());
    EventId::from_bytes(bytes)
}
