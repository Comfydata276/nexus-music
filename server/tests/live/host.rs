//! The judge on the live line (design D2, slice S25): `X-Nexus-Host` on the opening, the
//! first word after Ready, a word in answer to every report, one slot of waiting words, the
//! close causes told apart, and a line that did not ask seeing nothing new.

use super::*;
use nexus_core::nexus::host::{AWAY_MS, LEASE_MS};
use nexus_core::nexus::line::{Press, RunId, Sound, SoundState, Word};

fn host_opening(bearer: &Session) -> String {
    opening(bearer).replace("X-Nexus-Scheme: https", "X-Nexus-Scheme: https\r\nX-Nexus-Host: 1")
}

fn run_of(index: usize) -> RunId {
    RunId::from_bytes([index as u8 + 0x40; 16])
}

/// A line that asked for words, and what it has heard.
struct HostLine {
    wire: Wire,
    ready: Ready,
    seq: u64,
    last: Word,
    heard_at: Instant,
    index: usize,
}

impl Rig {
    async fn open_host(&self, index: usize) -> HostLine {
        let mut wire = Wire::connect(self.at, None).await;
        let head = wire.request(&host_opening(&self.devices[index].bearer)).await;
        assert_eq!(head.status, 101);
        let Some(ServerFrame::Ready(ready)) = wire.frame().await else { panic!("ready is first") };
        let mut line = HostLine { wire, ready, seq: 0, last: dummy_word(), heard_at: Instant::now(), index };
        let word = line.word().await;
        assert_eq!((word.n, word.seen), (1, 0), "the first word, straight after Ready");
        assert_eq!(word.epoch, self.registry().epoch());
        line
    }
}

fn dummy_word() -> Word {
    Word {
        n: 1, epoch: nexus_core::nexus::line::Epoch::from_bytes([0; 16]), rev: 0, device: None, act: None, away: false,
        car: false, seen: 0, retired: None,
    }
}

impl HostLine {
    /// The next word, passing over the other frames a line is sent.
    async fn word(&mut self) -> Word {
        loop {
            match self.wire.frame().await {
                Some(ServerFrame::Host(word)) => {
                    assert!(word.n > self.last.n || word.n == 1, "serials rise on a socket");
                    self.last = word.clone();
                    self.heard_at = Instant::now();
                    return word;
                }
                Some(ServerFrame::Places(_) | ServerFrame::Heartbeat {}) => {}
                other => panic!("a word, not {other:?}"),
            }
        }
    }

    /// Words until one answers this line's latest report.
    async fn answer(&mut self) -> Word {
        loop {
            let word = self.word().await;
            if word.seen == self.seq {
                return word;
            }
        }
    }

    fn sound(&mut self, n: Option<u64>, state: Option<SoundState>, car: bool) -> Sound {
        self.seq += 1;
        Sound {
            seq: self.seq,
            press: n.map(|n| Press { run: run_of(self.index), n }),
            state,
            age_ms: n.map(|_| 0),
            heard: self.last.n,
            // How long before this write the device received the word it names.
            since_ms: self.heard_at.elapsed().as_millis() as u64,
            car,
            moving: None, picked: None, offer: None, by: None, release: false, leaving: false,
        }
    }

    async fn report(&mut self, n: Option<u64>, state: Option<SoundState>) -> Word {
        let sound = self.sound(n, state, false);
        self.wire.client(ClientFrame::Sound(sound)).await.unwrap();
        self.answer().await
    }

    async fn send(&mut self, sound: Sound) {
        self.wire.client(ClientFrame::Sound(sound)).await.unwrap();
    }
}

const SOUNDING: Option<SoundState> = Some(SoundState::Sounding);
const QUIET: Option<SoundState> = Some(SoundState::Quiet);

#[tokio::test]
async fn the_first_word_follows_ready_and_every_report_is_answered() {
    let rig = Rig::new("host-first", 2, &[2], false).await;
    let mut line = rig.open_host(0).await;
    assert_eq!(line.last.device, None);
    let word = line.report(None, None).await;
    assert_eq!((word.seen, word.device), (1, None));
    let word = line.report(Some(1), SOUNDING).await;
    assert_eq!(word.device, Some(rig.devices[0].device));
    assert_eq!(word.act, Some(Press { run: run_of(0), n: 1 }));
    let rev = word.rev;
    let word = line.report(Some(1), QUIET).await;
    assert_eq!((word.seen, word.rev), (3, rev), "the host's own facts do not move the revision");
}

#[tokio::test]
async fn an_old_style_line_beside_a_new_style_line_sees_nothing_new() {
    let rig = Rig::new("host-old-beside-new", 3, &[2], false).await;
    let (mut old, old_ready) = rig.open(0).await;
    let mut new = rig.open_host(1).await;
    // The old line hears of the new place as it always has.
    let Some(ServerFrame::Places(places)) = old.frame().await else { panic!("membership") };
    assert_eq!(places.places.as_slice().len(), 2);
    new.report(Some(1), SOUNDING).await;
    new.report(Some(2), SOUNDING).await;
    new.report(Some(2), QUIET).await;
    assert!(old.frame_within(Duration::from_millis(200)).await.is_err(), "no word, no frame, for the old line");
    // The relay between them is as it was.
    new.wire.client(peer(old_ready.place, 3, 10)).await.unwrap();
    let Some(ServerFrame::Peer(got)) = old.frame().await else { panic!("relayed") };
    assert_eq!(got.from, new.ready.place);
    old.client(peer(new.ready.place, 4, 10)).await.unwrap();
    let Some(ServerFrame::Peer(got)) = new.wire.frame().await else { panic!("relayed back") };
    assert_eq!(got.from, old_ready.place);
    // An old-style line that sends a report is closed, as for any frame it could not send.
    let sound = new.sound(Some(1), SOUNDING, false);
    old.client(ClientFrame::Sound(sound)).await.unwrap();
    assert!(old.frame().await.is_none());
    // And the new line's seat is untouched by it.
    let word = new.report(None, None).await;
    assert_eq!(word.device, Some(rig.devices[1].device));
}

#[tokio::test]
async fn a_later_start_takes_the_seat_and_the_loser_is_told() {
    let rig = Rig::new("host-later-start", 2, &[2], false).await;
    let mut a = rig.open_host(0).await;
    let mut b = rig.open_host(1).await;
    let word = a.report(Some(1), SOUNDING).await;
    assert_eq!(word.device, Some(rig.devices[0].device));
    tokio::time::sleep(Duration::from_millis(30)).await;
    let word = b.report(Some(1), SOUNDING).await;
    assert_eq!(word.device, Some(rig.devices[1].device));
    // A reported nothing, and is told at once that its activation is retired.
    let told = a.word().await;
    assert_eq!(told.device, Some(rig.devices[1].device));
    assert_eq!(told.retired, Some(Press { run: run_of(0), n: 1 }));
    assert_eq!(told.rev, word.rev);
    // Its stale report changes nothing, and its answer carries the mark again.
    let word = a.report(Some(1), SOUNDING).await;
    assert_eq!((word.device, word.retired), (Some(rig.devices[1].device), Some(Press { run: run_of(0), n: 1 })));
}

#[tokio::test]
async fn the_host_s_line_closed_comes_back_inside_ten_seconds() {
    let rig = Rig::new("host-away", 2, &[2], false).await;
    let mut a = rig.open_host(0).await;
    let mut b = rig.open_host(1).await;
    a.report(Some(1), SOUNDING).await;
    let rev = b.word().await.rev;
    drop(a);
    let away = b.word().await;
    assert!(away.away);
    assert_eq!((away.device, away.rev), (Some(rig.devices[0].device), rev + 1));
    let mut a = rig.open_host(0).await;
    let back = a.report(Some(1), SOUNDING).await;
    assert_eq!((back.device, back.away, back.rev), (Some(rig.devices[0].device), false, rev + 1));
    assert!(!b.word().await.away, "the followers are told it is back");
    // Once more, and this time it does not come back: nobody after ten seconds.
    drop(a);
    assert!(b.word().await.away);
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(AWAY_MS as u64 + 500)).await;
    tokio::time::resume();
    let gone = b.word().await;
    assert_eq!((gone.device, gone.away), (None, false));
}

#[tokio::test]
async fn each_close_cause_is_told_apart_on_the_wire() {
    // One host and one follower each time; the follower reads the outcome in its words.
    async fn host_then(rig: &Rig) -> (HostLine, HostLine) {
        let mut a = rig.open_host(0).await;
        let mut b = rig.open_host(1).await;
        a.report(Some(1), SOUNDING).await;
        let word = b.word().await;
        assert_eq!(word.device, Some(rig.devices[0].device));
        (a, b)
    }
    async fn outcome(b: &mut HostLine) -> (bool, bool) {
        let word = b.word().await;
        (word.device.is_some(), word.away)
    }

    let rig = Rig::new("host-close-device", 2, &[2], false).await;
    let (mut a, mut b) = host_then(&rig).await;
    a.wire.masked(0x88, &[]).await.unwrap();
    assert_eq!(outcome(&mut b).await, (true, true), "closed by the device: away");

    let rig = Rig::new("host-close-transport", 2, &[2], false).await;
    let (a, mut b) = host_then(&rig).await;
    drop(a);
    assert_eq!(outcome(&mut b).await, (true, true), "the connection failed: away");

    let rig = Rig::new("host-close-replaced", 2, &[2], false).await;
    let (_a, mut b) = host_then(&rig).await;
    let _newer = rig.open_host(0).await;
    assert_eq!(outcome(&mut b).await, (true, true), "replaced by a newer line: away");

    let rig = Rig::new("host-close-unreadable", 2, &[2], false).await;
    let (mut a, mut b) = host_then(&rig).await;
    a.wire.masked(0x81, br#"{"sound":{"seq":1}}"#).await.unwrap();
    assert_eq!(outcome(&mut b).await, (false, false), "a frame it could not read: nobody");

    let rig = Rig::new("host-close-too-many", 2, &[2], false).await;
    let (mut a, mut b) = host_then(&rig).await;
    for _ in 0..=line::MAX_MESSAGES_PER_SECOND {
        if a.wire.client(ClientFrame::Heartbeat {}).await.is_err() {
            break;
        }
    }
    assert_eq!(outcome(&mut b).await, (false, false), "too many messages: nobody");

    let rig = Rig::new("host-close-ended", 2, &[2], false).await;
    let (_a, mut b) = host_then(&rig).await;
    rig.force_out(1, 0).await;
    assert_eq!(outcome(&mut b).await, (false, false), "signed out: nobody");

    let rig = Rig::new("host-close-silence", 2, &[2], false).await;
    let (_a, mut b) = host_then(&rig).await;
    tokio::time::pause();
    // B keeps talking; A says nothing for 75 seconds.
    for _ in 0..4 {
        tokio::time::advance(Duration::from_millis(line::HEARTBEAT_MS / 2)).await;
        b.wire.client(ClientFrame::Heartbeat {}).await.unwrap();
    }
    tokio::time::advance(Duration::from_millis(line::SILENCE_MS - 2 * line::HEARTBEAT_MS + 1_000)).await;
    tokio::time::resume();
    assert_eq!(outcome(&mut b).await, (false, false), "silence: nobody");
}

#[tokio::test]
async fn a_lease_is_said_in_the_word_and_lapses() {
    let rig = Rig::new("host-lease", 2, &[2], false).await;
    let mut p = rig.open_host(0).await;
    let mut b = rig.open_host(1).await;
    let sound = p.sound(Some(1), SOUNDING, true);
    p.send(sound).await;
    let word = p.answer().await;
    assert!(word.car);
    assert!(b.word().await.car);
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(LEASE_MS as u64 + 500)).await;
    tokio::time::resume();
    let lapsed = b.word().await;
    assert_eq!((lapsed.car, lapsed.device, lapsed.rev), (false, Some(rig.devices[0].device), word.rev));
}

#[tokio::test]
async fn reports_are_read_strictly() {
    let rig = Rig::new("host-strict", 2, &[2], false).await;
    let good = |seq: u64, heard: u64, age: &str| format!(
        r#"{{"sound":{{"seq":{seq},"press":{{"run":"{}","n":1}},"state":"sounding","age_ms":{age},"heard":{heard},"since_ms":0,"car":false,"move":null,"picked":null,"offer":null,"by":null,"release":false,"leaving":false}}}}"#,
        run_of(0).to_hex(),
    );
    // An age of a year and a word serial from the future are readable: the press time is
    // unknown, and an unknown time still takes an empty seat.
    let mut a = rig.open_host(0).await;
    a.wire.masked(0x81, good(1, 999, &(366u64 * 24 * 3600 * 1000).to_string()).as_bytes()).await.unwrap();
    a.seq = 1;
    let word = a.answer().await;
    assert_eq!(word.device, Some(rig.devices[0].device));
    // A known later press on the other device displaces it: known against unknown.
    let mut b = rig.open_host(1).await;
    let word = b.report(Some(1), SOUNDING).await;
    assert_eq!(word.device, Some(rig.devices[1].device));
    // A missing field, and a negative age, close the line as unreadable.
    for bad in [
        good(2, 1, "0").replace(r#","leaving":false"#, ""),
        good(2, 1, "-5"),
        good(0, 1, "0"),
        good(2, 0, "0"),
        good(2, 1, "0").replace(r#""by":null"#, r#""by":{"device":1,"run":"00000000000000000000000000000000","n":0}"#),
    ] {
        let mut line = rig.open_host(0).await;
        line.wire.masked(0x81, bad.as_bytes()).await.unwrap();
        loop {
            match line.wire.frame().await {
                None => break,
                Some(ServerFrame::Host(_) | ServerFrame::Places(_) | ServerFrame::Heartbeat {}) => {}
                other => panic!("closed without a word, not {other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn twenty_reports_a_second_are_each_dealt_with() {
    let rig = Rig::new("host-twenty", 1, &[1], false).await;
    let mut a = rig.open_host(0).await;
    for _ in 0..line::MAX_MESSAGES_PER_SECOND {
        let sound = a.sound(Some(1), SOUNDING, false);
        a.send(sound).await;
    }
    let word = a.answer().await;
    assert_eq!(word.seen, line::MAX_MESSAGES_PER_SECOND as u64);
    assert_eq!(word.device, Some(rig.devices[0].device));
}

/// Also 4.12's `a_later_word_always_takes_the_slot`, on the real socket.
#[tokio::test]
async fn a_line_that_never_reads_keeps_one_slot_and_is_not_dropped() {
    let rig = Rig::new("host-slot", 2, &[2], false).await;
    let mut wire = Wire::connect(rig.at, Some(4096)).await;
    let head = wire.request(&host_opening(&rig.devices[0].bearer)).await;
    assert_eq!(head.status, 101);
    // A never reads after this; B's presses change the seat over and over, each a word to A.
    let mut b = rig.open_host(1).await;
    for n in 1..=100u64 {
        b.report(Some(n), SOUNDING).await;
        if n % 15 == 0 {
            tokio::time::sleep(Duration::from_millis(1_050)).await;
        }
    }
    // When A reads at last, its line is still there and the word it gets last is the newest.
    let Some(ServerFrame::Ready(ready)) = wire.frame().await else { panic!("ready is first") };
    let a = &rig.devices[0];
    assert!(rig.registry().is_current(a.account, a.device, ready.place), "the slot never overflows");
    let mut last = None;
    while let Ok(Some(frame)) = wire.frame_within(Duration::from_millis(300)).await {
        if let ServerFrame::Host(word) = frame {
            last = Some(word);
        }
    }
    let last = last.unwrap();
    assert_eq!(last.device, Some(rig.devices[1].device));
    assert_eq!(last.rev, b.last.rev);
}

#[tokio::test]
async fn a_bad_host_header_is_refused_at_the_gate() {
    let rig = Rig::new("host-header", 1, &[1], false).await;
    let good = host_opening(&rig.devices[0].bearer);
    for bad in [
        good.replace("X-Nexus-Host: 1", "X-Nexus-Host: 2"),
        good.replace("X-Nexus-Host: 1", "X-Nexus-Host: 1\r\nX-Nexus-Host: 1"),
        good.replace("X-Nexus-Host: 1", "X-Nexus-Host: "),
    ] {
        let mut socket = Wire::connect(rig.at, None).await;
        assert_eq!(socket.request(&bad).await.status, 400);
    }
    rig.open_host(0).await;
}

#[tokio::test]
async fn a_host_whose_frames_cannot_be_written_is_nobody_at_once() {
    let rig = Rig::new("host-close-stalled", 2, &[2], false).await;
    let mut wire = Wire::connect(rig.at, Some(4096)).await;
    assert_eq!(wire.request(&host_opening(&rig.devices[0].bearer)).await.status, 101);
    let Some(ServerFrame::Ready(ready)) = wire.frame().await else { panic!("ready is first") };
    let Some(ServerFrame::Host(_)) = wire.frame().await else { panic!("the first word") };
    let sound = Sound {
        seq: 1, press: Some(Press { run: run_of(0), n: 1 }), state: SOUNDING, age_ms: None, heard: 1, since_ms: 0,
        car: false, moving: None, picked: None, offer: None, by: None, release: false, leaving: false,
    };
    wire.client(ClientFrame::Sound(sound)).await.unwrap();
    // A is the host and now never reads. B's large messages to it fill its mailbox.
    let mut b = rig.open_host(1).await;
    assert_eq!(b.last.device, Some(rig.devices[0].device));
    let mut nobody = false;
    'send: for marker in 1..=40 {
        b.wire.client(peer(ready.place, marker, 245 * 1024)).await.unwrap();
        while let Ok(Some(frame)) = b.wire.frame_within(Duration::from_millis(80)).await {
            if let ServerFrame::Host(word) = frame
                && word.device.is_none()
            {
                assert!(!word.away, "nobody at once, not away");
                nobody = true;
                break 'send;
            }
        }
    }
    assert!(nobody, "the stalled host's line was dropped and nobody is the host");
}

#[tokio::test]
async fn fifteen_minutes_quiet_make_nobody_on_a_driven_clock() {
    let rig = Rig::new("host-quiet", 2, &[2], false).await;
    let mut a = rig.open_host(0).await;
    let mut b = rig.open_host(1).await;
    a.report(Some(1), SOUNDING).await;
    assert_eq!(b.word().await.device, Some(rig.devices[0].device));
    a.report(Some(1), QUIET).await;
    tokio::time::pause();
    // Both lines keep talking, and the host's later quiet reports do not move its first quiet.
    for step in 0..44 {
        tokio::time::advance(Duration::from_secs(20)).await;
        a.wire.client(ClientFrame::Heartbeat {}).await.unwrap();
        b.wire.client(ClientFrame::Heartbeat {}).await.unwrap();
        if step % 10 == 0 {
            let sound = a.sound(Some(1), QUIET, false);
            a.send(sound).await;
        }
    }
    // 880 seconds: still the host. Then past 900.
    let rig_host = rig.devices[0].device;
    assert_eq!(a.report(None, None).await.device, Some(rig_host), "not before fifteen minutes");
    tokio::time::advance(Duration::from_secs(25)).await;
    tokio::time::resume();
    let mut nobody = None;
    for _ in 0..10 {
        let word = b.word().await;
        if word.device.is_none() {
            nobody = Some(word);
            break;
        }
        assert_eq!(word.device, Some(rig_host));
    }
    assert!(nobody.is_some(), "nobody fifteen minutes after the first quiet");
}
