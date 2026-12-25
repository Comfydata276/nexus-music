use super::*;
use crate::{
    nexus::{
        account::AccountId,
        events,
        proto::{BackendId, Speaks},
        write::*,
    },
    notes::{Kept, Note},
    playlists::{Edit as PlaylistEdit, spot},
    sync::ListPrefs,
};
use std::collections::{BTreeMap, VecDeque};

fn scope(device: u64) -> Scope {
    Scope {
        backend: BackendId::from_bytes([17; 16]),
        account: AccountId::new(7).unwrap(),
        device: DeviceId::new(device).unwrap(),
        restore: 2,
    }
}
fn n(number: u64) -> NonZeroU64 {
    NonZeroU64::new(number).unwrap()
}
fn pin(key: &str, rank: Option<u32>, at: i64) -> Edit {
    Edit::new(at, Item::Pin { key: key.into(), rank }).unwrap()
}
fn theme(name: &str, at: i64) -> Edit {
    Edit::new(at, Item::Theme { name: name.into() }).unwrap()
}
fn version(edit: Edit, device: u64, number: u64) -> Version {
    Version {
        edit,
        device: scope(device).device,
        restore: scope(device).restore,
        number: n(number),
    }
}
fn ask(s: Scope, number: u64, edit: Edit, sent_at: i64) -> WriteRequest {
    WriteRequest {
        head: RequestHead {
            speaks: Speaks::new(1, 1).unwrap(),
            restore: s.restore,
        },
        write: Numbered {
            scope: s,
            number: n(number),
            payload: edit,
        },
        sent_at,
    }
}
fn row(revision: u64, version: Version) -> Row {
    Row {
        revision: n(revision),
        version,
    }
}
fn picks(ops: &[Version]) -> BTreeMap<Key, Version> {
    let mut seen = BTreeMap::new();
    for op in ops {
        let key = op.edit.item.key();
        let new = match seen.get(&key) {
            Some(old) => winner(old, op).unwrap(),
            None => op,
        };
        seen.insert(key, new.clone());
    }
    seen
}
fn order(items: &BTreeMap<Key, Version>) -> Vec<&str> {
    pin_order(items.values().map(|v| v.edit.item()))
}

#[test]
fn two_devices_pin_different_things_offline() {
    let a = version(pin("fern", Some(0), 10), 2, 1);
    let b = version(pin("ash", Some(0), 10), 3, 1);
    assert_eq!(order(&picks(&[a.clone(), b.clone()])), ["ash", "fern"]);
    assert_eq!(order(&picks(&[b, a])), ["ash", "fern"]);
}

#[test]
fn concurrent_pin_reorders_converge_with_stable_key_on_rank_ties() {
    let a = version(pin("fern", Some(2), 12), 2, 2);
    let b = version(pin("fern", Some(0), 12), 3, 1);
    let c = version(pin("ash", Some(0), 12), 2, 3);
    let d = version(pin("moss", Some(1), 11), 3, 2);
    let mut ops = vec![a, b, c, d];
    let expected = picks(&ops);
    assert_eq!(order(&expected), ["ash", "fern", "moss"]);
    ops.reverse();
    assert_eq!(picks(&ops), expected);
}

#[test]
fn same_second_on_one_device_uses_its_ordered_number() {
    let a = version(theme("Birch", 20), 4, 9);
    let b = version(theme("Dusk", 20), 4, 10);
    assert_eq!(winner(&b, &a), Ok(&b));
}

#[test]
fn same_second_on_two_devices_uses_device_before_number() {
    let a = version(theme("Birch", 20), 4, 900);
    let b = version(theme("Dusk", 20), 12, 1);
    assert_eq!(winner(&a, &b), Ok(&b));
}

#[test]
fn delayed_earlier_theme_returns_the_actual_winner_without_a_revision() {
    let already = version(theme("Dusk", 60), 2, 1);
    let earlier = ask(scope(3), 4, theme("Birch", 40), 1000);
    assert_eq!(
        change(&earlier, 1000, Some(&already), MAX_ITEMS, Horizon::default()).unwrap(),
        Change {
            outcome: Outcome::Winner(already),
            store_winner: false
        }
    );
}

#[test]
fn merge_is_commutative_associative_and_idempotent_for_valid_histories() {
    // Exhaust the product of timestamps, device order and sequence, including removals.
    let mut all = Vec::new();
    for device in 1..=3 {
        for number in 1..=4 {
            all.push(version(
                pin(
                    "fern",
                    (number % 3 != 0).then_some(number as u32),
                    10 + (number % 2) as i64,
                ),
                device,
                number,
            ));
        }
    }
    let join = |a, b| winner(a, b).unwrap();
    for a in &all {
        assert_eq!(join(a, a), a);
        for b in &all {
            assert_eq!(join(a, b), join(b, a));
            for c in &all {
                assert_eq!(join(join(a, b), c), join(a, join(b, c)));
            }
        }
    }
}

#[test]
fn older_add_never_undoes_a_removal_even_after_replay() {
    for device in 1..=3 {
        for at in 1..20 {
            let add = version(pin("fern", Some(0), at), device, 9);
            let gone = version(pin("fern", None, 20), 1, 1);
            assert!(order(&picks(&[add.clone(), gone, add])).is_empty());
        }
    }
}

#[test]
fn both_five_minute_boundaries_are_inclusive() {
    for (offset, allowed) in [(-301, false), (-300, true), (300, true), (301, false)] {
        let req = ask(scope(3), 1, theme("Birch", 10), 2000 + offset);
        let c = change(&req, 2000, None, 0, Horizon::default()).unwrap();
        assert_eq!(c.store_winner, allowed);
        if !allowed {
            assert_eq!(c.outcome, Outcome::Refused(Refused::Clock));
        }
    }
}

#[test]
fn explicit_clock_refusal_is_final_and_gets_a_new_number_before_the_next_edit() {
    let mut device = Outbox::new(scope(2));
    let mut stream = Stream::new(scope(2));
    device.push(theme("Birch", 20));
    device.push(theme("Dusk", 20));
    let first = device.prepare(&mut stream).unwrap().unwrap();
    let now = 500;
    let req = ask(scope(2), first.number.get(), first.payload.clone(), 900);
    let c = change(&req, now, None, 0, Horizon::default()).unwrap();
    let saved = StoredReceipt {
        identity: first.identity().unwrap(),
        committed_at: 500,
        outcome: c.outcome.clone(),
    };
    let corrected = ask(scope(2), first.number.get(), first.payload.clone(), now);
    assert_eq!(
        decide(&corrected.write.identity().unwrap(), scope(2), 1, Some(&saved), 501),
        Decision::Previous(&Outcome::Refused(Refused::Clock))
    );
    assert_eq!(
        device.finish(
            &mut stream,
            &mut Replica::new(scope(2)),
            WriteAnswer {
                floor: 20,
                identity: first.identity().unwrap(),
                revision: 0,
                outcome: c.outcome
            }
        ),
        Ok(Disposition::WaitForClock)
    );
    let again = device.prepare(&mut stream).unwrap().unwrap();
    let corrected_with_new_number = again.clone();
    assert_eq!((again.number, again.payload), (n(2), first.payload.clone()));
    let result = change(
        &ask(scope(2), 2, first.payload.clone(), now),
        now,
        None,
        0,
        Horizon::default(),
    )
    .unwrap();
    assert!(matches!(
        device.finish(
            &mut stream,
            &mut Replica::new(scope(2)),
            WriteAnswer {
                floor: 20,
                identity: corrected_with_new_number.identity().unwrap(),
                revision: 1,
                outcome: result.outcome
            }
        ),
        Ok(Disposition::Confirmed)
    ));
    assert_eq!(device.prepare(&mut stream).unwrap().unwrap().number, n(3));
}

#[test]
fn one_absent_copy_of_a_duplicated_playlist_song_only_removes_its_date() {
    let mut notes = Kept::default();
    notes.added_at("grove", &[("fern".into(), 100), ("fern".into(), 200)], true, 220);
    let list = ["fern".into(), "fern".into()];
    notes.edited(
        "grove",
        &list,
        &PlaylistEdit::Remove(vec![spot(&list, 0).unwrap()]),
        240,
    );
    let local = Shared {
        added: notes.shared(None),
        ..Shared::default()
    };
    let mut box_ = Outbox::new(scope(3));
    box_.seed_shared(None, true, Some(&local)).unwrap();
    assert_eq!(
        box_.pending()[0].item(),
        &Item::Dates {
            playlist: "grove".into(),
            song: "fern".into(),
            dates: vec![200]
        }
    );
    assert!(!box_.pending()[0].item().gone());
}

#[test]
fn ninety_day_tombstone_and_expired_cursor_force_a_replacing_snapshot() {
    let old = version(pin("fern", Some(0), 70), 1, 1);
    let gone = row(4, version(pin("fern", None, 90), 2, 2));
    assert!(!expires(&gone.version, 100, 100 + KEEP_REMOVED - 1));
    assert!(expires(&gone.version, 100, 100 + KEEP_REMOVED));
    let mut horizon = Horizon::default();
    horizon.purged(&gone, 5).unwrap();
    let req = ask(scope(1), 4, old.edit.clone(), 100 + KEEP_REMOVED);
    assert_eq!(
        change(&req, req.sent_at, None, 0, horizon).unwrap().outcome,
        Outcome::Refused(Refused::BeforeHorizon)
    );
    for base in [2, 4] {
        let mut replica = Replica {
            scope: scope(1),
            observed: 0,
            revision: Some(base),
            items: picks(std::slice::from_ref(&old)),
        };
        let mut box_ = Outbox::new(scope(1));
        let new = pin("fern", Some(1), req.sent_at);
        box_.push(new.clone());
        let mut catch = CatchUp::new(&replica);
        let w = window(catch.cursor(), 5, horizon).unwrap();
        assert_eq!(w.since, None);
        assert!(catch.take(Page::from_rows(w, []).unwrap(), &mut replica).unwrap());
        assert!(replica.items.is_empty());
        assert_eq!(box_.visible(&new.item.key(), None), Some(new.item()));
        assert_eq!(replica.revision, Some(5));
    }
}

#[test]
fn repeat_after_a_lost_receipt_or_crash_recovers_the_exact_write() {
    let mut box_ = Outbox::new(scope(1));
    box_.push(theme("Birch", 20));
    let mut stream = Stream::new(scope(1));
    let write = box_.prepare(&mut stream).unwrap().unwrap();
    let id = write.identity().unwrap();
    assert_eq!(decide::<Outcome>(&id, scope(1), 0, None, 100), Decision::New);
    let bytes = wire::encode(&stream).unwrap();
    let mut reopened: Stream = wire::read(bytes.bytes()).unwrap();
    let edits = box_
        .pending()
        .iter()
        .map(|e| wire::read(wire::encode(e).unwrap().bytes()).unwrap())
        .collect::<VecDeque<_>>();
    let mut recovered = Outbox::restore(scope(1), edits);
    let retry = recovered.prepare(&mut reopened).unwrap().unwrap();
    assert_eq!(retry, write);
    let accepted = version(write.payload.clone(), 1, 1);
    let saved = StoredReceipt {
        identity: id,
        committed_at: 100,
        outcome: Outcome::Winner(accepted.clone()),
    };
    assert_eq!(
        decide(
            &retry.identity().unwrap(),
            scope(1),
            1,
            Some(&saved),
            100 + RECEIPT_SECONDS - 1
        ),
        Decision::Previous(&saved.outcome)
    );
    assert_eq!(
        decide(&id, scope(1), 1, Some(&saved), 100 + RECEIPT_SECONDS),
        Decision::TooOld
    );
    assert_eq!(decide::<Outcome>(&id, scope(1), 1, None, 200), Decision::TooOld);
    assert_eq!(
        recovered.finish(
            &mut reopened,
            &mut Replica::new(scope(1)),
            WriteAnswer {
                floor: 20,
                identity: saved.identity,
                revision: 1,
                outcome: saved.outcome
            }
        ),
        Ok(Disposition::Confirmed)
    );
    assert_eq!(recovered.prepare(&mut reopened).unwrap(), None);
}

#[test]
fn seed_never_invents_an_absence_for_any_subset_of_local_choices() {
    for mask in 0..16 {
        let keys = ["ash", "birch", "fern", "moss"];
        let pins: Vec<_> = keys
            .into_iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, k)| k.to_owned())
            .collect();
        let local = Shared {
            pins: pins.clone(),
            pins_at: 42,
            theme: "Default".into(),
            ..Shared::default()
        };
        let mut b = Outbox::new(scope(1));
        b.seed_shared(None, true, Some(&local)).unwrap();
        assert_eq!(b.pending().len(), pins.len());
        assert!(b.pending().iter().all(|e| !e.item().gone() && e.changed_at() == 42));
        assert_eq!(pin_order(b.pending().iter().map(Edit::item)), pins);
    }
}

#[test]
fn bootstrap_waits_for_opt_in_and_profile_and_is_once_across_restores() {
    let mut local = Shared {
        theme: "Birch".into(),
        theme_at: 75,
        ..Shared::default()
    };
    local.lists.insert(
        "grove".into(),
        ListPrefs {
            shuffle: true,
            sort: 3,
            descending: true,
            sort_chosen: true,
            at: 50,
        },
    );
    local.lists.insert("undated".into(), ListPrefs::default());
    local.added.entry("grove".into()).or_default().extend([
        ("gone".into(), Note { times: vec![], at: 30 }),
        ("observed".into(), Note { times: vec![30], at: 0 }),
    ]);
    let mut b = Outbox::new(scope(1));
    assert_eq!(b.seed_shared(None, false, Some(&local)), Ok(None));
    assert_eq!(b.seed_shared(None, true, None), Ok(None));
    assert!(b.pending().is_empty());
    b.push(theme("Dusk", 75)); // already recorded by the person
    let mark = b.seed_shared(None, true, Some(&local)).unwrap().unwrap();
    assert_eq!(b.pending().len(), 3);
    assert_eq!(b.pending()[0], theme("Dusk", 75));
    assert!(b.pending().iter().any(|e| e.changed_at == 30 && e.item.gone()));
    assert!(b.pending().iter().any(|e| matches!(
        &e.item,
        Item::List {
            sort: 3,
            descending: true,
            sort_chosen: true,
            shuffle: true,
            ..
        }
    )));
    let mut restored = Outbox::new(Scope { restore: 3, ..scope(1) });
    assert_eq!(restored.seed_shared(Some(mark), true, Some(&local)), Ok(None));
    assert_eq!(
        Outbox::new(scope(2)).seed_shared(Some(mark), true, Some(&local)),
        Err(SeedError::WrongScope)
    );
}

#[test]
fn oversize_seed_is_reported_atomically_and_never_truncates_duplicate_dates() {
    let mut local = Shared {
        pins: vec!["fern".into()],
        pins_at: 7,
        ..Shared::default()
    };
    local.added.entry("grove".into()).or_default().insert(
        "fern".into(),
        Note {
            times: vec![1234567890; 450],
            at: 30,
        },
    );
    let mut b = Outbox::new(scope(1));
    b.push(theme("Dusk", 15));
    let before = b.clone();
    assert_eq!(
        b.seed_shared(None, true, Some(&local)),
        Err(SeedError::Invalid(BadMessage::TooLarge))
    );
    assert_eq!(before, b);
    assert_eq!(local.added["grove"]["fern"].times.len(), 450);
    let over = Shared {
        pins: (0..=MAX_ITEMS).map(|i| format!("sprig-{i}")).collect(),
        pins_at: 10,
        ..Shared::default()
    };
    assert_eq!(b.seed_shared(None, true, Some(&over)), Err(SeedError::TooMany));
    assert_eq!(before, b);
}

#[test]
fn exact_item_and_account_limits_keep_overflow_as_a_visible_local_choice() {
    let base = theme("x", 1).canonical().unwrap().len() - 1;
    let max = "x".repeat(MAX_ITEM_BYTES - base);
    assert_eq!(theme(&max, 1).canonical().unwrap().len(), MAX_ITEM_BYTES);
    assert_eq!(
        Edit::new(
            1,
            Item::Theme {
                name: format!("{max}x")
            }
        ),
        Err(BadMessage::TooLarge)
    );
    let item = pin("fern", Some(2), 100);
    let req = ask(scope(1), 1, item.clone(), 100);
    assert!(
        change(&req, 100, None, MAX_ITEMS - 1, Horizon::default())
            .unwrap()
            .store_winner
    );
    let full = change(&req, 100, None, MAX_ITEMS, Horizon::default()).unwrap();
    assert_eq!(full.outcome, Outcome::Refused(Refused::AccountFull));
    let mut b = Outbox::new(scope(1));
    let mut s = Stream::new(scope(1));
    b.push(item.clone());
    b.prepare(&mut s).unwrap();
    assert_eq!(
        b.finish(
            &mut s,
            &mut Replica::new(scope(1)),
            WriteAnswer {
                floor: 20,
                identity: req.write.identity().unwrap(),
                revision: 1,
                outcome: full.outcome
            }
        ),
        Ok(Disposition::Hold {
            edit: item,
            reason: Refused::AccountFull
        })
    );
    let old = version(pin("fern", None, 50), 2, 1);
    assert!(
        change(&req, 100, Some(&old), MAX_ITEMS, Horizon::default())
            .unwrap()
            .store_winner
    );
}

#[test]
fn canonical_fixture_decodes_and_every_semantic_change_conflicts() {
    const ASK: &[u8] = include_bytes!("../../../tests/fixtures/record/record-write.json");
    const BYTES: &[u8] = include_bytes!("../../../tests/fixtures/record/pin.semantic.json");
    const HASH: &str = include_str!("../../../tests/fixtures/record/pin.sha256");
    let req: WriteRequest = wire::read(ASK).unwrap();
    assert_eq!(wire::encode(&req).unwrap().bytes(), ASK);
    assert_eq!(req.write.payload.canonical().unwrap(), BYTES);
    let id = req.write.identity().unwrap();
    assert_eq!(id.digest.iter().map(|b| format!("{b:02x}")).collect::<String>(), HASH);
    let saved = StoredReceipt {
        identity: id,
        committed_at: 42,
        outcome: 1,
    };
    let alternate = r#"{"item":{"rank":0,"key":"mix:\u006cantern","kind":"pin"},"changed_at":1700000000}"#;
    let equiv = ask(id.scope, 9, wire::read(alternate.as_bytes()).unwrap(), 100);
    assert_eq!(equiv.write.identity().unwrap(), id);
    for e in [
        pin("mix:lantern", Some(2), 1700000000),
        pin("mix:lantern", None, 1700000000),
        pin("mix:lantern", Some(0), 1700000001),
        pin("mix:other", Some(0), 1700000000),
    ] {
        let changed = ask(id.scope, 9, e, req.sent_at);
        assert_eq!(
            decide(&changed.write.identity().unwrap(), id.scope, 9, Some(&saved), 43),
            Decision::ConflictingReuse
        );
    }
    struct Queue;
    impl Semantic for Queue {
        const OPERATION: Operation = Operation::Queue;
        fn canonical(&self) -> Result<Vec<u8>, BadMessage> {
            Ok(BYTES.to_vec())
        }
    }
    let q = Numbered {
        scope: id.scope,
        number: id.number,
        payload: Queue,
    }
    .identity()
    .unwrap();
    assert_eq!(decide(&q, id.scope, 9, Some(&saved), 43), Decision::ConflictingReuse);
    for other in [
        scope(2),
        Scope {
            backend: BackendId::from_bytes([99; 16]),
            ..id.scope
        },
        Scope {
            account: AccountId::new(6).unwrap(),
            ..id.scope
        },
        Scope { restore: 3, ..id.scope },
    ] {
        assert_eq!(decide(&id, other, 0, Some(&saved), 43), Decision::ConflictingReuse);
    }
}

#[test]
fn stamped_fixtures_roundtrip_and_malformed_deletions_fail_closed() {
    macro_rules! reply {
        ($ty:ty,$file:literal) => {{
            let data = include_bytes!(concat!("../../../tests/fixtures/record/", $file));
            let r = account::read_reply::<$ty>(200, data).unwrap();
            assert_eq!(wire::encode(&r).unwrap().bytes(), data);
            assert!(account::read_reply::<$ty>(403, data).is_err());
        }};
    }
    reply!(Page, "record-read.reply.json");
    reply!(WriteAnswer, "record-write.reply.json");
    reply!(RecentPage, "recent-starts.reply.json");
    wire::read::<ReadRequest>(include_bytes!("../../../tests/fixtures/record/record-read.json")).unwrap();
    wire::read::<RecentRequest>(include_bytes!("../../../tests/fixtures/record/recent-starts.json")).unwrap();
    for payload in [
        r#"{"kind":"pin","key":"ash"}"#,
        r#"{"kind":"pin","key":"ash","rank":null,"rank":0}"#,
        r#"{"kind":"dates","playlist":"grove","song":"ash"}"#,
        r#"{"kind":"dates","playlist":"grove","song":"ash","dates":[10,-1]}"#,
        r#"{"kind":"theme","name":" "}"#,
    ] {
        assert!(wire::read::<Edit>(format!(r#"{{"changed_at":100,"item":{payload}}}"#).as_bytes()).is_err());
    }
}

#[test]
fn pending_edit_is_visible_only_over_an_older_winner_and_receipts_match_the_head() {
    let mut b = Outbox::new(scope(3));
    let mut s = Stream::new(scope(3));
    let edit = theme("Birch", 30);
    b.push(edit.clone());
    b.prepare(&mut s).unwrap();
    for (device, at, mine) in [
        (4, 29, true),
        (1, 30, true),
        (3, 30, true),
        (4, 30, false),
        (2, 31, false),
    ] {
        let confirmed = version(theme("Dusk", at), device, 1);
        assert_eq!(
            b.visible(&Key::Theme, Some(&confirmed)),
            Some(if mine { edit.item() } else { confirmed.edit.item() })
        );
    }
    let before = b.clone();
    for (number, actual) in [
        (2, version(edit.clone(), 3, 1)),
        (1, version(pin("other", Some(0), 60), 3, 4)),
        (1, version(theme("Gone", 10), 4, 5)),
    ] {
        assert!(
            b.finish(
                &mut s,
                &mut Replica::new(scope(3)),
                WriteAnswer {
                    floor: 20,
                    identity: ask(scope(3), number, edit.clone(), 30).write.identity().unwrap(),
                    revision: 1,
                    outcome: Outcome::Winner(actual)
                }
            )
            .is_err()
        );
    }
    assert_eq!(before, b);
    assert!(s.unresolved().is_some());
}

#[test]
fn pages_publish_only_a_complete_watermark_and_restart_after_a_purge() {
    let mut replica = Replica::new(scope(1));
    let mut catch = CatchUp::new(&replica);
    let first = window(catch.cursor(), 501, Horizon::default()).unwrap();
    let rows = (1..=501).map(|i| row(i, version(pin(&format!("sprig-{i}"), Some(i as u32), 10), 2, i)));
    let page = Page::from_rows(first, rows).unwrap();
    assert!(page.more);
    assert!(!catch.take(page, &mut replica).unwrap());
    assert_eq!(replica, Replica::new(scope(1)));
    // A purge removed rows between HTTP reads. Restart and drop all staged rows.
    let restart = window(
        catch.cursor(),
        502,
        Horizon {
            revision: 502,
            changed_at: 10,
        },
    )
    .unwrap();
    assert_eq!(restart.after, 0);
    let current = row(502, version(theme("Birch", 20), 2, 502));
    assert!(
        catch
            .take(Page::from_rows(restart, [current]).unwrap(), &mut replica)
            .unwrap()
    );
    assert_eq!(replica.items.len(), 1);
    assert_eq!(replica.revision, Some(502));

    let mut catch = CatchUp::new(&replica);
    let delta = window(catch.cursor(), 504, Horizon::default()).unwrap();
    let last = row(504, version(pin("ash", Some(0), 30), 2, 504));
    assert!(
        !catch
            .take(
                Page {
                    window: delta,
                    rows: vec![row(503, version(pin("fern", Some(1), 30), 3, 1))],
                    more: true
                },
                &mut replica
            )
            .unwrap()
    );
    let continuation = window(catch.cursor(), 504, Horizon::default()).unwrap();
    assert_eq!(continuation.after, 503);
    assert!(
        catch
            .take(Page::from_rows(continuation, [last]).unwrap(), &mut replica)
            .unwrap()
    );
    assert_eq!(order(&replica.items), ["ash", "fern"]);
    assert!(replica.items.contains_key(&Key::Theme));
}

#[test]
fn corrupt_or_overlapping_continuations_never_publish_partial_settings() {
    let mut replica = Replica::new(scope(1));
    let mut catch = CatchUp::new(&replica);
    let first = window(catch.cursor(), 5, Horizon::default()).unwrap();
    let op = version(theme("Birch", 20), 2, 1);
    catch
        .take(
            Page {
                window: first,
                rows: vec![row(2, op.clone())],
                more: true,
            },
            &mut replica,
        )
        .unwrap();
    let w = window(catch.cursor(), 5, Horizon::default()).unwrap();
    assert!(
        catch
            .take(
                Page {
                    window: w,
                    rows: vec![row(4, op)],
                    more: false
                },
                &mut replica
            )
            .is_err()
    );
    assert_eq!(replica, Replica::new(scope(1)));
}

#[test]
fn ordered_writes_share_one_stream_and_never_wrap_or_retire_a_stale_receipt() {
    let mut s = Stream::new(scope(2));
    let a = s.reserve(theme("Birch", 5)).unwrap().identity().unwrap();
    assert_eq!(s.reserve(theme("Dusk", 5)), Err(IssueError::Occupied));
    assert!(s.retire(a));
    s.reserve(theme("Dusk", 5)).unwrap();
    assert!(!s.retire(a));
    assert!(Stream::restore(scope(1), 5, Some(a)).is_none());
    assert_eq!(
        Stream::restore(scope(1), u64::MAX, None)
            .unwrap()
            .reserve(theme("Birch", 4)),
        Err(IssueError::Exhausted)
    );
}

#[test]
fn recent_starts_fold_adjacent_repeats_only_and_bound_the_display() {
    fn start(song: &str, t: u64) -> events::Record {
        events::Record::new(
            events::EventId::from_bytes([t as u8; 16]),
            t,
            events::Kind::Start {
                genres: Vec::new(),
                song_id: song.into(),
                title: "Fern".into(),
                artist: "Mica".into(),
                album: "Clearing".into(),
                from: events::PlayedFrom::Queue,
                began: events::Began::PressedHere,
                sound: events::Sound::Streamed,
                position_ms: 0,
            },
        )
        .unwrap()
    }
    let events = [
        start("ash", 3),
        start("ash", 4),
        start("fern", 2),
        start("ash", 1),
        events::Record::new(
            events::EventId::from_bytes([5; 16]),
            5,
            events::Kind::Pause {
                start: events::EventId::from_bytes([4; 16]),
                position_ms: 100,
            },
        )
        .unwrap(),
    ];
    let recent = recent_starts(&events);
    assert_eq!(
        recent.iter().map(|s| (s.song.as_str(), s.at_ms)).collect::<Vec<_>>(),
        [("ash", 4), ("fern", 2), ("ash", 1)]
    );
    assert_eq!(
        recent_starts(&(1..=120).map(|i| start(&format!("fern-{i}"), i)).collect::<Vec<_>>()).len(),
        100
    );
}

#[test]
fn a_replayed_receipt_cannot_resurrect_a_pin_absent_from_a_newer_snapshot() {
    let mut b = Outbox::new(scope(2));
    b.push(pin("fern", Some(0), 8));
    let mut stream = Stream::new(scope(2));
    let write = b.prepare(&mut stream).unwrap().unwrap();
    let mut replica = Replica {
        revision: Some(12),
        ..Replica::new(scope(2))
    };
    let answer = WriteAnswer {
        floor: 20,
        identity: write.identity().unwrap(),
        revision: 2,
        outcome: Outcome::Winner(version(write.payload, 2, 1)),
    };
    assert_eq!(b.finish(&mut stream, &mut replica, answer), Ok(Disposition::Confirmed));
    assert!(replica.items.is_empty());
}

#[test]
fn an_in_flight_read_older_than_an_acknowledged_edit_must_restart() {
    let mut replica = Replica::new(scope(2));
    let mut catch = CatchUp::new(&replica);
    let older = window(catch.cursor(), 1, Horizon::default()).unwrap();
    let mut b = Outbox::new(scope(2));
    let mut stream = Stream::new(scope(2));
    b.push(theme("Birch", 10));
    let write = b.prepare(&mut stream).unwrap().unwrap();
    let answer = WriteAnswer {
        floor: 20,
        identity: write.identity().unwrap(),
        revision: 2,
        outcome: Outcome::Winner(version(write.payload, 2, 1)),
    };
    assert_eq!(b.finish(&mut stream, &mut replica, answer), Ok(Disposition::Confirmed));
    assert!(catch.take(Page::from_rows(older, []).unwrap(), &mut replica).is_err());
    assert_eq!(replica.revision, None);
    assert_eq!(replica.items[&Key::Theme].edit, theme("Birch", 10));
}

#[test]
fn receipt_for_another_payload_or_stream_never_retires_the_pending_head() {
    let mut b = Outbox::new(scope(1));
    let mut stream = Stream::new(scope(1));
    b.push(theme("Birch", 20));
    let id = b.prepare(&mut stream).unwrap().unwrap().identity().unwrap();
    for different in [
        Identity { digest: [0; 32], ..id },
        Identity { scope: scope(2), ..id },
        Identity {
            operation: Operation::Queue,
            ..id
        },
    ] {
        assert!(
            b.finish(
                &mut stream,
                &mut Replica::new(scope(1)),
                WriteAnswer {
                    floor: 20,
                    identity: different,
                    revision: 0,
                    outcome: Outcome::Refused(Refused::Clock)
                }
            )
            .is_err()
        );
        assert_eq!(stream.unresolved(), Some(id));
        assert_eq!(b.pending().len(), 1);
    }
}

#[test]
fn history_from_a_bad_old_clock_cannot_freeze_the_theme_in_the_future() {
    let req = ask(scope(1), 1, theme("Birch", 100000), 100);
    assert_eq!(
        change(&req, 100, None, 0, Horizon::default()).unwrap().outcome,
        Outcome::Refused(Refused::FutureEdit)
    );
}

#[test]
fn server_projection_reads_past_a_long_run_and_stops_at_the_display_bound() {
    let rows = (0..1000).map(|i| Start {
        song: if i < 500 { "fern".into() } else { format!("seed-{i}") },
        at_ms: 1000 - i,
    });
    let mut met = 0;
    let projected = recent_ordered(rows.inspect(|_| met += 1)).unwrap();
    assert_eq!((projected.len(), met), (100, 599));
    let a = Start {
        song: "fern".into(),
        at_ms: 20,
    };
    let b = Start {
        song: "ash".into(),
        at_ms: 20,
    };
    assert_eq!(recent_ordered([a.clone(), b.clone()]), Err(BadMessage::Form));
    assert_eq!(recent_ordered([b.clone(), a.clone()]).unwrap(), [b, a]);
}

#[test]
fn canonical_edits_preserve_unicode_nulls_and_occurrence_order_after_clock_reset() {
    for bytes in [
        include_bytes!("../../../tests/fixtures/record/dates.semantic.json").as_slice(),
        include_bytes!("../../../tests/fixtures/record/list.semantic.json").as_slice(),
        include_bytes!("../../../tests/fixtures/record/unpin.semantic.json").as_slice(),
    ] {
        let edit: Edit = wire::read(bytes).unwrap();
        assert_eq!(edit.canonical().unwrap(), bytes);
    }
    let mut notes = Kept::default();
    notes.added("grove", &["fern".into()], 30);
    notes.added("grove", &["fern".into()], 20);
    let mut b = Outbox::new(scope(1));
    let local = Shared {
        added: notes.shared(None),
        ..Default::default()
    };
    b.seed_shared(None, true, Some(&local)).unwrap();
    assert!(matches!(b.pending()[0].item(), Item::Dates {dates,..} if dates == &[30,20]));
}

fn upgrade(choices: &crate::step::Choices, legacy_account: &str, now: i64, device: u64) -> Outbox {
    let mut b = Outbox::new(scope(device));
    b.bootstrap(
        None,
        true,
        Some(LocalSeed {
            agreed_owner: Some(scope(device).into()),
            added_owner: Some(scope(device).into()),
            choices,
            added: &Default::default(),
            legacy_account: Some(AdoptedLogin {
                owner: scope(device).into(),
                tag: legacy_account,
            }),
            now,
        }),
    )
    .unwrap();
    b
}

#[test]
fn upgrade_offline_unpin_stays_gone_and_waiting_pin_beats_an_older_tombstone() {
    use crate::step::{Agreed, Change as Legacy, Choices};
    let mut laptop = Choices {
        agreed: Agreed {
            pins: vec!["ash".into(), "fern".into()],
            pins_at: 10,
            ..Default::default()
        },
        ..Default::default()
    };
    let phone = laptop.clone();
    assert!(laptop.change("grove", Legacy::Unpin("ash".into())));
    assert!(laptop.change("grove", Legacy::Pin("birch".into())));
    let mut versions = vec![version(pin("birch", None, 20), 2, 10)];
    for (who, choices) in [(1, &laptop), (2, &phone)] {
        let b = upgrade(choices, "grove", 30, who);
        versions.extend(
            b.pending()
                .iter()
                .enumerate()
                .map(|(i, e)| version(e.clone(), who, i as u64 + 1)),
        );
    }
    for _ in 0..2 {
        let winners = picks(&versions);
        assert_eq!(order(&winners), ["fern", "birch"]);
        assert!(winners[&Key::Pin("ash".into())].edit.item().gone());
        assert_eq!(winners[&Key::Pin("fern".into())].edit.changed_at(), 10);
        versions.reverse();
    }
}

/// What a device had before its first sharing.
#[derive(Clone, Default)]
struct Shared {
    pins: Vec<String>,
    pins_at: i64,
    theme: String,
    theme_at: i64,
    lists: std::collections::HashMap<String, ListPrefs>,
    added: crate::notes::Notes,
}

trait SeedShared {
    fn seed_shared(
        &mut self,
        mark: Option<SeedMark>,
        enabled: bool,
        shared: Option<&Shared>,
    ) -> Result<Option<SeedMark>, SeedError>;
}
impl SeedShared for Outbox {
    fn seed_shared(
        &mut self,
        mark: Option<SeedMark>,
        enabled: bool,
        shared: Option<&Shared>,
    ) -> Result<Option<SeedMark>, SeedError> {
        let Some(s) = shared else {
            return self.bootstrap(mark, enabled, None);
        };
        let choices = crate::step::Choices {
            agreed: crate::step::Agreed {
                pins: s.pins.clone(),
                pins_at: s.pins_at,
                theme: s.theme.clone(),
                theme_at: s.theme_at,
                lists: s.lists.clone(),
            },
            ..Default::default()
        };
        self.bootstrap(
            mark,
            enabled,
            Some(LocalSeed {
                agreed_owner: Some(self.scope().into()),
                added_owner: Some(self.scope().into()),
                choices: &choices,
                added: &s.added,
                legacy_account: Some(AdoptedLogin {
                    owner: self.scope().into(),
                    tag: "grove",
                }),
                now: 100,
            }),
        )
    }
}

#[test]
fn switching_accounts_only_seeds_the_verified_profiles_agreement_and_own_waiting_edits() {
    use crate::step::{Agreed, Change as Legacy, Choices};
    let a = scope(1);
    let b = Scope {
        account: AccountId::new(99).unwrap(),
        ..a
    };
    let mut choices = Choices {
        agreed: Agreed {
            pins: vec!["a-pin".into()],
            pins_at: 5,
            theme: "A theme".into(),
            theme_at: 5,
            ..Default::default()
        },
        ..Default::default()
    };
    choices.change("login-a", Legacy::Pin("a-waiting".into()));
    choices.change("login-b", Legacy::Pin("b-waiting".into()));
    let added = crate::notes::Notes::from([(
        "a-list".into(),
        [("a-song".into(), Note { times: vec![1], at: 1 })].into(),
    )]);
    for owner in [Some(SeedMark::from(a)), None] {
        let mut out = Outbox::new(b);
        out.bootstrap(
            None,
            true,
            Some(LocalSeed {
                choices: &choices,
                added: &added,
                agreed_owner: owner,
                added_owner: owner,
                legacy_account: Some(AdoptedLogin {
                    owner: b.into(),
                    tag: "login-b",
                }),
                now: 20,
            }),
        )
        .unwrap();
        assert_eq!(out.pending(), &VecDeque::from([pin("b-waiting", Some(0), 20)]));
    }
    let mut unknown = Outbox::new(b);
    let mark = unknown
        .bootstrap(
            None,
            true,
            Some(LocalSeed {
                choices: &choices,
                added: &added,
                agreed_owner: None,
                added_owner: None,
                legacy_account: Some(AdoptedLogin {
                    owner: a.into(),
                    tag: "login-a",
                }),
                now: 20,
            }),
        )
        .unwrap();
    assert_eq!(mark, None);
    assert!(unknown.pending().is_empty());
    let mut own = Outbox::new(a);
    own.bootstrap(
        None,
        true,
        Some(LocalSeed {
            choices: &choices,
            added: &added,
            agreed_owner: Some(a.into()),
            added_owner: Some(a.into()),
            legacy_account: Some(AdoptedLogin {
                owner: a.into(),
                tag: "login-a",
            }),
            now: 20,
        }),
    )
    .unwrap();
    assert_eq!(own.pending().len(), 4);
    assert!(
        !own.pending()
            .iter()
            .any(|e| e.item().key() == Key::Pin("b-waiting".into()))
    );
}

#[test]
fn restore_restarts_the_replica_and_carries_pending_edits_into_the_new_history_once() {
    let page = window(Cursor::Start(Some(1000)), 800, Horizon::default()).unwrap();
    assert_eq!(
        page,
        Window {
            since: None,
            through: 800,
            after: 0
        }
    );
    let old = scope(1);
    let new = Scope {
        restore: old.restore + 1,
        ..old
    };
    let mut replica = Replica::new(old);
    replica.revision = Some(1000);
    replica.observed = 1001;
    replica.items.insert(Key::Theme, version(theme("Old", 9), 1, 10));
    let mut late = CatchUp::new(&replica);
    let mut out = Outbox::new(old);
    let edit = pin("fern", Some(0), 20);
    out.push(edit.clone());
    let mut old_stream = Stream::restore(old, 10, None).unwrap();
    let original = out.prepare(&mut old_stream).unwrap().unwrap();
    out.carry(new).unwrap();
    assert!(out.prepare(&mut old_stream).is_err());
    replica.reset(new);
    assert!(replica.items.is_empty() && replica.revision.is_none() && replica.observed == 0);
    assert!(
        late.take(
            Page::from_rows(
                Window {
                    since: None,
                    after: 0,
                    through: 1010
                },
                []
            )
            .unwrap(),
            &mut replica
        )
        .is_err()
    );
    let mut catch = CatchUp::new(&replica);
    assert_eq!(catch.cursor(), Cursor::Start(None));
    // Put-back retained an earlier edit of the same key, at the same second, by this very device.
    let survived = version(pin("fern", None, 20), 1, 1);
    assert!(
        catch
            .take(
                Page::from_rows(page, [row(800, survived.clone())]).unwrap(),
                &mut replica
            )
            .unwrap()
    );
    let mut stream = Stream::new(new);
    let w = out.prepare(&mut stream).unwrap().unwrap();
    let id = w.identity().unwrap();
    assert_ne!(id, original.identity().unwrap());
    let c = change(&ask(new, 1, edit, 30), 30, Some(&survived), 1, Horizon::default()).unwrap();
    assert!(c.store_winner);
    let saved = StoredReceipt {
        identity: id,
        committed_at: 30,
        outcome: c.outcome,
    };
    let repeated = out.prepare(&mut stream).unwrap().unwrap();
    assert_eq!(
        decide(&repeated.identity().unwrap(), new, 1, Some(&saved), 31),
        Decision::Previous(&saved.outcome)
    );
    assert_eq!(
        out.finish(
            &mut stream,
            &mut replica,
            WriteAnswer {
                floor: 20,
                identity: id,
                revision: 801,
                outcome: saved.outcome
            }
        ),
        Ok(Disposition::Confirmed)
    );
    assert!(out.pending().is_empty());
    assert_eq!(order(&replica.items), ["fern"]);
    let mut catch = CatchUp::new(&replica);
    let w = window(catch.cursor(), 802, Horizon::default()).unwrap();
    let pin = replica.items[&Key::Pin("fern".into())].clone();
    let later = Version {
        restore: new.restore,
        ..version(theme("New", 32), 2, 1)
    };
    assert!(
        catch
            .take(
                Page::from_rows(w, [row(801, pin), row(802, later)]).unwrap(),
                &mut replica
            )
            .unwrap()
    );
    assert_eq!(replica.revision, Some(802));
    assert_eq!(replica.items[&Key::Theme].edit, theme("New", 32));
}

fn recover_number(
    initial: u64,
    floor: u64,
    edit: Edit,
    before: Option<&Version>,
    expired: bool,
) -> (Version, u64, bool) {
    let s = scope(1);
    let mut replica = Replica::new(s);
    let mut stream = Stream::restore(s, initial, None).unwrap();
    let mut out = Outbox::new(s);
    out.push(edit.clone());
    let original = out.prepare(&mut stream).unwrap().unwrap();
    let id = original.identity().unwrap();
    // Either different content already occupied the number, or the committed receipt was lost to retention.
    let mut stored_id = id;
    if !expired {
        stored_id.digest[0] ^= 1;
    }
    let receipt = StoredReceipt {
        identity: stored_id,
        committed_at: 10,
        outcome: (),
    };
    let reason = match decide(
        &id,
        s,
        floor,
        Some(&receipt),
        if expired { 10 + RECEIPT_SECONDS + 1 } else { 20 },
    ) {
        Decision::ConflictingReuse => Refused::ConflictingReuse,
        Decision::TooOld => Refused::TooOld,
        _ => panic!(),
    };
    let disposition = out
        .finish(
            &mut stream,
            &mut replica,
            WriteAnswer {
                identity: id,
                floor,
                revision: 22,
                outcome: Outcome::Refused(reason),
            },
        )
        .unwrap();
    assert_eq!(disposition, Disposition::ReserveAgain);
    assert_eq!(out.pending().len(), 1);
    let retry = out.prepare(&mut stream).unwrap().unwrap();
    assert_eq!(retry.number.get(), floor + 1);
    let req = WriteRequest {
        head: ask(s, 1, edit, 100).head,
        write: retry,
        sent_at: 100,
    };
    let c = change(&req, 100, before, usize::from(before.is_some()), Horizon::default()).unwrap();
    let Outcome::Winner(v) = c.outcome else { panic!() };
    let id = req.write.identity().unwrap();
    out.finish(
        &mut stream,
        &mut replica,
        WriteAnswer {
            identity: id,
            floor: floor + 1,
            revision: 23,
            outcome: Outcome::Winner(v.clone()),
        },
    )
    .unwrap();
    assert!(out.pending().is_empty());
    (v, stream.high(), c.store_winner)
}

#[test]
fn number_recovery_after_a_device_profile_rollback_skips_all_ten_occupied_numbers() {
    let (v, high, stored) = recover_number(10, 20, theme("Birch", 40), None, false);
    assert!(stored);
    assert_eq!((v.edit, high), (theme("Birch", 40), 21));
}

#[test]
fn number_recovery_after_a_lost_reply_and_thirty_days_away_reconciles_the_confirmed_edit() {
    let prior = version(pin("fern", Some(1), 40), 1, 11);
    let (v, high, stored) = recover_number(10, 11, prior.edit.clone(), Some(&prior), true);
    assert_eq!((v, high, stored), (prior, 12, false));
}

#[test]
fn number_recovery_of_a_same_second_pin_cannot_undo_a_later_confirmed_removal() {
    let unpin = version(pin("fern", None, 40), 1, 19);
    for expired in [false, true] {
        let (v, high, stored) = recover_number(10, 20, pin("fern", Some(1), 40), Some(&unpin), expired);
        assert_eq!((v, high, stored), (unpin.clone(), 21, false));
    }
}

#[test]
fn a_recovery_guard_is_durable_bound_to_the_identity_and_fits_a_full_size_item() {
    let sample = include_bytes!("../../../tests/fixtures/record/pin.retry.semantic.json");
    let retried: Edit = wire::read(sample).unwrap();
    assert_eq!(retried.canonical().unwrap(), sample);
    let plain = pin("mix:lantern", Some(0), 1700000000);
    assert_ne!(
        ask(scope(1), 21, plain, 1).write.identity().unwrap(),
        ask(scope(1), 21, retried.clone(), 1).write.identity().unwrap()
    );
    assert!(wire::encode(&ask(scope(1), 11, retried, 1)).is_err());

    let base = theme("x", 1).canonical().unwrap().len() - 1;
    let mut full = theme(&"x".repeat(MAX_ITEM_BYTES - base), 1);
    full.retry_of = Some(n(u64::MAX - 1));
    let bytes = wire::encode(&full).unwrap();
    assert_eq!(bytes.bytes().len(), MAX_ITEM_BYTES + 32);
    assert_eq!(wire::read::<Edit>(bytes.bytes()).unwrap(), full);

    let mut open = Stream::restore(scope(1), 10, None).unwrap();
    let id = open.reserve(theme("Birch", 1)).unwrap().identity().unwrap();
    assert_eq!(open.skip_past(20), Err(IssueError::Occupied));
    assert!(open.retire(id));
    open.skip_past(20).unwrap();
    open.skip_past(7).unwrap();
    assert_eq!(open.high(), 20);
    open.skip_past(u64::MAX).unwrap();
    assert_eq!(open.reserve(theme("Dusk", 1)), Err(IssueError::Exhausted));
}

#[test]
fn snapshot_makes_progress_during_a_seed_and_revisits_a_key_only_after_it_changed() {
    for since in [None, Some(0)] {
        let mut replica = Replica::new(scope(1));
        replica.revision = since;
        let mut catch = CatchUp::new(&replica);
        let first = window(catch.cursor(), 3, Horizon::default()).unwrap();
        let ash = row(1, version(pin("ash", Some(0), 10), 1, 1));
        assert!(
            !catch
                .take(
                    Page {
                        window: first,
                        rows: vec![ash],
                        more: true
                    },
                    &mut replica
                )
                .unwrap()
        );
        // The writer updates the first key while the reader works through the remaining keys.
        let next = window(catch.cursor(), 4, Horizon::default()).unwrap();
        assert_eq!(next.after, 1);
        let fern = row(2, version(pin("fern", Some(1), 11), 1, 2));
        assert!(
            !catch
                .take(
                    Page {
                        window: next,
                        rows: vec![fern],
                        more: true
                    },
                    &mut replica
                )
                .unwrap()
        );
        let last = window(catch.cursor(), 5, Horizon::default()).unwrap();
        let rows = [
            row(3, version(theme("Birch", 12), 1, 3)),
            row(4, version(pin("ash", None, 13), 1, 4)),
            row(5, version(pin("birch", Some(2), 14), 1, 5)),
        ];
        assert!(catch.take(Page::from_rows(last, rows).unwrap(), &mut replica).unwrap());
        assert_eq!(order(&replica.items), ["fern", "birch"]);
        assert_eq!(replica.revision, Some(5));
    }
}

/// A device that lost the secret its number was found by gets another number at its next sign-in.
#[test]
fn a_new_device_number_of_the_same_account_carries_what_waits_with_its_dates() {
    let old = scope(1);
    let new = scope(2);
    let mut out = Outbox::new(old);
    let mut waiting = pin("fern", Some(0), 20);
    waiting.retry_of = Some(n(7));
    for edit in [waiting, theme("Dusk", 30), pin("moss", Some(1), 31)] {
        out.push(edit);
    }
    let mut old_stream = Stream::restore(old, 10, None).unwrap();
    let sent = out.prepare(&mut old_stream).unwrap().unwrap();

    // Another person's, another server's, or a history older than the one held: nothing changes.
    for other in [
        Scope { account: AccountId::new(8).unwrap(), ..new },
        Scope { backend: BackendId::from_bytes([18; 16]), ..new },
        Scope { restore: old.restore - 1, ..new },
        Scope { account: AccountId::new(8).unwrap(), ..old },
    ] {
        let before = out.clone();
        assert!(out.carry(other).is_err());
        assert_eq!(out, before);
    }

    out.carry(new).unwrap();
    assert_eq!(out.scope(), new);
    let edits = [pin("fern", Some(0), 20), theme("Dusk", 30), pin("moss", Some(1), 31)];
    assert!(out.pending().iter().eq(&edits), "in their order, with their dates, and tied to no old number");
    assert!(out.prepare(&mut old_stream).is_err());

    // The server had the first one under the old number, its answer lost; and another theme was
    // chosen since, on another device.
    let mut stored = BTreeMap::new();
    stored.insert(Key::Pin("fern".into()), version(edits[0].clone(), 1, sent.number.get()));
    let (mut stream, mut replica) = (Stream::new(new), Replica::new(new));
    let elsewhere = version(theme("Noon", 40), 3, 90);
    stored.insert(Key::Theme, elsewhere.clone());
    for (at, edit) in (1..).zip(&edits) {
        let write = out.prepare(&mut stream).unwrap().unwrap();
        assert_eq!((write.scope, write.number, &write.payload), (new, n(at), edit));
        let old_answer = WriteAnswer {
            identity: sent.identity().unwrap(),
            floor: 11,
            revision: 5,
            outcome: Outcome::Winner(stored[&Key::Pin("fern".into())].clone()),
        };
        assert!(out.finish(&mut stream, &mut replica, old_answer).is_err());
        let key = edit.item().key();
        let done = change(&ask(new, at, edit.clone(), 50), 50, stored.get(&key), stored.len(), Horizon::default()).unwrap();
        let Outcome::Winner(actual) = done.outcome.clone() else { panic!("{:?}", done.outcome) };
        stored.insert(key, actual);
        let answer = WriteAnswer { identity: write.identity().unwrap(), floor: at, revision: 100 + at, outcome: done.outcome };
        assert_eq!(out.finish(&mut stream, &mut replica, answer), Ok(Disposition::Confirmed));
    }
    assert!(out.pending().is_empty());
    assert_eq!(stored[&Key::Pin("fern".into())].edit, edits[0], "sent twice, and the same");
    assert_eq!(stored[&Key::Theme], elsewhere, "the later choice stands");
    assert_eq!(order(&stored), ["fern", "moss"]);
    assert_eq!(out.visible(&Key::Theme, replica.items.get(&Key::Theme)), Some(theme("Noon", 40).item()));
}

/// An old copy of the profile's file put back beside a number that was used since: the numbers go on
/// from where the server has them, and what waited in the copy still goes by its date.
#[test]
fn a_profile_carried_to_a_number_already_used_goes_on_from_the_servers_floor() {
    let new = scope(2);
    let mut out = Outbox::new(scope(1));
    out.push(theme("Dusk", 30));
    out.carry(new).unwrap();
    let (mut stream, mut replica) = (Stream::new(new), Replica::new(new));
    let write = out.prepare(&mut stream).unwrap().unwrap();
    let id = write.identity().unwrap();
    assert_eq!(decide::<()>(&id, new, 40, None, 50), Decision::TooOld);
    let refused = WriteAnswer { identity: id, floor: 40, revision: 9, outcome: Outcome::Refused(Refused::TooOld) };
    assert_eq!(out.finish(&mut stream, &mut replica, refused), Ok(Disposition::ReserveAgain));
    let again = out.prepare(&mut stream).unwrap().unwrap();
    assert_eq!(again.number, n(41));
    for (since, stands) in [(20, "Dusk"), (35, "Noon")] {
        let current = version(theme("Noon", since), 2, 40);
        let request = WriteRequest { head: ask(new, 1, theme("Dusk", 30), 50).head, write: again.clone(), sent_at: 50 };
        let done = change(&request, 50, Some(&current), 1, Horizon::default()).unwrap();
        let Outcome::Winner(actual) = done.outcome else { panic!() };
        assert_eq!(actual.edit, theme(stands, if stands == "Dusk" { 30 } else { since }));
    }
}

/// The server's choices belong to the account. Were they dropped with the device number, a press of
/// shuffle before the next reading would send the list without its order, to every device.
#[test]
fn a_new_device_number_keeps_the_copy_of_the_servers_choices() {
    let old = scope(1);
    let new = scope(2);
    let list = |shuffle| Item::List { key: "playlist:p".into(), shuffle, sort: 3, descending: true, sort_chosen: true };
    let confirmed = [version(Edit::new(10, list(false)).unwrap(), 1, 4), version(pin("fern", Some(0), 12), 3, 1)];
    let held = |scope| Replica { revision: Some(60), observed: 61, items: picks(&confirmed), ..Replica::new(scope) };

    let mut out = Outbox::new(old);
    out.carry(new).unwrap();
    let mut replica = held(old);
    let mut late = CatchUp::new(&replica);
    replica.reset(new);
    assert_eq!(replica, held(new));
    let change = crate::step::Change::Shuffle { key: "playlist:p".into(), on: true };
    let shuffled = out.choice(&replica, change, 50).unwrap().unwrap();
    assert_eq!(shuffled.item(), &list(true), "its order goes with it");

    // The next reading goes on from there; one begun under the old number is not taken in.
    assert_eq!(CatchUp::new(&replica).cursor(), Cursor::Start(Some(60)));
    let page = || Page::from_rows(window(Cursor::Start(Some(60)), 62, Horizon::default()).unwrap(), [row(62, version(theme("Dusk", 40), 3, 2))]).unwrap();
    assert!(late.take(page(), &mut replica).is_err());
    assert!(CatchUp::new(&replica).take(page(), &mut replica).unwrap());
    assert_eq!((replica.revision, replica.items.len()), (Some(62), 3));

    // Another history, account or server: nothing of it holds.
    for other in [
        Scope { restore: new.restore + 1, ..new },
        Scope { account: AccountId::new(8).unwrap(), ..old },
        Scope { backend: BackendId::from_bytes([18; 16]), ..old },
    ] {
        let mut replica = held(old);
        replica.reset(other);
        assert_eq!(replica, Replica::new(other));
    }
}
