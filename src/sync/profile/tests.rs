use super::*;
use nexus_core::nexus::{
    account::AccountId,
    proto::BackendId,
    record::{Item, Outcome},
};

fn scope() -> Scope {
    Scope {
        backend: BackendId::from_hex("11111111111111111111111111111111").unwrap(),
        account: AccountId::new(7).unwrap(),
        device: DeviceId::new(3).unwrap(),
        restore: 1,
    }
}

fn answer(write: &Numbered<Edit>) -> (record::WriteAnswer, Box<RawValue>) {
    let value = record::WriteAnswer {
        identity: write.identity().unwrap(),
        floor: write.number.get(),
        revision: 1,
        outcome: Outcome::Winner(Version {
            edit: write.payload.clone(),
            device: write.scope.device,
            restore: write.scope.restore,
            number: write.number,
        }),
    };
    let raw = serde_json::value::to_raw_value(&value).unwrap();
    (value, raw)
}

fn draft(enabled: bool) -> Profile {
    let choices = step::Choices {
        agreed: step::Agreed {
            theme: "Dusk".to_owned(),
            theme_at: 31,
            ..Default::default()
        },
        ..Default::default()
    };
    Profile::new(scope(), choices, notes::Kept::default(), enabled)
}

fn temp() -> PathBuf {
    std::env::temp_dir().join(format!("nexus-sharing-{}-{:016x}.json", std::process::id(), fastrand::u64(..)))
}

#[test]
fn import_keeps_its_number_and_edit_until_the_receipt_is_durable() {
    let path = temp();
    let mut profile = draft(true);
    assert!(profile.plan(100).unwrap());
    let write = profile.reserve_record().unwrap().unwrap();
    profile.keep(&path).unwrap();

    let mut restart = Profile::read(&path).unwrap();
    assert!(!restart.import.complete());
    assert!(!restart.plan(101).unwrap());
    assert_eq!(restart.reserve_record().unwrap(), Some(write.clone()));

    let (reply, receipt) = answer(&write);
    assert_eq!(restart.finish_record(reply, receipt).unwrap(), record::Disposition::Confirmed);
    assert!(!Profile::read(&path).unwrap().import.complete());
    restart.keep(&path).unwrap();

    let finished = Profile::read(&path).unwrap();
    assert!(finished.import.complete());
    assert!(finished.outbox.pending().is_empty());
    assert_eq!(finished.import.receipts.len(), 1);
    assert_eq!(finished.replica.items.get(&record::Key::Theme).unwrap().edit.item(),
        &Item::Theme { name: "Dusk".to_owned() });
    std::fs::remove_file(path).unwrap();
}

#[test]
fn opt_out_waits_and_restore_carries_the_pending_edit_only_within_its_owner() {
    let mut profile = draft(false);
    assert!(!profile.plan(100).unwrap());
    assert!(profile.outbox.pending().is_empty());
    profile.enabled = true;
    profile.plan(100).unwrap();
    let write = profile.reserve_record().unwrap().unwrap();

    let another = Scope { account: AccountId::new(8).unwrap(), restore: 2, ..scope() };
    assert_ne!(path(Path::new("settings.json"), another), path(Path::new("settings.json"), scope()));
    assert!(profile.carry(another).is_err());
    assert_eq!(profile.stream.unresolved(), Some(write.identity().unwrap()));

    let restored = Scope { restore: 2, ..scope() };
    profile.carry(restored).unwrap();
    assert_eq!(profile.stream.high(), 0);
    assert!(profile.replica.items.is_empty());
    assert!(!profile.plan(101).unwrap());
    let reissued = profile.reserve_record().unwrap().unwrap();
    assert_eq!(reissued.scope, restored);
    assert_eq!(reissued.payload, write.payload);
    let (reply, receipt) = answer(&write);
    assert!(profile.finish_record(reply, receipt).is_err());
    assert!(!profile.import.complete());
}

#[test]
fn the_released_choices_and_date_notes_follow_only_the_r1_owner() {
    let mut settings = crate::config::Settings {
        server: "https://music.example.org".to_string(),
        username: "lantern".to_string(),
        sync: true,
        choices: draft(true).choices,
        ..Default::default()
    };
    let tag = settings.account();
    settings.choices.agreed.pins.push("playlist:lantern".into());
    settings.choices.agreed.pins_at = 30;
    settings.choices.change(&tag, step::Change::Unpin("playlist:lantern".into()));
    settings.choices.change("https://music.example.org\nfern", step::Change::Theme("Fern".into()));
    let mut added = notes::Kept::default();
    added.added("lantern", &["dawn".to_owned(), "dawn".to_owned()], 32);
    let decision = crate::config::Legacy {
        server: settings.server.clone(),
        username: settings.username.clone(),
        decided: true,
        carried_to: Some(crate::config::Legacy::who(&scope().backend.to_hex(), scope().account.get())),
    };

    let other = Scope { account: AccountId::new(9).unwrap(), ..scope() };
    let mut fresh = Profile::adopt(other, &decision.stem(), Some(&decision), &settings, added.clone());
    fresh.plan(100).unwrap();
    assert!(fresh.outbox.pending().is_empty());
    assert!(fresh.choices.agreed.theme.is_empty());
    assert!(fresh.added.lists.is_empty());

    let mut inherited = Profile::adopt(scope(), &decision.stem(), Some(&decision), &settings, added);
    inherited.plan(100).unwrap();
    let edits = inherited.outbox.pending();
    assert_eq!(edits.len(), 3);
    assert!(edits.iter().any(|edit| matches!(edit.item(), Item::Pin { key, rank: None } if key == "playlist:lantern")));
    assert!(edits.iter().any(|edit| matches!(edit.item(), Item::Theme { name } if name == "Dusk")));
    assert!(edits.iter().any(|edit| matches!(edit.item(), Item::Dates { dates, .. } if dates == &[32, 32])));
}

fn claim(profile: &mut Profile, shape: u64, generation: u64, now: i64) -> (u64, QueueClaim) {
    let mut claim = QueueClaim::default();
    claim.chose(nexus_core::ways::Owed { count: false, claim: true }, now, 7);
    profile.choose_queue(Choice { shape, generation, claim: claim.pending().unwrap() });
    (generation, claim)
}

fn captured(claim: QueueClaim, now: i64, position_ms: u64) -> Capture {
    let queue = queue::Queue::new(vec!["dawn".to_owned(), "dawn".to_owned()], "dawn".to_owned(),
        1, position_ms, 0, "Lantern".to_owned()).unwrap();
    claim.capture(queue, now, false, None).unwrap().unwrap()
}

#[test]
fn restart_keeps_a_queue_choice_and_replays_the_same_capture() {
    let path = temp();
    let mut live = draft(true);
    let (generation, claim) = claim(&mut live, 15, 3, 100);
    let write = live.reserve_queue(generation, captured(claim, 103, 250)).unwrap();
    live.keep(&path).unwrap();

    let mut restarted = Profile::read(&path).unwrap();
    assert!(restarted.resume_queue(16).is_none());
    let (generation, still) = restarted.resume_queue(15).unwrap();
    assert_eq!(generation, 3);
    assert_eq!(still.pending(), claim.pending());
    let retry = restarted.reserve_queue(generation, captured(still, 115, 500)).unwrap();
    assert_eq!(write, retry);
    assert!(matches!(restarted.outbox.prepare(&mut restarted.stream), Ok(None)));
    restarted.outbox.push(Edit::new(110, Item::Theme { name: "Fern".to_owned() }).unwrap());
    assert!(matches!(restarted.reserve_record(), Err(IssueError::Occupied)));
    restarted.abandon_queue_capture();
    let fresh = restarted.reserve_queue(generation, captured(still, 116, 750)).unwrap();
    assert!(fresh.number > retry.number);
    assert_eq!(fresh.payload.queue().index(), 1);
    assert_eq!(fresh.payload.queue().position_ms(), 750);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_losing_save_clears_only_its_own_choice_and_requests_a_read_once() {
    let mut live = draft(true);
    let (generation, choice) = claim(&mut live, 15, 3, 100);
    let write = live.reserve_queue(generation, captured(choice, 103, 250)).unwrap();
    let answer = queue::SaveAnswer {
        identity: write.identity().unwrap(),
        floor: write.number.get(),
        revision: 8,
        outcome: queue::Outcome::Other {
            device: DeviceId::new(9).unwrap(),
            claimed_at: queue::TimeRange { earliest: 100, latest: 101 },
            saved_at: 103,
        },
    };
    assert_eq!(live.finish_queue(generation + 1, &answer), None);
    assert!(live.resume_queue(15).is_some());
    assert_eq!(live.finish_queue(generation, &answer), Some(AfterSave::ReadQueue));
    assert_eq!(live.finish_queue(generation, &answer), None);
    assert!(live.resume_queue(15).is_none());

    let (_, choice) = claim(&mut live, 15, 4, 100);
    live.reserve_queue(4, captured(choice, 109, 500)).unwrap();
    assert_eq!(live.finish_queue(4, &answer), None);
    assert!(live.resume_queue(15).is_some());
    live.carry(Scope { restore: 2, ..scope() }).unwrap();
    assert!(live.resume_queue(15).is_none());
}

#[test]
fn a_cutover_requires_verified_capability_and_is_permanent_for_that_profile() {
    assert_eq!(mode(false, false, Some(true)), Mode::Released);
    assert_eq!(mode(false, true, None), Mode::AwaitHello);
    assert_eq!(mode(false, true, Some(false)), Mode::Released);
    assert_eq!(mode(false, true, Some(true)), Mode::Shared);

    for capability in [None, Some(false), Some(true)] {
        assert_eq!(mode(true, false, capability), Mode::Paused);
    }
    assert_eq!(mode(true, true, None), Mode::Paused);
    assert_eq!(mode(true, true, Some(false)), Mode::Paused);
    assert_eq!(mode(true, true, Some(true)), Mode::Shared);
}
