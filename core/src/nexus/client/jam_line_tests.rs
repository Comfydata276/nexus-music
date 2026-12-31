//! Jams on the app's line (`docs/JAMS.md`): asked for only where they are offered, and never
//! at the cost of the line's own.

use super::*;
use crate::nexus::jam::app::{Ending, Over, ToHost};
use crate::nexus::jam::{HAS_JAMS, JAM_HEADER, JAM_VALUE, ids::RunId};
use crate::nexus::jam::limits::GRACE_MS;
use crate::nexus::line::{Envelope, Nonce, ToPeer};

/// The line writes at most this many of its ordinary messages in any second.
const A_SECOND: usize = 7;

fn hello(client: &mut Client, words: &[&str]) {
    let backend = client.app_session().unwrap().scope.backend;
    let origin = client.active_origin().unwrap().to_owned();
    let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), backend, SPEAKS, words).unwrap();
    client.heard_line_hello(&origin, &hello);
}

/// A line of an app that can host, on a server that says `words`.
fn line_on(words: &[&str]) -> (Client, AppScope, LinePermit) {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    client.host_jams();
    hello(&mut client, words);
    let open = opening(&host_config(&mut client, scope, 0, u64::MAX, LineReport::default()));
    (client, scope, open)
}

const OFFERED: &[&str] = &[proto::HAS_ACCOUNTS, proto::HAS_LIVE, HAS_JAMS];

/// The line of an app that can host, judged: at 2 ms, its first report written at 3 ms.
fn judged() -> (Client, AppScope, LineId) {
    let (mut client, scope, open) = line_on(OFFERED);
    ready(&mut client, open, 1);
    let first = word(&mut client, open.line, 2, 1, 0);
    assert!(first.effects.iter().any(|effect| matches!(effect, LineEffect::Host(HostLineEffect::Jams { line }) if *line == open.line)), "{first:?}");
    let report = send(&first);
    grant(&mut client, report, 3);
    host_event(&mut client, 3, HostLineEvent::Written { permit: report });
    word(&mut client, open.line, 4, 2, 1);
    (client, scope, open.line)
}

fn jam(client: &mut Client, line: LineId, at: u64) -> LineUpdate {
    host_event(client, at, HostLineEvent::Jam { line })
}

fn over() -> ServerFrame {
    let said = ToHost::Over(Over { run: RunId::from_bytes([1; 16]), why: Ending::Quiet });
    ServerFrame::Jam(Envelope::new(&said.encode().unwrap()).unwrap())
}

#[test]
fn the_opening_asks_for_jams_only_where_they_are_offered() {
    let headers = |(mut client, _, open): (Client, AppScope, LinePermit)| {
        let Some(LineSend::Upgrade(opening)) = client.waits_for_line(open, 1) else { panic!("upgrade grant") };
        opening.headers
    };
    let before = [(line::SPEAKS_HEADER, "2,2".to_owned()), (line::RESTORE_HEADER, "41".to_owned()),
        (line::HOST_HEADER, line::HOST_VALUE.to_owned())];
    assert_eq!(headers(line_on(&[proto::HAS_ACCOUNTS, proto::HAS_LIVE])), before, "not offered");
    let mut with = before.to_vec();
    with.push((JAM_HEADER, JAM_VALUE.to_owned()));
    assert_eq!(headers(line_on(OFFERED)), with, "offered");

    // An app that cannot host one says nothing, whatever is offered.
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    hello(&mut client, OFFERED);
    assert!(!client.offers_jams());
    let open = opening(&host_config(&mut client, scope, 0, u64::MAX, LineReport::default()));
    assert_eq!(headers((client, scope, open)), before);

    // Nor does a line that only steers: hosting needs the judge.
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    client.host_jams();
    hello(&mut client, OFFERED);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    assert_eq!(headers((client, scope, open)), before[..2]);
}

/// An older server's word, or a newer one's, offers this app nothing, as this one's offers
/// nothing to an older or a newer app: none but its own is read.
#[test]
fn a_server_of_another_level_offers_no_jams() {
    assert_eq!((HAS_JAMS, crate::nexus::jam::HAD_JAMS), ("jams3", &["jams", "jams2"][..]));
    for other in ["jams", "jams2", "jams4", "jams33", "jams_3"] {
        let (mut client, _, open) = line_on(&[proto::HAS_ACCOUNTS, proto::HAS_LIVE, other]);
        assert!(!client.offers_jams(), "{other}");
        let Some(LineSend::Upgrade(opening)) = client.waits_for_line(open, 1) else { panic!("upgrade grant") };
        assert!(opening.headers.iter().all(|(name, _)| *name != JAM_HEADER), "{other}");
    }
}

#[test]
fn what_is_offered_is_the_last_hello_of_this_account_s_own_server() {
    let (mut client, _, _) = line_on(OFFERED);
    assert!(client.offers_jams());
    hello(&mut client, &[proto::HAS_ACCOUNTS, proto::HAS_LIVE]);
    assert!(!client.offers_jams(), "no more");
    hello(&mut client, &[proto::HAS_ACCOUNTS, HAS_JAMS]);
    assert!(!client.offers_jams(), "there is no line to host on");
    let other = proto::Hello::new(Version::parse("0.41.1").unwrap(), BackendId::from_bytes([9; 16]), SPEAKS, OFFERED).unwrap();
    client.heard_line_hello("https://other.example", &other);
    assert!(!client.offers_jams(), "another server's");
    hello(&mut client, OFFERED);
    assert!(client.offers_jams());
    client.stop_with_line();
    assert!(!client.offers_jams(), "nobody is signed in");
}

#[test]
fn a_line_not_opened_for_jams_says_and_takes_nothing_of_them() {
    let (mut client, _, open) = line_on(&[proto::HAS_ACCOUNTS, proto::HAS_LIVE]);
    ready(&mut client, open, 1);
    let first = word(&mut client, open.line, 2, 1, 0);
    assert!(!first.effects.iter().any(|effect| matches!(effect, LineEffect::Host(HostLineEffect::Jams { .. }))));
    grant(&mut client, send(&first), 3);
    // The server begins to offer them: this line was opened without all the same.
    hello(&mut client, OFFERED);
    let asked = jam(&mut client, open.line, 200);
    assert!(sends(&asked).is_empty());
    assert!(cancelled(&text(&mut client, open.line, 201, over().encode().unwrap().bytes()), open.line));
}

#[test]
fn a_jam_message_reaches_the_app_and_one_that_cannot_be_read_costs_nothing() {
    let (mut client, _, line) = judged();
    let heard = text(&mut client, line, 10, over().encode().unwrap().bytes());
    assert!(matches!(&heard.effects[..], [LineEffect::Host(HostLineEffect::Jam { line: on, said })]
        if *on == line && matches!(**said, ToHost::Over(_))), "{heard:?}");
    for unread in [r#"{"jam":{"v":2,"later":{}}}"#, r#"{"jam":7}"#, r#"{"jam":{"v":1,"over":{"run":"x"}}}"#] {
        let heard = text(&mut client, line, 20_000, unread.as_bytes());
        assert!(heard.effects.is_empty(), "{unread}: {heard:?}");
    }
    assert!(client.line_is_live(line, 20_000 + line::SILENCE_MS - 1), "it was heard all the same");
    assert!(cancelled(&text(&mut client, line, 20_001, br#"{"jam":{},"peer":{}}"#), line), "what is not a Jam's is as it was");
}

#[test]
fn the_jam_is_given_one_turn_at_a_time() {
    let (mut client, _, line) = judged();
    let first = send(&jam(&mut client, line, 10));
    assert!(sends(&jam(&mut client, line, 11)).is_empty(), "asked twice");
    assert!(matches!(client.waits_for_line(first, 12), Some(LineSend::Jam)));
    assert!(client.waits_for_line(first, 12).is_none(), "once");
    let second = send(&jam(&mut client, line, 13));
    assert_ne!(first, second);
    // The line goes: so does the turn, and the next line starts with none.
    drive(&mut client, 14, LineEvent::Closed { line });
    assert!(client.waits_for_line(second, 14).is_none());
    assert!(sends(&jam(&mut client, line, 15)).is_empty());
}

/// The line's own messages find a place at once, whatever the Jam has to say.
#[test]
fn the_jam_leaves_places_for_the_line_s_own() {
    let (mut client, scope, line) = judged();
    let mut at = 2_000;
    let mut jams = 0;
    loop {
        let Some(permit) = sends(&jam(&mut client, line, at)).first().copied() else { break };
        assert!(matches!(client.waits_for_line(permit, at), Some(LineSend::Jam)));
        (jams, at) = (jams + 1, at + 1);
    }
    assert_eq!(jams, A_SECOND - 2);
    let to = line::PlaceId::from_bytes([2; 16]);
    for n in 0..2 {
        let ask = LineEvent::Peer { line, peer: ask(to, n), until_ms: None };
        let permit = send(&drive(&mut client, at, ask));
        assert!(matches!(client.waits_for_line(permit, at), Some(LineSend::Text(_))));
    }
    // The Jam's next waits for a place, and is woken for it.
    let due = client.next_line_ms().unwrap();
    assert!(due > at && due <= 3_000, "{due}");
    let mut granted = None;
    while granted.is_none() && at < 4_000 {
        at = client.next_line_ms().unwrap().max(at + 1);
        granted = sends(&drive(&mut client, at, LineEvent::Tick { scope })).first().copied();
    }
    assert!((3_000..3_050).contains(&at), "{at}");
    assert!(matches!(client.waits_for_line(granted.unwrap(), at), Some(LineSend::Jam)));
}

/// With the line's own waiting without end (a volume key held), the Jam is let in as often as its
/// own pace lets it say anything then (two in 1,250 ms) or little less, so that a guest's search is answered in
/// its two seconds. The line keeps five of its seven places, and the window is never overrun.
#[test]
fn the_jam_is_not_shut_out_by_a_line_that_never_rests() {
    let (mut client, scope, line) = judged();
    let to = line::PlaceId::from_bytes([2; 16]);
    let (mut own, mut jams, mut writes) = (0, Vec::new(), Vec::new());
    let mut waiting = std::collections::VecDeque::new();
    for at in (1_000..11_000).step_by(10) {
        if at % 100 == 0 {
            waiting.extend(sends(&drive(&mut client, at, LineEvent::Peer { line, peer: ask(to, (at / 100) as u8), until_ms: None })));
        }
        waiting.extend(sends(&jam(&mut client, line, at)));
        waiting.extend(sends(&drive(&mut client, at, LineEvent::Tick { scope })));
        while let Some(permit) = waiting.pop_front() {
            match client.waits_for_line(permit, at) {
                Some(LineSend::Jam) => jams.push(at),
                Some(_) => own += 1,
                None => continue,
            }
            writes.push(at);
        }
        if at % 5_000 == 0 {
            text(&mut client, line, at, HEARTBEAT);
        }
    }
    // (The first few find the window empty.)
    let mut waits = jams.windows(2).map(|two| two[1] - two[0]).skip(4);
    assert!(jams.len() > 12 && waits.all(|wait| (550..=800).contains(&wait)), "{jams:?}");
    assert!(own >= 50, "{own}");
    for end in &writes {
        let within = writes.iter().filter(|at| **at <= *end && **at + 1_000 > *end).count();
        assert!(within <= A_SECOND, "{within} in the second to {end}");
    }
}

fn ask(to: line::PlaceId, n: u8) -> ToPeer {
    let ClientFrame::Peer(ask) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    ToPeer { to, nonce: Nonce::from_bytes([n; 16]), ..ask }
}

/// The hello of the released server of 0.41.28 as it sent it, but for `speaks`: with the `[1,1]`
/// it said, a 1.x app is told that the server is too old, and this is about Jams.
const RELEASED: &str = r#"{"has":["accounts","stats_overview","recording_notice_2","recording_notice_3","recap_events_v1","recording_notice_4","live"],"id":"08080808080808080808080808080808","nexus":"0.41.28","speaks":[2,2]}"#;

/// With a server that knows nothing of Jams the app has none: not offered, not asked for, no
/// turn on the line.
#[test]
fn the_released_server_offers_none() {
    let (mut client, _, _) = line_on(OFFERED);
    let origin = client.active_origin().unwrap().to_owned();
    let hello = proto::Hello::read(&proto::Body::read(RELEASED.as_bytes()).unwrap()).unwrap();
    assert_eq!(hello.id, client.app_session().unwrap().scope.backend);
    client.heard_line_hello(&origin, &hello);
    assert!(client.line_supported());
    assert!(!client.offers_jams());
}

// ---- a host's line that is refused while its Jam waits ---------------------------------------

/// When the line goes in these tests, after it was judged and held.
const LOST: u64 = 20_000;

/// The random bytes of a turn: another draw for every one, or none at all, which leaves every
/// wait at its longest.
fn chance(seed: Option<u8>, turn: u64) -> Given {
    let random = seed.map(|seed| {
        let mut bytes = [seed; 32];
        bytes[..8].copy_from_slice(&turn.to_le_bytes());
        Random::new(bytes)
    });
    Given { random, ..given() }
}

fn chances() -> impl Iterator<Item = Option<u8>> {
    std::iter::once(None).chain((0..100).map(Some))
}

/// A host's line that was opened for Jams is gone at [`LOST`].
fn lost_line(seed: Option<u8>) -> (Client, AppScope) {
    let (mut client, scope, line) = judged();
    client.line_happened(LineEvent::Closed { line }, LOST, &chance(seed, LOST));
    (client, scope)
}

/// The check asked in the opening's place is refused at once: nothing is there.
fn refuse(client: &mut Client, update: &LineUpdate, at: u64, given: &Given) {
    let ask = update.things.iter().find_map(|thing| match thing {
        Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id),
        _ => None,
    }).expect("the check in the opening's place");
    let failure = Failure { how: How::Connect, inside: None, permission: None };
    client.happened_with_line(Happened::Failed { ask, failure }, at, given);
}

/// How long after `lost` each try comes, all refused at once until the server is there again
/// `back` ms after it. The last one opens the line.
fn tries(client: &mut Client, scope: AppScope, lost: u64, back: u64, seed: Option<u8>) -> Vec<u64> {
    let mut tries = Vec::new();
    loop {
        let due = client.line_look().reopen_at.expect("the line is asked for again");
        tries.push(due - lost);
        let chance = chance(seed, due);
        let mut update = client.line_happened(LineEvent::Tick { scope }, due, &chance);
        if due >= lost + back {
            answer_checks(client, due, &mut update);
            assert!(opens(&update), "{tries:?}");
            return tries;
        }
        assert!(!opens(&update), "{tries:?}");
        refuse(client, &update, due, &chance);
    }
}

fn steps(tries: &[u64]) -> Vec<u64> {
    tries.windows(2).map(|two| two[1] - two[0]).collect()
}

/// Something further off starts again (the internet box, the server's proxy): each try is refused
/// at once, and the PC is told of no change.
#[test]
fn a_hosts_line_back_within_a_minute_is_found_within_eight_seconds() {
    for seed in chances() {
        for back in [50_000, 60_000] {
            let (mut client, scope) = lost_line(seed);
            let tries = tries(&mut client, scope, LOST, back, seed);
            let found = *tries.last().unwrap();
            assert!(found <= back + 8_000 && found < GRACE_MS, "back at {back}, {seed:?}: {tries:?}");
        }
    }
}

/// The last try is not left to fall just past the end of the wait: it comes with time to open.
#[test]
fn a_hosts_line_back_five_seconds_before_the_end_is_found_in_time() {
    for seed in chances() {
        for back in [65_000, 66_000] {
            let (mut client, scope) = lost_line(seed);
            let tries = tries(&mut client, scope, LOST, back, seed);
            assert!(*tries.last().unwrap() <= GRACE_MS - 3_000, "back at {back}, {seed:?}: {tries:?}");
        }
    }
}

#[test]
fn a_hosts_line_back_after_its_jam_has_ended_is_too_late() {
    for seed in chances() {
        let (mut client, scope) = lost_line(seed);
        let tries = tries(&mut client, scope, LOST, 75_000, seed);
        assert!(*tries.last().unwrap() > GRACE_MS, "{seed:?}: {tries:?}");
    }
}

#[test]
fn a_hosts_line_is_tried_every_eight_seconds_and_no_more_than_fourteen_times_while_a_jam_waits() {
    for seed in chances() {
        let (mut client, scope) = lost_line(seed);
        let mut tries = tries(&mut client, scope, LOST, 75_000, seed);
        tries.retain(|at| *at <= GRACE_MS);
        assert!(steps(&tries).iter().all(|step| *step <= 8_000), "{seed:?}: {tries:?}");
        assert!(tries.len() <= 14, "{seed:?}: {tries:?}");
    }
}

/// Then as ever: twice as long each time, to a minute.
#[test]
fn a_hosts_line_goes_on_to_a_minute_once_no_jam_can_wait() {
    let (mut client, scope) = lost_line(None);
    let mut tries = tries(&mut client, scope, LOST, 300_000, None);
    tries.retain(|at| *at > GRACE_MS);
    assert_eq!(steps(&tries)[..5], [8_000, 16_000, 32_000, 60_000, 60_000], "{tries:?}");
}

/// The router the PC hangs on starts again: the PC hears of a change when the cable goes dead, and
/// of another when it is live, well before there is a way to the server. The app closes the line
/// itself at the first, and the Jam waits all the same.
#[test]
fn a_change_of_the_network_leaves_the_steps_short_while_a_jam_waits() {
    let (mut client, scope, _) = judged();
    for at in [LOST, LOST + 30_000] {
        let changed = client.happened_with_line(Happened::TransportChanged, at, &given());
        assert!(!opens(&changed));
        refuse(&mut client, &changed, at, &given());
    }
    let mut tries = tries(&mut client, scope, LOST, 75_000, None);
    tries.retain(|at| *at <= GRACE_MS);
    assert!(steps(&tries).iter().all(|step| *step <= 8_000), "{tries:?}");
    assert!(*tries.last().unwrap() >= 60_000, "{tries:?}");
}

const ORDINARY: [u64; 8] = [1_000, 3_000, 7_000, 15_000, 31_000, 63_000, 123_000, 183_000];

#[test]
fn a_line_not_opened_for_jams_is_tried_as_it_always_was() {
    let (mut client, scope, open) = line_on(&[proto::HAS_ACCOUNTS, proto::HAS_LIVE]);
    ready(&mut client, open, 1);
    client.line_happened(LineEvent::Closed { line: open.line }, 10, &given());
    assert_eq!(tries(&mut client, scope, 10, 183_000, None), ORDINARY);
}

/// Nor does the next person's line on this PC have anything of the last one's Jam.
#[test]
fn a_sign_out_forgets_that_a_jam_waits() {
    let (mut client, _) = lost_line(None);
    client.stop_with_line();
    let scope = start(&mut client, 11, true);
    let at = LOST + 100;
    let open = opening(&host_config(&mut client, scope, at, u64::MAX, LineReport::default()));
    assert!(matches!(client.waits_for_line(open, at), Some(LineSend::Upgrade(_))));
    client.line_happened(LineEvent::Rejected { line: open.line, status: 503, body: AnswerBody::new(Vec::new()) }, at, &given());
    assert_eq!(tries(&mut client, scope, at, 183_000, None), ORDINARY);
}

/// The opening due now is let through the check, and `status` answers it with `body`.
fn reject(client: &mut Client, scope: AppScope, status: u16, body: Vec<u8>) -> u64 {
    let due = client.line_look().reopen_at.unwrap();
    let open = opening(&drive(client, due, LineEvent::Tick { scope }));
    assert!(matches!(client.waits_for_line(open, due), Some(LineSend::Upgrade(_))));
    drive(client, due, LineEvent::Rejected { line: open.line, status, body: AnswerBody::new(body) });
    client.line_look().reopen_at.unwrap() - due
}

#[test]
fn the_server_s_own_wait_is_kept_while_a_jam_waits() {
    let (mut client, scope) = lost_line(None);
    let busy = Refusal::Busy { retry_after_seconds: account::Wait::new(60) };
    let busy = serde_json::to_vec(&Reply::<SignedOut>::Refused(busy)).unwrap();
    assert_eq!(reject(&mut client, scope, 429, busy), 60_000);
}

#[test]
fn a_refusal_that_stays_is_not_asked_more_often_for_a_jam() {
    let (mut client, scope) = lost_line(None);
    for step in [2_000, 4_000, 8_000, 16_000, 32_000, 64_000] {
        assert_eq!(reject(&mut client, scope, 403, b"<html>not the server</html>".to_vec()), step);
    }
}

#[test]
fn a_hosts_lines_that_die_young_still_double() {
    let (mut client, scope) = lost_line(None);
    for step in [2_000, 4_000, 8_000, 16_000, 32_000] {
        let at = client.line_look().reopen_at.unwrap();
        let open = opening(&drive(&mut client, at, LineEvent::Tick { scope }));
        hello(&mut client, OFFERED);
        ready(&mut client, open, at);
        let first = word(&mut client, open.line, at + 1, 1, 0);
        assert!(first.effects.iter().any(|effect| matches!(effect, LineEffect::Host(HostLineEffect::Jams { .. }))), "for Jams");
        drive(&mut client, at + 10, LineEvent::Closed { line: open.line });
        assert_eq!(client.line_look().reopen_at.unwrap() - (at + 10), step);
    }
}
