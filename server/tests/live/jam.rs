//! Jams on the live line (`docs/JAMS.md`): a scripted host, speaking the app's side over a real
//! socket, and guests let in at the server's own door (their page and socket come later). And
//! the three things a server with Jams switched off must answer exactly as it did before them.

use super::host::{HostLine, host_opening};
use super::*;
use nexus_core::nexus::jam::app::{
    self, Apply, Applied, Ask, Attach, Attached, Change, EndRun, Ending, FromHost, HostView, Matches, Now, Pick, Playing,
    Prepared, Publish, Pulse, Remove, Replace, Song, Start, Started, ToHost, Why,
};
use nexus_core::nexus::jam::Upto;
use nexus_core::nexus::jam::guest::{self, Add, Closing, FromGuest, Join, Outcome, State, ToGuest, View, Welcome};
use nexus_core::nexus::jam::ids::{Handle, Proof, RunId, SongId};
use nexus_core::nexus::jam::limits;
use nexus_core::nexus::jam::text::{Shown, Typed};
use nexus_core::nexus::line::{Envelope, Sound};

#[path = "jam_history.rs"]
mod history;

/// The reader of `hello` exactly as Windows 0.41.28 and phone 0.9.16 have it: lines cut whole
/// from `core/src/nexus/proto.rs` at the tag `v0.41.28` (43c52ae3). The phone's pinned revision
/// of the shared library, 35a4253a, has the same file. Never edit it.
#[allow(dead_code)]
#[path = "../fixtures/v0.41.28/hello_reader.rs"]
mod v0_41_28;

impl Rig {
    pub(super) async fn with_jams(name: &str, groups: &[usize]) -> Self {
        let cap = groups.iter().sum::<usize>().max(1);
        let config = Config::with_jams(cap, revisions, ORIGIN).unwrap();
        Self::with_config(name, groups, false, Arc::new(|| NOW), Some(config), DATA_BUDGET_DEFAULT).await
    }

    pub(super) fn jams(&self) -> &Arc<Jams> {
        self.jams.as_ref().unwrap()
    }

    pub(super) async fn open_jam(&self, index: usize) -> JamHost {
        JamHost { line: self.open_host_with(index, &jam_opening(&self.devices[index].bearer)).await, asks: 0, view: waiting(), run: None, record: None }
    }
}

fn jam_opening(bearer: &Session) -> String {
    host_opening(bearer).replace("X-Nexus-Host: 1", "X-Nexus-Host: 1\r\nX-Nexus-Jam: 1")
}

pub(super) fn shown(text: &str) -> Shown {
    Shown::new(text)
}

fn waiting() -> HostView {
    HostView {
        revision: 1, clock: 10, library: 1, search: true, state: Playing::Waiting, now: None, picks: Upto::none(),
        queue: Upto::none(), more: 0, shuffle: false, repeat: nexus_core::nexus::jam::app::Repeat::Off, steer: true,
    }
}

pub(super) fn now_playing(number: u8) -> Option<Now> {
    Some(Now { song: SongId::from_bytes([number; 16]), title: shown("A song"), artist: shown("A band"), duration_ms: 1, position_ms: 0, age_ms: 0, sounding: true, by: None })
}

/// The app's side of a Jam.
pub(super) struct JamHost {
    pub line: HostLine,
    pub asks: u64,
    pub view: HostView,
    pub run: Option<Started>,
    /// The notice its person was shown, where a history is to be kept.
    pub record: Option<u64>,
}

impl JamHost {
    pub async fn say(&mut self, said: &FromHost) {
        let envelope = Envelope::new(&said.encode().unwrap()).unwrap();
        self.line.wire.client(ClientFrame::Jam(envelope)).await.unwrap();
    }

    /// The next Jam message, passing over what else a line is sent.
    pub async fn told(&mut self) -> ToHost {
        loop {
            match self.line.wire.frame().await {
                Some(ServerFrame::Jam(envelope)) => return ToHost::read(envelope.bytes()).unwrap(),
                Some(ServerFrame::Host(word)) => self.line.last = Some(word),
                Some(ServerFrame::Places(_) | ServerFrame::Notice(_) | ServerFrame::Heartbeat {}) => {}
                other => panic!("a Jam message, not {other:?}"),
            }
        }
    }

    /// The answer to this, passing over the list of people.
    pub async fn ask(&mut self, said: FromHost) -> ToHost {
        self.say(&said).await;
        loop {
            match self.told().await {
                ToHost::People(_) | ToHost::Show(_) => {}
                answer => return answer,
            }
        }
    }

    pub async fn try_start(&mut self) -> Result<Started, Why> {
        self.asks += 2;
        let Prepared { draft, .. } = match self.ask(FromHost::Prepare(Ask { ask: self.asks })).await {
            ToHost::Prepared(prepared) => prepared,
            ToHost::No(no) => return Err(no.why),
            other => panic!("{other:?}"),
        };
        match self.ask(FromHost::Start(Start { ask: self.asks + 1, draft, view: self.view.clone(), record: self.record })).await {
            ToHost::Started(started) => {
                self.run = Some(started.clone());
                Ok(started)
            }
            ToHost::No(no) => Err(no.why),
            other => panic!("{other:?}"),
        }
    }

    pub async fn start(&mut self) -> Started {
        self.try_start().await.unwrap()
    }

    pub fn run(&self) -> RunId {
        self.run.as_ref().unwrap().run
    }

    pub async fn publish(&mut self, grant: u64, change: impl FnOnce(&mut HostView)) {
        self.view.revision += 1;
        change(&mut self.view);
        let (run, view) = (self.run(), self.view.clone());
        self.say(&FromHost::Publish(Publish { run, grant, view })).await;
    }

    pub async fn attach(&mut self, run: RunId, proof: Proof) -> Result<Attached, Why> {
        let view = self.view.clone();
        match self.ask(FromHost::Attach(Attach { ask: 99, run, proof, view })).await {
            ToHost::Attached(attached) => Ok(attached),
            ToHost::No(no) => Err(no.why),
            other => panic!("{other:?}"),
        }
    }

    pub async fn over(&mut self) -> Ending {
        loop {
            if let ToHost::Over(over) = self.told().await {
                return over.why;
            }
        }
    }

    /// Whether the server says there is a Jam of this device's, as an app asks after any doubt.
    pub async fn has_one(&mut self) -> bool {
        match self.ask(FromHost::Read(Ask { ask: 98 })).await {
            ToHost::Mine(mine) => mine.jam.is_some(),
            other => panic!("{other:?}"),
        }
    }
}

struct Guest {
    line: GuestLine,
    welcome: Welcome,
}

impl Guest {
    async fn join(rig: &Rig, run: &Started, name: &str) -> Self {
        let line = rig.jams().open(&run.link.invitation()).unwrap();
        line.say(FromGuest::Join(Join { name: Typed::new(name), terms: guest::TERMS }));
        let Ok(ToGuest::Welcome(welcome)) = line.next().await else { panic!("a welcome") };
        Self { line, welcome }
    }

    async fn told(&self) -> ToGuest {
        timeout(WAIT, self.line.next()).await.expect("something said").expect("still open")
    }

    async fn view(&self, wanted: impl Fn(&View) -> bool) -> View {
        loop {
            if let ToGuest::View(view) = self.told().await
                && wanted(&view)
            {
                return view;
            }
        }
    }

    async fn closed(&self) -> Closing {
        timeout(WAIT, async {
            loop {
                if let Err(why) = self.line.next().await {
                    return why;
                }
            }
        }).await.expect("closed")
    }

    /// Search, be answered by the host with one song, and ask for it.
    async fn ask_for(&self, host: &mut JamHost, n: u64, number: u8) -> Apply {
        self.line.say(FromGuest::Search(guest::Ask { n, text: Typed::new("river") }));
        let query = loop {
            if let ToHost::Search(search) = host.told().await {
                assert_eq!((search.text.as_str(), search.participant), ("river", self.welcome.participant));
                break search.query;
            }
        };
        let handle = Handle::from_bytes([number; 16]);
        let found = Upto::new(vec![Song { handle, title: shown("River"), artist: shown("A band") }]);
        let run = host.run();
        host.say(&FromHost::Matches(Matches { run, query, library: 1, found })).await;
        while !matches!(self.told().await, ToGuest::Matches(_)) {}
        self.line.say(FromGuest::Add(Add { n, run, generation: self.welcome.generation, handle, next: false }));
        loop {
            if let ToHost::Apply(apply) = host.told().await {
                return apply;
            }
        }
    }
}

pub(super) async fn applied(host: &mut JamHost, apply: &Apply, number: u8) {
    let Change::Add(_) = apply.change else { panic!("an add") };
    let pick = SongId::from_bytes([number; 16]);
    let mut picks = host.view.picks.to_vec();
    picks.push(Pick { pick, by: apply.participant, title: shown("River"), artist: shown("A band") });
    host.view.revision += 1;
    host.view.picks = Upto::new(picks).unwrap();
    let (run, view) = (host.run(), host.view.clone());
    host.say(&FromHost::Applied(Applied { run, op: apply.op, pick: Some(pick), view })).await;
}

// ----- Off -----------------------------------------------------------------------------------

/// A whole answer as its bytes, less the clock.
async fn raw(rig: &Rig, request: &str) -> String {
    let mut wire = Wire::connect(rig.at, None).await;
    wire.send(request.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    timeout(WAIT, wire.0.read_to_end(&mut bytes)).await.unwrap().unwrap();
    String::from_utf8(bytes).unwrap().split("\r\n").filter(|line| !line.to_ascii_lowercase().starts_with("date:")).collect::<Vec<_>>().join("\r\n")
}

#[tokio::test]
async fn off_the_jam_paths_are_paths_there_are_not() {
    let rig = Rig::new("jam-off-paths", 1, &[1], false).await;
    let id = "0123456789abcdef".repeat(3);
    for method in ["GET", "HEAD", "POST", "OPTIONS"] {
        for tail in ["", "/live", "/"] {
            let request = |root: &str, extra: &str| format!("{method} /{root}/{id}{tail} HTTP/1.1\r\nHost: fixture.invalid\r\nX-Nexus-Scheme: https\r\n{extra}Connection: close\r\n\r\n");
            let unknown = raw(&rig, &request("pam", "")).await;
            assert_eq!(raw(&rig, &request("jam", "")).await, unknown, "{method} {tail}");
            let socket = "Upgrade: websocket\r\nOrigin: https://fixture.invalid:8443\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
            assert_eq!(raw(&rig, &request("jam", socket)).await, raw(&rig, &request("pam", socket)).await, "{method} {tail}");
        }
    }
}

#[tokio::test]
async fn off_a_jam_message_is_one_the_server_cannot_read() {
    let rig = Rig::new("jam-off-frame", 4, &[2], false).await;
    let frames = [r#"{"jam":{"v":1,"read":{"ask":1}}}"#, r#"{"pam":{"v":1,"read":{"ask":1}}}"#];
    for text in frames {
        // With the header or without it: off, it is a header the server does not know.
        for head in [host_opening(&rig.devices[0].bearer), jam_opening(&rig.devices[0].bearer), jam_opening(&rig.devices[0].bearer).replace("Jam: 1", "Jam: 7")] {
            let mut host = rig.open_host_with(0, &head).await;
            let mut other = rig.open_host(1).await;
            host.report(Some(1), true).await;
            while other.word().await.device.is_none() {}
            host.wire.masked(0x81, text.as_bytes()).await.unwrap();
            host.closed().await;
            let word = other.word().await;
            // As after any frame it cannot read: no ten seconds, and nobody is the host.
            assert_eq!((word.device, word.away), (None, false), "{text}");
        }
    }
}

#[tokio::test]
async fn on_a_line_that_did_not_ask_sees_nothing_new() {
    let (off, on) = (Rig::new("jam-same-off", 3, &[3], false).await, Rig::with_jams("jam-same-on", &[3]).await);
    let mut both = Vec::new();
    for rig in [&off, &on] {
        let mut heard = Vec::new();
        // Another device of the account does host one, where it can.
        let mut host = match &rig.jams {
            Some(_) => {
                let mut host = rig.open_jam(2).await;
                host.start().await;
                host.line
            }
            None => rig.open_host(2).await,
        };
        let (mut plain, ready) = rig.open(0).await;
        let mut judged = rig.open_host(1).await;
        heard.push(format!("{:?}", judged.last));
        plain.client(peer(ready.place, 1, 10)).await.unwrap();
        heard.push(format!("{:?}", judged.report(Some(1), true).await.n));
        let sound = host.sound(None, false, false);
        host.send(sound).await;
        for wire in [&mut plain, &mut judged.wire] {
            while let Ok(Some(frame)) = wire.frame_within(Duration::from_millis(200)).await {
                heard.push(match frame {
                    ServerFrame::Places(places) => format!("places {}", places.places.as_slice().len()),
                    ServerFrame::Host(word) => format!("{word:?}"),
                    other => format!("{other:?}").split(['(', ' ']).next().unwrap().to_owned(),
                });
            }
        }
        // And the message is refused it, as the same server refused it before.
        judged.wire.masked(0x81, br#"{"jam":{"v":1,"read":{"ask":1}}}"#).await.unwrap();
        judged.closed().await;
        both.push(heard);
    }
    assert_eq!(both[0], both[1]);
    assert_eq!(both[0].len(), 4, "{both:?}");
}

#[tokio::test]
async fn an_app_of_0_41_reads_the_new_hello_and_is_told_to_update() {
    let rig = Rig::with_jams("jam-hello", &[1]).await;
    let mut wire = Wire::connect(rig.at, None).await;
    let head = wire.request(&format!("GET {} HTTP/1.1\r\nHost: fixture.invalid\r\nX-Nexus-Scheme: https\r\nConnection: close\r\n\r\n", proto::HELLO)).await;
    let body = wire.body(&head).await;
    // An app of before the histories looks for "jams", and one of before J6 (0.41.31) for "jams2":
    // each finds nothing to offer.
    let said = String::from_utf8_lossy(&body);
    assert!(said.contains(r#""jams3""#) && !said.contains(r#""jams""#) && !said.contains(r#""jams2""#));
    let v0_41_28::Found::Backend(hello) = v0_41_28::classify(head.status, body.as_slice()) else { panic!("an app of today refuses it") };
    assert!(!hello.speaks.meets(&v0_41_28::SPEAKS), "it speaks nothing that app does, and that app has words for it");
}

#[tokio::test]
async fn on_the_header_is_read_strictly() {
    let rig = Rig::with_jams("jam-header", &[1]).await;
    let good = jam_opening(&rig.devices[0].bearer);
    for bad in [
        good.replace("X-Nexus-Jam: 1", "X-Nexus-Jam: 2"),
        good.replace("X-Nexus-Jam: 1", "X-Nexus-Jam: 1\r\nX-Nexus-Jam: 1"),
        good.replace("X-Nexus-Jam: 1", "X-Nexus-Jam: "),
        good.replace("X-Nexus-Host: 1\r\n", ""),
    ] {
        assert_eq!(Wire::connect(rig.at, None).await.request(&bad).await.status, 400);
    }
    let mut host = rig.open_jam(0).await;
    // Wrong inside, or not yet known here: an answer, and the line lives.
    for text in [r#"{"jam":{"v":2,"read":{"ask":1}}}"#, r#"{"jam":{}}"#, r#"{"jam":{"v":1,"read":{"ask":1,"x":1}}}"#] {
        host.line.wire.masked(0x81, text.as_bytes()).await.unwrap();
        assert!(matches!(host.told().await, ToHost::No(no) if no.why == Why::Unreadable));
    }
    assert!(!host.has_one().await);
}

// ----- A Jam ---------------------------------------------------------------------------------

#[tokio::test]
async fn a_jam_from_silence_to_the_first_song_and_its_end() {
    let rig = Rig::with_jams("jam-whole", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    assert!(started.link.text().starts_with(&format!("{ORIGIN}/jam/")));
    assert_eq!(host.try_start().await.err(), Some(Why::Already));
    let sam = Guest::join(&rig, &started, "Sam").await;
    let view = sam.view(|_| true).await;
    assert_eq!((view.state, view.open, view.here), (State::Waiting, true, 1));

    let apply = sam.ask_for(&mut host, 1, 5).await;
    assert_eq!((apply.name.as_str(), apply.mode), ("Sam", app::Mode::Waiting));
    applied(&mut host, &apply, 5).await;
    let view = sam.view(|view| view.later.len() == 1).await;
    assert_eq!((view.later[0].name.as_ref().unwrap().as_str(), view.later[0].by), ("Sam", Some(sam.welcome.participant)));
    assert!(matches!(sam.told().await, ToGuest::Result(result) if result.n == 1 && result.outcome == Outcome::Added));

    // The host starts its music: the seat first, then what plays.
    let sound = host.line.sound(Some(1), true, false);
    host.line.send(sound).await;
    let grant = loop {
        if let ToHost::Show(show) = host.told().await {
            break show.grant;
        }
    };
    assert_eq!(grant, 2);
    host.publish(1, |view| (view.state, view.now) = (Playing::Playing, now_playing(8))).await;
    host.publish(2, |view| (view.state, view.now) = (Playing::Playing, now_playing(9))).await;
    // What was made before it had the seat is shown to nobody.
    let view = sam.view(|view| view.state == State::Playing).await;
    assert_eq!(view.now.unwrap().song, SongId::from_bytes([9; 16]));
    // An older one, come late, changes nothing.
    let (run, older) = (host.run(), HostView { revision: 2, ..waiting() });
    host.say(&FromHost::Publish(Publish { run, grant: 2, view: older })).await;
    // A newer one that never came is asked for, and the view is made afresh from it.
    host.view.revision += 1;
    host.view.now = now_playing(10);
    let revision = host.view.revision;
    host.say(&FromHost::Pulse(Pulse { run, grant: 2, revision, clock: 11 })).await;
    assert!(matches!(host.told().await, ToHost::Show(show) if show.grant == 2));
    let view = host.view.clone();
    host.say(&FromHost::Publish(Publish { run, grant: 2, view })).await;
    let view = sam.view(|_| true).await;
    assert_eq!((view.state, view.now.unwrap().song), (State::Playing, SongId::from_bytes([10; 16])));

    let invitation = started.link.invitation();
    assert!(matches!(host.ask(FromHost::End(EndRun { ask: 50, run, record: None, last: None })).await, ToHost::Done(done) if done.ask == 50));
    assert_eq!(sam.closed().await, Closing::Ended);
    assert!(matches!(rig.jams().open(&invitation), Err(guest::Why::Unavailable)));
    assert_eq!(rig.jams().totals(), (0, 0));
    // It touched nothing else: the device is the host still, and may begin another.
    assert_eq!(host.line.report(Some(1), true).await.device, rig.device(0));
    (host.view.picks, host.view.state, host.view.now) = (Upto::none(), Playing::Waiting, None);
    let next = host.start().await;
    assert!(next.run != run && next.link.invitation() != invitation);
    assert!(matches!(rig.jams().open(&invitation), Err(guest::Why::Unavailable)));
}

#[tokio::test]
async fn an_end_takes_back_what_was_on_its_way_to_the_host() {
    let rig = Rig::with_jams("jam-end-first", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let (sam, ann) = (Guest::join(&rig, &started, "Sam").await, Guest::join(&rig, &started, "Ann").await);
    let _out = sam.ask_for(&mut host, 1, 5).await;
    let run = host.run();
    // Ann's waits behind Sam's, at the server. The end comes before either is answered.
    ann.line.say(FromGuest::Search(guest::Ask { n: 1, text: Typed::new("lake") }));
    host.say(&FromHost::End(EndRun { ask: 50, run, record: None, last: None })).await;
    for guest in [&sam, &ann] {
        assert_eq!(guest.closed().await, Closing::Ended);
        guest.line.say(FromGuest::Read(guest::Read { n: None }));
        assert_eq!(guest.line.closed(), Some(Closing::Ended));
    }
    // After the word that it is done, nothing more of it.
    while !matches!(host.told().await, ToHost::Done(_)) {}
    assert!(!host.has_one().await);
    let late = FromHost::Applied(Applied { run, op: 1, pick: Some(SongId::from_bytes([5; 16])), view: HostView { revision: 9, ..waiting() } });
    assert!(matches!(host.ask(late).await, ToHost::No(no) if no.why == Why::NoJam));
}

#[tokio::test]
async fn managing_is_the_hosts_alone() {
    let rig = Rig::with_jams("jam-manage", &[2, 1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let (sam, ann) = (Guest::join(&rig, &started, "Sam").await, Guest::join(&rig, &started, "Ann").await);
    let run = host.run();
    // Another device of the account, and another account, know of no Jam and manage none.
    for index in [1, 2] {
        let mut other = rig.open_jam(index).await;
        assert!(!other.has_one().await);
        for said in [FromHost::End(EndRun { ask: 1, run, record: None, last: None }), FromHost::Remove(Remove { ask: 1, run, participant: 1 }), FromHost::Replace(Replace { ask: 1, run, generation: 1 })] {
            assert!(matches!(other.ask(said).await, ToHost::No(no) if no.why == Why::NoJam));
        }
        assert_eq!(other.attach(run, started.proof).await.err(), Some(Why::NoJam));
    }
    assert!(matches!(host.ask(FromHost::Remove(Remove { ask: 3, run, participant: sam.welcome.participant })).await, ToHost::Done(_)));
    assert_eq!(sam.closed().await, Closing::Removed);
    let ToHost::Replaced(replaced) = host.ask(FromHost::Replace(Replace { ask: 4, run, generation: 1 })).await else { panic!() };
    assert_eq!(ann.closed().await, Closing::LinkReplaced);
    assert!(rig.jams().open(&started.link.invitation()).is_err());
    assert!(rig.jams().open(&replaced.link.invitation()).is_ok());
}

// ----- What ends it --------------------------------------------------------------------------

#[tokio::test]
async fn another_owner_the_car_and_leaving_each_end_it() {
    let rig = Rig::with_jams("jam-endings", &[2]).await;
    let mut host = rig.open_jam(0).await;
    let mut other = rig.open_host(1).await;
    for (number, why) in [Ending::OtherDevice, Ending::Car, Ending::Left].into_iter().enumerate() {
        let started = host.start().await;
        let sam = Guest::join(&rig, &started, "Sam").await;
        match why {
            Ending::OtherDevice => {
                other.report(Some(1), true).await;
            }
            // Neither has the seat: the app says these though nothing of its own plays.
            why => {
                let mut sound = host.line.sound(Some(number as u64), false, why == Ending::Car);
                sound.leaving = why == Ending::Left;
                host.line.send(sound).await;
            }
        }
        assert_eq!(host.over().await, why);
        assert_eq!(sam.closed().await, Closing::Ended, "and a guest is not told which");
        if why == Ending::OtherDevice {
            assert_eq!(host.try_start().await.err(), Some(Why::OtherDevice));
            let sound = Sound { leaving: true, sounding: false, act: None, age_ms: None, ..other.sound(Some(1), false, false) };
            other.send(sound).await;
            while other.word().await.device.is_some() {}
        }
    }
}

#[tokio::test]
async fn a_sign_out_and_a_restore_end_it_though_the_line_be_away() {
    for away in [false, true] {
        let rig = Rig::with_jams(&format!("jam-sign-out-{away}"), &[2]).await;
        let mut host = rig.open_jam(0).await;
        let started = host.start().await;
        let sam = Guest::join(&rig, &started, "Sam").await;
        let line = if away { drop(host); None } else { Some(host) };
        if away {
            sam.view(|view| view.state == State::HostAway).await;
        }
        rig.force_out(1, 0).await;
        assert_eq!(sam.closed().await, Closing::Ended, "away: {away}");
        assert_eq!(rig.jams().totals(), (0, 0));
        drop(line);

        let mut host = rig.open_jam(1).await;
        let started = host.start().await;
        let sam = Guest::join(&rig, &started, "Sam").await;
        if away {
            drop(host);
            sam.view(|view| view.state == State::HostAway).await;
        }
        rig.registry().put_back();
        assert_eq!(sam.closed().await, Closing::Ended, "away: {away}");
        assert_eq!(rig.jams().totals(), (0, 0));
    }
}

#[tokio::test]
async fn the_same_device_comes_back_inside_seventy_seconds_and_not_after() {
    let rig = Rig::with_jams("jam-grace", &[2]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let sam = Guest::join(&rig, &started, "Sam").await;
    let view = host.view.clone();
    drop(host);
    let away = sam.view(|view| view.state == State::HostAway).await;
    assert!(!away.open);

    let mut host = rig.open_jam(0).await;
    host.view = view;
    assert_eq!(host.attach(started.run, Proof::from_bytes([1; 32])).await.err(), Some(Why::NoJam));
    let attached = host.attach(started.run, started.proof).await.unwrap();
    assert_eq!((attached.jam.run, attached.jam.people.len(), attached.jam.generation), (started.run, 1, 1));
    sam.view(|view| view.state == State::Waiting && view.open).await;

    // A newer line of the same device, opened before the old one is known to be dead.
    let mut newer = rig.open_jam(0).await;
    newer.view = host.view.clone();
    newer.attach(started.run, started.proof).await.unwrap();
    sam.view(|view| view.open).await;

    tokio::time::pause();
    drop(newer);
    sam.view(|view| view.state == State::HostAway).await;
    tokio::time::advance(Duration::from_millis(limits::GRACE_MS - 1)).await;
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert_eq!((sam.line.closed(), rig.jams().totals()), (None, (1, 1)), "not before seventy seconds");
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(sam.closed().await, Closing::Ended);
    tokio::time::resume();
    let mut late = rig.open_jam(0).await;
    assert_eq!(late.attach(started.run, started.proof).await.err(), Some(Why::NoJam));
    assert!(!late.has_one().await);
}

/// In a lift or a tunnel nothing closes the old line: it is silent until the device is back on a
/// new one, and only then replaced.
#[tokio::test]
async fn a_host_back_after_fifty_silent_seconds_has_its_jam() {
    let rig = Rig::with_jams("jam-long-silence", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let sam = Guest::join(&rig, &started, "Sam").await;
    sam.view(|view| view.open).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(limits::FREEZE_MS)).await;
    sam.view(|view| view.state == State::HostAway).await;
    tokio::time::advance(Duration::from_millis(50_000 - limits::FREEZE_MS)).await;
    tokio::time::resume();

    let mut back = rig.open_jam(0).await;
    back.view = host.view.clone();
    let attached = back.attach(started.run, started.proof).await.expect("its Jam");
    assert_eq!((attached.jam.run, attached.jam.people.len(), attached.jam.generation), (started.run, 1, 1));
    sam.view(|view| view.state == State::Waiting && view.open).await;
}

/// A report and a Jam message that come together are taken in the order they came.
#[tokio::test]
async fn what_the_line_said_just_before_counts() {
    let rig = Rig::with_jams("jam-together", &[1]).await;
    let mut host = rig.open_jam(0).await;
    host.start().await;
    let mut sound = host.line.sound(Some(1), false, false);
    sound.leaving = true;
    let read = Envelope::new(&FromHost::Read(Ask { ask: 7 }).encode().unwrap()).unwrap();
    let mut together = Vec::new();
    for frame in [ClientFrame::Sound(sound), ClientFrame::Jam(read)] {
        together.extend(Wire::masked_bytes(0x81, frame.encode().unwrap().bytes()));
    }
    host.line.wire.send(&together).await.unwrap();
    assert_eq!(host.over().await, Ending::Left);
    assert!(matches!(host.told().await, ToHost::Mine(mine) if mine.ask == 7 && mine.jam.is_none()));
}

/// A Jam message that cannot be read is answered, however badly it is made, and the line, the
/// seat and the Jam go on. What is no Jam message closes the line as it always did.
#[tokio::test]
async fn a_badly_made_jam_message_does_not_cost_the_line() {
    let rig = Rig::with_jams("jam-badly-made", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let deep = format!(r#"{{"jam":{{"v":1,"publish":{}1{}}}}}"#, r#"{"a":"#.repeat(40), "}".repeat(40));
    let large = format!(r#"{{"jam":{{"v":1,"publish":"{}"}}}}"#, "a".repeat(limits::FROM_HOST_MAX));
    let huge = format!(r#"{{"jam":{{"v":1,"publish":"{}"}}}}"#, "a".repeat(line::MAX_TEXT_BYTES - 64));
    for bad in [
        r#"{"jam":{"v":1,"read":{"ask":1},"read":{"ask":1}}}"#, r#"{"jam":{"v":1,"v":1,"read":{"ask":1}}}"#, r#"{"jam":[]}"#, r#"{"jam":7}"#, r#"{"jam":null}"#,
        r#"{"jam":{"v":2,"read":{"ask":1}}}"#, r#"{"jam":{"v":1}}"#, r#"{"jam":{}}"#, r#"{"jam":{"v":1,"read":{"ask":1.5}}}"#, &deep, &large, &huge,
    ] {
        host.line.wire.masked(0x81, bad.as_bytes()).await.unwrap();
        let told = host.told().await;
        assert!(matches!(&told, ToHost::No(no) if no.ask.is_none() && no.why == Why::Unreadable), "{told:?} to {}", &bad[..bad.len().min(60)]);
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(host.has_one().await);
    let sam = Guest::join(&rig, &started, "Sam").await;
    sam.view(|view| view.open).await;

    for other in [
        r#"{"jam":{"v":1,"read":{"ask":1}},"heartbeat":{}}"#, r#"{"jam":{"v":1,"read":{"ask":1}},"jam":{"v":1,"read":{"ask":1}}}"#, r#"{"jam":{"v":1,"read":{"ask":1}}"#,
        r#"{"jam":{}} x"#, r#"["jam"]"#, r#"{"Jam":{}}"#, "", r#"{"sound":{"jam":{}}}"#,
    ] {
        let rig = Rig::with_jams("jam-not-one", &[1]).await;
        let mut host = rig.open_jam(0).await;
        host.start().await;
        host.line.wire.masked(0x81, other.as_bytes()).await.unwrap();
        host.line.closed().await;
        let device = &rig.devices[0];
        assert!(!rig.registry().is_current(device.account, device.device, host.line.ready.place), "{other}");
    }
}

/// A line closed for what it sent gets no ten seconds.
#[tokio::test]
async fn a_host_the_server_had_to_close_has_no_way_back() {
    let rig = Rig::with_jams("jam-no-grace", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let sam = Guest::join(&rig, &started, "Sam").await;
    host.line.wire.masked(0x82, b"x").await.unwrap();
    assert_eq!(sam.closed().await, Closing::Ended);
}

/// What has been written to the server is read there, with no time passing.
async fn all_read() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn time_alone_ends_one_nobody_speaks_for() {
    let rig = Rig::with_jams("jam-silent", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let sam = Guest::join(&rig, &started, "Sam").await;
    sam.view(|_| true).await;
    tokio::time::pause();
    // The last word there is of the Jam, on a clock that stands from here on.
    let last = Pulse { run: started.run, grant: started.grant, revision: host.view.revision, clock: 10 };
    host.say(&FromHost::Pulse(last)).await;
    all_read().await;
    tokio::time::advance(Duration::from_millis(limits::FREEZE_MS)).await;
    sam.view(|view| view.state == State::HostAway).await;
    // The line goes on speaking for itself, as it would be closed for its silence before that. It
    // is no word of the Jam's.
    let (mut gone, before) = (limits::FREEZE_MS, limits::EXPIRE_MS - 1);
    while gone < before {
        let step = line::HEARTBEAT_MS.min(before - gone);
        tokio::time::advance(Duration::from_millis(step)).await;
        host.line.wire.client(ClientFrame::Heartbeat {}).await.unwrap();
        all_read().await;
        gone += step;
    }
    assert_eq!((sam.line.closed(), rig.jams().totals()), (None, (1, 1)), "not before its time");
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(sam.closed().await, Closing::Ended);
    tokio::time::resume();
    assert_eq!(host.over().await, Ending::HostLost);
    // The line itself is as it was.
    assert_eq!(host.line.report(Some(1), true).await.device, rig.device(0));
}

// ----- Beside the line's own work ------------------------------------------------------------

/// Both volume keys held, and a Jam as busy as it may be: nothing of the line's is lost, late
/// or out of order, and the Jam goes on.
#[tokio::test]
async fn held_volume_keys_lose_nothing_to_a_busy_jam() {
    let rig = Rig::with_jams("jam-volume", &[2]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let place = host.line.ready.place;
    let (mut phone, _) = rig.open(1).await;
    let guests = {
        let mut guests = Vec::new();
        for number in 0..8 {
            guests.push(Guest::join(&rig, &started, &format!("Guest {number}")).await);
        }
        guests
    };
    let (mut heard, mut searches, mut worst) = (0u8, [0; 2], Duration::ZERO);
    for turn in 0..40u8 {
        let sent = Instant::now();
        phone.client(peer(place, turn, 40)).await.unwrap();
        // Each twice a second and no more: four messages a second are all a guest may send.
        for (index, guest) in guests.iter().enumerate() {
            match (usize::from(turn) + index) % 12 {
                0 => guest.line.say(FromGuest::Search(guest::Ask { n: u64::from(turn) + 1, text: Typed::new(&format!("song {index}")) })),
                6 => guest.line.say(FromGuest::Read(guest::Read { n: None })),
                _ => {}
            }
        }
        loop {
            match host.line.wire.frame().await.unwrap() {
                ServerFrame::Peer(peer) => {
                    assert_eq!(peer.nonce, Nonce::from_bytes([turn; 16]), "in order");
                    worst = worst.max(sent.elapsed());
                    heard += 1;
                    break;
                }
                ServerFrame::Jam(message) => if let Ok(ToHost::Search(search)) = ToHost::read(message.bytes()) {
                    searches[usize::from(turn >= 20)] += 1;
                    let (run, library) = (host.run(), host.view.library);
                    host.say(&FromHost::Matches(Matches { run, query: search.query, library, found: Some(Upto::none()) })).await;
                },
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_millis(55)).await;
    }
    assert_eq!(heard, 40);
    // Three a second is the most a host is asked: the first three alone would say nothing of
    // how the Jam fares beside the keys.
    assert!(searches[0] >= 3 && searches[1] >= 3, "the Jam was served too: {searches:?}");
    // (By the wall clock, on a machine that may be doing anything else.)
    assert!(worst < Duration::from_millis(1_500), "{worst:?}");
    println!("held keys: worst {worst:?} from phone to host, beside {searches:?} searches");
    assert!(rig.registry().is_current(rig.devices[0].account, rig.devices[0].device, place));
}

/// A host that stops reading keeps its place exactly as long as it would with no Jam.
#[tokio::test]
async fn a_full_jam_slot_takes_nothing_from_the_lines_own_room() {
    let rig = Rig::with_jams("jam-full", &[2]).await;
    let mut wire = Wire::connect(rig.at, Some(4096)).await;
    assert_eq!(wire.request(&jam_opening(&rig.devices[0].bearer)).await.status, 101);
    let Some(ServerFrame::Ready(ready)) = wire.frame().await else { panic!("ready is first") };
    let mut host = JamHost {
        line: HostLine { wire, ready, seq: 0, last: None, index: 0, started: Default::default() }, asks: 0, view: waiting(), run: None, record: None,
    };
    let started = host.start().await;
    let place = host.line.ready.place;
    let mut guests = Vec::new();
    for number in 0..limits::PLACES {
        guests.push(Guest::join(&rig, &started, &format!("Guest number {number}")).await);
    }
    // It reads no more. Everybody comes and goes, searches and asks, for as long as the rates
    // allow, and it keeps asking things of its own.
    for round in 1..=12u64 {
        for guest in &guests {
            guest.line.say(FromGuest::Search(guest::Ask { n: round, text: Typed::new("anything") }));
        }
        let ask = FromHost::Read(Ask { ask: round });
        host.say(&ask).await;
    }
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let device = &rig.devices[0];
    assert!(rig.registry().is_current(device.account, device.device, place));
    // The whole of its ordinary room is still there: fifteen frames and the one on the wire.
    let (mut phone, _) = rig.open(1).await;
    for marker in 0..14 {
        phone.client(peer(place, marker, 1024)).await.unwrap();
        assert!(phone.frame_within(NO_FRAME).await.is_err(), "taken, at {marker}");
    }
    assert!(rig.registry().is_current(device.account, device.device, place));
    // And when it reads again, its own come in order and the Jam's are still whole.
    let (mut own, mut jam) = (Vec::new(), 0);
    while let Ok(Some(frame)) = host.line.wire.frame_within(Duration::from_millis(400)).await {
        match frame {
            ServerFrame::Peer(peer) => own.push(peer.nonce),
            ServerFrame::Jam(message) => {
                ToHost::read(message.bytes()).unwrap();
                jam += 1;
            }
            _ => {}
        }
    }
    assert_eq!(own, (0..14).map(|marker| Nonce::from_bytes([marker; 16])).collect::<Vec<_>>());
    assert!(jam >= 1, "{jam}");
}

/// The way to the host stands still for far longer than one write may take, with Jam messages
/// on their way to it. A write of the Jam's that never ends is the Jam's loss alone: the line,
/// which has nothing of its own to send, lives as it would have with no Jam.
#[tokio::test]
async fn a_jam_message_that_cannot_be_written_does_not_cost_the_line() {
    let rig = Rig::with_jams("jam-stuck", &[2]).await;
    let mut wire = Wire::connect(rig.at, Some(4096)).await;
    assert_eq!(wire.request(&jam_opening(&rig.devices[0].bearer)).await.status, 101);
    let Some(ServerFrame::Ready(ready)) = wire.frame().await else { panic!("ready is first") };
    let mut host = JamHost {
        line: HostLine { wire, ready, seq: 0, last: None, index: 0, started: Default::default() }, asks: 0, view: waiting(), run: None, record: None,
    };
    let started = host.start().await;
    let (place, device) = (host.line.ready.place, &rig.devices[0]);
    let mut guests = Vec::new();
    for number in 0..limits::PLACES {
        guests.push(Guest::join(&rig, &started, &format!("Guest number {number} 👩🏽‍🎤👩🏽‍🎤")).await);
    }
    // It reads no more, for three times what one write is given. Its people come and go.
    let from = Instant::now();
    let mut round = 0;
    while from.elapsed() < 3 * nexus_music_server::bounds::LIVE_WRITE_DEADLINE {
        round += 1;
        for guest in guests.iter().take(4) {
            guest.line.say(FromGuest::Search(guest::Ask { n: round, text: Typed::new("anything") }));
        }
        if round % 4 == 0 && let Some(guest) = guests.pop() {
            guest.line.say(FromGuest::Leave(Default::default()));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(rig.registry().is_current(device.account, device.device, place), "closed after {:?}", from.elapsed());
    }
    // When it reads again, all that comes is whole, its own is there, and the Jam is too.
    let (mut phone, _) = rig.open(1).await;
    phone.client(peer(place, 5, 1024)).await.unwrap();
    let (mut own, mut jam) = (0, 0);
    while own == 0 {
        match host.line.wire.frame().await.expect("the line is open") {
            ServerFrame::Peer(peer) => {
                assert_eq!(peer.nonce, Nonce::from_bytes([5; 16]));
                own += 1;
            }
            ServerFrame::Jam(message) => {
                ToHost::read(message.bytes()).unwrap();
                jam += 1;
            }
            _ => {}
        }
    }
    assert!(jam > 3, "{jam}");
    // Having been heard again, it is told the rest: the people as they are now.
    host.say(&FromHost::Read(Ask { ask: 77 })).await;
    loop {
        if let ToHost::People(people) = host.told().await
            && people.people.len() == guests.len()
        {
            break;
        }
    }
    assert!(host.has_one().await);
}

/// The same, with a host that goes on speaking while it does not read. Being heard from sets
/// nothing more on its way behind a message of the Jam's that stands still, and the line's own
/// next is given the time it would have had, however long the Jam's has stood there.
#[tokio::test]
async fn a_host_heard_from_while_its_way_stands_still_keeps_its_line() {
    let rig = Rig::with_jams("jam-heard", &[2]).await;
    let mut wire = Wire::connect(rig.at, Some(4096)).await;
    assert_eq!(wire.request(&jam_opening(&rig.devices[0].bearer)).await.status, 101);
    let Some(ServerFrame::Ready(ready)) = wire.frame().await else { panic!("ready is first") };
    let mut host = JamHost {
        line: HostLine { wire, ready, seq: 0, last: None, index: 0, started: Default::default() }, asks: 0, view: waiting(), run: None, record: None,
    };
    let started = host.start().await;
    let (place, device) = (host.line.ready.place, &rig.devices[0]);
    let mut guests = Vec::new();
    for number in 0..limits::PLACES {
        guests.push(Guest::join(&rig, &started, &format!("Guest number {number} 👩🏽‍🎤👩🏽‍🎤")).await);
    }
    let from = Instant::now();
    let mut round = 0u64;
    while from.elapsed() < nexus_music_server::bounds::WRITE_DEADLINE + 2 * nexus_music_server::bounds::LIVE_WRITE_DEADLINE {
        // It asks for the list of people three times a second and reads none of the answers.
        let ask = FromHost::Read(Ask { ask: round });
        host.say(&ask).await;
        for guest in guests.iter().take(4) {
            guest.line.say(FromGuest::Search(guest::Ask { n: round + 1, text: Typed::new("anything") }));
        }
        round += 1;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(rig.registry().is_current(device.account, device.device, place), "closed after {:?}", from.elapsed());
    }
    // It reads again. What was on its way comes, the last of it only as far as the connection
    // had taken it; with the next of its own the rest of that comes too, and the Jam goes on.
    let (mut phone, _) = rig.open(1).await;
    let speaks = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        phone.client(peer(place, 5, 1024)).await.unwrap();
    };
    let reads = async {
        loop {
            match host.line.wire.frame().await.expect("the line is open") {
                ServerFrame::Peer(peer) => return assert_eq!(peer.nonce, Nonce::from_bytes([5; 16])),
                ServerFrame::Jam(message) => drop(ToHost::read(message.bytes()).unwrap()),
                _ => {}
            }
        }
    };
    tokio::join!(speaks, reads);
    host.say(&FromHost::Read(Ask { ask: 7_000 })).await;
    while !matches!(host.told().await, ToHost::Mine(mine) if mine.ask == 7_000) {}
}

/// The host's side of the same evening: it answers each press of a phone's held volume keys,
/// everything the server asks of it, and shows its state twice a second, and is never over the
/// twenty messages a second that would close its line.
#[tokio::test]
async fn a_busy_jam_leaves_the_host_room_to_answer_held_volume_keys() {
    // The most an app sends of its own in a second beside held keys, sound notices included.
    const OWN: u64 = 15;
    let rig = Rig::with_jams("jam-host-side", &[2]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let place = host.line.ready.place;
    let (mut phone, ready) = rig.open(1).await;
    let mut guests = Vec::new();
    for number in 0..limits::PLACES {
        guests.push(Guest::join(&rig, &started, &format!("Guest {number}")).await);
    }
    while host.line.wire.frame_within(NO_FRAME).await.is_ok() {}
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    let (mut answered, mut sent) = (0, Vec::new());
    for step in 0..OWN * 8 {
        for (index, guest) in guests.iter().enumerate() {
            if step % 8 == index as u64 % 8 {
                guest.line.say(FromGuest::Search(guest::Ask { n: step + 1, text: Typed::new("anything") }));
                guest.line.say(FromGuest::Read(guest::Read { n: None }));
            }
        }
        phone.client(peer(place, step as u8, 40)).await.unwrap();
        loop {
            match host.line.wire.frame().await.expect("the line is open") {
                ServerFrame::Peer(_) => break,
                ServerFrame::Jam(message) => {
                    if let Ok(ToHost::Search(search)) = ToHost::read(message.bytes()) {
                        let found = Upto::new(vec![Song { handle: Handle::from_bytes([3; 16]), title: shown("Found"), artist: shown("Band") }]);
                        let (run, library) = (host.run(), host.view.library);
                        host.say(&FromHost::Matches(Matches { run, query: search.query, library, found })).await;
                        sent.push(tokio::time::Instant::now());
                        answered += 1;
                    }
                }
                _ => {}
            }
        }
        host.line.wire.client(peer(ready.place, step as u8, 40)).await.unwrap();
        sent.push(tokio::time::Instant::now());
        if step % 8 == 0 {
            host.publish(started.grant, |_| {}).await;
            sent.push(tokio::time::Instant::now());
        }
        // What was sent is read before time moves on.
        while !matches!(phone.frame().await.expect("the phone's line is open"), ServerFrame::Peer(peer) if peer.nonce == Nonce::from_bytes([step as u8; 16])) {}
        tokio::time::advance(Duration::from_millis(1_000 / OWN + 1)).await;
        assert!(rig.registry().is_current(rig.devices[0].account, rig.devices[0].device, place), "closed at step {step}: {} sent", sent.len());
    }
    tokio::time::resume();
    let most = sent.iter().enumerate().map(|(index, at)| sent[index..].iter().take_while(|later| **later - *at < Duration::from_secs(1)).count()).max();
    println!("host side: {} sent in eight seconds, {answered} of them answers, {most:?} in the busiest second", sent.len());
    assert!(answered >= 12, "the Jam was served too: {answered}");
    assert!(most >= Some(19), "busy enough to show it: {most:?}");
}
