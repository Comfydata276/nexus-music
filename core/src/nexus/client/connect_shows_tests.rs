//! W28: what an app's Connect shows, as core says it from the session and the line: no Connect
//! for nobody signed in or a different server at the address; Offline; too old; connecting or
//! can't reach while the session is not verified (C34's `checking`); no linking; and a loss of
//! the line not told for its first `CONNECT_HOLD_MS`.

use super::*;

fn shows(client: &Client) -> ConnectShows {
    client.connect_shows(false)
}

/// A start whose hello is answered by `backend`, or not answered at all.
fn start_answered(client: &mut Client, backend: Option<BackendId>) {
    let effects = start_saved(client, 10);
    let ask = effects.iter().find_map(|effect| match effect {
        Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id),
        _ => None,
    });
    if let (Some(ask), Some(backend)) = (ask, backend) {
        let has = &[proto::HAS_ACCOUNTS, proto::HAS_LIVE][..];
        let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), backend, SPEAKS, has).unwrap();
        client.happened(Happened::Answered { ask, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()) }, &given());
    }
}

#[test]
fn connect_is_hidden_with_nobody_signed_in_or_a_different_server_at_the_address() {
    assert_eq!(shows(&Client::default()), ConnectShows::Hidden, "nobody signed in");
    let mut client = Client::default();
    start_answered(&mut client, Some(BackendId::from_bytes([9; 16])));
    assert!(client.app_session().is_some(), "the session is kept");
    assert_eq!(shows(&client), ConnectShows::Hidden, "a different server answers: signed out of it, no Connect");
    assert_eq!(client.connect_shows(true), ConnectShows::Hidden, "even in Offline mode");
}

#[test]
fn connect_says_offline_too_old_no_linking_or_links() {
    let mut client = Client::default();
    start(&mut client, 10, true);
    assert_eq!(shows(&client), ConnectShows::Linking, "verified, linking offered, no line yet");
    assert_eq!(client.connect_shows(true), ConnectShows::Reason(ConnectReason::Offline), "Offline mode as the app has it");
    client.happened(Happened::Offline(true), &given());
    assert_eq!(shows(&client), ConnectShows::Reason(ConnectReason::Offline), "Offline mode as core has it");
    client.happened(Happened::Offline(false), &given());
    // Refused as too old: never "comes back by itself".
    let at = client.live.as_ref().unwrap().saved.as_ref().unwrap().nexus.clone();
    client.live.as_mut().unwrap().too_old = Some(at);
    assert_eq!(shows(&client), ConnectShows::Reason(ConnectReason::TooOld));
    assert_eq!(client.connect_shows(true), ConnectShows::Reason(ConnectReason::Offline), "Offline is said first");
    // A server without linking.
    let mut client = Client::default();
    start(&mut client, 10, false);
    assert_eq!(shows(&client), ConnectShows::Reason(ConnectReason::NoLinking));
}

/// A loss of the line is not told for its first three seconds: today's panel stays; after that
/// the line reopening says "can't reach". The hold's end is on the line's clock, and told.
#[test]
fn a_loss_of_the_line_is_held_for_three_seconds() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let permit = opening(&configure(&mut client, scope, false, u64::MAX));
    assert_eq!(shows(&client), ConnectShows::Reason(ConnectReason::Connecting), "the first open");
    ready(&mut client, permit, 1);
    assert_eq!(shows(&client), ConnectShows::Linking);
    let lost = 10_000;
    let update = drive(&mut client, lost, LineEvent::Closed { line: permit.line });
    assert!(update.effects.iter().any(|effect| matches!(effect, LineEffect::Show { status: LineStatus::Reopening, .. })));
    assert_eq!(shows(&client), ConnectShows::Linking, "a young loss");
    assert!(update.next_ms.is_some_and(|next| next <= lost + CONNECT_HOLD_MS), "woken by the hold's end");
    drive(&mut client, lost + 2_900, LineEvent::Tick { scope });
    assert_eq!(shows(&client), ConnectShows::Linking, "2.9 s");
    let ended = drive(&mut client, lost + 3_100, LineEvent::Tick { scope });
    let reason = shows(&client);
    assert!(matches!(reason, ConnectShows::Reason(ConnectReason::CantReach) | ConnectShows::Reason(ConnectReason::Connecting)),
        "3.1 s: told ({reason:?})");
    assert!(ended.effects.iter().any(|effect| matches!(effect, LineEffect::Show { .. })), "the hold's end is told");
}

#[test]
fn c39_ready_line_reports_a_known_network_outage_and_recovers() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let first = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, first, 1);
    let down_at = 5_000;
    let down = client.happened_with_line(Happened::Network { up: false }, down_at, &given());
    assert!(cancelled(&down, first.line));
    assert!(client.app_session().unwrap().verified);
    drive_raw(&mut client, down_at + CONNECT_HOLD_MS + 1, LineEvent::Tick { scope });
    assert_eq!(shows(&client), ConnectShows::Reason(ConnectReason::CantReach));
    let up_at = down_at + CONNECT_HOLD_MS + 2;
    let up = client.happened_with_line(Happened::Network { up: true }, up_at, &given());
    assert_eq!(shows(&client), ConnectShows::Reason(ConnectReason::Connecting), "while confirming");
    let second = opening(&confirm(&mut client, up_at, up));
    assert_eq!(shows(&client), ConnectShows::Reason(ConnectReason::Connecting), "while opening");
    ready(&mut client, second, up_at + 1);
    assert_eq!(shows(&client), ConnectShows::Linking);
}

#[test]
fn c39_network_down_while_opening_reports_the_outage() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let first = opening(&configure(&mut client, scope, false, u64::MAX));
    let down = client.happened_with_line(Happened::Network { up: false }, 10, &given());
    assert!(cancelled(&down, first.line));
    assert_eq!(shows(&client), ConnectShows::Reason(ConnectReason::CantReach));
}

#[test]
fn c39_offline_wins_over_network_down() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let first = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, first, 1);
    client.happened_with_line(Happened::Network { up: false }, 10, &given());
    client.happened_with_line(Happened::Offline(true), 20, &given());
    assert_eq!(shows(&client), ConnectShows::Reason(ConnectReason::Offline));
}
