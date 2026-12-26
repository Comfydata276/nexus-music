use super::*;

fn play(act: u64, started_at_ms: u64) -> LineReport {
    LineReport {
        act: line::Act::new(act), sounding: true, started_at_ms: Some(started_at_ms), ..LineReport::default()
    }
}

fn host_event(client: &mut Client, at: u64, event: HostLineEvent) -> LineUpdate {
    drive(client, at, LineEvent::Host(event))
}

fn host_config(client: &mut Client, scope: AppScope, at: u64, until: u64, report: LineReport) -> LineUpdate {
    host_event(client, at, HostLineEvent::Configure {
        scope, sharing: false, eligible_until_ms: Some(until), cursors: LineCursors::default(), report,
    })
}

fn start_host(until: u64, report: LineReport) -> (Client, AppScope, LinePermit) {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&host_config(&mut client, scope, 0, until, report));
    (client, scope, open)
}

fn word(client: &mut Client, line: LineId, at: u64, n: u64, seen: u64) -> LineUpdate {
    let word = ServerFrame::Host(line::Word { n, seen, device: None, act: None, away: false, car: false });
    text(client, line, at, word.encode().unwrap().bytes())
}

fn sends(update: &LineUpdate) -> Vec<LinePermit> {
    update.effects.iter().filter_map(|effect| match effect {
        LineEffect::Send { permit } => Some(*permit),
        _ => None,
    }).collect()
}

fn send(update: &LineUpdate) -> LinePermit {
    let [permit] = sends(update)[..] else { panic!("one send: {update:?}") };
    permit
}

fn grant(client: &mut Client, permit: LinePermit, at: u64) -> (line::Sound, LineReportWrite) {
    let Some(LineSend::Report { body, write }) = client.waits_for_line(permit, at) else { panic!("report grant") };
    let ClientFrame::Sound(sound) = ClientFrame::read(body.expose().as_bytes()).unwrap() else { panic!("sound frame") };
    assert_eq!((write.permit, write.seq, write.report.act), (permit, sound.seq, sound.act));
    (sound, write)
}

fn first_report(client: &mut Client, open: LinePermit) -> LinePermit {
    ready(client, open, 1);
    send(&word(client, open.line, 2, 1, 0))
}

fn report(client: &mut Client, scope: AppScope, at: u64, report: LineReport) -> LineUpdate {
    host_event(client, at, HostLineEvent::Report { scope, report })
}

#[test]
fn no_report_before_the_first_word() {
    let (mut client, scope, open) = start_host(u64::MAX, LineReport::default());
    let Some(LineSend::Upgrade(opening)) = client.waits_for_line(open, 1) else { panic!("upgrade grant") };
    assert_eq!(opening.headers, [(line::SPEAKS_HEADER, "2,2".to_owned()), (line::RESTORE_HEADER, "41".to_owned()),
        (line::HOST_HEADER, line::HOST_VALUE.to_owned())]);
    drive(&mut client, 1, LineEvent::Upgraded { line: open.line });
    let opened = text(&mut client, open.line, 2, READY);
    assert!(matches!(&opened.effects[..], [LineEffect::Ready { .. },
        LineEffect::Host(HostLineEffect::Judging { line, status: LineJudging::Waiting }), ..] if *line == open.line));
    assert!(sends(&opened).is_empty());
    assert!(sends(&report(&mut client, scope, 3, play(3, 3))).is_empty());
    let first = word(&mut client, open.line, 4, 41, 0);
    assert!(matches!(&first.effects[..], [
        LineEffect::Host(HostLineEffect::Judging { line, status: LineJudging::Judging }),
        LineEffect::Host(HostLineEffect::Word { line: word_line, word }), LineEffect::Send { .. },
    ] if *line == open.line && *word_line == open.line && word.n == 41));
    let (sound, _) = grant(&mut client, send(&first), 5);
    assert_eq!((sound.seq, sound.act, sound.sounding), (1, line::Act::new(3), true));
    for (at, n) in [(6, 42), (7, 46)] {
        let next = word(&mut client, open.line, at, n, 1);
        assert!(matches!(&next.effects[..], [LineEffect::Host(HostLineEffect::Word { line, word })]
            if *line == open.line && word.n == n && word.seen == 1));
    }
}

#[test]
fn the_current_socket_owns_claims_before_words_and_after_partial_acknowledgements() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let act = line::Act::new(1).unwrap();
    let other = line::Act::new(2).unwrap();
    let first = first_report(&mut client, open);
    // C31: an unsent ticket that claims it is the latest claim, numbered past any word.
    assert_eq!(client.line_latest_claim(open.line, act), Some(2), "unsent ticket");
    grant(&mut client, first, 3);
    assert_eq!(client.line_latest_claim(open.line, act), Some(1));
    let held = LineReport { holding: true, sounding: false, ..play(1, 0) };
    let second = send(&report(&mut client, scope, 103, held));
    grant(&mut client, second, 103);
    word(&mut client, open.line, 104, 2, 1);
    assert_eq!(client.line_latest_claim(open.line, act), Some(2), "latest claim beats older seen");
    let retry = host_event(&mut client, 105, HostLineEvent::NotWritten { permit: second });
    assert_eq!(retry.next_ms, Some(203));
    // (C31: the held report, not written, is owed again: past any word.)
    assert_eq!(client.line_latest_claim(open.line, act), Some(3));
    let stalled = LineReport { sounding: false, deliberate: true, ..play(2, 202) };
    assert!(sends(&report(&mut client, scope, 202, stalled)).is_empty());
    let retry = send(&drive(&mut client, 203, LineEvent::Tick { scope }));
    grant(&mut client, retry, 207);
    assert_eq!(client.line_latest_claim(open.line, other), None, "a stalled start is no claim");
    assert_eq!(client.line_latest_claim(open.line, act), Some(1));
    let query = json!({"line_latest_claim":{"line":open.line,"act":1}});
    let answer = client.call_json(&serde_json::to_vec(&query).unwrap());
    assert_eq!(serde_json::from_slice::<Value>(&answer).unwrap(), json!({"seq":1}));
    let closed = drive(&mut client, 208, LineEvent::Closed { line: open.line });
    assert!(cancelled(&closed, open.line));
    assert_eq!(client.line_latest_claim(open.line, act), None);
}

#[test]
fn only_the_latest_unsent_state_is_written() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let pending = first_report(&mut client, open);
    assert!(sends(&report(&mut client, scope, 3, play(2, 3))).is_empty());
    let held = LineReport { sounding: false, holding: true, deliberate: true, ..play(3, 4) };
    assert!(sends(&report(&mut client, scope, 4, held)).is_empty());
    let (sound, write) = grant(&mut client, pending, 5);
    assert_eq!(write.report, held);
    assert_eq!((sound.seq, sound.act, sound.sounding, sound.holding, sound.deliberate),
        (1, line::Act::new(3), false, true, true));
    assert!(client.waits_for_line(pending, 5).is_none());
}

#[test]
fn the_age_is_worked_out_at_the_write() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let pending = first_report(&mut client, open);
    assert_eq!(grant(&mut client, pending, 900).0.age_ms, Some(900));
    let pending = send(&report(&mut client, scope, 1_000, play(2, 1_040)));
    assert_eq!(grant(&mut client, pending, 1_050).0.age_ms, None, "future when reported, even after the clock catches up");
    word(&mut client, open.line, 1_051, 2, 2);
    let pending = send(&report(&mut client, scope, 25_000, play(3, 1_000)));
    // A much later clock sample includes suspend time, but keeps the original instant.
    assert_eq!(grant(&mut client, pending, 25_900).0.age_ms, Some(24_900));
}

#[test]
fn a_regressed_clock_cannot_make_an_old_sample_look_like_a_start_from_this_boot() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 5));
    let pending = first_report(&mut client, open);
    report(&mut client, scope, 200, play(1, 5));
    let (sound, write) = grant(&mut client, pending, 20);
    assert_eq!(sound.age_ms, None);
    assert_eq!(write.write_by_ms, 2_020);
}

#[test]
fn every_report_grant_has_a_write_limit_inside_the_watchdog() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let initial = first_report(&mut client, open);
    let retried = send(&drive(&mut client, 4_500, LineEvent::Tick { scope }));
    assert_ne!(initial, retried);
    let (sound, write) = grant(&mut client, retried, 4_700);
    assert_eq!(sound.age_ms, Some(4_700));
    assert_eq!(write.write_by_ms, 5_002);
    assert_eq!(write.close_by_ms, None);
    assert!(cancelled(&drive(&mut client, write.write_by_ms, LineEvent::Tick { scope }), open.line));
}

#[test]
fn denied_and_expired_reports_retry_the_latest_state_with_new_numbers() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let first = first_report(&mut client, open);
    let second = send(&host_event(&mut client, 3, HostLineEvent::NotWritten { permit: first }));
    assert!(client.waits_for_line(first, 3).is_none());
    assert!(client.waits_for_line(second, 1_003).is_none(), "expiry is exclusive");
    let third = send(&report(&mut client, scope, 1_004, play(4, 1_004)));
    let (sound, _) = grant(&mut client, third, 1_005);
    assert_eq!((sound.seq, sound.act), (3, line::Act::new(4)));
    // The driver can deny the write even after grant, provided no socket write was attempted.
    assert!(sends(&host_event(&mut client, 1_006, HostLineEvent::NotWritten { permit: first })).is_empty());
    let retry = host_event(&mut client, 1_006, HostLineEvent::NotWritten { permit: third });
    assert_eq!(retry.next_ms, Some(1_105));
    let fourth = send(&drive(&mut client, 1_105, LineEvent::Tick { scope }));
    let (sound, _) = grant(&mut client, fourth, 1_107);
    assert_eq!((sound.seq, sound.act), (4, line::Act::new(4)));
    word(&mut client, open.line, 1_108, 2, 4);
    assert!(!cancelled(&drive(&mut client, 5_002, LineEvent::Tick { scope }), open.line));
}

#[test]
fn a_report_owed_for_five_seconds_closes_the_line() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let first = first_report(&mut client, open);
    let retry = send(&drive(&mut client, 1_002, LineEvent::Tick { scope }));
    assert_ne!(first, retry);
    assert!(client.waits_for_line(first, 1_002).is_none());
    let latest = play(2, 5_001);
    let retry = send(&report(&mut client, scope, 5_001, latest));
    assert!(client.waits_for_line(retry, 5_002).is_none());
    let overdue = drive(&mut client, 5_002, LineEvent::Tick { scope });
    assert!(cancelled(&overdue, open.line));
    let reopened = opening(&drive(&mut client, overdue.next_ms.unwrap(), LineEvent::Tick { scope }));
    assert_ne!(reopened.line, open.line);
    assert!(sends(&ready(&mut client, reopened, 6_003)).is_empty());
    let pending = send(&word(&mut client, reopened.line, 6_004, 1, 0));
    let (sound, written) = grant(&mut client, pending, 6_005);
    assert_eq!((sound.seq, written.report), (1, latest));
}

#[test]
fn partial_acknowledgement_does_not_clear_or_extend_the_newer_report_deadline() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let first = first_report(&mut client, open);
    grant(&mut client, first, 500);
    let second = send(&report(&mut client, scope, 2_000, play(2, 2_000)));
    grant(&mut client, second, 2_500);
    let received = word(&mut client, open.line, 4_999, 2, 1);
    assert_eq!(received.next_ms, Some(7_000));
    assert!(!cancelled(&text(&mut client, open.line, 6_999, HEARTBEAT), open.line));
    assert!(cancelled(&word(&mut client, open.line, 7_000, 3, 2), open.line));
}

#[test]
fn a_burst_of_two_hundred_states_is_paced_and_the_latest_is_acknowledged() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    word(&mut client, open.line, 4, 2, 1);
    let mut writes = vec![3];
    let mut wake = None;
    for index in 0..200 {
        let at = 4 + index * 2;
        let update = report(&mut client, scope, at, play(index + 2, at));
        wake = update.next_ms;
        if let [permit] = sends(&update)[..] {
            let (sound, _) = grant(&mut client, permit, at);
            writes.push(at);
            word(&mut client, open.line, at, sound.seq + 1, sound.seq);
        }
    }
    let at = wake.unwrap();
    let last = send(&drive(&mut client, at, LineEvent::Tick { scope }));
    let (sound, _) = grant(&mut client, last, at);
    assert_eq!(sound.act, line::Act::new(201));
    writes.push(at);
    assert!(writes.len() < line::MAX_MESSAGES_PER_SECOND);
    assert!(writes.windows(2).all(|pair| pair[1] - pair[0] >= 100));
    let ack = word(&mut client, open.line, at + 1, sound.seq + 1, sound.seq);
    assert!(matches!(&ack.effects[..], [LineEffect::Host(HostLineEffect::Word { word, .. })]
        if word.seen == sound.seq));
    assert!(!cancelled(&drive(&mut client, at + 5_001, LineEvent::Tick { scope }), open.line));
}

#[test]
fn reports_heartbeats_and_peer_messages_are_three_kinds() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    word(&mut client, open.line, 4, 2, 1);
    let due = 3 + line::HEARTBEAT_MS;
    let ClientFrame::Peer(peer) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    let peer_send = send(&drive(&mut client, due - 2, LineEvent::Peer { line: open.line, peer, until_ms: None }));
    let report_send = send(&report(&mut client, scope, due - 1, play(2, due - 1)));
    let heartbeat_send = send(&drive(&mut client, due, LineEvent::Tick { scope }));
    assert_ne!(heartbeat_send, report_send);
    assert_ne!(heartbeat_send, peer_send);
    assert!(matches!(client.waits_for_line(heartbeat_send, due), Some(LineSend::Text(body))
        if body.expose().as_bytes() == HEARTBEAT.trim_ascii_end()));
    assert!(matches!(client.waits_for_line(peer_send, due), Some(LineSend::Text(body))
        if body.expose().as_bytes() == fixture!("peer-out.json").trim_ascii_end()));
    assert_eq!(grant(&mut client, report_send, due).0.seq, 2);
}

#[test]
fn the_ordinary_window_never_holds_a_report_and_resumes_after_it() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    word(&mut client, open.line, 4, 2, 1);
    let ClientFrame::Peer(peer) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
    for _ in 0..7 {
        let staged = drive(&mut client, 4, LineEvent::Peer { line: open.line, peer: peer.clone(), until_ms: None });
        assert!(matches!(client.waits_for_line(send(&staged), 4), Some(LineSend::Text(_))));
    }
    let waiting = drive(&mut client, 5, LineEvent::Peer { line: open.line, peer, until_ms: None });
    assert!(sends(&waiting).is_empty());
    assert_eq!(waiting.next_ms, Some(1_004));
    for seq in 2..=11 {
        let at = 4 + (seq - 1) * 100;
        let started = report(&mut client, scope, at, play(seq, at));
        let permits = sends(&started);
        assert_eq!(grant(&mut client, permits[0], at).0.seq, seq);
        if seq == 11 {
            assert_eq!(permits.len(), 2);
            assert!(matches!(client.waits_for_line(permits[1], at), Some(LineSend::Text(_))));
        } else {
            assert_eq!(permits.len(), 1);
        }
        word(&mut client, open.line, at, seq + 1, seq);
    }
}

#[test]
fn no_first_word_by_five_seconds_leaves_sharing_available() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let configured = host_event(&mut client, 0, HostLineEvent::Configure {
        scope, sharing: true, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(), report: play(1, 0),
    });
    let open = opening(&configured);
    let opened = ready(&mut client, open, 1);
    assert_eq!(opened.next_ms, Some(5_001));
    assert!(drive(&mut client, 5_000, LineEvent::Tick { scope }).effects.is_empty());
    let timeout = drive(&mut client, 5_001, LineEvent::Tick { scope });
    assert!(matches!(&timeout.effects[..], [LineEffect::Host(HostLineEffect::Judging { line, status: LineJudging::Unsupported })]
        if *line == open.line));
    assert!(report(&mut client, scope, 5_003, play(2, 5_003)).effects.is_empty());
    assert!(text(&mut client, open.line, 5_004, fixture!("peer-in.json")).effects.is_empty());
    assert!(client.line_place(scope, 5_004).is_some());
    for ((_, fetch, _), revision) in fetches(&configured).into_iter().zip([4, 2, 8]) {
        assert!(fetches(&fetched(&mut client, scope, 5_005, fetch, revision)).is_empty());
    }
    assert_eq!(fetches(&drive(&mut client, 5_006, LineEvent::Refresh { scope })).len(), 3);
}

#[test]
fn the_first_word_starts_judging_before_or_after_the_fallback() {
    for (first_at, late) in [(4_901, false), (5_101, true), (60_001, true)] {
        let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
        ready(&mut client, open, 1);
        assert!(sends(&report(&mut client, scope, 4_900, play(2, 4_900))).is_empty());
        let current = if late {
            let timeout = drive(&mut client, 5_001, LineEvent::Tick { scope });
            assert!(matches!(&timeout.effects[..], [LineEffect::Host(HostLineEffect::Judging {
                line, status: LineJudging::Unsupported,
            })] if *line == open.line));
            let current = play(3, 5_002);
            assert!(sends(&report(&mut client, scope, 5_002, current)).is_empty());
            if first_at == 60_001 {
                let heartbeat = drive(&mut client, 30_001, LineEvent::Tick { scope });
                assert!(matches!(client.waits_for_line(send(&heartbeat), 30_001), Some(LineSend::Text(_))));
            }
            current
        } else {
            play(2, 4_900)
        };
        let update = word(&mut client, open.line, first_at, 1, 0);
        assert!(matches!(&update.effects[..3], [
            LineEffect::Host(HostLineEffect::Judging { line, status: LineJudging::Judging }),
            LineEffect::Host(HostLineEffect::Word { line: word_line, .. }), LineEffect::Send { .. },
        ] if *line == open.line && *word_line == open.line));
        let (sound, write) = grant(&mut client, sends(&update)[0], first_at);
        assert_eq!((sound.seq, write.report), (1, current));
    }
}

#[test]
fn a_late_first_word_reports_both_transitions_when_the_timer_could_not_run() {
    let (mut client, _, open) = start_host(u64::MAX, LineReport::default());
    ready(&mut client, open, 1);
    let update = word(&mut client, open.line, 5_101, 1, 0);
    assert!(matches!(&update.effects[..], [
        LineEffect::Host(HostLineEffect::Judging { line, status: LineJudging::Unsupported }),
        LineEffect::Host(HostLineEffect::Judging { line: judged, status: LineJudging::Judging }),
        LineEffect::Host(HostLineEffect::Word { line: word_line, .. }), LineEffect::Send { .. },
    ] if *line == open.line && *judged == open.line && *word_line == open.line));
}

#[test]
fn a_word_for_a_stale_line_never_reaches_the_consumer() {
    let (mut client, scope, old) = start_host(u64::MAX, play(1, 0));
    let initial = first_report(&mut client, old);
    grant(&mut client, initial, 3);
    assert!(cancelled(&drive(&mut client, 4, LineEvent::Closed { line: old.line }), old.line));
    let replacement = opening(&drive(&mut client, 1_004, LineEvent::Tick { scope }));
    ready(&mut client, replacement, 1_005);
    assert!(word(&mut client, old.line, 1_006, 2, 1).effects.is_empty());
    assert!(matches!(&word(&mut client, replacement.line, 1_007, 1, 0).effects[..], [
        LineEffect::Host(HostLineEffect::Judging { line, status: LineJudging::Judging }),
        LineEffect::Host(HostLineEffect::Word { .. }), LineEffect::Send { .. },
    ] if *line == replacement.line));
    assert!(word(&mut client, old.line, 1_008, 3, 1).effects.is_empty());
}

#[test]
fn leaving_is_written_before_close_and_uses_the_eligibility_deadline() {
    let until = 30_000;
    let (mut client, scope, open) = start_host(until, LineReport::default());
    let first = first_report(&mut client, open);
    assert!(!grant(&mut client, first, 3).0.leaving);
    let ack = word(&mut client, open.line, 4, 2, 1);
    assert_eq!(ack.next_ms, Some(until - 2_000));
    assert!(drive(&mut client, until - 2_001, LineEvent::Tick { scope }).effects.is_empty());
    let leaving = drive(&mut client, until - 2_000, LineEvent::Tick { scope });
    assert!(!cancelled(&leaving, open.line));
    let permit = send(&leaving);
    let (sound, write) = grant(&mut client, permit, until - 1_999);
    assert!(sound.leaving);
    assert_eq!(write.write_by_ms, until);
    assert_eq!(write.close_by_ms, Some(until));
    assert!(drive(&mut client, until - 1_998, LineEvent::Tick { scope }).effects.is_empty());
    let closed = host_event(&mut client, until - 1_997, HostLineEvent::Written { permit });
    assert!(cancelled(&closed, open.line));
    assert!(!opens(&drive(&mut client, until - 1_996, LineEvent::Reconnect { scope })));
    assert!(opens(&host_config(&mut client, scope, until - 1_995, u64::MAX, play(2, until - 1_995))));
}

#[test]
fn resuming_during_terminal_leave_keeps_or_reopens_the_line() {
    let (mut client, scope, open) = start_host(10_000, LineReport::default());
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    word(&mut client, open.line, 4, 2, 1);
    let pending = send(&drive(&mut client, 8_000, LineEvent::Tick { scope }));
    let playing = play(2, 8_001);
    assert!(sends(&host_config(&mut client, scope, 8_001, u64::MAX, playing)).is_empty());
    // (C31: the report itself comes by a report event, as both apps send it.)
    assert!(sends(&report(&mut client, scope, 8_001, playing)).is_empty());
    let (sound, written) = grant(&mut client, pending, 8_002);
    assert!(sound.sounding && !sound.leaving && written.close_by_ms.is_none());
    word(&mut client, open.line, 8_003, 3, 2);
    host_config(&mut client, scope, 8_104, 20_000, LineReport::default());
    let quiet = send(&report(&mut client, scope, 8_104, LineReport::default()));
    grant(&mut client, quiet, 8_106);
    word(&mut client, open.line, 8_107, 4, 3);
    let terminal = send(&drive(&mut client, 18_000, LineEvent::Tick { scope }));
    assert!(grant(&mut client, terminal, 18_001).0.leaving);
    let newer = play(3, 18_002);
    let resumed = host_config(&mut client, scope, 18_002, u64::MAX, newer);
    assert!(sends(&resumed).is_empty());
    assert!(sends(&report(&mut client, scope, 18_002, newer)).is_empty());
    let closed = host_event(&mut client, 18_003, HostLineEvent::Written { permit: terminal });
    assert!(cancelled(&closed, open.line));
    let second = opening(&closed);
    ready(&mut client, second, 18_004);
    let judging = word(&mut client, second.line, 18_005, 5, 0);
    assert!(sends(&judging).is_empty());
    assert_eq!(judging.next_ms, Some(18_101), "the terminal report still occupies its write interval");
    let report = send(&drive(&mut client, 18_101, LineEvent::Tick { scope }));
    assert_eq!(grant(&mut client, report, 18_101).1.report, newer);
}

#[test]
fn a_terminal_write_that_does_not_finish_cannot_extend_its_deadline() {
    let (mut client, scope, open) = start_host(10_000, LineReport::default());
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    word(&mut client, open.line, 4, 2, 1);
    let leaving = send(&drive(&mut client, 8_000, LineEvent::Tick { scope }));
    assert!(grant(&mut client, leaving, 8_001).0.leaving);
    let resumed = host_config(&mut client, scope, 8_002, u64::MAX, play(2, 8_002));
    assert_eq!(resumed.next_ms, Some(10_000));
    assert!(!cancelled(&drive(&mut client, 9_999, LineEvent::Tick { scope }), open.line));
    let closed = drive(&mut client, 10_000, LineEvent::Tick { scope });
    assert!(cancelled(&closed, open.line));
    assert_ne!(opening(&closed).line, open.line);
    assert!(host_event(&mut client, 10_001, HostLineEvent::Written { permit: leaving }).effects.is_empty());
}

#[test]
fn steer_mode_is_unchanged_and_closes_on_an_unasked_word() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let open = opening(&configure(&mut client, scope, false, u64::MAX));
    let Some(LineSend::Upgrade(opening)) = client.waits_for_line(open, 1) else { panic!("upgrade grant") };
    assert_eq!(opening.headers.len(), 2);
    drive(&mut client, 1, LineEvent::Upgraded { line: open.line });
    let opened = text(&mut client, open.line, 2, READY);
    assert!(opened.effects.iter().all(|e| !matches!(e, LineEffect::Host(_))));
    assert!(report(&mut client, scope, 3, play(3, 3)).effects.is_empty());
    assert!(cancelled(&word(&mut client, open.line, 4, 1, 0), open.line));
}

#[test]
fn switching_to_steer_invalidates_the_judged_socket_and_its_pending_report() {
    let (mut client, scope, judged) = start_host(u64::MAX, play(1, 0));
    let pending = first_report(&mut client, judged);
    let switched = configure(&mut client, scope, false, u64::MAX);
    assert!(cancelled(&switched, judged.line));
    let steer = opening(&switched);
    assert!(client.waits_for_line(pending, 3).is_none());
    let Some(LineSend::Upgrade(grant)) = client.waits_for_line(steer, 4) else { panic!("upgrade grant") };
    assert_eq!(grant.headers.len(), 2);
    assert!(word(&mut client, judged.line, 5, 2, 0).effects.is_empty());
}

#[test]
fn explicit_leaving_with_an_open_ended_policy_has_a_bounded_write() {
    let (mut client, scope, open) = start_host(u64::MAX, LineReport::default());
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    word(&mut client, open.line, 4, 2, 1);
    let request = LineReport { leaving: true, ..LineReport::default() };
    let permit = send(&report(&mut client, scope, 103, request));
    let (sound, write) = grant(&mut client, permit, 104);
    assert!(sound.leaving);
    assert_eq!(write.write_by_ms, 2_104);
    assert_eq!(write.close_by_ms, Some(write.write_by_ms));
    assert!(cancelled(&host_event(&mut client, 105, HostLineEvent::Written { permit }), open.line));
    assert!(opens(&report(&mut client, scope, 106, play(1, 106))));
}

#[test]
fn a_stop_with_leftover_start_fields_is_sent_as_a_stop() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    word(&mut client, open.line, 4, 2, 1);
    let stop = LineReport { act: None, car: true, deliberate: true, started_at_ms: Some(0), ..LineReport::default() };
    let pending = send(&report(&mut client, scope, 103, stop));
    let (sound, written) = grant(&mut client, pending, 104);
    assert_eq!(written.report, LineReport { car: true, ..LineReport::default() });
    assert!(sound.car && !sound.sounding && !sound.holding && !sound.deliberate);
    assert_eq!((sound.act, sound.age_ms), (None, None));
    let answer = word(&mut client, open.line, 105, 3, sound.seq);
    assert!(matches!(&answer.effects[..], [LineEffect::Host(HostLineEffect::Word { word, .. })]
        if word.seen == sound.seq));
}

#[test]
fn contradictory_report_flags_are_tidied_in_configuration_and_updates() {
    let invalid = LineReport { act: None, holding: true, ..play(1, 0) };
    let (mut client, scope, open) = start_host(u64::MAX, invalid);
    let first = first_report(&mut client, open);
    assert_eq!(grant(&mut client, first, 3).1.report, LineReport::default());
    word(&mut client, open.line, 4, 2, 1);
    let invalid = LineReport { holding: true, ..play(2, 103) };
    let next = send(&report(&mut client, scope, 103, invalid));
    let (sound, written) = grant(&mut client, next, 104);
    assert!(sound.sounding && !sound.holding);
    assert_eq!(written.report, play(2, 103));
    assert_eq!(client.line_latest_claim(open.line, line::Act::new(2).unwrap()), Some(sound.seq));
}

#[test]
fn json_one_host_events_and_report_grants_are_typed() {
    let mut client = Client::default();
    start(&mut client, 10, true);
    let fixture: Value = serde_json::from_slice(fixture!("open-driver.json")).unwrap();
    let scope = &fixture["configure"]["line"]["event"]["configure"]["scope"];
    let call = |client: &mut Client, value: Value| -> Value {
        serde_json::from_slice(&client.call_json(&serde_json::to_vec(&value).unwrap())).unwrap()
    };
    let configure = |report: Value| json!({"line":{"event":{"host":{"configure":{
        "scope":scope,"sharing":false,"eligible_until_ms":u64::MAX,"report":report
    }}},"at_ms":0,"given":{"now_ms":0}}});
    let mut invalid = json!(play(1, 0));
    invalid["act"] = json!(0);
    assert_eq!(call(&mut client, configure(invalid)), json!({"error":"input"}));
    let opened = call(&mut client, configure(json!(play(1, 0))));
    let open = serde_json::from_value(opened["line"]["effects"][0]["open"]["permit"].clone()).unwrap();
    let first = first_report(&mut client, open);
    let grant = call(&mut client, json!({"waits_for":{"permit":first,"at_ms":101}}));
    let send = &grant["line_send"]["report"];
    assert_eq!(send["write"]["permit"], json!(first));
    assert_eq!(send["write"]["seq"], 1);
    assert_eq!(send["write"]["write_by_ms"], 2_101);
    assert_eq!(send["write"]["report"], json!(play(1, 0)));
    assert!(matches!(ClientFrame::read(send["body"].as_str().unwrap().as_bytes()),
        Ok(ClientFrame::Sound(line::Sound { seq: 1, age_ms: Some(101), .. }))));
}

/// C25 (X6 fault 5), one-host mode: on a judging line the first word is the proof the line is
/// whole; a short drop after it reopens in about a second whatever an earlier outage grew.
#[test]
fn a_judging_line_that_had_its_first_word_resets_the_back_off() {
    let (mut client, scope, mut open) = start_host(u64::MAX, LineReport::default());
    let mut now = 1;
    for delay in [1_000, 2_000, 4_000, 8_000, 16_000, 32_000] {
        ready(&mut client, open, now);
        drive(&mut client, now + 20, LineEvent::Closed { line: open.line });
        assert_eq!(client.line_look().reopen_at, Some(now + 20 + delay));
        now = client.line_look().reopen_at.unwrap();
        open = opening(&drive(&mut client, now, LineEvent::Tick { scope }));
    }
    ready(&mut client, open, now);
    word(&mut client, open.line, now + 50, 1, 0);
    let cut = now + 1_000;
    let drop = drive(&mut client, cut, LineEvent::Closed { line: open.line });
    assert_eq!(drop.next_ms, Some(cut + line::REOPEN_FIRST_MS), "back in a second after the first word");
}

/// C28 (review 5): a host whose five-second report watchdog keeps tripping (its reports are
/// stuck) reopens a second after each trip, as before C27, so a host in the middle of a move
/// is back inside the judge's ten seconds; the trips do not count against the server, and an
/// ordinary young death after them is still followed in a second.
#[test]
fn the_report_watchdog_reopens_in_a_second_every_time_and_is_not_damped() {
    let (mut client, scope, mut open) = start_host(u64::MAX, play(1, 0));
    let mut now = 1;
    let mut gaps = Vec::new();
    for _ in 0..5 {
        ready(&mut client, open, now);
        send(&word(&mut client, open.line, now + 1, 1, 0));
        // Nothing is written: the report is owed from the first word.
        let trip = now + 1 + 5_000;
        let overdue = drive(&mut client, trip, LineEvent::Tick { scope });
        assert!(cancelled(&overdue, open.line));
        gaps.push(overdue.next_ms.unwrap() - trip);
        now = overdue.next_ms.unwrap();
        open = opening(&drive(&mut client, now, LineEvent::Tick { scope }));
    }
    assert_eq!(gaps, [1_000; 5], "a second after every trip");
    // A judging line the server cuts after three seconds: counted, and the first is a second.
    ready(&mut client, open, now);
    send(&word(&mut client, open.line, now + 1, 1, 0));
    let cut = now + 3_000;
    let lost = drive(&mut client, cut, LineEvent::Closed { line: open.line });
    assert_eq!(lost.next_ms.unwrap() - cut, 1_000, "the first young death after the trips");
}

/// C31 (the lead's ruling): on the same session a host `configure` keeps the line's report, and
/// only a `report` event changes it; a configure for a new session starts from what the app
/// hands it.
#[test]
fn a_configure_on_the_same_session_keeps_the_line_s_report() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    host_event(&mut client, 4, HostLineEvent::Written { permit: first });
    word(&mut client, open.line, 5, 2, 1);
    // A configure saying "no activation" on the same session: nothing owed, nothing sent.
    let quiet = host_config(&mut client, scope, 6, u64::MAX, LineReport::default());
    assert!(sends(&quiet).is_empty(), "a configure does not change the report");
    assert_eq!(client.line_latest_claim(open.line, line::Act::new(1).unwrap()), Some(1));
    // A report event does.
    let reported = report(&mut client, scope, 200, LineReport::default());
    assert_eq!(sends(&reported).len(), 1, "a report event changes it");
    // A new session (signed out and in): the app's report is the line's from the start.
    client.stop_with_line();
    let scope = start(&mut client, 11, true);
    let open = opening(&host_config(&mut client, scope, 10, u64::MAX, play(5, 9)));
    let first = first_report(&mut client, open);
    let (sound, _) = grant(&mut client, first, 12);
    assert_eq!(sound.act, line::Act::new(5));
}

/// C32: a line whose act 1 was claimed (seq 1) and then paused (seq 2), both written and seen;
/// at `owed_at` act 1 sounds again, and that claim is owed and never written (stuck writes).
fn a_claim_owed_afresh_at(owed_at: u64) -> (Client, AppScope, LineId, line::Act) {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let act = line::Act::new(1).unwrap();
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    word(&mut client, open.line, 4, 2, 1);
    let paused = send(&report(&mut client, scope, 500, LineReport { sounding: false, ..play(1, 0) }));
    grant(&mut client, paused, 500);
    word(&mut client, open.line, 501, 3, 2);
    assert_eq!(client.line_latest_claim(open.line, act), Some(1));
    report(&mut client, scope, owed_at, play(1, 0));
    (client, scope, open.line, act)
}

fn tick(client: &mut Client, scope: AppScope, at: u64) -> LineUpdate {
    drive(client, at, LineEvent::Tick { scope })
}

/// A start (act 2) told at 500 as not sounding, and claimed at 512: that report waits for the
/// line's 100 ms.
fn a_claim_that_waits() -> (Client, AppScope, LineId, line::Act) {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    word(&mut client, open.line, 4, 2, 1);
    let start = send(&report(&mut client, scope, 500, LineReport { sounding: false, ..play(2, 500) }));
    grant(&mut client, start, 500);
    host_event(&mut client, 501, HostLineEvent::Written { permit: start });
    assert!(sends(&report(&mut client, scope, 512, play(2, 500))).is_empty(), "the line's 100 ms");
    (client, scope, open.line, line::Act::new(2).unwrap())
}

/// L28 (A1's walk, 26 Dec): a claim that only waits for its turn is taken back, and the writer
/// doesn't say it, also when it comes before the player's next report. That one, if the stop was
/// declined, claims as ever.
#[test]
fn a_claim_that_waits_for_its_turn_can_be_taken_back() {
    use crate::link::host::ClaimHold;
    let (mut client, scope, line, act) = a_claim_that_waits();
    assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::Bounded), Some(3));
    for _ in 0..2 {
        assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::TakeBack), Some(0));
    }
    for hold in [ClaimHold::Bounded, ClaimHold::UntilWritten] {
        assert_eq!(client.line_claim_for_stop(line, act, hold), None);
    }
    let due = send(&tick(&mut client, scope, 600));
    let (sound, write) = grant(&mut client, due, 600);
    assert_eq!((sound.act, sound.sounding, sound.holding), (Some(act), false, false));
    assert!(!write.report.sounding);
    assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::UntilWritten), None);
    assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::TakeBack), Some(0), "a stop tried again");

    report(&mut client, scope, 610, play(2, 500));
    let due = send(&tick(&mut client, scope, 700));
    assert!(grant(&mut client, due, 700).0.sounding, "the stop was declined");
}

/// The other side: once the writer has the claim it may be out, and it can't be taken back.
/// One it could not write waits again. One the line has not been handed is not known to it.
#[test]
fn a_claim_that_is_out_is_not_taken_back() {
    use crate::link::host::ClaimHold;
    let ask = |client: &Client, line, act| client.line_claim_for_stop(line, act, ClaimHold::TakeBack);
    let (mut client, scope, line, act) = a_claim_that_waits();
    assert_eq!(ask(&client, line, line::Act::new(3).unwrap()), None);
    let due = send(&tick(&mut client, scope, 600));
    assert!(grant(&mut client, due, 600).0.sounding);
    assert_eq!(ask(&client, line, act), Some(3), "granted");
    host_event(&mut client, 601, HostLineEvent::NotWritten { permit: due });
    assert_eq!(ask(&client, line, act), Some(0), "not written after all");

    let (mut client, scope, line, act) = a_claim_that_waits();
    let due = send(&tick(&mut client, scope, 600));
    grant(&mut client, due, 600);
    host_event(&mut client, 601, HostLineEvent::Written { permit: due });
    assert_eq!(ask(&client, line, act), Some(3), "written");
    report(&mut client, scope, 610, LineReport { car: true, ..play(2, 500) });
    assert_eq!(ask(&client, line, act), Some(4), "and claimed again");
}

/// L28 with the real rule and the real line: this PC, paused, is the host, and carries out an old
/// Play for the phone (act 2). It has told the line of the start, not sounding yet: `quiet` is
/// the permit asked for that. The word naming the phone is still to come.
struct OldPress {
    client: Client,
    scope: AppScope,
    line: LineId,
    rule: crate::link::host::Rule,
    quiet: LinePermit,
}

const PC: u64 = 3;
const PHONE: u64 = 4;

fn named(n: u64, seen: u64, host: Option<(u64, u64)>) -> line::Word {
    line::Word {
        n, seen, device: host.and_then(|(device, _)| DeviceId::new(device)), act: host.and_then(|(_, act)| line::Act::new(act)),
        away: false, car: false,
    }
}

impl OldPress {
    fn carried_out() -> Self {
        let mut rule = crate::link::host::Rule::new(DeviceId::new(PC).unwrap());
        rule.activate(line::Act::new(1).unwrap(), 0, false, false);
        rule.sounding(true);
        let (mut client, scope, open) = start_host(u64::MAX, rule.report(0).expect("the PC plays"));
        let first = first_report(&mut client, open);
        assert!(grant(&mut client, first, 3).0.sounding);
        rule.heard(crate::link::host::Heard::Ready(open.line), 3);
        let mut old = Self { client, scope, line: open.line, rule, quiet: first };
        old.read(4, &named(2, 1, Some((PC, 1))));
        old.applied(4, named(2, 1, Some((PC, 1))));
        old.rule.paused();
        let paused = send(&old.hand_over(200));
        grant(&mut old.client, paused, 200);
        old.read(210, &named(3, 2, Some((PC, 1))));
        old.applied(210, named(3, 2, Some((PC, 1))));
        old.rule.activate_carried(line::Act::new(2).unwrap(), 500, false, false);
        old.rule.gives_way();
        old.quiet = send(&old.hand_over(500));
        old
    }

    /// The player's state, handed to the line.
    fn hand_over(&mut self, at: u64) -> LineUpdate {
        let state = self.rule.report(at).expect("something to tell");
        report(&mut self.client, self.scope, at, state)
    }

    /// The socket reads a word: the line knows it, the player does not yet.
    fn read(&mut self, at: u64, word: &line::Word) -> LineUpdate {
        text(&mut self.client, self.line, at, ServerFrame::Host(word.clone()).encode().unwrap().bytes())
    }

    /// The window gets as far as the word.
    fn applied(&mut self, at: u64, word: line::Word) {
        self.rule.heard(crate::link::host::Heard::Word { line: self.line, word }, at);
    }

    fn turn(&mut self) -> Option<crate::link::host::Stop> {
        let client = &self.client;
        self.rule.turn(&|line, act, hold| client.line_claim_for_stop(line, act, hold))
    }

    fn said(&mut self, permit: LinePermit, at: u64) -> (Option<u64>, bool) {
        let (sound, _) = grant(&mut self.client, permit, at);
        (sound.act.map(line::Act::get), sound.sounding)
    }
}

/// The second reader's M1 (26 Dec): a permit holds no copy of the report it was asked for. The
/// one asked for the quiet start is collected after the player has sounded, and after the socket
/// has read that the phone has the music; the window has not come to that word. The PC must not
/// tell the server that it sounds. Nor where the quiet report went out in time, and the window
/// is slower than the line's 100 ms.
#[test]
fn an_old_press_does_not_claim_past_a_word_the_window_has_yet_to_read() {
    for quiet_in_time in [false, true] {
        let mut old = OldPress::carried_out();
        let quiet = old.quiet;
        if quiet_in_time {
            assert_eq!(old.said(quiet, 500), (Some(2), false));
            host_event(&mut old.client, 501, HostLineEvent::Written { permit: quiet });
        }
        let news = named(4, 2, Some((PHONE, 7)));
        old.read(505, &news);
        old.rule.sounding(true);
        assert!(sends(&old.hand_over(512)).is_empty(), "the permit is out, or the line's 100 ms");
        let (permit, at) = if quiet_in_time { (send(&tick(&mut old.client, old.scope, 600)), 600) } else { (quiet, 513) };
        assert_eq!(old.said(permit, at), (Some(2), false), "quiet in time: {quiet_in_time}");

        // The window comes to the word: the start gives way, and the next report has no music.
        old.applied(at + 40, news);
        assert_eq!(old.turn().map(|stop| stop.act), line::Act::new(2), "quiet in time: {quiet_in_time}");
        old.hand_over(at + 41);
        let after = send(&tick(&mut old.client, old.scope, at + 100));
        assert_eq!(old.said(after, at + 100), (None, false));
    }
}

/// O10's later 1 (26 Dec): the phone's report goes to the line by another thread. The turn for the
/// word comes before that thread has handed the claim over: the line knows of no claim, and the
/// start goes on. Then the line gets the claim and withholds it. Nobody else has anything more to
/// say, so the rule must ask for a turn itself, soon, or both devices play.
#[test]
fn a_claim_that_reaches_the_line_after_the_turn_for_the_word_brings_another_turn() {
    let mut old = OldPress::carried_out();
    let quiet = old.quiet;
    let news = named(4, 2, Some((PHONE, 7)));
    old.read(505, &news);
    old.rule.sounding(true);
    let claim = old.rule.report(512).expect("the claim, on its way to the line");
    old.applied(515, news);
    assert_eq!(old.turn(), None, "the line knows of no claim yet");
    report(&mut old.client, old.scope, 520, claim);
    assert_eq!(old.said(quiet, 521), (Some(2), false), "withheld");

    let at = old.rule.next_deadline().expect("another turn is asked for");
    assert!((516..=765).contains(&at), "soon: {at}");
    old.rule.tick(at);
    assert_eq!(old.turn().map(|stop| stop.act), line::Act::new(2), "it gives way");
}

/// The turn is asked for again while the line has still not been told, never at a time already
/// past, and no longer once a word leaves the music here. A press on the device itself, under the
/// same news, asks for none: it gives way to nothing.
#[test]
fn another_turn_is_asked_for_only_while_a_carried_start_may_have_to_stop() {
    let news = named(4, 2, Some((PHONE, 7)));
    let mut old = OldPress::carried_out();
    old.applied(505, news.clone());
    assert_eq!(old.rule.next_deadline(), None, "not claimed: the turn for the word stops it");

    let mut old = OldPress::carried_out();
    old.rule.sounding(true);
    old.rule.report(512).expect("the claim, on its way to the line");
    assert_eq!(old.rule.next_deadline(), None, "no news yet");
    old.applied(515, news.clone());
    for at in [765, 1_015, 1_265] {
        assert_eq!(old.turn(), None, "the line knows of no claim yet");
        assert_eq!(old.rule.next_deadline(), Some(at));
        old.rule.tick(at);
    }
    let mut won = old.rule.clone();
    won.heard(crate::link::host::Heard::Word { line: old.line, word: named(5, 4, Some((PC, 2))) }, 1_300);
    assert_eq!(won.next_deadline(), None, "the music is here");
    old.rule.paused();
    assert_eq!(old.rule.next_deadline(), None, "paused");

    let mut old = OldPress::carried_out();
    old.rule.activate(line::Act::new(3).unwrap(), 510, false, false);
    old.rule.sounding(true);
    old.rule.report(512).expect("a person's own press");
    old.applied(515, news);
    assert_eq!(old.rule.next_deadline(), None);
    old.rule.tick(2_000);
    assert_eq!((old.turn(), old.rule.act()), (None, line::Act::new(3)), "it goes on");
}

/// The claim withheld for one word is said after all when another word follows, before the
/// window has come to the first, and that one stops nothing: nobody has the music, or the other
/// device has gone away. The PC plays on, and everybody is told.
#[test]
fn a_withheld_claim_is_said_after_a_word_that_stops_nothing() {
    let nobody = named(6, 3, None);
    let away = line::Word { away: true, ..named(6, 3, Some((PHONE, 7))) };
    for after in [nobody, away] {
        let mut old = OldPress::carried_out();
        let quiet = old.quiet;
        let news = named(4, 2, Some((PHONE, 7)));
        old.read(505, &news);
        old.rule.sounding(true);
        old.hand_over(512);
        assert_eq!(old.said(quiet, 513), (Some(2), false));
        host_event(&mut old.client, 514, HostLineEvent::Written { permit: quiet });
        // The phone has the music as before: nothing to add.
        assert!(sends(&old.read(530, &named(5, 3, Some((PHONE, 7))))).is_empty());
        let again = send(&old.read(700, &after));
        assert_eq!(old.said(again, 700), (Some(2), true), "{after:?}");
        old.applied(710, news);
        old.applied(711, after);
        assert_eq!(old.turn(), None, "it plays on");
    }
}

/// What it costs a person at the PC: nothing. A press on the PC itself, after the phone and over
/// the old Play, is said at once. So is a start carried out under a line that has gone since:
/// the words of the new one are numbered afresh.
#[test]
fn only_a_start_carried_out_on_this_line_gives_way_to_it() {
    let mut old = OldPress::carried_out();
    old.read(505, &named(4, 2, Some((PHONE, 7))));
    old.rule.activate(line::Act::new(3).unwrap(), 510, false, false);
    old.rule.sounding(true);
    old.hand_over(512);
    let quiet = old.quiet;
    assert_eq!(old.said(quiet, 513), (Some(3), true));

    let mut old = OldPress::carried_out();
    old.read(505, &named(4, 2, Some((PHONE, 7))));
    old.rule.sounding(true);
    let mut state = old.rule.report(512).expect("the claim");
    let way = state.gives_way.as_mut().expect("it gives way");
    assert_eq!((way.line, way.under, way.before), (old.line, 3, line::Act::new(1)));
    way.line.line_generation += 1;
    report(&mut old.client, old.scope, 512, state);
    let quiet = old.quiet;
    assert_eq!(old.said(quiet, 513), (Some(2), true));
}

/// C32 (the C31 round 2 review's LATER 3 a): the owed claim's hold is two seconds from when
/// the claim became owed; a word, and a second word, during it do not restart it.
#[test]
fn the_line_s_hold_is_from_the_owed_claim_and_a_second_word_does_not_restart_it() {
    let (mut client, scope, line, act) = a_claim_owed_afresh_at(1_000);
    word(&mut client, line, 1_500, 4, 2);
    assert!(client.line_latest_claim(line, act) > Some(2), "held: numbered past any word");
    let woken = word(&mut client, line, 2_500, 5, 2);
    assert!(client.line_latest_claim(line, act) > Some(2), "still held");
    assert_eq!(woken.next_ms, Some(3_000), "woken when the hold ends, two seconds after the claim became owed");
    tick(&mut client, scope, 3_000);
    assert_eq!(client.line_latest_claim(line, act), Some(1), "the hold is over: the written claim, which the words have seen");
}

#[test]
fn nobody_can_wait_for_an_unwritten_claim_after_the_bounded_hold() {
    use crate::link::host::ClaimHold;
    let (mut client, scope, line, act) = a_claim_owed_afresh_at(1_000);
    tick(&mut client, scope, 3_500);
    assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::Bounded), Some(1));
    assert!(client.line_claim_for_stop(line, act, ClaimHold::UntilWritten) > Some(2));

    report(&mut client, scope, 3_501, LineReport { sounding: false, ..play(1, 0) });
    assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::UntilWritten), Some(1));
}

/// S31: an expired permit, followed by a grant whose write stays blocked.
#[test]
fn a_granted_recovery_does_not_extend_the_rival_hold() {
    use crate::link::host::{ClaimHold, Heard, Rule};

    let (mut client, scope, line, act) = a_claim_owed_afresh_at(1_000);
    let me = DeviceId::new(1).unwrap();
    let rival = DeviceId::new(2).unwrap();
    let mut rule = Rule::new(me);
    rule.activate(act, 0, false, false);
    rule.sounding(true);
    rule.heard(Heard::Ready(line), 1_000);
    let verdict = line::Word { n: 4, seen: 2, device: Some(rival), act: line::Act::new(2), away: false, car: false };
    rule.heard(Heard::Word { line, word: verdict.clone() }, 1_000);
    rule.report(1_000);
    text(&mut client, line, 1_000, ServerFrame::Host(verdict).encode().unwrap().bytes());

    let replacement = send(&tick(&mut client, scope, 2_000));
    let (sound, write) = grant(&mut client, replacement, 2_800);
    assert_eq!(sound.seq, 4);
    assert_eq!(write.write_by_ms, 4_800);
    tick(&mut client, scope, 2_999);
    rule.tick(2_999);
    assert!(rule.due(&|line, act, hold| client.line_claim_for_stop(line, act, hold)).is_none());

    tick(&mut client, scope, 3_000);
    rule.tick(3_000);
    assert!(client.line_is_live(line, 3_000));
    assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::Bounded), Some(1));
    assert!(rule.due(&|line, act, hold| client.line_claim_for_stop(line, act, hold)).is_some());
    assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::UntilWritten), Some(4));

    host_event(&mut client, 4_600, HostLineEvent::Written { permit: replacement });
    assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::Bounded), Some(4));
}

/// C32 (LATER 3 b): a word more than three seconds after the claim became owed, the writes
/// stuck, finds the hold over: the device is stopped before the report watchdog closes the line.
#[test]
fn a_word_long_after_the_claim_became_owed_finds_no_hold() {
    let (mut client, scope, line, act) = a_claim_owed_afresh_at(1_000);
    tick(&mut client, scope, 4_100);
    word(&mut client, line, 4_100, 4, 2);
    assert_eq!(client.line_latest_claim(line, act), Some(1), "no hold: the stop is due at the word");
    // (The report watchdog closes the line at five seconds from the claim becoming owed.)
    assert!(cancelled(&tick(&mut client, scope, 6_000), line));
}

/// C32 (LATER 3 c): a claim owed a second and a half after the word has its own full two
/// seconds; measured from the word it had half of one.
#[test]
fn a_claim_owed_after_the_word_has_its_own_two_seconds() {
    let (mut client, scope, line, act) = {
        let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
        let act = line::Act::new(1).unwrap();
        let first = first_report(&mut client, open);
        grant(&mut client, first, 3);
        let paused = send(&report(&mut client, scope, 500, LineReport { sounding: false, ..play(1, 0) }));
        grant(&mut client, paused, 500);
        word(&mut client, open.line, 1_000, 2, 2);
        report(&mut client, scope, 2_500, play(1, 0));
        (client, scope, open.line, act)
    };
    tick(&mut client, scope, 3_500);
    assert!(client.line_latest_claim(line, act) > Some(2), "held a second after it became owed");
    tick(&mut client, scope, 4_500);
    assert_eq!(client.line_latest_claim(line, act), Some(1), "over two seconds after it became owed");
}

/// C34 (the C32 review's finding 6): the hold is two seconds from the first claim of the
/// unwritten stretch; a pause and a newer claim while the writes are stuck do not restart it.
#[test]
fn a_newer_claim_while_unwritten_keeps_the_first_claim_s_hold() {
    let (mut client, scope, line, act) = a_claim_owed_afresh_at(1_000);
    word(&mut client, line, 1_500, 4, 2);
    assert!(client.line_latest_claim(line, act) > Some(2), "held");
    report(&mut client, scope, 2_000, LineReport { sounding: false, ..play(1, 0) });
    report(&mut client, scope, 2_500, play(1, 0));
    assert!(client.line_latest_claim(line, act) > Some(2), "still held at 2 500");
    tick(&mut client, scope, 3_000);
    assert_eq!(client.line_latest_claim(line, act), Some(1), "over two seconds after the first claim, not after the newer one");
}

/// C34 (the review's LATER 4, the lead's M4): a write that comes back not written after a newer
/// claim has anchored the hold takes the earlier anchor back, so a run of failed writes cannot
/// push the hold's start forward.
#[test]
fn a_failed_write_after_a_newer_claim_keeps_the_earlier_anchor() {
    let (mut client, scope, open) = start_host(u64::MAX, play(1, 0));
    let act = line::Act::new(1).unwrap();
    let first = first_report(&mut client, open);
    grant(&mut client, first, 3);
    word(&mut client, open.line, 4, 2, 1);
    let paused = send(&report(&mut client, scope, 500, LineReport { sounding: false, ..play(1, 0) }));
    grant(&mut client, paused, 500);
    word(&mut client, open.line, 501, 3, 2);
    // A claim owed at 1 000 and written at 1 100: the hold's anchor is cleared by the write.
    let claim = send(&report(&mut client, scope, 1_000, play(1, 0)));
    grant(&mut client, claim, 1_100);
    // A newer claim at 1 500 anchors the hold afresh; then the 1 000 claim's write fails.
    report(&mut client, scope, 1_500, play(1, 40));
    host_event(&mut client, 1_600, HostLineEvent::NotWritten { permit: claim });
    word(&mut client, open.line, 1_700, 4, 2);
    assert!(client.line_latest_claim(open.line, act) > Some(2), "held");
    drive(&mut client, 3_100, LineEvent::Tick { scope });
    assert_eq!(client.line_latest_claim(open.line, act), Some(1), "over two seconds after the 1 000 claim, the earlier anchor");
}

#[test]
fn nobody_hold_ends_with_the_watchdog_socket_and_reopen_reports_the_claim() {
    use crate::link::host::ClaimHold;
    let (mut client, scope, line, act) = a_claim_owed_afresh_at(1_000);
    tick(&mut client, scope, 5_999);
    assert!(client.line_claim_for_stop(line, act, ClaimHold::UntilWritten) > Some(2));

    let expired = tick(&mut client, scope, 6_000);
    assert!(cancelled(&expired, line));
    assert!(expired.effects.iter().all(|effect| !matches!(effect, LineEffect::Host(_))));
    assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::UntilWritten), None);

    let open = opening(&tick(&mut client, scope, 7_000));
    assert_ne!(open.line, line);
    ready(&mut client, open, 7_000);
    let first = send(&word(&mut client, open.line, 7_001, 1, 0));
    let (sound, _) = grant(&mut client, first, 7_001);
    assert_eq!(sound.act, Some(act));
    assert!(sound.sounding);
    assert_eq!(client.line_claim_for_stop(open.line, act, ClaimHold::Bounded), Some(sound.seq));
    assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::UntilWritten), None);
}

#[test]
fn c39_host_connect_keeps_its_prior_presentation_during_route_change_and_network_down() {
    let (mut client, scope, first) = start_host(u64::MAX, LineReport::default());
    ready(&mut client, first, 1);
    assert_eq!(client.connect_shows(false), ConnectShows::Linking);

    let at = 5_000;
    let route = client.happened_with_line(Happened::TransportChanged, at, &given());
    assert!(cancelled(&route, first.line));
    assert!(route.effects.iter().any(|effect| matches!(effect, LineEffect::Show { status: LineStatus::Unavailable, .. })));
    assert!(!opens(&route));
    assert_eq!(client.connect_shows(false), ConnectShows::Linking);
    let tick = drive_raw(&mut client, at + 3_001, LineEvent::Tick { scope });
    assert!(!opens(&tick));
    assert!(!tick.effects.iter().any(|effect| matches!(effect, LineEffect::Show { .. })));
    assert_eq!(client.connect_shows(false), ConnectShows::Linking);

    let second = opening(&confirm(&mut client, at + 3_002, route));
    ready(&mut client, second, at + 3_003);
    let down = client.happened_with_line(Happened::Network { up: false }, at + 3_004, &given());
    assert!(cancelled(&down, second.line));
    assert!(down.effects.iter().any(|effect| matches!(effect, LineEffect::Show { status: LineStatus::Unavailable, .. })));
    assert_eq!(client.connect_shows(false), ConnectShows::Linking);
}

/// At reopen the covering word can arrive after the write's deadline, as long as
/// the report's five-second watchdog still accepts it.
#[test]
fn the_reopened_claims_covering_word_has_until_the_report_watchdog() {
    use crate::link::host::{Heard, Rule, REPORT_WATCHDOG_MS};
    use crate::link::host::recovery_overlap::REVIEW_GRANT_MS;

    for (arrives_in_time, apply_delay) in [(true, 0), (true, 2_000), (false, 0)] {
        let (mut client, scope, old, act) = a_claim_owed_afresh_at(1_000);
        let old_deadline = 1_000 + REPORT_WATCHDOG_MS;
        assert!(cancelled(&tick(&mut client, scope, old_deadline), old));
        let reopened_at = old_deadline + line::REOPEN_FIRST_MS;
        let open = opening(&tick(&mut client, scope, reopened_at));
        ready(&mut client, open, reopened_at);
        let line = open.line;
        let first_at = reopened_at + 1;
        let rival = line::Word { n: 1, seen: 0, device: DeviceId::new(2), act: line::Act::new(2), away: false, car: false };
        let bytes = |word| ServerFrame::Host(word).encode().unwrap();
        let first = send(&text(&mut client, line, first_at, bytes(rival.clone()).bytes()));

        let mut rule = Rule::new(DeviceId::new(1).unwrap());
        rule.activate(act, 0, false, false);
        rule.sounding(true);
        rule.heard(Heard::Ready(line), first_at);
        rule.heard(Heard::Word { line, word: rival.clone() }, first_at);
        rule.report(first_at);

        let replacement = send(&tick(&mut client, scope, first_at + 1_000));
        assert_ne!(first, replacement);
        assert!(client.waits_for_line(first, first_at + 1_000).is_none());
        let (sound, granted) = grant(&mut client, replacement, first_at + REVIEW_GRANT_MS);
        assert_eq!(granted.write_by_ms, first_at + 3_800);
        assert_eq!(sound.act, Some(act));

        for at in [first_at + 3_100, first_at + 3_600] {
            tick(&mut client, scope, at);
            rule.tick(at);
            assert!(rule.due(&|line, act, hold| client.line_claim_for_stop(line, act, hold)).is_none());
        }
        host_event(&mut client, first_at + 3_600, HostLineEvent::Written { permit: replacement });
        let seen_at = first_at + REPORT_WATCHDOG_MS - u64::from(arrives_in_time);
        let covering = line::Word { n: 2, seen: sound.seq, ..rival };
        let update = text(&mut client, line, seen_at, bytes(covering.clone()).bytes());
        if arrives_in_time {
            assert!(!cancelled(&update, line));
            assert!(update.effects.iter().any(|effect| matches!(effect,
                LineEffect::Host(HostLineEffect::Word { line: at, word }) if *at == line && word.seen == sound.seq)));
            let applied_at = seen_at + apply_delay;
            tick(&mut client, scope, applied_at);
            rule.tick(applied_at);
            assert!(client.line_is_live(line, applied_at));
            assert!(rule.due(&|line, act, hold| client.line_claim_for_stop(line, act, hold)).is_none(),
                "a received word cannot stop the player before it is applied");
            rule.heard(Heard::Word { line, word: covering }, applied_at);
            assert!(rule.due(&|line, act, hold| client.line_claim_for_stop(line, act, hold)).is_some());
        } else {
            assert!(cancelled(&update, line));
            assert!(update.effects.iter().all(|effect| !matches!(effect, LineEffect::Host(_))));
            rule.heard(Heard::Closed(line), seen_at);
            assert!(rule.due(&|line, act, hold| client.line_claim_for_stop(line, act, hold)).is_none());
        }
    }
}

#[test]
fn s33_first_reopen_stops_when_a_late_application_covers_the_claim() {
    use crate::link::host::{Heard, Rule, REPORT_WATCHDOG_MS};
    use crate::link::host::recovery_overlap::{FIRST_REOPEN_OVERLAP_MS, REVIEW_GRANT_MS};

    let recovered = 1_000;
    let (mut client, scope, old, act) = a_claim_owed_afresh_at(recovered);
    let old_deadline = recovered + REPORT_WATCHDOG_MS;
    assert!(cancelled(&tick(&mut client, scope, old_deadline), old));
    let first_at = old_deadline + line::REOPEN_FIRST_MS;
    let open = opening(&tick(&mut client, scope, first_at));
    ready(&mut client, open, first_at);
    let line = open.line;
    let rival = line::Word { n: 4, seen: 0, device: DeviceId::new(2), act: line::Act::new(2), away: false, car: false };
    let bytes = |word| ServerFrame::Host(word).encode().unwrap();
    let first = send(&text(&mut client, line, first_at, bytes(rival.clone()).bytes()));
    let mut rule = Rule::new(DeviceId::new(1).unwrap());
    rule.activate(act, 0, false, false);
    rule.sounding(true);
    rule.heard(Heard::Ready(line), first_at);
    rule.heard(Heard::Word { line, word: rival.clone() }, first_at);
    rule.report(first_at);

    let replacement = send(&tick(&mut client, scope, first_at + 1_000));
    assert_ne!(first, replacement);
    let (sound, write) = grant(&mut client, replacement, first_at + REVIEW_GRANT_MS);
    assert_eq!(write.write_by_ms - first_at, 3_800);
    host_event(&mut client, first_at + 3_600, HostLineEvent::Written { permit: replacement });
    let covering = line::Word { n: 5, seen: sound.seq, ..rival };
    let received_at = first_at + REPORT_WATCHDOG_MS - 1;
    let update = text(&mut client, line, received_at, bytes(covering.clone()).bytes());
    assert!(update.effects.iter().any(|effect| matches!(effect,
        LineEffect::Host(HostLineEffect::Word { line: at, word }) if *at == line && *word == covering)));

    let applied_at = recovered + FIRST_REOPEN_OVERLAP_MS + 1;
    tick(&mut client, scope, applied_at);
    rule.tick(applied_at);
    assert!(client.line_is_live(line, applied_at));
    assert!(rule.state().sounding);
    assert!(rule.due(&|line, act, hold| client.line_claim_for_stop(line, act, hold)).is_none());
    rule.heard(Heard::Word { line, word: covering }, applied_at);
    assert_eq!(rule.turn(&|line, act, hold| client.line_claim_for_stop(line, act, hold)).unwrap().act, act);
    assert!(!rule.state().sounding);
    eprintln!("S33: received at {} ms, stopped on application at {} ms on the same live line",
        received_at - recovered, applied_at - recovered);
}

#[test]
fn s33_two_successful_writes_without_covering_words_still_give_way() {
    use crate::link::host::{ClaimHold, Heard, Rule, REPORT_WATCHDOG_MS};
    use crate::link::host::recovery_overlap::TWO_RETIRED_OVERLAP_MS;

    let recovered = 1_000;
    let (mut client, scope, old, act) = a_claim_owed_afresh_at(recovered);
    let mut retired_at = recovered + REPORT_WATCHDOG_MS;
    assert!(cancelled(&tick(&mut client, scope, retired_at), old));
    let mut rule = Rule::new(DeviceId::new(1).unwrap());
    rule.activate(act, 0, false, false);
    rule.sounding(true);

    for repeat in 0..3 {
        let at = retired_at + line::REOPEN_FIRST_MS;
        let open = opening(&tick(&mut client, scope, at));
        ready(&mut client, open, at);
        let line = open.line;
        rule.heard(Heard::Ready(line), at);

        let rival = line::Word { n: 4 + repeat, seen: 0, device: DeviceId::new(2), act: line::Act::new(2), away: false, car: false };
        let bytes = ServerFrame::Host(rival.clone()).encode().unwrap();
        let permit = send(&text(&mut client, line, at, bytes.bytes()));
        rule.heard(Heard::Word { line, word: rival }, at);
        rule.report(at);
        if repeat == 2 {
            let latest = |line, act, hold| client.line_claim_for_stop(line, act, hold);
            assert_eq!(rule.turn(&latest).unwrap().act, act);
            assert!(!rule.state().sounding);
            assert_eq!(at - recovered, 18_000);
            assert!(at - recovered < TWO_RETIRED_OVERLAP_MS);

            let next = line::Act::new(3).unwrap();
            rule.activate(next, at + 1, false, false);
            rule.sounding(true);
            // The replacement activation cannot use the old evidence, even before hand-over.
            assert!(rule.due(&latest).is_none());
            report(&mut client, scope, at + 1, play(next.get(), at + 1));
            assert_eq!(client.line_claim_for_stop(line, next, ClaimHold::GiveWay), None);
            assert_eq!(client.line_claim_for_stop(line, act, ClaimHold::GiveWay), None);
            eprintln!("S33: two successful local writes, stopped at {} ms without judge coverage",
                at - recovered);
            break;
        }
        let (sound, _) = grant(&mut client, permit, at);
        host_event(&mut client, at + 1, HostLineEvent::Written { permit });
        assert_eq!(client.line_latest_claim(line, act), Some(sound.seq));

        let just_before = at + REPORT_WATCHDOG_MS - 1;
        tick(&mut client, scope, just_before);
        rule.tick(just_before);
        assert!(client.line_is_live(line, just_before));
        assert!(rule.due(&|line, act, hold| client.line_claim_for_stop(line, act, hold)).is_none());
        retired_at = just_before + 1;
        assert!(cancelled(&tick(&mut client, scope, retired_at), line));
        rule.heard(Heard::Closed(line), retired_at);
        assert!(rule.state().sounding);
        assert!(rule.due(&|line, act, hold| client.line_claim_for_stop(line, act, hold)).is_none());
    }
}

#[test]
fn omitting_written_allows_an_old_rival_word_to_stop_a_successfully_written_claim() {
    use crate::link::host::{Heard, Rule};

    for forward_written in [true, false] {
        let (mut client, scope, line, act) = a_claim_owed_afresh_at(1_000);
        let mut rule = Rule::new(DeviceId::new(1).unwrap());
        rule.activate(act, 0, false, false);
        rule.sounding(true);
        rule.heard(Heard::Ready(line), 1_000);
        let verdict = line::Word { n: 4, seen: 2, device: DeviceId::new(2), act: line::Act::new(2), away: false, car: false };
        let old_word = ServerFrame::Host(verdict.clone()).encode().unwrap();
        rule.heard(Heard::Word { line, word: verdict }, 1_000);
        rule.report(1_000);
        text(&mut client, line, 1_000, old_word.bytes());
        let replacement = send(&tick(&mut client, scope, 2_000));
        let (sound, _) = grant(&mut client, replacement, 2_800);
        // The wire completed before the hold expired. Only one bridge reports it to core.
        if forward_written {
            host_event(&mut client, 2_999, HostLineEvent::Written { permit: replacement });
        }
        tick(&mut client, scope, 3_000);
        rule.tick(3_000);
        let stop = rule.due(&|line, act, hold| client.line_claim_for_stop(line, act, hold));
        assert_eq!(stop.is_none(), forward_written, "a missing completion permits the older stop");
        word(&mut client, line, 3_001, 5, sound.seq);
        assert_eq!(client.line_latest_claim(line, act), Some(sound.seq), "acknowledgement also credits the write");
    }
}

#[derive(Default)]
struct DeviceGrants {
    frames: std::collections::VecDeque<(u64, bool)>,
    seen: u64,
    word: u64,
    ordinary_peak: usize,
    report_peak: usize,
    heartbeats: usize,
}

impl DeviceGrants {
    fn take(&mut self, client: &mut Client, at: u64, update: LineUpdate) {
        let mut ready: std::collections::VecDeque<_> = sends(&update).into();
        while let Some(permit) = ready.pop_front() {
            let judge = match client.waits_for_line(permit, at) {
                Some(LineSend::Text(body) | LineSend::Ask { body, .. }) => {
                    if matches!(ClientFrame::read(body.expose().as_bytes()).unwrap(), ClientFrame::Heartbeat {}) {
                        self.heartbeats += 1;
                    }
                    false
                }
                Some(LineSend::Report { write, .. }) => {
                    ready.extend(sends(&host_event(client, at, HostLineEvent::Written { permit })));
                    self.seen = write.seq;
                    self.word += 1;
                    ready.extend(sends(&word(client, permit.line, at, self.word, self.seen)));
                    true
                }
                Some(LineSend::Upgrade(_) | LineSend::Jam) => panic!("neither is this device's here"),
                None => continue,
            };
            while self.frames.front().is_some_and(|&(sent, _)| sent + 1_000 <= at) {
                self.frames.pop_front();
            }
            self.frames.push_back((at, judge));
            let reports = self.frames.iter().filter(|&&(_, judge)| judge).count();
            let ordinary = self.frames.len() - reports;
            assert!(self.frames.len() <= 18 && reports <= 10 && ordinary <= 7, "at {at}: {:?}", self.frames);
            self.ordinary_peak = self.ordinary_peak.max(ordinary);
            self.report_peak = self.report_peak.max(reports);
        }
    }

    fn opened(&mut self, client: &mut Client, open: LinePermit, at: u64) {
        let update = ready(client, open, at);
        self.take(client, at, update);
        self.seen = 0;
        self.word = 1;
        let update = word(client, open.line, at, self.word, 0);
        self.take(client, at, update);
    }

    fn burst(&mut self, client: &mut Client, line: LineId, at: u64) {
        let ClientFrame::Peer(mut peer) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
        for tag in 1..=9 {
            peer.nonce = line::Nonce::from_bytes([tag; 16]);
            let update = drive(client, at, LineEvent::Peer { line, peer: peer.clone(), until_ms: Some(at + 12_000) });
            self.take(client, at, update);
        }
    }
}

#[test]
fn c49_the_write_window_follows_the_device_across_line_and_account_changes() {
    for downtime in [0, 750] {
        for replacement in ["close", "offline", "switch", "account"] {
            let (mut client, mut scope, open) = start_host(u64::MAX, LineReport::default());
            let mut grants = DeviceGrants::default();
            grants.opened(&mut client, open, 100);
            for at in (200..=1_000).step_by(100) {
                let update = report(&mut client, scope, at, play(at, at));
                grants.take(&mut client, at, update);
            }
            grants.burst(&mut client, open.line, 1_000);
            assert_eq!(grants.frames.len(), 17, "both meters are full");
            let at = 1_000 + downtime;
            if replacement == "account" {
                scope = start(&mut client, 11, true);
            } else if replacement == "switch" {
                let update = drive(&mut client, 1_000, LineEvent::Configure {
                    scope, steering: false, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
                });
                grants.take(&mut client, 1_000, update);
            } else if replacement == "offline" {
                client.happened(Happened::Offline(true), &given());
                let things = client.happened(Happened::Offline(false), &given());
                confirm(&mut client, at, LineUpdate { things, ..LineUpdate::default() });
            } else {
                let update = drive(&mut client, 1_000, LineEvent::Closed { line: open.line });
                grants.take(&mut client, 1_000, update);
            }
            let mut reopened = host_config(&mut client, scope, at, u64::MAX, LineReport::default());
            if !opens(&reopened) {
                reopened = drive(&mut client, at, LineEvent::Reconnect { scope });
            }
            let new = opening(&reopened);
            assert_ne!(open.line, new.line);
            grants.opened(&mut client, new, at);
            grants.burst(&mut client, new.line, at);
            let update = drive(&mut client, 2_100, LineEvent::Tick { scope });
            grants.take(&mut client, 2_100, update);
        }
    }
}

#[test]
fn c49_device_grants_under_seeded_ready_order_traffic_and_reconnects() {
    for seed in [1_u64, 31, 49, 67, 101, 0x21a7_e591] {
        let (mut client, scope, mut open) = start_host(u64::MAX, LineReport::default());
        let mut grants = DeviceGrants::default();
        grants.opened(&mut client, open, 1);
        let mut rng = seed;
        let mut at = 1;
        let ClientFrame::Peer(peer) = ClientFrame::read(fixture!("peer-out.json")).unwrap() else { panic!("peer") };
        for step in 0..1_200 {
            rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            at += 1 + ((rng >> 32) & 0x1f);
            let update = match (rng >> 43) % 13 {
                0..=3 => report(&mut client, scope, at, play(at, at)),
                4..=9 => {
                    let mut peer = peer.clone();
                    peer.nonce = line::Nonce::from_bytes(rng.to_be_bytes().repeat(2).try_into().unwrap());
                    match (rng >> 58) % 3 {
                        0 => {}
                        1 => peer.kind = line::PeerKind::Answer,
                        _ => { peer.kind = line::PeerKind::State; peer.number = None; }
                    }
                    drive(&mut client, at, LineEvent::Peer { line: open.line, peer, until_ms: Some(at + 12_000) })
                }
                10 if step % 4 == 0 => {
                    let closed = drive(&mut client, at, LineEvent::Closed { line: open.line });
                    grants.take(&mut client, at, closed);
                    let reopen = drive(&mut client, at, LineEvent::Reconnect { scope });
                    if opens(&reopen) {
                        open = opening(&reopen);
                    } else {
                        at = client.line_look().reopen_at.expect("retry after the line's backoff");
                        open = opening(&drive(&mut client, at, LineEvent::Tick { scope }));
                    }
                    grants.opened(&mut client, open, at);
                    continue;
                }
                _ => drive(&mut client, at, LineEvent::Tick { scope }),
            };
            grants.take(&mut client, at, update);
        }
        assert_eq!(grants.ordinary_peak, 7, "seed {seed}");
        assert_eq!(grants.report_peak, 10, "seed {seed}");
        // A reconnect's quiet stretch puts heartbeats through the same writer.
        for offset in (100..=55_000).step_by(100) {
            let update = drive(&mut client, at + offset, LineEvent::Tick { scope });
            grants.take(&mut client, at + offset, update);
        }
        assert_ne!(grants.heartbeats, 0, "seed {seed}");
        println!("seed {seed}: ordinary {}, reports {}, heartbeats {}", grants.ordinary_peak, grants.report_peak, grants.heartbeats);
    }
}

#[path = "jam_line_tests.rs"]
mod jam_line_tests;
