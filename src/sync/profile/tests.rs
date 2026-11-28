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
