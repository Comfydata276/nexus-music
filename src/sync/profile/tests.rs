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

fn answer(write: &Numbered<Edit>) -> record::WriteAnswer {
    record::WriteAnswer {
        identity: write.identity().unwrap(),
        floor: write.number.get(),
        revision: 1,
        outcome: Outcome::Winner(Version {
            edit: write.payload.clone(),
            device: write.scope.device,
            restore: write.scope.restore,
            number: write.number,
        }),
    }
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
fn kept_edits_wait_and_resume_in_order() {
    let path = temp();
    let mut profile = draft(true);
    profile.plan(100).unwrap();
    Store::initialize(&path, profile).unwrap();
    let seed = Store::with(&path, Store::reserve_record).unwrap().unwrap();
    Store::with(&path, |store| store.finish_record(answer(&seed))).unwrap();

    Store::with(&path, |store| {
        assert!(!store.profile.projection().record_waiting);
        for (key, at) in [("first", 110), ("second", 111)] {
            let prior = store.profile.outbox.pending().len();
            store.profile.choose(step::Change::Pin(key.into()), at).unwrap();
            store.keep_local(prior)?;
        }
        Ok(())
    }).unwrap();
    Store::forget();
    let mut prior_number = seed.number;
    for (key, revision) in [("first", 2), ("second", 3)] {
        Store::with(&path, |store| {
            assert!(store.profile.projection().record_waiting);
            let write = store.reserve_record()?.unwrap();
            assert!(matches!(write.payload.item(), Item::Pin { key: found, .. } if found == key));
            assert!(write.number > prior_number);
            prior_number = write.number;
            let reply = record::WriteAnswer { revision, ..answer(&write) };
            assert_eq!(store.finish_record(reply)?, record::Disposition::Confirmed);
            Ok(())
        }).unwrap();
    }
    Store::forget();
    Store::with(&path, |store| {
        assert!(!store.profile.projection().record_waiting);
        assert_eq!(store.reserve_record()?, None);
        Ok(())
    }).unwrap();
    Store::forget();
    Store::remove_test_files(&path);
}

#[test]
fn committed_seed_progress_and_playback_keep_the_record_separate() {
    let path = temp();
    let mut profile = draft(true);
    profile.plan(100).unwrap();
    Store::initialize(&path, profile).unwrap();
    let original = std::fs::read(&path).unwrap();
    let write = Store::with(&path, |store| store.reserve_record()).unwrap().unwrap();
    Store::forget();
    assert_eq!(Store::with(&path, |store| store.reserve_record()).unwrap(), Some(write.clone()));
    let reply = answer(&write);
    Store::with(&path, |store| store.finish_record(reply)).unwrap();
    Store::forget();
    Store::with(&path, |store| {
        assert!(store.profile.import.complete());
        assert!(store.profile.outbox.pending().is_empty());
        Ok(())
    }).unwrap();

    let mut writer = Writer::open(&path).unwrap();
    let record_epoch = writer.epoch();
    let mut choice = QueueClaim::default();
    choice.chose(nexus_core::ways::Owed { claim: true, count: true }, 100, 7);
    writer.queue.choose_queue(Choice { shape: 15, generation: 3, claim: choice.pending().unwrap() });
    let reserved = writer.queue.reserve_queue(3, captured(choice, 103, 250)).unwrap();
    writer.keep().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let mut writer = Writer::open(&path).unwrap();
    assert_eq!(writer.epoch(), record_epoch);
    assert_eq!(writer.queue.reserve_queue(3, captured(choice, 105, 500)).unwrap(), reserved);
    assert!(reserved.number > write.number);
    Store::forget();
    Store::remove_test_files(&path);
}

#[test]
fn a_torn_record_turn_leaves_the_previous_progress_and_exact_reservation() {
    use std::io::Write as _;
    let path = temp();
    let mut profile = draft(true);
    profile.added.added("p", &["s".into()], 35);
    profile.plan(100).unwrap();
    Store::initialize(&path, profile).unwrap();
    let first = Store::with(&path, Store::reserve_record).unwrap().unwrap();
    Store::with(&path, |store| store.finish_record(answer(&first))).unwrap();
    let second = Store::with(&path, Store::reserve_record).unwrap().unwrap();
    let trail = Writer::open(&path).unwrap().test_files().1;
    std::fs::OpenOptions::new().append(true).open(&trail).unwrap().write_all(b"{\"checked\":\n").unwrap();
    Store::forget();
    Store::with(&path, |store| {
        assert_eq!(store.profile.replica.items.len(), 1);
        assert_eq!(store.profile.outbox.pending().len(), 1);
        assert_eq!(store.reserve_record()?, Some(second.clone()));
        assert!(!store.profile.import.complete());
        store.finish_record(answer(&second))?;
        assert!(store.profile.import.complete());
        Ok(())
    }).unwrap();
    assert!(!trail.exists());
    Store::forget();
    Store::with(&path, |store| {
        assert_eq!(store.profile.replica.items.len(), 2);
        assert!(store.profile.import.complete());
        Ok(())
    }).unwrap();
    Store::forget();
    Store::remove_test_files(&path);
}

#[test]
fn a_local_edit_and_reserved_number_reopen_with_the_unchanged_replica_file() {
    let path = temp();
    let mut profile = draft(true);
    profile.plan(100).unwrap();
    Store::initialize(&path, profile).unwrap();
    let first = Store::with(&path, Store::reserve_record).unwrap().unwrap();
    Store::with(&path, |store| store.finish_record(answer(&first))).unwrap();
    let before = Writer::open(&path).unwrap().test_replica();
    let bytes = std::fs::read(&before).unwrap();

    Store::with(&path, |store| {
        let prior = store.profile.outbox.pending().len();
        store.profile.choose(step::Change::Theme("Ocean".into()), 125).unwrap();
        store.keep_local(prior)
    }).unwrap();
    let write = Store::with(&path, Store::reserve_record).unwrap().unwrap();
    assert_eq!(Writer::open(&path).unwrap().test_replica(), before);
    assert_eq!(std::fs::read(before).unwrap(), bytes);
    Store::forget();
    Store::with(&path, |store| {
        assert_eq!(store.profile.replica.items.len(), 1);
        assert_eq!(store.profile.shown().theme, "Ocean");
        assert_eq!(store.reserve_record()?, Some(write));
        Ok(())
    }).unwrap();
    Store::forget();
    Store::remove_test_files(&path);
}

#[test]
#[ignore = "writes a complete 5,000- and 20,000-row storage benchmark"]
fn w12_checkpoint_cost() {
    use record::{CatchUp, Page, Window};
    use std::time::Instant;
    fn steady_page(revision: u64) -> Page {
        Page::from_rows(Window { since: Some(revision), through: revision, after: revision }, []).unwrap()
    }
    for count in [5_000, 20_000] {
        let path = temp();
        let mut dates = notes::Kept::default();
        for index in 0..count {
            let playlist = format!("{:032x}", index / 100);
            let song = format!("{:032x}", index);
            dates.lists.entry(playlist).or_default().insert(song, notes::Note {
                times: vec![1_700_000_000, 1_700_000_001, 1_700_000_002], at: 1_700_000_002,
            });
        }
        let mut profile = Profile::new(scope(), step::Choices::default(), dates, true);
        profile.plan(1_700_000_003).unwrap();
        assert_eq!(profile.outbox.pending().len(), count);
        storage::WRITTEN.set(0);
        let started = Instant::now();
        Store::initialize(&path, profile).unwrap();
        for _ in 0..count {
            let write = Store::with(&path, Store::reserve_record).unwrap().unwrap();
            let mut checked = answer(&write);
            checked.revision = write.number.get();
            Store::with(&path, |store| store.finish_record(checked)).unwrap();
        }
        Store::with(&path, |store| {
            assert!(store.profile.import.complete());
            assert_eq!(store.profile.replica.items.len(), count);
            // The post-seed read advances the cursor to the acknowledged tip.
            store.profile.replica.revision = Some(count as u64);
            store.keep()
        }).unwrap();
        let seed_bytes = storage::WRITTEN.get();
        let seed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let kept = Writer::open(&path).unwrap();
        let record_bytes = std::fs::metadata(kept.test_replica()).unwrap().len();
        let profile_bytes = std::fs::metadata(kept.test_files().0).unwrap().len();
        let mut rebuild_ms = Vec::new();
        for _ in 0..3 {
            Store::with(&path, |store| {
                let started = Instant::now();
                store.keep()?;
                rebuild_ms.push(started.elapsed().as_secs_f64() * 1000.0);
                Ok(())
            }).unwrap();
        }
        rebuild_ms.sort_by(f64::total_cmp);
        let mut keep_ms = Vec::new();
        for index in 0..7 {
            Store::with(&path, |store| {
                let prior = store.profile.outbox.pending().len();
                store.profile.choose(step::Change::Theme(format!("Fixture {index}")), 1_700_000_005 + index).unwrap();
                let started = Instant::now();
                store.keep_local(prior)?;
                keep_ms.push(started.elapsed().as_secs_f64() * 1000.0);
                Ok(())
            }).unwrap();
        }
        keep_ms.sort_by(f64::total_cmp);

        let mut choice = QueueClaim::default();
        choice.chose(nexus_core::ways::Owed { claim: true, count: true }, 100, 7);
        let kept_epoch = Writer::open(&path).unwrap().epoch();
        let marker_bytes = std::fs::metadata(&path).unwrap().len();
        storage::WRITTEN.set(0);
        for minute in 1..=10 {
            let mut writer = Writer::open(&path).unwrap();
            let now = 100 + minute * 60;
            let queue = queue::Queue::new(vec!["s".into(); 20], "s".into(), 1, 30_000, 0, "Fixture".into()).unwrap();
            let capture = choice.capture(queue, now, true, None).unwrap().unwrap();
            let write = writer.queue.reserve_queue(3, capture.clone()).unwrap();
            writer.keep().unwrap();
            let reply = queue::SaveAnswer {
                identity: write.identity().unwrap(), floor: write.number.get(), revision: minute as u64,
                outcome: queue::Outcome::Mine { claimed_at: queue::TimeRange { earliest: 100, latest: 100 }, saved_at: now },
            };
            let mut writer = Writer::open(&path).unwrap();
            assert_eq!(writer.queue.finish_queue(3, &reply), Some(AfterSave::Stored));
            writer.keep().unwrap();
            choice.stored(&capture);
            for _ in 0..4 { // Three listening acknowledgements and the saved queue's refresh.
                let revision = count as u64;
                Store::with(&path, |store| {
                    let catch_up = CatchUp::new(&store.profile.replica);
                    assert!(matches!(store.apply_page(catch_up, steady_page(revision))?, Some((Some(value), None)) if value == revision));
                    Ok(())
                }).unwrap();
            }
        }
        let writer = Writer::open(&path).unwrap();
        assert_eq!(writer.epoch(), kept_epoch);
        let writer_bytes = std::fs::metadata(path.with_extension("store").join("queue.json")).unwrap().len();
        println!("rows={count} marker_bytes={marker_bytes} writer_bytes={writer_bytes} profile_bytes={profile_bytes} replica_bytes={record_bytes} keep_median_ms={:.3} keep_max_ms={:.3} rebuild_median_ms={:.3} seed_bytes={seed_bytes} seed_ms={seed_ms:.0} ten_min_record_bytes=0 ten_min_writer_bytes={}",
            keep_ms[3], keep_ms[6], rebuild_ms[1], storage::WRITTEN.get());
        Store::forget();
        Store::remove_test_files(&path);
    }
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

    let reply = answer(&write);
    assert_eq!(restart.finish_record(reply).unwrap(), record::Disposition::Confirmed);
    assert!(!Profile::read(&path).unwrap().import.complete());
    restart.keep(&path).unwrap();

    let finished = Profile::read(&path).unwrap();
    assert!(finished.import.complete());
    assert!(finished.outbox.pending().is_empty());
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
    assert_eq!(profile.writer.stream.unresolved(), Some(write.identity().unwrap()));

    let restored = Scope { restore: 2, ..scope() };
    profile.carry(restored).unwrap();
    assert_eq!(profile.writer.stream.high(), 0);
    assert!(profile.replica.items.is_empty());
    assert!(!profile.plan(101).unwrap());
    let reissued = profile.reserve_record().unwrap().unwrap();
    assert_eq!(reissued.scope, restored);
    assert_eq!(reissued.payload, write.payload);
    let reply = answer(&write);
    assert!(profile.finish_record(reply).is_err());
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
    profile.writer.choose_queue(Choice { shape, generation, claim: claim.pending().unwrap() });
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
    let write = live.writer.reserve_queue(generation, captured(claim, 103, 250)).unwrap();
    live.keep(&path).unwrap();

    let mut restarted = Profile::read(&path).unwrap();
    assert!(restarted.writer.resume_queue(16).is_none());
    let (generation, still) = restarted.writer.resume_queue(15).unwrap();
    assert_eq!(generation, 3);
    assert_eq!(still.pending(), claim.pending());
    let retry = restarted.writer.reserve_queue(generation, captured(still, 115, 500)).unwrap();
    assert_eq!(write, retry);
    assert!(matches!(restarted.outbox.prepare(&mut restarted.writer.stream), Ok(None)));
    restarted.outbox.push(Edit::new(110, Item::Theme { name: "Fern".to_owned() }).unwrap());
    assert!(matches!(restarted.reserve_record(), Err(IssueError::Occupied)));
    restarted.writer.abandon_queue_capture();
    let fresh = restarted.writer.reserve_queue(generation, captured(still, 116, 750)).unwrap();
    assert!(fresh.number > retry.number);
    assert_eq!(fresh.payload.queue().index(), 1);
    assert_eq!(fresh.payload.queue().position_ms(), 750);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn forgetting_the_queue_preserves_the_accounts_pending_record_and_write_floor() {
    let path = temp();
    let another = temp();
    let mut profile = draft(true);
    let (generation, claim) = claim(&mut profile, 15, 3, 100);
    let queue = profile.writer.reserve_queue(generation, captured(claim, 103, 250)).unwrap();
    let items = [Item::Pin { key: "playlist:lantern".into(), rank: None }, Item::Theme { name: "Fern".into() }];
    for (i, item) in items.into_iter().enumerate() {
        profile.outbox.push(Edit::new(110 + i as i64, item).unwrap());
    }
    let pending = profile.outbox.pending().clone();
    profile.keep(&path.with_extension("local.json")).unwrap();
    Store::initialize(&path, profile).unwrap();
    let snapshot = Writer::open(&path).unwrap().test_files().0;

    let other_scope = Scope { account: AccountId::new(8).unwrap(), ..scope() };
    let mut other = Profile::new(other_scope, step::Choices::default(), notes::Kept::default(), true);
    other.writer.reserve_queue(generation, captured(claim, 103, 250)).unwrap();
    Store::initialize(&another, other).unwrap();
    Store::forget_queue(&path).unwrap();
    Store::forget();

    assert!(!snapshot.exists());
    let draft = Profile::read(&path.with_extension("local.json")).unwrap();
    assert!(draft.writer.resume_queue(15).is_none());
    assert!(draft.writer.prepared_queue(generation).is_none());
    assert_eq!(draft.outbox.pending(), &pending);
    assert!(Writer::open(&another).unwrap().queue.prepared_queue(generation).is_some());
    let record_write = Store::with(&path, |store| {
        let writer = &store.profile.writer;
        assert!(writer.resume_queue(15).is_none());
        assert!(writer.prepared_queue(generation).is_none());
        assert_eq!(store.profile.outbox.pending(), &pending);
        store.reserve_record()
    }).unwrap().unwrap();
    assert!(record_write.number > queue.number);
    assert_eq!(record_write.payload, pending[0]);
    Store::forget_queue(&path).unwrap();
    Store::forget();
    let retried = Store::with(&path, Store::reserve_record).unwrap().unwrap();
    assert_eq!(retried, record_write);
    Store::remove_test_files(&path);
    Store::remove_test_files(&another);
    std::fs::remove_file(path.with_extension("local.json")).unwrap();
}

#[test]
fn an_unreadable_shared_queue_is_owed_until_startup_can_scrub_it() {
    let directory = temp().with_extension("dir");
    std::fs::create_dir(&directory).unwrap();
    let settings = directory.join("settings.json");
    let owner = crate::app_nexus_calls::JournalAccount { backend_id: scope().backend, account: scope().account };
    let path = path(&settings, scope());
    let mut profile = draft(true);
    let (generation, claim) = claim(&mut profile, 15, 3, 100);
    let queue = profile.writer.reserve_queue(generation, captured(claim, 103, 250)).unwrap();
    Store::initialize(&path, profile).unwrap();
    let writer = path.with_extension("store").join("queue.json");
    let original = std::fs::read(&writer).unwrap();
    std::fs::write(&writer, b"unreadable").unwrap();
    crate::sync::shared::mark_queue_scrub(&settings, owner).unwrap();
    assert!(Store::finish_queue_scrub(&path).is_err());
    crate::sync::shared::retry_queue_scrubs(&settings);
    assert!(Store::queue_scrub_owed(&path));
    std::fs::write(writer, original).unwrap();
    crate::sync::shared::retry_queue_scrubs(&settings);
    assert!(!Store::queue_scrub_owed(&path));
    Store::forget();
    let scrubbed = Writer::open(&path).unwrap().queue;
    assert!(scrubbed.prepared_queue(generation).is_none());
    assert_eq!(scrubbed.stream.high(), queue.number.get());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn a_losing_save_clears_only_its_own_choice_and_requests_a_read_once() {
    let mut live = draft(true);
    let (generation, choice) = claim(&mut live, 15, 3, 100);
    let write = live.writer.reserve_queue(generation, captured(choice, 103, 250)).unwrap();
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
    assert_eq!(live.writer.finish_queue(generation + 1, &answer), None);
    assert!(live.writer.resume_queue(15).is_some());
    assert_eq!(live.writer.finish_queue(generation, &answer), Some(AfterSave::ReadQueue));
    assert_eq!(live.writer.finish_queue(generation, &answer), None);
    assert!(live.writer.resume_queue(15).is_none());

    let (_, choice) = claim(&mut live, 15, 4, 100);
    live.writer.reserve_queue(4, captured(choice, 109, 500)).unwrap();
    assert_eq!(live.writer.finish_queue(4, &answer), None);
    assert!(live.writer.resume_queue(15).is_some());
    live.carry(Scope { restore: 2, ..scope() }).unwrap();
    assert!(live.writer.resume_queue(15).is_none());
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
