//! The judge on the live line (design D2, fifth version; slice S25): `X-Nexus-Host` on the
//! opening, the first word after Ready, a word in answer to every report, one slot of waiting
//! words, report numbers that must rise, no report read before the first word is written, the
//! close causes told apart, the account's own timer, and a line that did not ask seeing
//! nothing new.

use super::*;
use nexus_core::nexus::host::{AWAY_MS, LEASE_MS, QUIET_MS};
use nexus_core::nexus::line::{Act, Sound, Word};

pub(super) fn host_opening(bearer: &Session) -> String {
    opening(bearer).replace("X-Nexus-Scheme: https", "X-Nexus-Scheme: https\r\nX-Nexus-Host: 1")
}

/// A line that asked for words, and what it has heard.
pub(super) struct HostLine {
    pub wire: Wire,
    pub ready: Ready,
    pub seq: u64,
    pub last: Option<Word>,
    pub index: usize,
    /// When each activation began, so that every report of it carries its true age.
    pub started: std::collections::HashMap<u64, Instant>,
}

impl Rig {
    pub(super) async fn open_host(&self, index: usize) -> HostLine {
        self.open_host_with(index, &host_opening(&self.devices[index].bearer)).await
    }

    pub(super) async fn open_host_with(&self, index: usize, opening: &str) -> HostLine {
        let mut wire = Wire::connect(self.at, None).await;
        let head = wire.request(opening).await;
        assert_eq!(head.status, 101);
        let Some(ServerFrame::Ready(ready)) = wire.frame().await else { panic!("ready is first") };
        let mut line = HostLine { wire, ready, seq: 0, last: None, index, started: Default::default() };
        let word = line.word().await;
        assert_eq!(word.seen, 0, "the first word, straight after Ready");
        line
    }

    pub(super) fn device(&self, index: usize) -> Option<DeviceId> {
        Some(self.devices[index].device)
    }
}

/// With the clock paused: let every task run, then check that no word has reached the line
/// (a roster or a heartbeat may have), without letting time move.
async fn nothing_yet(wire: &mut Wire) -> bool {
    loop {
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        if tokio::time::timeout(Duration::ZERO, wire.0.fill_buf()).await.is_err() {
            return true;
        }
        match wire.frame().await {
            Some(ServerFrame::Places(_) | ServerFrame::Heartbeat {}) => {}
            _ => return false,
        }
    }
}

/// With the clock paused and held: let every task run, then take the word that must already
/// be on the line, without letting time move. A wake one millisecond late finds nothing.
async fn word_now(line: &mut HostLine) -> Word {
    loop {
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(
            tokio::time::timeout(Duration::ZERO, line.wire.0.fill_buf()).await.is_ok(),
            "the word was not there at the instant",
        );
        match line.wire.frame().await {
            Some(ServerFrame::Host(word)) => {
                line.last = Some(word.clone());
                return word;
            }
            Some(ServerFrame::Places(_) | ServerFrame::Heartbeat {}) => {}
            other => panic!("a word, not {other:?}"),
        }
    }
}

fn act_of(index: usize, n: u64) -> Option<Act> {
    Act::new(1_000 * (index as u64 + 1) + n)
}

impl HostLine {
    /// The next word, passing over the other frames a line is sent.
    pub async fn word(&mut self) -> Word {
        loop {
            match self.wire.frame().await {
                Some(ServerFrame::Host(word)) => {
                    if let Some(last) = &self.last {
                        assert!(word.n > last.n, "the word counter rises");
                    }
                    self.last = Some(word.clone());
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

    pub fn sound(&mut self, n: Option<u64>, sounding: bool, car: bool) -> Sound {
        self.seq += 1;
        let act = n.and_then(|n| act_of(self.index, n));
        let age_ms = n.map(|n| self.started.entry(n).or_insert_with(Instant::now).elapsed().as_millis() as u64);
        Sound { seq: self.seq, act, sounding, age_ms, car, deliberate: false, holding: false, leaving: false }
    }

    pub async fn send(&mut self, sound: Sound) {
        self.wire.client(ClientFrame::Sound(sound)).await.unwrap();
    }

    pub async fn report(&mut self, n: Option<u64>, sounding: bool) -> Word {
        let sound = self.sound(n, sounding, false);
        self.send(sound).await;
        self.answer().await
    }

    pub async fn closed(&mut self) {
        loop {
            match self.wire.frame().await {
                None => return,
                Some(ServerFrame::Host(_) | ServerFrame::Places(_) | ServerFrame::Heartbeat {}) => {}
                other => panic!("closed without anything else, not {other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn the_first_word_follows_ready_and_every_report_is_answered() {
    let rig = Rig::new("host-first", 2, &[2], false).await;
    let mut line = rig.open_host(0).await;
    assert_eq!(line.last.as_ref().unwrap().device, None);
    let word = line.report(None, false).await;
    assert_eq!((word.seen, word.device), (1, None));
    let word = line.report(Some(1), true).await;
    assert_eq!((word.device, word.act), (rig.device(0), act_of(0, 1)));
    let word = line.report(Some(1), false).await;
    assert_eq!((word.seen, word.device), (3, rig.device(0)), "the host's own facts");
}

#[tokio::test]
async fn an_old_style_line_beside_a_new_style_line_sees_nothing_new() {
    let rig = Rig::new("host-old-beside-new", 3, &[2], false).await;
    let (mut old, old_ready) = rig.open(0).await;
    let mut new = rig.open_host(1).await;
    // The old line hears of the new place as it always has.
    let Some(ServerFrame::Places(places)) = old.frame().await else { panic!("membership") };
    assert_eq!(places.places.as_slice().len(), 2);
    new.report(Some(1), true).await;
    new.report(Some(2), true).await;
    new.report(Some(2), false).await;
    assert!(old.frame_within(Duration::from_millis(200)).await.is_err(), "no word, no frame, for the old line");
    // The relay between them is as it was.
    new.wire.client(peer(old_ready.place, 3, 10)).await.unwrap();
    let Some(ServerFrame::Peer(got)) = old.frame().await else { panic!("relayed") };
    assert_eq!(got.from, new.ready.place);
    old.client(peer(new.ready.place, 4, 10)).await.unwrap();
    let Some(ServerFrame::Peer(got)) = new.wire.frame().await else { panic!("relayed back") };
    assert_eq!(got.from, old_ready.place);
    // An old-style line that sends a report is closed, as for any frame it could not send.
    let sound = new.sound(Some(1), true, false);
    old.client(ClientFrame::Sound(sound)).await.unwrap();
    assert!(old.frame().await.is_none());
    let word = new.report(Some(2), false).await;
    assert_eq!(word.device, rig.device(1), "the new line's seat is untouched by it");
}

#[tokio::test]
async fn a_later_start_takes_the_seat_and_the_loser_is_told() {
    let rig = Rig::new("host-later-start", 2, &[2], false).await;
    let mut a = rig.open_host(0).await;
    let mut b = rig.open_host(1).await;
    assert_eq!(a.report(Some(1), true).await.device, rig.device(0));
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(b.report(Some(1), true).await.device, rig.device(1));
    // A reported nothing more, and is told at once: the word names B and has seen A's claim.
    let told = a.word().await;
    assert_eq!((told.device, told.act), (rig.device(1), act_of(1, 1)));
    assert!(told.seen >= 1);
    // Its old start, reported again, is told to stop again.
    assert_eq!(a.report(Some(1), true).await.device, rig.device(1));
}

#[tokio::test]
async fn report_numbers_must_rise() {
    let rig = Rig::new("host-numbers", 1, &[1], false).await;
    let mut a = rig.open_host(0).await;
    a.report(Some(1), true).await;
    let release = a.sound(None, false, false);
    a.send(release.clone()).await;
    assert_eq!(a.answer().await.device, None, "the host gave the seat up");
    let word = a.report(Some(2), true).await;
    assert_eq!(word.device, rig.device(0));
    // The release, presented again on the same line, changes nothing.
    a.send(release).await;
    let word = a.word().await;
    assert_eq!((word.device, word.seen), (rig.device(0), 3), "answered with the current word");
    // A gap is allowed.
    a.seq = 10;
    assert_eq!(a.report(Some(2), false).await.seen, 11);
}

#[tokio::test]
async fn no_report_is_read_before_the_first_word_is_written() {
    let rig = Rig::new("host-first-word-gate", 2, &[2], false).await;
    let mut b = rig.open_host(1).await;
    // A's first word is held in its slot, unwritten (a fixture of the registry; the socket
    // loop knows nothing of it).
    let a = &rig.devices[0];
    rig.registry().hold_words(a.account, a.device);
    let mut wire = Wire::connect(rig.at, None).await;
    let head = wire.request(&host_opening(&a.bearer)).await;
    assert_eq!(head.status, 101);
    let Some(ServerFrame::Ready(_)) = wire.frame().await else { panic!("ready is first") };
    let sound = Sound { seq: 1, act: act_of(0, 1), sounding: true, age_ms: Some(0), car: false, deliberate: false, holding: false, leaving: false };
    wire.client(ClientFrame::Sound(sound)).await.unwrap();
    // The report waits unread: B hears of no host.
    loop {
        match b.wire.frame_within(Duration::from_millis(300)).await {
            Err(_) => break,
            Ok(Some(ServerFrame::Places(_))) => {}
            other => panic!("the report was read before A's first word was written: {other:?}"),
        }
    }
    rig.registry().release_words(a.account, a.device);
    let Some(ServerFrame::Host(first)) = wire.frame().await else { panic!("the first word") };
    assert_eq!((first.seen, first.device), (0, None), "the first word, then the report");
    let answer = loop {
        match wire.frame().await {
            Some(ServerFrame::Places(_)) => {}
            other => break other,
        }
    };
    let Some(ServerFrame::Host(answer)) = answer else { panic!("the answer, not {answer:?}") };
    assert_eq!((answer.seen, answer.device), (1, rig.device(0)));
    assert_eq!(b.word().await.device, rig.device(0));
}

#[tokio::test]
async fn the_host_s_line_closed_comes_back_inside_ten_seconds() {
    let rig = Rig::new("host-away", 2, &[2], false).await;
    let mut a = rig.open_host(0).await;
    let mut b = rig.open_host(1).await;
    a.report(Some(1), true).await;
    assert_eq!(b.word().await.device, rig.device(0));
    drop(a);
    let away = b.word().await;
    assert!(away.away && !away.car);
    let mut a = rig.open_host(0).await;
    assert!(a.last.as_ref().unwrap().away);
    let back = a.report(Some(1), true).await;
    assert_eq!((back.device, back.away), (rig.device(0), false));
    assert!(!b.word().await.away, "the followers are told it is back");
    // Again, and this time it does not come back: nobody at ten seconds, at that instant.
    tokio::time::pause();
    drop(a);
    assert!(b.word().await.away);
    tokio::time::advance(Duration::from_millis(AWAY_MS as u64 - 1)).await;
    assert!(nothing_yet(&mut b.wire).await, "not before ten seconds");
    tokio::time::advance(Duration::from_millis(1)).await;
    let gone = word_now(&mut b).await;
    tokio::time::resume();
    assert_eq!((gone.device, gone.away), (None, false));
}

#[tokio::test]
async fn the_lease_lapses_at_its_instant() {
    let rig = Rig::new("host-lease", 2, &[2], false).await;
    let mut p = rig.open_host(0).await;
    let mut b = rig.open_host(1).await;
    tokio::time::pause();
    let sound = p.sound(Some(1), true, true);
    p.send(sound).await;
    assert!(p.answer().await.car);
    assert!(b.word().await.car);
    // B is idle; nothing is due from its line. The account's timer makes the word.
    tokio::time::advance(Duration::from_millis(LEASE_MS as u64 - 1)).await;
    assert!(nothing_yet(&mut b.wire).await, "fresh until 12 seconds");
    tokio::time::advance(Duration::from_millis(1)).await;
    let lapsed = word_now(&mut b).await;
    tokio::time::resume();
    assert_eq!((lapsed.car, lapsed.device), (false, rig.device(0)), "the host stays, without the lease");
}

#[tokio::test]
async fn fifteen_minutes_quiet_make_nobody_at_that_instant() {
    let rig = Rig::new("host-quiet", 2, &[2], false).await;
    let mut a = rig.open_host(0).await;
    let mut b = rig.open_host(1).await;
    a.report(Some(1), true).await;
    assert_eq!(b.word().await.device, rig.device(0));
    tokio::time::pause();
    a.report(Some(1), false).await;
    // The server judged the quiet report at this instant: the clock is held.
    let quiet_at = Instant::now();
    let deadline = quiet_at + Duration::from_millis(QUIET_MS as u64);
    // Both lines keep talking (heartbeats only, so nothing waits on the clock).
    while Instant::now() + Duration::from_secs(20) < deadline {
        tokio::time::advance(Duration::from_secs(20)).await;
        a.wire.client(ClientFrame::Heartbeat {}).await.unwrap();
        b.wire.client(ClientFrame::Heartbeat {}).await.unwrap();
    }
    tokio::time::advance(deadline - Instant::now() - Duration::from_millis(1)).await;
    assert!(nothing_yet(&mut b.wire).await, "not before fifteen minutes");
    tokio::time::advance(Duration::from_millis(1)).await;
    let gone = word_now(&mut b).await;
    assert_eq!(gone.device, None, "nobody, at the instant");
    tokio::time::resume();
}

#[tokio::test]
async fn each_close_cause_is_told_apart_on_the_wire() {
    // One host and one follower each time; the follower reads the outcome in its words.
    async fn host_then(rig: &Rig) -> (HostLine, HostLine) {
        let mut a = rig.open_host(0).await;
        let mut b = rig.open_host(1).await;
        a.report(Some(1), true).await;
        assert_eq!(b.word().await.device, rig.device(0));
        (a, b)
    }
    async fn outcome(b: &mut HostLine) -> (bool, bool) {
        let word = b.word().await;
        (word.device.is_some(), word.away)
    }
    const AWAY: (bool, bool) = (true, true);
    const NOBODY: (bool, bool) = (false, false);

    let rig = Rig::new("host-close-device", 2, &[2], false).await;
    let (mut a, mut b) = host_then(&rig).await;
    a.wire.masked(0x88, &[]).await.unwrap();
    assert_eq!(outcome(&mut b).await, AWAY, "closed by the device");

    let rig = Rig::new("host-close-transport", 2, &[2], false).await;
    let (a, mut b) = host_then(&rig).await;
    drop(a);
    assert_eq!(outcome(&mut b).await, AWAY, "the connection failed");

    let rig = Rig::new("host-close-replaced", 2, &[2], false).await;
    let (_a, mut b) = host_then(&rig).await;
    let _newer = rig.open_host(0).await;
    assert_eq!(outcome(&mut b).await, AWAY, "replaced by a newer line");

    for (name, opcode, bytes) in [
        ("host-close-unparsable", 0x81u8, br#"{"sound":{"seq":1}}"#.to_vec()),
        ("host-close-binary", 0x82, b"\x01\x02".to_vec()),
        ("host-close-not-utf8", 0x81, b"{\"heartbeat\":\xff}".to_vec()),
        ("host-close-oversize", 0x81, vec![b' '; line::MAX_TEXT_BYTES + 1]),
    ] {
        let rig = Rig::new(name, 2, &[2], false).await;
        let (mut a, mut b) = host_then(&rig).await;
        a.wire.masked(opcode, &bytes).await.unwrap();
        assert_eq!(outcome(&mut b).await, NOBODY, "{name}: a frame the server will not take");
    }

    let rig = Rig::new("host-close-protocol", 2, &[2], false).await;
    let (mut a, mut b) = host_then(&rig).await;
    // A frame with a reserved bit set is a protocol error in the decoder.
    let mut frame = vec![0xC1, 0x80 | 2, 1, 2, 3, 4];
    frame.extend_from_slice(b"{}");
    a.wire.send(&frame).await.unwrap();
    assert_eq!(outcome(&mut b).await, NOBODY, "a protocol error");

    let rig = Rig::new("host-close-too-many", 2, &[2], false).await;
    let (mut a, mut b) = host_then(&rig).await;
    for _ in 0..=line::MAX_MESSAGES_PER_SECOND {
        if a.wire.client(ClientFrame::Heartbeat {}).await.is_err() {
            break;
        }
    }
    assert_eq!(outcome(&mut b).await, NOBODY, "too many messages");

    let rig = Rig::new("host-close-ended", 2, &[2], false).await;
    let (_a, mut b) = host_then(&rig).await;
    rig.force_out(1, 0).await;
    assert_eq!(outcome(&mut b).await, NOBODY, "signed out");

    let rig = Rig::new("host-close-silence", 2, &[2], false).await;
    let (_a, mut b) = host_then(&rig).await;
    tokio::time::pause();
    for _ in 0..4 {
        tokio::time::advance(Duration::from_millis(line::HEARTBEAT_MS / 2)).await;
        b.wire.client(ClientFrame::Heartbeat {}).await.unwrap();
    }
    tokio::time::advance(Duration::from_millis(line::SILENCE_MS - 2 * line::HEARTBEAT_MS + 1_000)).await;
    tokio::time::resume();
    assert_eq!(outcome(&mut b).await, NOBODY, "75 seconds of silence");
}

#[tokio::test]
async fn a_sign_out_during_the_ten_seconds_clears_the_seat() {
    let rig = Rig::new("host-away-sign-out", 2, &[2], false).await;
    let mut a = rig.open_host(0).await;
    let mut b = rig.open_host(1).await;
    a.report(Some(1), true).await;
    assert_eq!(b.word().await.device, rig.device(0));
    drop(a);
    assert!(b.word().await.away);
    rig.force_out(1, 0).await;
    let word = b.word().await;
    assert_eq!((word.device, word.away), (None, false), "nobody, at once, and B is told");
}

#[tokio::test]
async fn reports_are_read_strictly() {
    let rig = Rig::new("host-strict", 2, &[2], false).await;
    let good = |seq: u64, age: &str| format!(
        r#"{{"sound":{{"seq":{seq},"act":{},"sounding":true,"age_ms":{age},"car":false,"deliberate":false,"holding":false,"leaving":false}}}}"#,
        act_of(0, 1).unwrap().get(),
    );
    // An age of a year is readable: the start's time is unknown, which takes an empty seat.
    let mut a = rig.open_host(0).await;
    a.wire.masked(0x81, good(1, &(366u64 * 24 * 3600 * 1000).to_string()).as_bytes()).await.unwrap();
    a.seq = 1;
    assert_eq!(a.answer().await.device, rig.device(0));
    // A known start on the other device displaces it.
    let mut b = rig.open_host(1).await;
    assert_eq!(b.report(Some(1), true).await.device, rig.device(1));
    // A missing field, a negative age, a zero number, a member that is not there: closed.
    for bad in [
        good(2, "0").replace(r#","leaving":false"#, ""),
        good(2, "-5"),
        good(0, "0"),
        good(2, "0").replace(r#""leaving":false"#, r#""leaving":false,"heard":1"#),
    ] {
        let mut line = rig.open_host(0).await;
        line.wire.masked(0x81, bad.as_bytes()).await.unwrap();
        line.closed().await;
    }
}

#[tokio::test]
async fn twenty_reports_a_second_are_each_dealt_with() {
    let rig = Rig::new("host-twenty", 1, &[1], false).await;
    let mut a = rig.open_host(0).await;
    for _ in 0..line::MAX_MESSAGES_PER_SECOND {
        let sound = a.sound(Some(1), true, false);
        a.send(sound).await;
    }
    let word = a.answer().await;
    assert_eq!((word.seen, word.device), (line::MAX_MESSAGES_PER_SECOND as u64, rig.device(0)));
}

/// 4.2: the newest word made always takes the place of what waits, on the real socket.
#[tokio::test]
async fn a_line_that_never_reads_keeps_one_slot_and_is_not_dropped() {
    let rig = Rig::new("host-slot", 2, &[2], false).await;
    let mut wire = Wire::connect(rig.at, Some(4096)).await;
    let head = wire.request(&host_opening(&rig.devices[0].bearer)).await;
    assert_eq!(head.status, 101);
    // A never reads after this; B's new starts change the seat over and over, each a word to A.
    let mut b = rig.open_host(1).await;
    for n in 1..=100u64 {
        b.report(Some(n), true).await;
        if n % 15 == 0 {
            tokio::time::sleep(Duration::from_millis(1_050)).await;
        }
    }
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
    assert_eq!((last.device, last.act), (rig.device(1), act_of(1, 100)), "the newest word came last");
}

#[tokio::test]
async fn a_host_whose_word_cannot_be_handed_to_its_line_is_nobody_at_once() {
    let rig = Rig::new("host-close-stalled", 2, &[2], false).await;
    let mut wire = Wire::connect(rig.at, Some(4096)).await;
    assert_eq!(wire.request(&host_opening(&rig.devices[0].bearer)).await.status, 101);
    let Some(ServerFrame::Ready(ready)) = wire.frame().await else { panic!("ready is first") };
    let Some(ServerFrame::Host(_)) = wire.frame().await else { panic!("the first word") };
    let sound = Sound { seq: 1, act: act_of(0, 1), sounding: true, age_ms: None, car: false, deliberate: false, holding: false, leaving: false };
    wire.client(ClientFrame::Sound(sound)).await.unwrap();
    // A is the host and now never reads. B's large messages to it fill its mailbox.
    let mut b = rig.open_host(1).await;
    assert_eq!(b.last.as_ref().unwrap().device, rig.device(0));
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
