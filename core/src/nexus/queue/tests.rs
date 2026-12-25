use super::*;
use crate::{
    link::command::Adopt,
    model::Song,
    nexus::{account::AccountId, proto::{BackendId, Speaks}, write::Stream},
    ways::{Ways, What, Who},
};
use std::{collections::BTreeMap, num::NonZeroU64};

const A: u64 = 1;
const B: u64 = 2;
const C: u64 = 3;
const START: i64 = 1_700_000_000;
const FIXTURE: &[u8] = include_bytes!("../../../tests/fixtures/queue/saved.semantic.json");

fn scope(device: u64) -> Scope {
    Scope {
        backend: BackendId::from_bytes([17; 16]),
        account: AccountId::new(7).unwrap(),
        device: DeviceId::new(device).unwrap(),
        restore: 2,
    }
}

fn place(device: u64) -> PlaceId {
    PlaceId::from_bytes([device as u8; 16])
}

fn clock(min: i64, max: i64, age_seconds: u64) -> Option<ClockReading> {
    Some(ClockReading { sample: ClockSample::new(min, max)?, age_seconds })
}

fn queue(tail: &str, position_ms: u64) -> Queue {
    Queue::new(vec!["dawn".into(), "dawn".into(), tail.into()], "dawn".into(),
        1, position_ms, 1, "Lantern Walk".into()).unwrap()
}

fn request(device: u64, number: u64, payload: Capture) -> SaveRequest {
    let scope = scope(device);
    SaveRequest {
        head: RequestHead { speaks: Speaks::new(1, 1).unwrap(), restore: scope.restore },
        sent_at: payload.captured_at(),
        clock: None,
        write: Numbered { scope, number: NonZeroU64::new(number).unwrap(), payload },
    }
}

fn save_for(device: u64, number: u64, seen: u64, claim: i64, captured: i64, live: bool) -> SaveRequest {
    let tail = match device { A => "ash", B => "birch", _ => "cedar" };
    request(device, number, Capture::new(queue(tail, 12_500), seen, START + claim, START + captured,
        live, live.then(|| place(device))).unwrap())
}

#[derive(Default)]
struct World {
    revision: u64,
    owner: Option<DeviceId>,
    saves: BTreeMap<DeviceId, DeviceSave>,
    places: BTreeMap<DeviceId, PlaceId>,
}

impl World {
    fn open(&mut self, device: u64) {
        self.places.insert(scope(device).device, place(device));
    }

    fn close(&mut self, device: u64) {
        self.places.remove(&scope(device).device);
    }

    fn state(&self) -> State<'_> {
        State { revision: self.revision, authority: self.owner.map(|id| &self.saves[&id]) }
    }

    fn submit(&mut self, request: &SaveRequest, at: i64, clock: Option<ClockReading>) -> SaveAnswer {
        let request = SaveRequest {
            head: RequestHead { speaks: request.head.speaks, restore: request.head.restore },
            write: request.write.clone(),
            sent_at: request.sent_at,
            clock: clock.map(ClockReport::from),
        };
        self.submit_request(&request, at)
    }

    fn submit_request(&mut self, request: &SaveRequest, at: i64) -> SaveAnswer {
        let candidates: Vec<_> = self.saves.values().collect();
        let decision = save(request, request.write.scope, 0, None, SaveTurn {
            state: self.state(), candidates: &candidates, current_place: &|device| self.places.get(&device).copied(),
            received_at: START + at, now: START + at,
        }).unwrap();
        let SaveDecision::New { answer, store, authority_changed } = decision else {
            panic!("expected a new save, got {decision:?}");
        };
        if let Some(stored) = store {
            self.saves.insert(stored.entry.device, stored);
        }
        if authority_changed {
            self.owner = Some(winning(&answer));
            self.revision = answer.revision;
        }
        answer
    }

    fn view(&self, at: i64) -> View {
        read(self.state(), START + at, |d| self.places.get(&d).copied()).current
    }
}

fn winning(answer: &SaveAnswer) -> DeviceId {
    answer.authority_device().unwrap_or_else(|| panic!("{answer:?}"))
}

#[test]
fn all_five_rows_store_mine_and_report_authority() {
    struct Row {
        name: &'static str,
        incumbent_sounds: bool,
        mine_sounds: bool,
        saw_incumbent: bool,
        mine_claim: i64,
        winner: u64,
    }
    let rows = [
        Row { name: "1 sole sound", incumbent_sounds: false, mine_sounds: true, saw_incumbent: false, mine_claim: 1, winner: B },
        Row { name: "2 simultaneous, newer", incumbent_sounds: true, mine_sounds: true, saw_incumbent: false, mine_claim: 11, winner: B },
        Row { name: "2 simultaneous, older", incumbent_sounds: true, mine_sounds: true, saw_incumbent: true, mine_claim: 9, winner: A },
        Row { name: "2 simultaneous, tied", incumbent_sounds: true, mine_sounds: true, saw_incumbent: true, mine_claim: 10, winner: A },
        Row { name: "3 silent with sounding incumbent", incumbent_sounds: true, mine_sounds: false, saw_incumbent: true, mine_claim: 11, winner: A },
        Row { name: "4 silent with current view", incumbent_sounds: false, mine_sounds: false, saw_incumbent: true, mine_claim: 1, winner: B },
        Row { name: "5 silent stale view, newer", incumbent_sounds: false, mine_sounds: false, saw_incumbent: false, mine_claim: 11, winner: B },
        Row { name: "5 silent stale view, older", incumbent_sounds: false, mine_sounds: false, saw_incumbent: false, mine_claim: 9, winner: A },
        Row { name: "5 silent stale view, tied", incumbent_sounds: false, mine_sounds: false, saw_incumbent: false, mine_claim: 10, winner: A },
    ];
    for row in rows {
        let mut world = World::default();
        world.open(A);
        world.open(B);
        world.submit(&save_for(A, 1, 0, 10, 12, row.incumbent_sounds), 12, clock(0, 0, 0));
        let latest = save_for(B, 1, u64::from(row.saw_incumbent), row.mine_claim, 15, row.mine_sounds);
        let answer = world.submit(&latest, 15, clock(0, 0, 0));
        assert_eq!(world.saves[&scope(B).device].entry.queue, *latest.write.payload.queue(), "{}", row.name);
        assert_eq!(world.owner, Some(scope(row.winner).device), "{}", row.name);
        let winner = &world.saves[&scope(row.winner).device].entry;
        let outcome = if row.winner == B {
            Outcome::Mine { claimed_at: winner.claimed_at, saved_at: winner.saved_at }
        } else {
            Outcome::Other { device: winner.device, claimed_at: winner.claimed_at, saved_at: winner.saved_at }
        };
        assert_eq!(answer.outcome, outcome, "{}", row.name);
        assert_eq!(answer.revision, if row.winner == A { 1 } else { 2 }, "{}", row.name);
    }
}

#[test]
fn a_lost_save_requests_one_fresh_queue_read() {
    let mut world = World::default();
    world.open(A);
    let sample = clock(0, 0, 0);
    world.submit(&save_for(A, 1, 0, 1, 2, true), 2, sample);
    let mut stream = Stream::new(scope(B));
    let request = save_for(B, 1, 1, 3, 3, false);
    stream.reserve(request.write.payload.clone()).unwrap();
    let answer = world.submit(&request, 3, sample);
    assert!(matches!(answer.outcome, Outcome::Other { device, .. } if device == scope(A).device));
    assert!(serde_json::to_vec(&answer).unwrap().len() < 420);

    // The winner refreshed before the queue read. Offer the current snapshot.
    world.submit(&save_for(A, 2, 1, 1, 4, true), 4, sample);
    assert_eq!(answer.finish_reservation(&mut stream), Some(AfterSave::ReadQueue));
    let view = world.view(4);
    assert!(view.revision > answer.revision);
    let here = SharingHere { device: scope(B).device, ownership: Ownership::Empty,
        sounding: false, queue: None, dismissed_through: 0 };
    assert!(matches!(sharing_look(&view, &here, sample, START + 4), SharingLook::TakeUp(_)));
    assert_eq!(answer.finish_reservation(&mut stream), None);

    let mut old = serde_json::to_value(&answer).unwrap();
    old["outcome"]["other"]["queue"] = serde_json::to_value(&view.authority.unwrap().queue).unwrap();
    assert!(SaveAnswer::read(serde_json::value::to_raw_value(&old).unwrap().as_ref()).is_err());
}

#[test]
fn three_devices_with_the_same_start_choose_by_queue_and_claim() {
    let mut world = World::default();
    world.open(A);
    world.open(B);
    world.submit(&save_for(A, 1, 0, 1, 2, true), 2, clock(0, 0, 0));
    world.submit(&save_for(B, 1, 1, 3, 3, false), 3, clock(0, 0, 0));
    let view = world.view(3);
    let here = SharingHere {
        device: scope(C).device, ownership: Ownership::Own { claimed_at: START },
        sounding: false, queue: Some(&queue("cedar", 0)), dismissed_through: 0,
    };
    let SharingLook::Continue(offer) = sharing_look(&view, &here, clock(0, 0, 0), START + 3) else {
        panic!("the same start with a different tail must be offered");
    };
    assert_eq!((offer.authority.device, offer.authority.queue.index(), offer.sound), (scope(A).device, 1, Sound::Now));
    let empty = SharingHere { ownership: Ownership::Empty, queue: None, ..here };
    assert!(matches!(sharing_look(&view, &empty, clock(0, 0, 0), START + 3), SharingLook::TakeUp(_)));
    let already = SharingHere { dismissed_through: offer.revision, ..here };
    assert_eq!(sharing_look(&view, &already, clock(0, 0, 0), START + 3), SharingLook::Nothing);

    // A queue handed to another device, or taken up from one and left alone, is not the
    // person's own: a newer one takes its place, and the one it already has does not.
    for (ownership, taken_up) in [
        (Ownership::HandedOn { claimed_at: START }, true),
        (Ownership::HandedOn { claimed_at: START + 2 }, false),
        (Ownership::Following { revision: offer.revision - 1, claimed_at: START }, true),
        (Ownership::Following { revision: offer.revision, claimed_at: START }, false),
    ] {
        let left_alone = SharingHere { ownership, ..here };
        let look = sharing_look(&view, &left_alone, clock(0, 0, 0), START + 3);
        assert_eq!(matches!(look, SharingLook::TakeUp(_)), taken_up, "{ownership:?}: {look:?}");
        assert_eq!(look == SharingLook::Nothing, !taken_up, "{ownership:?}: {look:?}");
    }

    world.submit(&save_for(B, 2, 1, 3, 5, true), 5, clock(0, 0, 0));
    assert_eq!(world.owner, Some(scope(B).device));
    assert_eq!(world.saves[&scope(A).device].sound(Some(place(A)), START + 5), Sound::Now);
    world.submit(&save_for(C, 1, 2, 3, 6, true), 6, clock(0, 0, 0));
    assert_eq!(world.owner, Some(scope(B).device));
}

#[test]
fn a_third_sounding_device_competes_with_a_non_authoritative_live_queue() {
    let mut world = World::default();
    for device in [A, B, C] { world.open(device); }
    world.submit(&save_for(A, 1, 0, 10, 10, true), 10, clock(0, 0, 0));
    world.submit(&save_for(B, 1, 0, 8, 11, true), 11, clock(0, 0, 0));
    world.close(A);
    assert_eq!(world.view(12).sound, Sound::WasSounding);
    let result = world.submit(&save_for(C, 1, 1, 7, 12, true), 12, clock(0, 0, 0));
    assert_eq!(winning(&result), scope(B).device);
    assert_eq!(world.view(12).sound, Sound::Now);
}

#[test]
fn close_or_ninety_seconds_of_silence_releases_sound_but_keeps_the_say() {
    for close in [true, false] {
        let mut world = World::default();
        for device in [A, B, C] { world.open(device); }
        world.submit(&save_for(A, 1, 0, 1, 2, true), 2, clock(0, 0, 0));
        // At 89 seconds silence a new quiet queue still loses.
        world.submit(&save_for(B, 1, 1, 90, 91, false), 91, clock(0, 0, 0));
        assert_eq!(world.view(91).sound, Sound::Now);
        if close {
            world.close(A);
            world.places.insert(scope(A).device, place(14)); // replacement is not the old place
        }
        let at = if close { 91 } else { 92 };
        let before = world.view(at);
        assert_eq!((before.revision, before.sound), (1, Sound::WasSounding));
        assert_eq!(before.authority.unwrap().device, scope(A).device);
        world.submit(&save_for(C, 1, 0, 91, at, false), at, clock(0, 0, 0));
        assert_eq!(world.owner, Some(scope(C).device));
    }
}

#[test]
fn a_slow_save_cannot_come_back_with_a_fresh_send_clock() {
    let mut world = World::default();
    world.open(A);
    world.open(B);
    world.submit(&save_for(A, 1, 0, 1, 2, true), 2, clock(0, 0, 0));
    let mut held = save_for(B, 1, 1, 10, 10, true);
    let digest = held.write.identity().unwrap();
    held.sent_at = START + 41;
    assert_eq!(held.write.identity().unwrap(), digest);
    let late = world.submit(&held, 41, clock(0, 0, 0));
    assert_eq!(late.outcome, Outcome::Refused(Refused::Late));
    assert_eq!((world.revision, world.saves.len()), (1, 1));

    let accepted = world.submit(&save_for(C, 1, 1, 11, 11, false), 41, clock(0, 0, 0));
    assert_eq!(winning(&accepted), scope(A).device);
    assert_eq!(world.saves.len(), 2);
}

#[test]
fn skew_and_stale_or_uncertain_samples_refuse_saves_and_offers() {
    let mut world = World::default();
    world.submit(&save_for(A, 1, 0, 1, 2, false), 2, clock(0, 0, 0));
    let save_request = save_for(B, 1, 1, 2, 3, false);
    for bad in [clock(-301, -301, 0), clock(301, 301, 0), clock(-31, 0, 0),
        clock(-301, -299, 0), clock(0, 0, 301), None] {
        let refusal = world.submit(&save_request, 3, bad);
        assert_eq!((refusal.revision, refusal.outcome), (1, Outcome::Refused(Refused::Clock)));
        let here = SharingHere { device: scope(C).device, ownership: Ownership::Empty,
            sounding: false, queue: None, dismissed_through: 0 };
        assert_eq!(sharing_look(&world.view(3), &here, bad, START + 3), SharingLook::Nothing);
    }
    assert_eq!(world.saves.len(), 1);
    assert_eq!(ClockSample::measured(START + 300, START, START + 300), ClockSample::new(-300, -300));
    assert_eq!(ClockSample::measured(START - 300, START, START - 300), ClockSample::new(300, 300));
    assert!(read(world.state(), START + 3, |_| None).current.authority.is_some());
}

#[test]
fn compares_claims_on_the_backend_clock_and_keeps_overlapping_claims_tied() {
    let mut world = World::default();
    world.open(A);
    world.open(B);
    world.submit(&save_for(A, 1, 0, 100, 101, true), 11, clock(-91, -90, 0));
    let a = world.view(11).authority.unwrap();
    assert_eq!(a.claimed_at, TimeRange { earliest: START + 9, latest: START + 10 });
    world.submit(&save_for(B, 1, 0, 8, 10, true), 13, clock(1, 3, 0));
    assert_eq!(world.owner, Some(scope(A).device));
    world.submit(&save_for(B, 2, 0, 10, 13, true), 16, clock(1, 3, 0));
    assert_eq!(world.owner, Some(scope(B).device));
}

#[test]
fn sounding_http_and_placed_devices_compare_claims_and_can_share_offers() {
    let mut world = World::default();
    world.open(A);
    world.submit(&save_for(A, 1, 0, 2, 3, true), 3, clock(0, 0, 0));
    let offline_line = Capture::new(queue("birch", 555), 1, START + 1, START + 4, true, None).unwrap();
    let answer = world.submit(&request(B, 1, offline_line), 4, clock(0, 0, 0));
    assert_eq!(winning(&answer), scope(A).device);
    assert_eq!(world.saves[&scope(B).device].sound_evidence, SoundEvidence::Http);
    assert_eq!(world.saves[&scope(B).device].sound(None, START + 4), Sound::Now);
    world.close(A);
    let answer = world.submit(&save_for(B, 2, 1, 4, 5, false), 5, clock(0, 0, 0));
    assert_eq!(winning(&answer), scope(B).device);
    let here = SharingHere { device: scope(C).device, ownership: Ownership::Own { claimed_at: START + 3 },
        sounding: false, queue: None, dismissed_through: 0 };
    let view = world.view(5);
    assert!(matches!(sharing_look(&view, &here, clock(0, 0, 0), START + 5),
        SharingLook::Continue(Offered { sound: Sound::Unknown, .. })));
}

#[test]
fn old_place_capture_cannot_lend_sound_to_a_replacement() {
    let mut world = World::default();
    world.open(A);
    world.submit(&save_for(A, 1, 0, 1, 2, true), 2, clock(0, 0, 0));
    world.places.insert(scope(B).device, place(12));
    let result = world.submit(&save_for(B, 1, 1, 2, 3, true), 3, clock(0, 0, 0));
    assert_eq!(winning(&result), scope(A).device);
    assert_eq!(world.saves[&scope(B).device].sound_evidence, SoundEvidence::Unknown);
    let without_place = Capture::new(queue("birch", 555), 1, START + 3, START + 4, true, None).unwrap();
    let result = world.submit(&request(B, 2, without_place), 4, clock(0, 0, 0));
    assert_eq!(winning(&result), scope(A).device);
    assert_eq!(world.saves[&scope(B).device].sound_evidence, SoundEvidence::Unknown);
}

#[test]
fn property_duplicate_replay_and_passive_restore_never_take_the_say() {
    for device in [A, B, C] {
        for later in [0, 30, 89, 90, 301, write::RECEIPT_SECONDS as i64] {
            for connected in [false, true] {
                let mut world = World::default();
                if connected { world.open(device); }
                let mut ways = Ways::default();
                let mut claim = QueueClaim::default();
                claim.chose(ways.touch(Who::Here, What::Playing), START + 1, 0);
                let captured = claim.capture(queue("grove", 12), START + 1, connected,
                    connected.then(|| place(device))).unwrap().unwrap();
                let request = request(device, 2, captured);
                let answer = world.submit(&request, 1, clock(0, 0, 0));
                let receipt = StoredReceipt { identity: answer.identity, committed_at: (START + 1) as u64, outcome: answer };
                let other = if device == A { C } else { A };
                let authority = world.submit(&save_for(other, 1, 1, 2, 2, false), 2, clock(0, 0, 0));
                let before = world.view(2 + later);
                let turn = || SaveTurn {
                    state: world.state(), candidates: &[], current_place: &|_| panic!("replay consulted the registry"),
                    received_at: START + 2 + later, now: START + 2 + later,
                };
                let replay = save(&request, request.write.scope, 2, Some(&receipt), turn()).unwrap();
                if later >= write::RECEIPT_SECONDS as i64 {
                    assert!(matches!(replay, SaveDecision::Rejected(SaveAnswer {
                        floor: 2, outcome: Outcome::Refused(Refused::TooOld), ..
                    })));
                } else {
                    assert_eq!(replay, SaveDecision::Previous(&receipt.outcome));
                }
                assert!(matches!(save(&request, request.write.scope, 9, None, turn()).unwrap(),
                    SaveDecision::Rejected(SaveAnswer { floor: 9, outcome: Outcome::Refused(Refused::TooOld), .. })));
                assert_eq!(world.view(2 + later), before);
                if !connected { assert_eq!(before.revision, authority.revision); }
                if connected && later >= SOUND_FOR {
                    assert_eq!(before.sound, Sound::WasSounding);
                }

                // The file still restores protection of the person's own queue.
                // It cannot restore the runtime claim, even when it restores sound.
                let mut restored = QueueClaim::default();
                restored.chose(ways.touch(Who::Nobody, What::Playing), START + 2 + later, 0);
                assert_eq!(restored.capture(queue("grove", 12), START + 2 + later,
                    connected, connected.then(|| place(device))), Ok(None));
            }
        }
    }
}

#[test]
fn a_new_opportunity_captures_current_position_with_a_fresh_number() {
    let mut stream = Stream::new(scope(A));
    let mut ways = Ways::default();
    let mut claim = QueueClaim::default();
    claim.chose(ways.touch(Who::Here, What::Playing), START, 0);
    let first = claim.capture(queue("ash", 5), START + 1, false, None).unwrap().unwrap();
    let first = stream.reserve(first).unwrap();
    let first_id = first.identity().unwrap();
    let second = claim.capture(queue("ash", 13_000), START + 5, false, None).unwrap().unwrap();
    assert_eq!(stream.reserve(second.clone()), Err(write::IssueError::Occupied));
    assert!(stream.retire(first_id));
    let second = stream.reserve(second).unwrap();
    assert_eq!((second.number.get(), second.payload.captured_at(), second.payload.queue().position_ms()), (2, START + 5, 13_000));
    claim.clear();
    assert_eq!(claim.capture(queue("ash", 13_000), START + 5, false, None), Ok(None));
}

#[test]
fn saved_window_preserves_repeated_start_queued_boundary_and_context() {
    let songs: Vec<_> = (0..1_000).map(|n| Song {
        id: if [88, 100].contains(&n) { "dawn".into() } else { format!("t{n}") },
        radio_url: if [80, 101].contains(&n) { "http://station.invalid".into() } else { String::new() },
        ..Song::default()
    }).collect();
    let refs: Vec<_> = songs.iter().collect();
    let window = saved_window(&refs, 100, 12.5, 4, "Lantern Walk").unwrap().unwrap();
    assert_eq!((window.ids().len(), window.index(), window.current(), window.position_ms(), window.queued(), window.context()),
        (498, 49, "dawn", 12_500, 3, "Lantern Walk"));
    assert_eq!(window.ids().first().unwrap(), "t50");
    assert_eq!(window.ids().last().unwrap(), "t549");
    assert_eq!(window.ids()[37], "dawn");
    // Near the start there are fewer than fifty before it, and as many from it as ever: 453
    // places here, less the two that are no songs.
    let early = saved_window(&refs, 3, 0.0, 0, "").unwrap().unwrap();
    assert_eq!((early.ids().len(), early.index(), early.current()), (451, 3, "t3"));
    assert_eq!(early.ids().first().unwrap(), "t0");
    assert_eq!(early.ids().last().unwrap(), "t452");
    assert_eq!(saved_window(&refs, 101, 0.0, 0, ""), Ok(None));
    assert_eq!(saved_window(&refs, refs.len(), 0.0, 0, ""), Ok(None));
    let immediate: Vec<_> = refs.iter().map(|s| s.id.clone()).collect();
    assert_eq!(Adopt::fitted(&immediate, 100, 4, 12.5, "Lantern Walk").unwrap().0.songs.len(), 1_000);
}

#[test]
fn cached_pickup_falls_forward_only_when_the_exact_start_cannot_play() {
    let queue = Queue::new(["dawn", "dawn", "birch", "cedar", "bay"].map(str::to_owned).to_vec(),
        "dawn".into(), 1, 25_000, 2, "Lantern Walk".into()).unwrap();
    let song = |id: &str| Song { id: id.into(), duration: 26, ..Song::default() };
    let (first, start, cedar, bay) = (song("dawn"), song("dawn"), song("cedar"), song("bay"));
    let fallback = pickup(&queue, &[Some(&first), None, None, Some(&cedar), Some(&bay)]).unwrap();
    assert_eq!((fallback.index, fallback.songs[fallback.index].id.as_str(), fallback.position, fallback.queued),
        (1, "cedar", 0.0, 0));
    assert!(pickup(&queue, &[Some(&first), None, None, None, None]).is_none());
    let resolved = [None, Some(&start), None, Some(&cedar), Some(&bay)];
    let picked = pickup(&queue, &resolved).unwrap();
    assert_eq!((picked.index, picked.position, picked.queued, picked.context), (0, 0.0, 1, "Lantern Walk"));
    assert_eq!(picked.songs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["dawn", "cedar", "bay"]);
}

/// LEFT-PLACE (a pin, true before the apps' change): the last save a host makes as it leaves
/// (its claim already stored, not sounding, naming no place) is stored over its own earlier
/// save, and a reader picks it up at that place exactly, however long after: nothing is added
/// for the time since. It takes nothing from a device that claimed later and plays.
#[test]
fn a_hosts_last_save_as_it_leaves_is_picked_up_at_its_place_unchanged() {
    let mut world = World::default();
    world.open(A);
    let mut ways = Ways::default();
    let mut host = QueueClaim::default();
    host.chose(ways.touch(Who::Here, What::Playing), START + 1, 0);
    let tick = host.capture(queue("ash", 15_000), START + 10, true, Some(place(A))).unwrap().unwrap();
    assert_eq!(winning(&world.submit(&request(A, 1, tick.clone()), 10, clock(0, 0, 0))), scope(A).device);
    assert!(host.stored(&tick));
    // 44 s later the host leaves while playing: its place now, not sounding, under the same claim.
    let last = host.capture(queue("ash", 59_000), START + 54, false, None).unwrap().unwrap();
    let answer = world.submit(&request(A, 2, last), 54, clock(0, 0, 0));
    assert_eq!(winning(&answer), scope(A).device);
    world.close(A);
    let song = |id: &str| Song { id: id.into(), duration: 240, ..Song::default() };
    let (dawn, ash) = (song("dawn"), song("ash"));
    for later in [55, 120, 3_600] {
        let view = world.view(later);
        let authority = view.authority.as_ref().unwrap();
        assert_eq!((authority.device, authority.queue.position_ms()), (scope(A).device, 59_000), "{later}");
        let picked = pickup(&authority.queue, &[Some(&dawn), Some(&dawn), Some(&ash)]).unwrap();
        assert_eq!((picked.index, picked.position), (1, 59.0), "read {later} s on");
    }
    // A device that claimed after it and plays keeps the say against a later save from it.
    world.open(B);
    world.submit(&save_for(B, 1, answer.revision, 60, 60, true), 60, clock(0, 0, 0));
    let again = host.capture(queue("ash", 61_000), START + 61, false, None).unwrap().unwrap();
    assert_eq!(winning(&world.submit(&request(A, 3, again), 61, clock(0, 0, 0))), scope(B).device);
}

#[test]
fn viewing_a_queue_translates_claims_and_handles_repeated_start_exactly() {
    let mut world = World::default();
    world.submit(&save_for(A, 1, 0, 10, 10, false), 10, clock(0, 0, 0));
    let view = world.view(10);
    let exact = queue("ash", 10_000);
    let first = Queue::new(exact.ids().into(), "dawn".into(), 0, 10_000, 1, "Lantern Walk".into()).unwrap();
    let here = SharingHere { device: scope(B).device, ownership: Ownership::Own { claimed_at: START - 6 },
        sounding: true, queue: Some(&exact), dismissed_through: 0 };
    assert_eq!(sharing_look(&view, &here, clock(10, 15, 0), START), SharingLook::Nothing);
    let here = SharingHere { queue: Some(&first), ..here };
    let SharingLook::Continue(offer) = sharing_look(&view, &here, clock(10, 15, 0), START) else { panic!("different occurrence") };
    assert_eq!(offer.claimed_at, TimeRange { earliest: START - 5, latest: START });
    let here = SharingHere { sounding: false, ownership: Ownership::Own { claimed_at: START - 5 }, ..here };
    assert_eq!(sharing_look(&view, &here, clock(10, 15, 0), START), SharingLook::Nothing);
}

#[test]
fn exact_fixture_bytes_digest_and_typed_requests_and_replies() {
    let parsed = wire::read::<Capture>(FIXTURE).unwrap();
    assert_eq!(parsed.canonical().unwrap(), FIXTURE);
    let bytes = include_bytes!("../../../tests/fixtures/queue/queue-save.json");
    let request = wire::read::<SaveRequest>(bytes).unwrap();
    assert_eq!(wire::encode(&request).unwrap().bytes(), bytes);
    assert_eq!(parsed, request.write.payload);
    let digest: String = request.write.identity().unwrap().digest.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(digest, include_str!("../../../tests/fixtures/queue/saved.sha256").trim());
    let read = include_bytes!("../../../tests/fixtures/queue/queue-read.json");
    assert_eq!(wire::encode(&wire::read::<ReadRequest>(read).unwrap()).unwrap().bytes(), read);

    macro_rules! reply {
        ($ty:ty, $file:literal) => {{
            let bytes = include_bytes!(concat!("../../../tests/fixtures/queue/", $file));
            let reply = account::read_reply::<$ty>(200, bytes).unwrap();
            assert_eq!(wire::encode(&reply).unwrap().bytes(), bytes);
        }};
    }
    reply!(SaveAnswer, "queue-save-done.json");
    reply!(SaveAnswer, "queue-save-other-done.json");
    reply!(ReadAnswer, "queue-read-done.json");
}

#[test]
fn changing_any_semantic_field_changes_the_identity() {
    let request = wire::read::<SaveRequest>(include_bytes!("../../../tests/fixtures/queue/queue-save.json")).unwrap();
    let original = request.write.identity().unwrap();
    let base: serde_json::Value = serde_json::from_slice(FIXTURE).unwrap();
    for (path, replacement) in [
        ("/queue/ids/2", serde_json::json!("bay")), ("/queue/index", serde_json::json!(0)),
        ("/queue/position_ms", serde_json::json!(32)), ("/queue/queued", serde_json::json!(0)),
        ("/queue/context", serde_json::json!("Maple")),
        ("/observed_revision", serde_json::json!(9)), ("/claimed_at", serde_json::json!(START - 1)),
        ("/captured_at", serde_json::json!(START + 1)), ("/place", serde_json::Value::Null),
        ("/sounding", serde_json::json!(false)),
    ] {
        let mut input = base.clone();
        *input.pointer_mut(path).unwrap() = replacement;
        if path == "/sounding" { input["place"] = serde_json::Value::Null; }
        let payload = wire::read::<Capture>(&serde_json::to_vec(&input).unwrap()).unwrap();
        let changed = Numbered { payload, ..request.write.clone() }.identity().unwrap();
        assert_ne!(changed, original, "{path}");
    }
}

#[test]
fn maximum_saved_queue_fits_and_bad_shapes_fail_closed() {
    let id = crate::ids::samples::longest(1);
    let all = vec![id.clone(); QUEUE_BEHIND + QUEUE_AHEAD];
    let queue = Queue::new(all.clone(), id.clone(), QUEUE_BEHIND, u64::MAX, QUEUE_AHEAD - 1,
        "𐂂".repeat(MAX_CONTEXT_CHARS)).unwrap();
    let payload = Capture::new(queue, u64::MAX, START, START + 1, true, Some(place(A))).unwrap();
    let good = request(A, u64::MAX, payload);
    let bytes = wire::encode(&good).unwrap();
    assert_eq!(wire::read::<SaveRequest>(bytes.bytes()), Ok(good));
    assert!(Queue::new(all.clone(), id.clone(), 49, 0, 0, "".into()).is_err());
    assert!(Queue::new(all.clone(), id.clone(), 51, 0, 0, "".into()).is_err());
    assert!(Queue::new(all, id, 50, 0, QUEUE_AHEAD, "".into()).is_err());
    assert!(Queue::new(vec!["dawn".into()], "birch".into(), 0, 0, 0, "".into()).is_err());
    assert!(wire::read::<Capture>(&vec![0; SAVE_BYTES + 1]).is_err());
    let fixture = std::str::from_utf8(FIXTURE).unwrap();
    for malformed in [
        fixture.replace("\"sounding\":true", "\"sounding\":true,\"sounding\":true"),
        fixture.replace("\"sounding\":true", "\"sounding\":false"),
        fixture.replace("\"position_ms\":12500", "\"position_ms\":12500.0"),
        fixture.replace("\"claimed_at\":1700000000", "\"claimed_at\":1700000010"),
        fixture.replace("\"observed_revision\":7", "\"observed_revision\":7,\"extra\":0"),
    ] {
        assert_eq!(wire::read::<Capture>(malformed.as_bytes()), Err(BadMessage::Form));
    }
}

#[test]
fn an_explicit_clock_refusal_keeps_its_answer_after_a_fresh_sample() {
    let mut stream = Stream::new(scope(A));
    let mut claim = QueueClaim::default();
    let mut ways = Ways::default();
    claim.chose(ways.touch(Who::Here, What::Playing), START, 0);
    let capture = claim.capture(queue("ash", 5), START + 1, false, None).unwrap().unwrap();
    let pending = stream.reserve(capture).unwrap();
    let mut request = request(A, pending.number.get(), pending.payload);
    let turn = || SaveTurn {
        state: State::default(), candidates: &[], current_place: &|_| None,
        received_at: START + 2, now: START + 2,
    };
    let SaveDecision::New { answer, store: None, authority_changed: false } =
        save(&request, scope(A), 0, None, turn()).unwrap() else { panic!("clock refusal") };
    assert_eq!(answer.outcome, Outcome::Refused(Refused::Clock));
    let receipt = StoredReceipt { identity: answer.identity, committed_at: (START + 2) as u64, outcome: answer };
    assert_eq!(receipt.outcome.floor, 1);
    request.clock = clock(0, 0, 0).map(Into::into);
    assert_eq!(request.write.identity().unwrap(), receipt.identity);
    assert_eq!(save(&request, scope(A), 3, Some(&receipt), turn()).unwrap(),
        SaveDecision::Previous(&receipt.outcome));
    assert_eq!(receipt.outcome.finish_reservation(&mut stream), Some(AfterSave::Refused));
    let capture = claim.capture(queue("ash", 9), START + 2, false, None).unwrap().unwrap();
    let fresh = stream.reserve(capture).unwrap();
    assert_eq!(fresh.number.get(), 2);
    assert_eq!(fresh.payload.queue().position_ms(), 9);
}

#[test]
fn mismatched_authenticated_scope_and_reuse_cannot_reach_the_sound_rule() {
    let original = save_for(A, 1, 0, 1, 2, true);
    let mut world = World::default();
    world.open(A);
    let answer = world.submit(&original, 2, clock(0, 0, 0));
    let receipt = StoredReceipt { identity: answer.identity, committed_at: (START + 2) as u64, outcome: answer };
    let turn = || SaveTurn {
        state: world.state(), candidates: &[], current_place: &|_| panic!("consulted the registry"),
        received_at: START + 3, now: START + 3,
    };
    assert_eq!(save(&original, scope(B), 1, Some(&receipt), turn()), Err(BadMessage::Form));
    let changed = save_for(A, 1, 0, 1, 3, true);
    let decision = save(&changed, scope(A), 7, Some(&receipt), turn()).unwrap();
    let SaveDecision::Rejected(answer) = decision else { panic!("expected reuse refusal") };
    assert_eq!(answer.identity, changed.write.identity().unwrap());
    assert_eq!((answer.floor, answer.revision), (7, 1));
    assert_eq!(answer.outcome, Outcome::Refused(Refused::ConflictingReuse));
    assert_eq!(world.view(3).revision, 1);
}

#[test]
fn a_checked_write_answer_must_agree_with_the_signed_backend_account_and_restore() {
    let fixture = include_bytes!("../../../tests/fixtures/queue/queue-save-done.json");
    let wire: serde_json::Value = serde_json::from_slice(fixture).unwrap();
    for (name, replacement) in [
        ("backend", serde_json::json!("12121212121212121212121212121212")),
        ("account", serde_json::json!(8)),
        ("restore", serde_json::json!(3)),
    ] {
        let mut bad = wire.clone();
        bad["done"]["receipt"]["stamp"][name] = replacement;
        let bytes = serde_json::to_vec(&bad).unwrap();
        assert!(account::read_reply::<SaveAnswer>(200, &bytes).is_err(), "{name}");
    }
    let mut bad = wire;
    bad["done"]["result"]["floor"] = serde_json::json!(8);
    let bytes = serde_json::to_vec(&bad).unwrap();
    assert!(account::read_reply::<SaveAnswer>(200, &bytes).is_err());
}

#[test]
fn a_matching_number_refusal_repairs_the_shared_stream_before_recapture() {
    let mut stream = Stream::new(scope(A));
    let mut claim = QueueClaim::default();
    let mut ways = Ways::default();
    claim.chose(ways.touch(Who::Here, What::Playing), START, 0);
    let capture = claim.capture(queue("ash", 5), START + 1, false, None).unwrap().unwrap();
    let waiting = stream.reserve(capture).unwrap();
    let request = request(A, waiting.number.get(), waiting.payload);
    let turn = SaveTurn {
        state: State::default(), candidates: &[], current_place: &|_| panic!("consulted the registry"),
        received_at: START + 2, now: START + 2,
    };
    let SaveDecision::Rejected(answer) = save(&request, scope(A), 7, None, turn).unwrap() else {
        panic!("expected an expired numbered save");
    };
    let mut wrong = answer.clone();
    wrong.identity.scope = scope(B);
    assert_eq!(wrong.finish_reservation(&mut stream), None);
    assert_eq!(stream.high(), 1);

    assert_eq!(answer.finish_reservation(&mut stream), Some(AfterSave::Refused));
    assert_eq!(stream.high(), 7);
    let fresh = claim.capture(queue("ash", 15), START + 2, false, None).unwrap().unwrap();
    let fresh = stream.reserve(fresh).unwrap();
    assert_eq!((fresh.number.get(), fresh.payload.queue().position_ms()), (8, 15));
    assert_eq!(answer.finish_reservation(&mut stream), None);
}

#[test]
fn link_off_devices_share_using_the_clock_in_the_http_request() {
    let mut world = World::default();
    let request = save_for(A, 1, 0, 100, 101, false);
    let clock = ClockSample::measured(START + 98, START + 9, START + 99).unwrap();
    let mut body = serde_json::to_value(request).unwrap();
    body["clock"] = serde_json::json!({"min_offset":-90,"max_offset":-89,"age_seconds":3});
    let request = wire::read::<SaveRequest>(&serde_json::to_vec(&body).unwrap()).unwrap();
    let answer = world.submit_request(&request, 12);
    assert_eq!(winning(&answer), scope(A).device);
    let read_request = ReadRequest { head: request.head, clock: None };
    assert_eq!(wire::read::<ReadRequest>(wire::encode(&read_request).unwrap().bytes()).unwrap(), read_request);
    let view = world.view(12);
    let here = SharingHere { device: scope(B).device, ownership: Ownership::Empty,
        sounding: false, queue: None, dismissed_through: 0 };
    assert!(matches!(sharing_look(&view, &here, Some(ClockReading { sample: clock, age_seconds: 3 }),
        START + 102), SharingLook::TakeUp(_)));
}

#[test]
fn a_late_offline_choice_keeps_the_revision_seen_at_the_press() {
    let mut world = World { revision: 3, ..World::default() };
    let sample = clock(0, 0, 0);
    world.submit(&save_for(A, 1, 3, 80, 80, false), 80, sample);
    assert_eq!(world.revision, 4);
    let mut phone = QueueClaim::default();
    let mut ways = Ways::default();
    phone.chose(ways.touch(Who::Here, What::Playing), START + 100, world.revision);
    let held = phone.capture(queue("birch", 0), START + 100, false, None).unwrap().unwrap();
    world.submit(&save_for(A, 2, 4, 200, 200, false), 200, sample);
    let view = world.view(400);
    assert_eq!(view.revision, 5);
    let here = SharingHere { device: scope(B).device, ownership: Ownership::Own { claimed_at: START + 100 },
        sounding: false, queue: None, dismissed_through: 0 };
    assert!(matches!(sharing_look(&view, &here, sample, START + 400), SharingLook::Continue(_)));
    let refusal = world.submit(&request(B, 1, held), 400, sample);
    assert_eq!(refusal.outcome, Outcome::Refused(Refused::Late));
    let fresh = phone.capture(queue("birch", 0), START + 400, false, None).unwrap().unwrap();
    assert_eq!(fresh.observed_revision(), 4);
    let answer = world.submit(&request(B, 2, fresh), 400, sample);
    assert_eq!(winning(&answer), scope(A).device);
    assert_eq!(world.view(400).authority.unwrap().queue.ids().last().unwrap(), "ash");

    // An explicit Continue is a new press against the offered revision.
    phone.chose(ways.touch(Who::Here, What::Playing), START + 401, view.revision);
    let continued = phone.capture(queue("ash", 500), START + 401, false, None).unwrap().unwrap();
    assert_eq!(continued.observed_revision(), 5);
    assert_eq!(winning(&world.submit(&request(B, 3, continued), 401, sample)), scope(B).device);
}

#[test]
fn http_only_sound_protects_the_playing_pc_and_duplicates_do_not_refresh_it() {
    let mut world = World::default();
    let sample = clock(0, 0, 0);
    let sounding = |number, captured| request(A, number,
        Capture::new(queue("ash", 120), 0, START + 100, START + captured, true, None).unwrap());
    world.submit(&sounding(1, 100), 100, sample);
    let quiet = world.submit(&save_for(B, 1, 0, 105, 105, false), 105, sample);
    assert_eq!(winning(&quiet), scope(A).device);
    let view = world.view(105);
    let tablet = SharingHere { device: scope(C).device, ownership: Ownership::Empty,
        sounding: false, queue: None, dismissed_through: 0 };
    assert!(matches!(sharing_look(&view, &tablet, sample, START + 105),
        SharingLook::TakeUp(Offered { authority, sound: Sound::Now, .. }) if authority.device == scope(A).device));

    let refresh = sounding(2, 160);
    let saved = world.submit(&refresh, 160, sample);
    let receipt = StoredReceipt { identity: saved.identity, committed_at: (START + 160) as u64, outcome: saved };
    assert_eq!(world.view(249).sound, Sound::Now);
    let turn = SaveTurn { state: world.state(), candidates: &[],
        current_place: &|_| panic!("duplicate looked for live sound"),
        received_at: START + 249, now: START + 249 };
    assert_eq!(save(&refresh, scope(A), 2, Some(&receipt), turn).unwrap(), SaveDecision::Previous(&receipt.outcome));
    assert_eq!(world.view(250).sound, Sound::WasSounding);
    assert_eq!(world.view(250).authority.unwrap().device, scope(A).device);
    let new_quiet = world.submit(&save_for(B, 2, 0, 105, 250, false), 250, sample);
    assert_eq!(winning(&new_quiet), scope(B).device);
}

#[test]
fn car_choice_that_never_reached_the_server_is_saved_after_restart() {
    let mut world = World { revision: 3, ..World::default() };
    let sample = clock(0, 0, 0);
    world.submit(&save_for(A, 1, 3, 80, 80, false), 80, sample);
    let mut phone = QueueClaim::default();
    let mut ways = Ways::default();
    phone.chose(ways.touch(Who::Here, What::Playing), START + 100, world.revision);
    let album = queue("birch", 420);
    let choice = phone.capture(album.clone(), START + 100, false, None).unwrap().unwrap();
    let kept = wire::encode(&phone.pending().unwrap()).unwrap();
    assert_eq!(kept.bytes(), include_bytes!("../../../tests/fixtures/queue/pending-claim.json"));

    // The local file restores the unsaved choice beside the album after a kill.
    let pending = wire::read::<PendingClaim>(kept.bytes()).unwrap();
    let mut restarted = QueueClaim::resume(pending);
    restarted.chose(ways.touch(Who::Nobody, What::Playing), START + 400, world.revision);
    let restored = restarted.capture(album.clone(), START + 400, true, Some(place(B))).unwrap().unwrap();
    assert_eq!(restored.claimed_at(), choice.claimed_at());
    assert_eq!(restored.observed_revision(), choice.observed_revision());
    assert_eq!((restored.sounding(), restored.place()), (false, None));
    let answer = world.submit(&request(B, 1, restored.clone()), 400, sample);
    assert_eq!(winning(&answer), scope(B).device);
    assert!(restarted.stored(&restored));
    assert_eq!(restarted.pending(), None);

    let passive = QueueClaim::default();
    assert_eq!(passive.capture(album, START + 500, true, None), Ok(None));
    assert!(wire::read::<PendingClaim>(br#"{"claimed_at":0,"observed_revision":4}"#).is_err());
}

#[test]
fn periodic_sound_receipt_does_not_echo_the_requesters_queue() {
    let mut world = World::default();
    let ids: Vec<_> = (0..500).map(|n| format!("lantern-{n:03}-orchard-branch")).collect();
    let make_queue = |ids, position| Queue::new(ids, "lantern-050-orchard-branch".into(),
        50, position, 4, "Lantern Walk".into()).unwrap();
    for (number, captured, position_ms) in [(1, 100, 0), (2, 160, 12_500)] {
        let payload = Capture::new(make_queue(ids.clone(), position_ms), 0, START + 100,
            START + captured, true, None).unwrap();
        let answer = world.submit(&request(A, number, payload), captured, clock(0, 0, 0));
        assert!(matches!(answer.outcome, Outcome::Mine { .. }));
        let retained = serde_json::to_vec(&answer).unwrap();
        assert!(retained.len() < 400, "{} bytes per receipt", retained.len());
        assert_eq!(world.view(captured).authority.unwrap().queue.position_ms(), position_ms);
    }
}


#[test]
fn released_queue_markers_keep_their_ownership_after_upgrade() {
    assert_eq!(Ownership::from_released(START, None), Ownership::Own { claimed_at: START });
    assert_eq!(Ownership::from_released(START, Some(crate::handover::HANDED)), Ownership::HandedOn { claimed_at: START });
    assert_eq!(Ownership::from_released(START, Some("2026-11-28T20:12:00Z")),
        Ownership::Following { revision: 0, claimed_at: START });
}
