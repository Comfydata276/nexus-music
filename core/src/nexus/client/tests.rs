//! The specification: every sequence of section 6 (and the slice notes' C10), fed in as
//! events, with the things to do checked; and each finding of the review of `b620845`, as
//! the sequence that showed it. Made-up names and addresses only.

use super::*;
use crate::nexus::account::{Device, MusicSalt, MusicToken, Notice, Person, RefusedWithReceipt, SignOutSecret, SignedIn, Stamp, StampTag, Wait};
use crate::nexus::line;
use crate::nexus::proto::Hello;

const NEXUS: &str = "https://nexus.example.org";
const MUSIC: &str = "https://music.example.org/navidrome";
const EMAIL: &str = "ada@example.org";
const PASSWORD: &str = "a long enough password";
const SESSION: [u8; 32] = [0x5e; 32];
const SIGN_OUT_SECRET: [u8; 32] = [0x50; 32];
const SALT: [u8; 32] = [0x51; 32];
const START_MS: u64 = 1_800_000_000_000;
const DAY: u64 = 24 * 60 * 60 * 1000;
const ACCOUNT: u64 = 21;
const SESSION_ID: u64 = 70;

fn backend() -> BackendId {
    BackendId::from_bytes([7; 16])
}

fn stranger() -> BackendId {
    BackendId::from_bytes([9; 16])
}

fn account() -> AccountId {
    AccountId::new(ACCOUNT).unwrap()
}

fn app(kind: DeviceKind) -> App {
    App { version: Version { major: 0, minor: 41, patch: 0 }, kind, device_name: Name::new("Ada's phone").unwrap() }
}

fn token(count: u64) -> [u8; 16] {
    [0xa0 | (count as u8 & 0x0f); 16]
}

fn login(count: u64) -> MusicLogin {
    MusicLogin {
        address: account::MusicAddress::new(MUSIC).unwrap(),
        name: Name::new("ada").unwrap(),
        salt: MusicSalt::from_random(SALT),
        token: MusicToken::from_bytes(token(count)),
        count,
    }
}

fn receipt_full(backend: BackendId, who: AccountId, restore: u64, life: u64, count: u64) -> Receipt {
    Receipt { stamp: Stamp { backend, restore, account: who, life, change: 1, tag: StampTag::from_bytes([1; 32]) }, music_login_count: count }
}

fn receipt(count: u64) -> Receipt {
    receipt_full(backend(), account(), 1, 1, count)
}

fn person() -> Person {
    Person { id: account(), revision: 1, email: Email::new(EMAIL).unwrap(), name: Name::new("Ada").unwrap(), admin: false }
}

fn revoke() -> SignOutNote {
    SignOutNote { session: SessionId::new(SESSION_ID).unwrap(), secret: SignOutSecret::from_bytes(SIGN_OUT_SECRET) }
}

fn hello_from(id: BackendId, has: &[&str]) -> (u16, Vec<u8>) {
    (200, Hello::new(Version { major: 0, minor: 2, patch: 0 }, id, SPEAKS, has).unwrap().to_json().into_bytes())
}

fn hello() -> (u16, Vec<u8>) {
    hello_from(backend(), &["accounts"])
}

/// A reply, with the status account gives its kind.
fn reply<T: Serialize>(reply: Reply<T>) -> (u16, Vec<u8>) {
    (reply.status(), serde_json::to_vec(&reply).unwrap())
}

fn done<T: Serialize>(result: T, receipt: Receipt) -> (u16, Vec<u8>) {
    reply(Reply::Done { result, receipt })
}

fn refused(refusal: Refusal) -> (u16, Vec<u8>) {
    reply(Reply::<SignedOut>::Refused(refusal))
}

fn refused_stamped(refusal: Refusal, receipt: Receipt) -> (u16, Vec<u8>) {
    reply(Reply::<SignedOut>::RefusedWithReceipt(RefusedWithReceipt::new(refusal, receipt).unwrap()))
}

fn session_ended() -> (u16, Vec<u8>) {
    refused(Refusal::NotSignedIn(NotSignedIn::SessionEnded))
}

fn signed_in_as(count: u64, music: MusicLoginResult) -> (u16, Vec<u8>) {
    done(
        SignedIn {
            session: Session::from_bytes(SESSION),
            session_id: SessionId::new(SESSION_ID).unwrap(),
            sign_out: revoke(),
            person: person(),
            device: DeviceId::new(3).unwrap(),
            restore: 1,
            music,
            notice: Notice::new("What you play is recorded.").unwrap(),
        },
        receipt(count),
    )
}

fn signed_in_body(count: u64) -> (u16, Vec<u8>) {
    signed_in_as(count, MusicLoginResult::Login(login(count)))
}

fn music_body(count: u64) -> (u16, Vec<u8>) {
    done(MusicLoginResult::Login(login(count)), receipt(count))
}

fn devices_body(count: u64, devices: Vec<Device>) -> (u16, Vec<u8>) {
    done(DevicePage::new(devices, false).unwrap(), receipt(count))
}

fn device(id: u64, session: Option<u64>, this_device: bool) -> Device {
    Device {
        id: DeviceId::new(id).unwrap(),
        name: Name::new(&format!("Device {id}")).unwrap(),
        kind: DeviceKind::Pc,
        app_version: Version { major: 0, minor: 41, patch: 0 },
        last_seen_ms: START_MS - DAY,
        session: session.and_then(SessionId::new),
        this_device,
    }
}

fn this_device() -> Device {
    device(3, Some(SESSION_ID), true)
}

fn saved(count: u64) -> Saved {
    Saved {
        nexus: NEXUS.to_owned(),
        backend_id: backend().to_hex(),
        account: account(),
        email: EMAIL.to_owned(),
        name: "Ada".to_owned(),
        device: 3,
        restore: 1,
        life: 1,
        change: 1,
        notice: None,
        notice_version: 1,
        prior_notice_version: 0,
        session: Some(Session::from_bytes(SESSION)),
        sign_out: Some(revoke()),
        music: Some(login(count)),
    }
}

/// This device's secret, for the backend `saved` names.
fn our_key() -> DeviceKey {
    DeviceKey { secret: DeviceSecret::from_bytes([0xd5; 32]), backend_id: Some(backend().to_hex()) }
}

fn note_forget(session: u64) -> Forget {
    Forget::Note { backend_id: backend().to_hex(), session }
}

fn kept_signed_in(count: u64) -> Kept {
    Kept { device_secret: Some(our_key()), saved: Some(saved(count)), ..Kept::default() }
}

/// A device under test: the machine, the clock, and every thing it was told to do.
struct Rig {
    client: Client,
    kind: DeviceKind,
    now: u64,
    /// Everything ever given back, as JSON, in order.
    log: Vec<String>,
    shown: Option<Shown>,
    /// The generation the player was last handed a login under.
    handed: u64,
    /// C37: our server answers the check owed after a failure at once (these tests are about
    /// other things, with the server ours and up); C37's own tests turn it off and answer,
    /// fail or hold that check by hand.
    confirm: bool,
    /// How far the wall clock (`Given::now_ms`) is from the line's (`now`): none but in tests of
    /// the two clocks apart (C61 F3).
    wall_skew: i64,
}

impl Rig {
    fn new(kind: DeviceKind) -> Rig {
        Rig { client: Client::default(), kind, now: START_MS, log: Vec::new(), shown: None, handed: 0, confirm: true, wall_skew: 0 }
    }

    fn given(&self) -> Given {
        Given { now_ms: self.now.saturating_add_signed(self.wall_skew), local_offset_minutes: 600, random: Some(Random::new([0x42; 32])) }
    }

    fn take(&mut self, mut out: Vec<Do>) -> Vec<Do> {
        for thing in &out {
            self.log.push(serde_json::to_string(thing).unwrap());
            match thing {
                Do::Show(shown) => self.shown = Some(shown.clone()),
                Do::Hand(Hand::Login { generation, .. }) => self.handed = *generation,
                _ => {}
            }
        }
        if self.confirm {
            // The check owed after a failure, or one asked for something held at its origin (a
            // sign-out's telling, M1): answered by that origin's own backend.
            let owed = |client: &Client, id: u64| -> Option<BackendId> {
                let live = client.live.as_ref()?;
                let Purpose::Verify { origin } = &live.flight.iter().find(|flight| flight.id == id)?.what else { return None };
                let held_tell = live.flight.iter().find_map(|flight| match (&flight.held, &flight.what) {
                    (Some((at, _)), Purpose::Tell { backend, .. }) if at == origin => Some(*backend),
                    _ => None,
                });
                let saved = live.saved.as_ref().filter(|saved| saved.nexus == *origin).and_then(|saved| BackendId::from_hex(&saved.backend_id));
                let held_here = live.flight.iter().any(|flight| flight.held.as_ref().is_some_and(|(at, _)| at == origin));
                let ending_note = client.origins.get(origin).and_then(|state| match &state.ending {
                    Some(Ending::Note { backend, .. }) => Some(*backend),
                    _ => None,
                });
                held_tell.or(ending_note).or(saved.filter(|id| (client.seen(origin) == Some(*id) && !client.active_confirmed()) || held_here))
            };
            if let Some((ask, ours)) = out.iter().find_map(|thing| match thing { Do::Ask(ask) => owed(&self.client, ask.id).map(|ours| (ask.id, ours)), _ => None }) {
                out.retain(|thing| !matches!(thing, Do::Ask(asked) if asked.id == ask));
                // That backend, saying what it said before (accounts; linking and the stats if
                // it offered them).
                let mut has = vec!["accounts"];
                if self.client.line_supported() {
                    has.push(proto::HAS_LIVE);
                }
                if self.client.stats_overview_supported() {
                    has.push(crate::nexus::events::stats::CAPABILITY);
                }
                let hello = Hello::new(Version::parse("0.2.0").unwrap(), ours, SPEAKS, &has).unwrap();
                let hello = match self.client.active_origin().and_then(|at| self.client.default_at(at)).flatten() {
                    Some(enabled) => hello.with_diagnostics_default(enabled),
                    None => hello,
                };
                let (status, body) = (200, hello.to_json().into_bytes());
                let given = self.given();
                let more = self.client.happened(Happened::Answered { ask, status, body: AnswerBody::new(body) }, &given);
                out.extend(self.take(more));
            }
        }
        out
    }

    fn start(&mut self, kept: Kept) -> Vec<Do> {
        let given = self.given();
        let out = self.client.start(app(self.kind), kept, &given);
        let confirm = std::mem::replace(&mut self.confirm, false);
        let out = self.take(out);
        self.confirm = confirm;
        out
    }

    /// Starts, and answers the `hello` asked before anything secret: gives back what that
    /// answer brought (the session's check, renewals, notes).
    fn start_verified(&mut self, kept: Kept) -> Vec<Do> {
        let out = self.start(kept);
        let verify = ask_to(&out, proto::HELLO).id;
        self.reply(verify, hello())
    }

    fn happen(&mut self, event: Happened) -> Vec<Do> {
        if self.confirm {
            self.client.advance_line_clock(self.client.line_clock() + HELLO_FLOOR_MS);
        }
        let given = self.given();
        let out = self.client.happened(event, &given);
        self.take(out)
    }

    fn pace(&mut self, mut out: Vec<Do>) -> Vec<Do> {
        if !asks(&out).iter().any(|ask| ask.url.ends_with(proto::HELLO)) {
            let now = self.client.line_clock().saturating_add(HELLO_FLOOR_MS);
            let update = self.client.happened_with_line(Happened::Wake, now, &self.given());
            out.extend(self.take(update.things));
        }
        out
    }

    fn press(&mut self, press: Press) -> Vec<Do> {
        self.happen(Happened::Pressed(press))
    }

    /// As the apps drive it: with the line's clock (the rig's time), so the session's re-check
    /// runs (C29, C32).
    fn happen_lined(&mut self, event: Happened) -> Vec<Do> {
        let given = self.given();
        let update = self.client.happened_with_line(event, self.now, &given);
        self.take(update.things)
    }

    fn reply(&mut self, ask: u64, (status, body): (u16, Vec<u8>)) -> Vec<Do> {
        self.happen(Happened::Answered { ask, status, body: AnswerBody::new(body) })
    }

    fn fail(&mut self, ask: u64, how: How) -> Vec<Do> {
        self.happen(Happened::Failed { ask, failure: Failure { how, inside: None, permission: None } })
    }

    fn refuse(&mut self, count: u64) -> Vec<Do> {
        let generation = self.handed;
        self.happen(Happened::MusicRefused { count, generation })
    }

    fn sign_in_press(&mut self) -> Vec<Do> {
        self.press(sign_in("nexus.example.org", EMAIL))
    }

    /// A whole sign-in, answered: gives back the last answer's things to do.
    fn sign_in(&mut self, count: u64) -> Vec<Do> {
        let mut out = self.sign_in_press();
        for _ in 0..2 {
            if !asks(&out).is_empty() { break; }
            out = self.pace(out);
        }
        let hello_ask = only_ask(&out).id;
        let out = self.reply(hello_ask, hello());
        let sign_in = only_ask(&out).id;
        self.reply(sign_in, signed_in_body(count))
    }

    fn shown(&self) -> &Shown {
        self.shown.as_ref().unwrap()
    }
}

fn sign_in(address: &str, email: &str) -> Press {
    Press::SignIn { address: address.to_owned(), email: email.to_owned(), password: Typed::new(PASSWORD), look: Look::default() }
}


fn asks(out: &[Do]) -> Vec<&Ask> {
    out.iter()
        .filter_map(|thing| match thing {
            Do::Ask(ask) => Some(ask),
            _ => None,
        })
        .collect()
}

fn only_ask(out: &[Do]) -> &Ask {
    let found = asks(out);
    assert_eq!(found.len(), 1, "one ask, in {out:?}");
    found[0]
}

fn ask_to<'a>(out: &'a [Do], path: &str) -> &'a Ask {
    asks(out).into_iter().find(|ask| ask.url.ends_with(path)).unwrap_or_else(|| panic!("an ask to {path} in {out:?}"))
}

fn asks_to(out: &[Do], path: &str) -> usize {
    asks(out).iter().filter(|ask| ask.url.ends_with(path)).count()
}

fn handed(out: &[Do]) -> Vec<&Hand> {
    out.iter()
        .filter_map(|thing| match thing {
            Do::Hand(hand) => Some(hand),
            _ => None,
        })
        .collect()
}

fn forgets(out: &[Do]) -> Vec<Forget> {
    out.iter()
        .filter_map(|thing| match thing {
            Do::Forget(forget) => Some(forget.clone()),
            _ => None,
        })
        .collect()
}

fn kept_saved(out: &[Do]) -> Vec<&Saved> {
    out.iter()
        .filter_map(|thing| match thing {
            Do::Keep(Keep::Saved(saved)) => Some(saved),
            _ => None,
        })
        .collect()
}

fn kept_note(out: &[Do]) -> Option<Note> {
    out.iter().find_map(|thing| match thing {
        Do::Keep(Keep::Note(note)) => Some(note.copy()),
        _ => None,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn body_of(ask: &Ask) -> serde_json::Value {
    serde_json::from_str(ask.body.as_ref().unwrap().expose()).unwrap()
}

/// Signed in, the session's check answered at this count.
fn running(count: u64) -> Rig {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(count));
    let check = only_ask(&out).id;
    rig.reply(check, devices_body(count, vec![this_device()]));
    rig
}

// ---------------------------------------------------------------------------------------
// Starting: playing never waits (R1, 6.1); the backend checked before anything secret (7.1)
// ---------------------------------------------------------------------------------------

#[test]
fn cold_start_plays_from_what_sign_in_left() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(kept_signed_in(4));
    // The very first thing: the player is handed the kept login, before anything is asked.
    assert!(matches!(&out[0], Do::Hand(Hand::Login { login, .. }) if login.count == 4), "{out:?}");
    // And the one thing asked is hello: nothing that carries the session yet.
    let verify = only_ask(&out);
    assert_eq!(verify.url, "https://nexus.example.org/nexus/api/hello");
    assert!(verify.authorization.is_none() && verify.body.is_none());
    assert_eq!(rig.shown().screen, Screen::SignedIn);
    assert!(rig.shown().plays);
    let verify = verify.id;
    let out = rig.reply(verify, hello());
    let check = only_ask(&out);
    assert!(check.url.ends_with(account::LIST_DEVICES));
    assert!(check.authorization.is_some());
}

#[test]
fn a_different_backend_at_the_remembered_address_is_sent_nothing_secret() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(kept_signed_in(4));
    let verify = only_ask(&out).id;
    let out = rig.reply(verify, hello_from(stranger(), &["accounts"]));
    assert!(asks(&out).is_empty(), "no session goes to it: {out:?}");
    assert!(forgets(&out).is_empty() && kept_saved(&out).is_empty(), "nothing is forgotten");
    assert!(handed(&out).is_empty(), "the music login goes on playing");
    assert_eq!(rig.shown().screen, Screen::SignIn);
    assert_eq!(rig.shown().sign_in.state, SignInState::StartAgain);
    assert!(rig.shown().plays);
    assert!(asks(&rig.refuse(4)).is_empty());
    assert!(asks(&rig.happen(Happened::Network { up: true })).is_empty());
    rig.now += DAY;
    assert!(asks(&rig.happen(Happened::Tick)).is_empty());
    assert!(!rig.log.iter().any(|line| line.contains("\"forget\"")));
}

#[test]
fn a_sign_in_to_the_remembered_address_now_another_backend_is_a_sign_in_to_a_new_one() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let mut kept = kept_signed_in(4);
    if let Some(saved) = kept.saved.as_mut() {
        saved.session = None;
        saved.sign_out = None;
    }
    rig.start(kept);
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    let out = rig.reply(hello_ask, hello_from(stranger(), &["accounts"]));
    let sign_in = only_ask(&out);
    assert_eq!(body_of(sign_in)["restore"], serde_json::Value::Null);
    assert!(kept_saved(&out).is_empty());
}

#[test]
fn a_cold_start_with_the_backend_down_keeps_everything_and_says_since_when() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start(kept_signed_in(4));
    let verify = only_ask(&out).id;
    let out = rig.fail(verify, How::Timeout);
    assert!(forgets(&out).is_empty());
    assert!(handed(&out).is_empty());
    // 1_800_000_000_000 ms is 08:00 UTC; ten hours east is 18:00.
    assert_eq!(rig.shown().row, "Nexus server: not reachable since 18:00. Your music plays as usual.");
    assert_eq!(rig.shown().screen, Screen::SignedIn);
    for _ in 0..10 {
        rig.now += 6 * 60 * 60 * 1000;
        assert!(asks(&rig.happen(Happened::Tick)).is_empty());
    }
}

#[test]
fn a_tick_alone_asks_nothing_of_the_session() {
    let mut rig = running(4);
    for _ in 0..30 {
        rig.now += 6 * 60 * 60 * 1000;
        assert!(asks(&rig.happen(Happened::Tick)).is_empty());
    }
}

#[test]
fn a_cold_start_with_offline_on_hands_the_login_and_asks_nothing() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let mut kept = kept_signed_in(4);
    kept.offline = true;
    let out = rig.start(kept);
    assert!(matches!(&out[0], Do::Hand(Hand::Login { .. })));
    assert!(asks(&out).is_empty());
    assert!(asks(&rig.happen(Happened::Tick)).is_empty());
    assert!(asks(&rig.happen(Happened::Network { up: true })).is_empty());
}

#[test]
fn a_device_secret_is_made_once_from_the_random_bytes_handed_in() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(Kept::default());
    assert!(out.iter().any(|thing| matches!(thing, Do::Keep(Keep::DeviceSecret(key)) if key.secret.expose_bytes() == &[0x42; 32] && key.backend_id.is_none())));
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(kept_signed_in(1));
    assert!(!out.iter().any(|thing| matches!(thing, Do::Keep(Keep::DeviceSecret(_)))));
}

#[test]
fn with_no_random_bytes_signing_in_waits_and_says_so() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let given = Given { now_ms: START_MS, local_offset_minutes: 0, random: None };
    let out = rig.client.start(app(DeviceKind::Phone), Kept::default(), &given);
    rig.take(out);
    let out = rig.client.happened(Happened::Pressed(sign_in(NEXUS, EMAIL)), &given);
    let out = rig.take(out);
    assert!(asks(&out).is_empty());
    assert_eq!(rig.shown().sign_in.state, SignInState::NoRandom);
}

// ---------------------------------------------------------------------------------------
// Signing in
// ---------------------------------------------------------------------------------------

#[test]
fn signing_in_asks_hello_at_the_typed_origin_then_signs_in_and_keeps_one_thing() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let out = rig.sign_in_press();
    let hello_ask = only_ask(&out);
    assert_eq!(hello_ask.url, "https://nexus.example.org/nexus/api/hello");
    assert_eq!(hello_ask.method, Method::Get);
    assert!(hello_ask.authorization.is_none() && hello_ask.body.is_none());
    assert_eq!(hello_ask.max_body, proto::HELLO_MAX_BYTES);
    assert_eq!(rig.shown().sign_in.state, SignInState::Working);
    let hello_ask = hello_ask.id;

    let out = rig.reply(hello_ask, hello());
    let sign_in = only_ask(&out);
    assert_eq!(sign_in.url, "https://nexus.example.org/nexus/api/signin");
    assert_eq!(sign_in.method, Method::Post);
    assert!(sign_in.authorization.is_none());
    assert_eq!(sign_in.within_ms, SIGN_IN_WITHIN_MS);
    assert_eq!(sign_in.max_body, account::SIGN_IN_REPLY_MAX_BYTES);
    let body = body_of(sign_in);
    assert_eq!(body["credential"]["password"]["email"], EMAIL);
    assert_eq!(body["device_secret"], hex(&[0x42; 32]));
    assert_eq!(body["restore"], serde_json::Value::Null);
    let sign_in = sign_in.id;

    let out = rig.reply(sign_in, signed_in_body(2));
    let kept = kept_saved(&out);
    assert_eq!(kept.len(), 1, "kept as one thing: {out:?}");
    assert_eq!(kept[0].nexus, NEXUS);
    assert_eq!(kept[0].backend_id, backend().to_hex());
    assert_eq!(kept[0].account, account());
    assert_eq!(kept[0].session.as_ref().map(|session| *session.expose_bytes()), Some(SESSION));
    assert_eq!(kept[0].sign_out.as_ref().map(|note| note.session.get()), Some(SESSION_ID));
    assert_eq!(kept[0].music.as_ref().map(|login| login.count), Some(2));
    let keep_at = out.iter().position(|thing| matches!(thing, Do::Keep(Keep::Saved(_)))).unwrap();
    let hand_at = out.iter().position(|thing| matches!(thing, Do::Hand(Hand::Login { .. }))).unwrap();
    assert!(keep_at < hand_at);
    let shown = rig.shown();
    assert_eq!(shown.screen, Screen::SignedIn);
    assert_eq!(shown.who.as_deref(), Some("Ada (ada@example.org)"));
    assert_eq!(shown.signed_in_as.as_deref(), Some("ada@example.org"));
    assert_eq!(shown.notice.as_deref(), Some("What you play is recorded."));
    assert_eq!(shown.row, "Nexus server: connected");

    let out = rig.press(Press::NoticeSeen);
    assert!(kept_saved(&out)[0].notice.is_none());
    assert!(rig.shown().notice.is_none());
}

#[test]
fn signed_in_with_no_music_login_says_which_and_stays_signed_in() {
    for (music, words) in [(MusicLoginResult::NoneSetYet, "no music sign-in for you yet"), (MusicLoginResult::UnusableNow, "can't be used just now")] {
        let mut rig = Rig::new(DeviceKind::Pc);
        rig.start(Kept::default());
        let hello_ask = only_ask(&rig.sign_in_press()).id;
        let sign_in = only_ask(&rig.reply(hello_ask, hello())).id;
        let out = rig.reply(sign_in, signed_in_as(0, music));
        assert!(kept_saved(&out)[0].music.is_none());
        assert!(handed(&out).is_empty());
        assert_eq!(rig.shown().screen, Screen::SignedIn);
        assert!(rig.shown().music.as_deref().unwrap().contains(words));
    }
}

#[test]
fn what_may_be_typed_as_the_address() {
    for (typed, state) in [
        ("http://nexus.example.org", SignInState::NeedsHttps),
        ("HTTP://nexus.example.org", SignInState::NeedsHttps),
        ("", SignInState::BadAddress),
        ("https://nexus.example.org/music", SignInState::BadAddress),
        ("https://nexus.example.org?x=1", SignInState::BadAddress),
        ("https://ada:pw@nexus.example.org", SignInState::BadAddress),
        ("https://nexus example.org", SignInState::BadAddress),
    ] {
        let mut rig = Rig::new(DeviceKind::Pc);
        rig.start(Kept::default());
        let out = rig.press(sign_in(typed, EMAIL));
        assert!(asks(&out).is_empty(), "{typed}");
        assert_eq!(rig.shown().sign_in.state, state, "{typed}");
    }
    for typed in ["nexus.example.org", "https://nexus.example.org/", " https://Nexus.Example.org ", "nexus.example.org:8443"] {
        let mut rig = Rig::new(DeviceKind::Pc);
        rig.start(Kept::default());
        let out = rig.press(sign_in(typed, EMAIL));
        assert!(only_ask(&out).url.starts_with("https://nexus.example.org"), "{typed}");
        assert!(only_ask(&out).url.ends_with("/nexus/api/hello"), "{typed}");
    }
}

#[test]
fn an_email_and_a_password_are_held_to_account_rules_before_anything_is_sent() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept::default());
    assert!(asks(&rig.press(sign_in(NEXUS, "not an email"))).is_empty());
    assert_eq!(rig.shown().sign_in.state, SignInState::BadEmail);
    let out = rig.press(Press::SignIn { address: NEXUS.to_owned(), email: EMAIL.to_owned(), password: Typed::new(""), look: Look::default() });
    assert!(asks(&out).is_empty());
    assert_eq!(rig.shown().sign_in.state, SignInState::NoPassword);
    // A password typed to sign in is presented as it is, of any length: the backend judges it.
    let out = rig.press(Press::SignIn { address: NEXUS.to_owned(), email: EMAIL.to_owned(), password: Typed::new("short"), look: Look::default() });
    assert_eq!(asks_to(&out, proto::HELLO), 1);
    rig.press(Press::FormClosed);
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept::default());
    let long = "a".repeat(TYPED_MAX_BYTES + 1);
    assert!(asks(&rig.press(sign_in(&long, EMAIL))).is_empty());
    assert!(rig.shown().sign_in.address.len() <= TYPED_MAX_BYTES);
    assert!(asks(&rig.press(sign_in(NEXUS, &long))).is_empty());
    assert!(rig.shown().sign_in.email.len() <= TYPED_MAX_BYTES);
}

#[test]
fn what_is_at_the_address_if_not_a_backend_that_has_accounts() {
    let cases: Vec<((u16, Vec<u8>), SignInState)> = vec![
        ((302, Vec::new()), SignInState::NoNexusServer),
        ((404, b"not found".to_vec()), SignInState::NoNexusServer),
        ((200, b"<html>Navidrome</html>".to_vec()), SignInState::NoNexusServer),
        (hello_from(backend(), &["plays"]), SignInState::ServerTooOld),
        // C31: a proxy's 502, 503 or 504 while the server is redeployed: can't be reached.
        ((502, b"<html>502 Bad Gateway</html>".to_vec()), SignInState::CantReach),
        ((503, b"<html>503 Service Unavailable</html>".to_vec()), SignInState::CantReach),
        ((504, b"<html>504 Gateway Time-out</html>".to_vec()), SignInState::CantReach),
        ((500, b"<html>500</html>".to_vec()), SignInState::NoNexusServer),
    ];
    for (answer, state) in cases {
        let mut rig = Rig::new(DeviceKind::Pc);
        rig.start(Kept::default());
        let hello_ask = only_ask(&rig.sign_in_press()).id;
        let out = rig.reply(hello_ask, answer);
        assert!(asks(&out).is_empty());
        assert_eq!(rig.shown().sign_in.state, state);
        if state == SignInState::CantReach {
            assert!(rig.shown().sign_in.words.starts_with("Your Nexus server can't be reached."), "{}", rig.shown().sign_in.words);
        }
    }
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    let too_new = Hello::new(Version { major: 9, minor: 0, patch: 0 }, backend(), Speaks::new(5, 6).unwrap(), &["accounts"]).unwrap();
    rig.reply(hello_ask, (200, too_new.to_json().into_bytes()));
    assert_eq!(rig.shown().sign_in.state, SignInState::AppTooOld);
    assert!(rig.shown().sign_in.words.contains("too old for your Nexus server"));
}

#[test]
fn each_refusal_of_a_sign_in_is_its_own_sentence() {
    let cases = [
        (Refusal::NotAllowed(NotAllowed::WrongLogin), SignInState::WrongLogin, "Wrong email or password."),
        (Refusal::NotAllowed(NotAllowed::AccountOff), SignInState::AccountOff, "switched off"),
        (Refusal::Busy { retry_after_seconds: None }, SignInState::Busy, "in a moment"),
        (Refusal::Busy { retry_after_seconds: Wait::new(8) }, SignInState::Busy, "in 8 seconds"),
    ];
    for (refusal, state, words) in cases {
        let mut rig = Rig::new(DeviceKind::Pc);
        rig.start(Kept::default());
        let hello_ask = only_ask(&rig.sign_in_press()).id;
        let sign_in = only_ask(&rig.reply(hello_ask, hello())).id;
        let out = rig.reply(sign_in, refused(refusal));
        assert!(asks(&out).is_empty());
        assert!(kept_saved(&out).is_empty());
        assert_eq!(rig.shown().sign_in.state, state);
        assert!(rig.shown().sign_in.words.contains(words), "{}", rig.shown().sign_in.words);
        assert_eq!(rig.shown().screen, Screen::SignIn);
    }
}

#[test]
fn a_sign_in_that_waits_its_turn_does_not_show_an_error() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept::default());
    rig.sign_in_press();
    assert!(rig.client.is_signing_in());
    assert!(rig.shown().sign_in.words.is_empty());
    assert!(!rig.shown().sign_in.state.is_error());
}

#[test]
fn come_back_in_n_seconds_is_shown_exactly_every_time_and_nothing_tries_again() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    for seconds in [5, 12] {
        let hello_ask = only_ask(&rig.sign_in_press()).id;
        let sign_in = only_ask(&rig.reply(hello_ask, hello())).id;
        let out = rig.reply(sign_in, refused(Refusal::Busy { retry_after_seconds: Wait::new(seconds) }));
        assert!(asks(&out).is_empty());
        assert_eq!(rig.shown().sign_in.wait_s, Some(seconds), "the exact seconds, the second time too");
        assert!(rig.shown().sign_in.words.contains(&format!("in {seconds} seconds")));
        rig.now += 60_000;
        for _ in 0..3 {
            assert!(asks(&rig.happen(Happened::Tick)).is_empty(), "nothing tries again by itself");
        }
    }
    // Another state clears it.
    rig.press(sign_in(NEXUS, "not an email"));
    assert_eq!(rig.shown().sign_in.wait_s, None);
}

#[test]
fn what_was_typed_lives_only_in_its_hello_flight_and_goes_with_it() {
    // FormClosed, a new press, Offline and stop each drop what was typed. An old GET may
    // finish occupying the origin's transport slot, but cannot make a sign-in request.
    let cases: [fn(&mut Rig); 4] = [
        |rig| {
            rig.press(Press::FormClosed);
        },
        |rig| {
            rig.press(sign_in("other.example.net", EMAIL));
        },
        |rig| {
            rig.happen(Happened::Offline(true));
        },
        |rig| {
            rig.client.stop();
            rig.start(Kept::default());
        },
    ];
    for (index, drop_it) in cases.into_iter().enumerate() {
        let mut rig = Rig::new(DeviceKind::Phone);
        rig.start(Kept::default());
        let hello_ask = only_ask(&rig.sign_in_press()).id;
        drop_it(&mut rig);
        if index >= 2 {
            assert!(!rig.client.waits_for(hello_ask), "case {index}");
        }
        let out = rig.reply(hello_ask, hello());
        assert_eq!(asks_to(&out, account::SIGN_IN), 0, "case {index}: no password goes out");
    }
    // And an answer that ends the try (no backend there) leaves nothing either.
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    rig.reply(hello_ask, (404, Vec::new()));
    assert!(!rig.client.waits_for(hello_ask));
}

#[test]
fn two_sign_ins_pressed_quickly_are_one_try() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let first = only_ask(&rig.sign_in_press()).id;
    // A second press while the first is at its hello replaces it: one sign-in still goes.
    assert!(asks(&rig.sign_in_press()).is_empty());
    assert!(asks(&rig.reply(first, hello())).is_empty(), "the first hello no longer owns typed credentials");
    let next = rig.pace(Vec::new());
    let second = only_ask(&next).id;
    let out = rig.reply(second, hello());
    assert_eq!(asks_to(&out, account::SIGN_IN), 1);
    // A press while the sign-in itself is out asks nothing.
    assert!(asks(&rig.sign_in_press()).is_empty());
}

#[test]
fn a_code_press_while_a_try_is_under_way_changes_nothing() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    rig.reply(hello_ask, hello());
    assert_eq!(rig.shown().sign_in.state, SignInState::Working);
    let out = rig.press(Press::SignInWithCode {
        address: NEXUS.to_owned(),
        code: Typed::new("ABCD-EFGH-JKMN"),
        password: Typed::new("one long new password"),
        again: Typed::new("another long new password"),
        look: Look::default(),
    });
    assert!(asks(&out).is_empty());
    assert_eq!(rig.shown().sign_in.state, SignInState::Working, "the try under way is still shown");
}

#[test]
fn an_answer_to_an_older_try_is_dropped() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    let first = only_ask(&rig.reply(hello_ask, hello())).id;
    rig.fail(first, How::Timeout);
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    let second = only_ask(&rig.reply(hello_ask, hello())).id;
    assert_ne!(first, second);
    let out = rig.reply(first, signed_in_body(1));
    assert!(out.is_empty(), "{out:?}");
    let out = rig.reply(second, signed_in_body(1));
    assert_eq!(kept_saved(&out).len(), 1);
}

#[test]
fn the_local_network_permission_is_asked_for_only_when_no_connection_was_opened() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    rig.happen(Happened::Failed { ask: hello_ask, failure: Failure { how: How::Connect, inside: Some(true), permission: Some(false) } });
    assert_eq!(rig.shown().sign_in.state, SignInState::NeedsPermission);
    assert!(rig.shown().sign_in.ask_permission);
    for failure in [
        Failure { how: How::Connect, inside: Some(false), permission: Some(false) },
        Failure { how: How::Connect, inside: Some(true), permission: Some(true) },
        Failure { how: How::Timeout, inside: Some(true), permission: Some(false) },
    ] {
        let mut rig = Rig::new(DeviceKind::Phone);
        rig.start(Kept::default());
        let hello_ask = only_ask(&rig.sign_in_press()).id;
        rig.happen(Happened::Failed { ask: hello_ask, failure });
        assert_eq!(rig.shown().sign_in.state, SignInState::CantReach, "{failure:?}");
        assert!(!rig.shown().sign_in.ask_permission);
    }
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    rig.happen(Happened::Failed { ask: hello_ask, failure: Failure { how: How::Secure, inside: Some(true), permission: Some(false) } });
    assert_eq!(rig.shown().sign_in.state, SignInState::NotSecure);
    assert!(!rig.shown().sign_in.ask_permission);
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    rig.happen(Happened::Failed { ask: hello_ask, failure: Failure { how: How::Connect, inside: Some(true), permission: Some(false) } });
    assert!(!rig.shown().sign_in.ask_permission);
}

/// The sentence under the sign-in form after a try whose secure connection was refused, with this
/// device's clock at `now_ms`.
fn refused_securely(kind: DeviceKind, now_ms: u64) -> String {
    let mut rig = Rig::new(kind);
    rig.wall_skew = now_ms.wrapping_sub(START_MS) as i64;
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    rig.fail(hello_ask, How::Secure);
    rig.shown().sign_in.words.clone()
}

// O9: with the phone's clock years back every certificate looks not yet valid, and the person was
// sent to check an address that was right.
#[test]
fn a_wrong_clock_is_not_called_a_fault_of_the_address() {
    // Before this copy of the app was written: the clock, for certain.
    for now_ms in [0, 1_577_836_800_000, 1_798_156_799_999] {
        assert_eq!(
            refused_securely(DeviceKind::Phone, now_ms),
            "This phone's clock looks wrong, so a secure connection couldn't be made. Set the date and time, then try again."
        );
        assert_eq!(
            refused_securely(DeviceKind::Pc, now_ms),
            "This PC's clock looks wrong, so a secure connection couldn't be made. Set the date and time, then try again."
        );
    }
    // From then on nobody can tell a clock that is ahead from a certificate that has run out.
    for now_ms in [1_798_156_800_000, START_MS, 4_102_444_800_000] {
        assert_eq!(
            refused_securely(DeviceKind::Phone, now_ms),
            "A secure connection to this server couldn't be made. Check the address. If it's right, check this phone's date and time, or ask whoever runs your server."
        );
        assert_eq!(
            refused_securely(DeviceKind::Pc, now_ms),
            "A secure connection to this server couldn't be made. Check the address. If it's right, check this PC's date and time, or ask whoever runs your server."
        );
    }
    // Any other failure says nothing of the clock.
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.wall_skew = -(START_MS as i64);
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    rig.fail(hello_ask, How::Connect);
    assert_eq!(rig.shown().sign_in.state, SignInState::CantReach);
}

#[test]
fn a_saved_session_on_the_home_network_without_the_permission_asks_for_it() {
    // The phone's walk: signed in, the backend's name now leads inside, the permission is
    // not held. Whatever asked, it is the one permission decision, on the screen that is up.
    let blocked = Failure { how: How::Connect, inside: Some(true), permission: Some(false) };
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(kept_signed_in(4));
    let verify = only_ask(&out).id;
    rig.happen(Happened::Failed { ask: verify, failure: blocked });
    assert!(rig.shown().ask_permission);
    assert!(rig.shown().row.contains("home network"));
    assert_eq!(rig.shown().screen, Screen::SignedIn);
    let out = rig.happen(Happened::Network { up: true });
    let verify = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(verify, hello());
    assert!(!rig.shown().ask_permission);
    let check = ask_to(&out, account::LIST_DEVICES).id;
    rig.reply(check, devices_body(4, vec![this_device()]));
    let renew = ask_to(&rig.refuse(4), account::MUSIC_LOGIN).id;
    rig.happen(Happened::Failed { ask: renew, failure: blocked });
    assert!(rig.shown().ask_permission);
    assert!(!rig.shown().music_ask_permission, "the backend's, not the music server's");
}

#[test]
fn a_code_is_redeemed_with_its_new_password_in_one_request() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let differ = rig.press(Press::SignInWithCode {
        address: NEXUS.to_owned(),
        code: Typed::new("ABCD-EFGH-JKMN"),
        password: Typed::new("my new long password"),
        again: Typed::new("my new long passw0rd"),
        look: Look::default(),
    });
    assert!(asks(&differ).is_empty());
    assert_eq!(rig.shown().sign_in.state, SignInState::PasswordsDiffer);
    let out = rig.press(Press::SignInWithCode {
        address: NEXUS.to_owned(),
        code: Typed::new("abcd efgh jkmn"),
        password: Typed::new("my new long password"),
        again: Typed::new("my new long password"),
        look: Look::default(),
    });
    let hello_ask = only_ask(&out).id;
    let out = rig.reply(hello_ask, hello());
    let sign_in = only_ask(&out);
    let body = body_of(sign_in);
    assert_eq!(body["credential"]["code"]["code"], "ABCDEFGHJKMN");
    assert_eq!(body["credential"]["code"]["new_password"], "my new long password");
    let sign_in = sign_in.id;
    let out = rig.reply(sign_in, signed_in_body(1));
    assert_eq!(kept_saved(&out).len(), 1);
    assert!(asks(&out).is_empty(), "one press, one request");
    assert_eq!(rig.shown().screen, Screen::SignedIn);
}

// ---------------------------------------------------------------------------------------
// The fence: what is no longer waited for is neither sent nor acted on
// ---------------------------------------------------------------------------------------

#[test]
fn an_answer_arriving_after_sign_out_is_thrown_away() {
    let mut rig = running(1);
    let music = ask_to(&rig.refuse(1), account::MUSIC_LOGIN).id;
    let out = rig.press(Press::SignOut);
    assert!(forgets(&out).contains(&Forget::Saved));
    let out = rig.reply(music, music_body(2));
    assert!(kept_saved(&out).is_empty() && handed(&out).is_empty(), "{out:?}");
    assert!(!rig.client.waits_for(music));
}

#[test]
fn the_account_switched_while_an_ask_is_in_flight() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start_verified(kept_signed_in(1));
    let check = only_ask(&out).id;
    let generation = rig.client.generation();
    rig.client.stop();
    assert!(rig.client.generation() > generation);
    assert!(!rig.client.waits_for(check), "not sent once stopped");
    assert!(rig.reply(check, session_ended()).is_empty());
    rig.start(kept_signed_in(7));
    let out = rig.reply(check, session_ended());
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(rig.shown().screen, Screen::SignedIn);
}

#[test]
fn what_was_queued_is_not_sent_after_offline_or_a_stop() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    let sign_in = only_ask(&rig.reply(hello_ask, hello())).id;
    assert!(rig.client.waits_for(sign_in));
    rig.happen(Happened::Offline(true));
    assert!(!rig.client.waits_for(sign_in), "the password is not sent after Offline went on");

    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(1));
    let check = only_ask(&out).id;
    let out = rig.press(Press::SignOut);
    let tell = ask_to(&out, account::SIGN_OUT).id;
    rig.happen(Happened::Offline(true));
    assert!(!rig.client.waits_for(check));
    assert!(!rig.client.waits_for(tell), "Offline fences a queued telling too");
    rig.client.stop();
    assert!(!rig.client.waits_for(tell), "an account change fences a queued telling too");
    assert!(rig.reply(tell, done(SignedOut {}, receipt(1))).is_empty());
    assert!(!rig.client.waits_for(tell));
}

#[test]
fn offline_switched_on_with_an_ask_in_flight() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    let out = rig.happen(Happened::Offline(true));
    assert!(asks(&out).is_empty());
    assert_eq!(rig.shown().sign_in.state, SignInState::Offline);
    let out = rig.reply(hello_ask, hello());
    assert!(asks(&out).is_empty());
    assert!(asks(&rig.sign_in_press()).is_empty());
    assert!(asks(&rig.happen(Happened::Tick)).is_empty());
}

#[test]
fn an_answer_is_taken_once_and_one_larger_than_its_ask_allowed_is_cut() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(1));
    let check = only_ask(&out).id;
    assert!(!rig.reply(check, devices_body(1, vec![this_device()])).is_empty());
    assert!(rig.reply(check, session_ended()).is_empty());
    assert_eq!(rig.shown().screen, Screen::SignedIn);
    let out = rig.refuse(1);
    let renew = ask_to(&out, account::MUSIC_LOGIN);
    assert_eq!(renew.max_body, account::SMALL_REPLY_MAX_BYTES);
    let renew = renew.id;
    let mut big = music_body(2);
    big.1.resize(account::SMALL_REPLY_MAX_BYTES + 1, b' ');
    let out = rig.reply(renew, big);
    assert!(handed(&out).is_empty() && kept_saved(&out).is_empty());
}

// ---------------------------------------------------------------------------------------
// Endings: only the backend, to this session, signs a device out
// ---------------------------------------------------------------------------------------

#[test]
fn a_forced_out_device_stops_only_when_told() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(1));
    let check = only_ask(&out).id;
    let out = rig.fail(check, How::Connect);
    assert!(forgets(&out).is_empty());
    let out = rig.happen(Happened::Network { up: true });
    let check = ask_to(&out, account::LIST_DEVICES).id;
    let out = rig.reply(check, (502, b"Bad Gateway".to_vec()));
    assert!(forgets(&out).is_empty());
    let out = rig.happen(Happened::Network { up: true });
    let check = ask_to(&out, account::LIST_DEVICES).id;
    let out = rig.reply(check, (401, b"{\"refused\":{\"not_signed_in\":\"session_ended\"},\"refused\":1}".to_vec()));
    assert!(forgets(&out).is_empty());
    assert_eq!(rig.shown().screen, Screen::SignedIn);
    let out = rig.happen(Happened::Network { up: true });
    let check = ask_to(&out, account::LIST_DEVICES).id;
    let out = rig.reply(check, session_ended());
    assert_eq!(forgets(&out), vec![Forget::Saved]);
    assert_eq!(rig.shown().screen, Screen::SignIn);
    assert_eq!(rig.shown().sign_in.state, SignInState::ForcedOut);
    assert!(!rig.shown().plays);
    assert!(rig.shown().sign_in.words.contains("downloads are still here"));
}

#[test]
fn the_session_ended_while_the_device_was_offline_for_a_week() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let mut kept = kept_signed_in(1);
    kept.offline = true;
    let out = rig.start(kept);
    assert!(asks(&out).is_empty());
    for _ in 0..7 {
        rig.now += DAY;
        assert!(asks(&rig.happen(Happened::Tick)).is_empty());
    }
    assert_eq!(rig.shown().screen, Screen::SignedIn);
    let out = rig.happen(Happened::Offline(false));
    let verify = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(verify, hello());
    let check = ask_to(&out, account::LIST_DEVICES).id;
    let out = rig.reply(check, session_ended());
    assert_eq!(forgets(&out), vec![Forget::Saved]);
    assert_eq!(rig.shown().sign_in.state, SignInState::ForcedOut);
}

/// The session's end, said by our backend to its check: gives back what was to be done.
fn end_from_elsewhere(rig: &mut Rig, kept: Kept) -> Vec<Do> {
    let out = rig.start_verified(kept);
    let check = ask_to(&out, account::LIST_DEVICES).id;
    let out = rig.reply(check, session_ended());
    assert_eq!(rig.shown().sign_in.state, SignInState::ForcedOut);
    out
}

/// BA8: ended from elsewhere, a note of it is kept before what signing in left is forgotten, as
/// the button does, so that a store that loses the forgetting does not open as that person.
#[test]
fn a_forced_out_device_keeps_a_note_before_forgetting_and_it_is_told_once() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = end_from_elsewhere(&mut rig, kept_signed_in(1));
    let keep_at = out.iter().position(|thing| matches!(thing, Do::Keep(Keep::Note(_)))).expect("a note is kept");
    let forget_at = out.iter().position(|thing| matches!(thing, Do::Forget(Forget::Saved))).unwrap();
    assert!(keep_at < forget_at, "a death between the two leaves the note");
    assert_eq!(forgets(&out), vec![Forget::Saved]);
    let note = kept_note(&out).unwrap();
    assert_eq!((note.nexus.as_str(), note.key(), note.restore), (NEXUS, (backend().to_hex().as_str(), SESSION_ID), 1));
    assert_eq!(note.made_ms, rig.given().now_ms, "without the time it would be too old at once");
    assert_eq!(note.request, SESSION_ID, "the session's own number, which is never given again");
    // Told like any other, without the session; the server says it is gone, and the note goes.
    let out = rig.happen(Happened::Tick);
    let tell = ask_to(&out, account::SIGN_OUT);
    assert!(tell.authorization.is_none());
    assert_eq!(body_of(tell)["revoke"]["secret"], hex(&SIGN_OUT_SECRET));
    let tell = tell.id;
    assert_eq!(forgets(&rig.reply(tell, session_ended())), vec![note_forget(SESSION_ID)]);
    rig.now += TELL_EVERY_MS;
    assert_eq!(asks_to(&rig.happen(Happened::Tick), account::SIGN_OUT), 0, "once");
    assert_eq!(rig.shown().sign_in.state, SignInState::ForcedOut, "the words stay");
}

/// BA8: the app closed before the forgetting held: the next start finds the note and the old
/// sign-in, opens signed out and hands the player nothing, in Offline mode too.
#[test]
fn a_start_with_the_note_of_a_forced_out_session_does_not_open_as_that_person() {
    for offline in [false, true] {
        let note = kept_note(&end_from_elsewhere(&mut Rig::new(DeviceKind::Pc), kept_signed_in(1))).expect("a note is kept");
        let mut rig = Rig::new(DeviceKind::Pc);
        let out = rig.start(Kept { notes: vec![note], offline, ..kept_signed_in(1) });
        assert!(handed(&out).is_empty(), "offline {offline}: the player is handed nothing");
        assert_eq!(forgets(&out), vec![Forget::Saved], "offline {offline}: forgotten now, and the note kept to be told");
        assert_eq!(rig.shown().screen, Screen::SignIn);
        assert!(!rig.shown().plays);
    }
}

/// BA8: a note waiting may be all that ends a session still alive: this one, of a session that
/// has ended, never pushes one out. With four waiting it is not kept; with three it is.
#[test]
fn the_note_of_a_forced_out_session_pushes_no_other_out() {
    for waiting in [NOTES_MAX, NOTES_MAX - 1] {
        let sessions: Vec<u64> = (101..).take(waiting).collect();
        let mut rig = Rig::new(DeviceKind::Pc);
        let kept = Kept { notes: sessions.iter().map(|session| old_note(*session)).collect(), ..kept_signed_in(1) };
        let out = end_from_elsewhere(&mut rig, kept);
        assert_eq!(forgets(&out), vec![Forget::Saved], "{waiting} waiting: only the sign-in goes");
        let room = waiting < NOTES_MAX;
        assert_eq!(kept_note(&out).map(|note| note.session()), room.then_some(SESSION_ID), "{waiting} waiting");
        let mut still: Vec<u64> = rig.client.live.as_ref().unwrap().notes.iter().map(Note::session).collect();
        still.retain(|session| *session != SESSION_ID);
        still.sort_unstable();
        assert_eq!(still, sessions, "{waiting} waiting: all still there");
    }
}

/// What ends the session after the one ended from elsewhere.
fn next_revoke() -> SignOutNote {
    SignOutNote { session: SessionId::new(SESSION_ID + 1).unwrap(), secret: SignOutSecret::from_bytes([0x61; 32]) }
}

/// Signs in again after an ending, with the next session: gives back the last answer's things.
fn sign_in_next(rig: &mut Rig) -> Vec<Do> {
    let hello_ask = ask_to(&rig.sign_in_press(), proto::HELLO).id;
    let sign_in = ask_to(&rig.reply(hello_ask, hello()), account::SIGN_IN).id;
    let answer = done(
        SignedIn {
            session: Session::from_bytes([0x62; 32]),
            session_id: SessionId::new(SESSION_ID + 1).unwrap(),
            sign_out: next_revoke(),
            person: person(),
            device: DeviceId::new(3).unwrap(),
            restore: 1,
            music: MusicLoginResult::Login(login(1)),
            notice: Notice::new("Recorded.").unwrap(),
        },
        receipt(1),
    );
    let out = rig.reply(sign_in, answer);
    assert_eq!(rig.shown().screen, Screen::SignedIn);
    out
}

/// BA8: nor does it push one out later. A sign-out here that needs room lets the note of the
/// session ended from elsewhere go, though three waiting are older: the server knows of it.
#[test]
fn a_sign_out_that_needs_room_lets_the_note_of_a_forced_out_session_go_first() {
    let waiting = [101_u64, 102, 103];
    let mut rig = Rig::new(DeviceKind::Pc);
    let notes = waiting.map(|session| Note { made_ms: START_MS - 1000 * session, ..old_note(session) }).into();
    let out = end_from_elsewhere(&mut rig, Kept { notes, ..kept_signed_in(1) });
    assert_eq!(kept_note(&out).map(|note| note.session()), Some(SESSION_ID));
    sign_in_next(&mut rig);
    let out = rig.press(Press::SignOut);
    assert_eq!(kept_note(&out).map(|note| note.session()), Some(SESSION_ID + 1));
    assert_eq!(forgets(&out), vec![note_forget(SESSION_ID), Forget::Saved]);
    let mut left: Vec<u64> = rig.client.live.as_ref().unwrap().notes.iter().map(Note::session).collect();
    left.sort_unstable();
    assert_eq!(left, [SESSION_ID + 1, 101, 102, 103], "the three that waited are still there");
}

/// BA8: whoever signs in after it stays signed in: while the old note is told, and at a start
/// that finds both.
#[test]
fn a_sign_in_after_a_forced_out_one_is_not_undone_by_its_note() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let note = kept_note(&end_from_elsewhere(&mut rig, kept_signed_in(1))).unwrap();
    let out = sign_in_next(&mut rig);
    assert!(!forgets(&out).contains(&Forget::Saved));
    let tell = ask_to(&rig.happen(Happened::Tick), account::SIGN_OUT).id;
    assert_eq!(forgets(&rig.reply(tell, session_ended())), vec![note_forget(SESSION_ID)]);
    assert_eq!(rig.shown().screen, Screen::SignedIn, "the old note's end is not the new session's");

    let mut kept = kept_signed_in(1);
    kept.saved.as_mut().unwrap().sign_out = Some(next_revoke());
    kept.notes = vec![note];
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start(kept);
    assert_eq!(handed(&out).len(), 1, "the new sign-in's music login");
    assert!(forgets(&out).is_empty(), "neither the sign-in nor the note");
    assert_eq!(rig.shown().screen, Screen::SignedIn);
}

#[test]
fn the_backend_put_back_from_a_copy_means_signing_in_again_with_the_music_kept() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(3));
    let check = only_ask(&out).id;
    let out = rig.reply(check, refused(Refusal::NotSignedIn(NotSignedIn::DataPutBack)));
    assert!(forgets(&out).is_empty(), "the music login is not forgotten");
    let kept = kept_saved(&out);
    assert_eq!(kept.len(), 1);
    assert!(kept[0].session.is_none() && kept[0].sign_out.is_none());
    assert_eq!(kept[0].music.as_ref().map(|login| login.count), Some(3));
    assert!(handed(&out).is_empty());
    assert_eq!(rig.shown().screen, Screen::SignIn);
    assert_eq!(rig.shown().sign_in.state, SignInState::StartAgain);
    assert!(rig.shown().plays);

    let mut rig = Rig::new(DeviceKind::Phone);
    let mut kept = kept_signed_in(3);
    if let Some(saved) = kept.saved.as_mut() {
        saved.session = None;
        saved.sign_out = None;
    }
    let out = rig.start(kept);
    assert!(matches!(&out[0], Do::Hand(Hand::Login { .. })));
    assert!(asks(&out).is_empty());
    assert_eq!(rig.shown().sign_in.state, SignInState::StartAgain);
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    let out = rig.reply(hello_ask, hello());
    assert_eq!(body_of(only_ask(&out))["restore"], 1);
}

#[test]
fn a_login_set_aside_stays_aside_through_start_again() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    rig.refuse(4);
    let out = rig.reply(check, refused(Refusal::NotSignedIn(NotSignedIn::DataPutBack)));
    assert!(handed(&out).is_empty(), "4 is not handed back as usable");
    assert!(rig.shown().car.is_some(), "the car keeps its line");
    assert!(rig.shown().music.as_deref().unwrap().contains("Sign in"));
}

#[test]
fn another_backend_answering_at_the_origin_is_not_ours() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(1));
    let check = only_ask(&out).id;
    let body = done(DevicePage::new(vec![], false).unwrap(), receipt_full(stranger(), account(), 1, 1, 1));
    let out = rig.reply(check, body);
    assert!(forgets(&out).is_empty() && kept_saved(&out).is_empty() && asks(&out).is_empty());
    assert!(rig.shown().row.contains("a different server answers"));
    assert!(asks(&rig.happen(Happened::Network { up: true })).is_empty());
    assert!(asks(&rig.refuse(1)).is_empty());
}

#[test]
fn a_receipt_never_goes_back_and_another_accounts_is_not_taken() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    let renew = ask_to(&rig.refuse(4), account::MUSIC_LOGIN).id;
    let out = rig.reply(check, done(DevicePage::new(vec![this_device()], false).unwrap(), receipt_full(backend(), account(), 1, 2, 4)));
    assert_eq!(kept_saved(&out)[0].life, 2);
    let out = rig.reply(renew, done(MusicLoginResult::Login(login(4)), receipt_full(backend(), account(), 1, 1, 4)));
    assert!(kept_saved(&out).iter().all(|saved| saved.life == 2));
    let out = rig.happen(Happened::Network { up: true });
    let renew = ask_to(&out, account::MUSIC_LOGIN).id;
    let other = AccountId::new(99).unwrap();
    let out = rig.reply(renew, done(MusicLoginResult::Login(login(5)), receipt_full(backend(), other, 1, 2, 5)));
    assert!(handed(&out).is_empty() && kept_saved(&out).is_empty());
}

#[test]
fn too_old_for_one_server_does_not_stop_signing_in_to_another() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    rig.reply(check, refused(Refusal::NotAllowed(NotAllowed::Incompatible { speaks: Speaks::new(7, 9).unwrap() })));
    assert!(rig.shown().row.contains("too old"));
    assert!(asks(&rig.happen(Happened::Network { up: true })).iter().all(|ask| ask.url.ends_with(proto::HELLO)));
    rig.press(Press::SignOut);
    let out = rig.press(sign_in("other.example.net", EMAIL));
    assert_eq!(asks_to(&out, proto::HELLO), 1, "the other server is asked");
}

// ---------------------------------------------------------------------------------------
// Signing out
// ---------------------------------------------------------------------------------------

#[test]
fn signing_out_keeps_the_note_before_forgetting_and_tells_the_backend_with_it() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start_verified(kept_signed_in(1));
    let out = rig.press(Press::SignOut);
    let keep_at = out.iter().position(|thing| matches!(thing, Do::Keep(Keep::Note(_)))).unwrap();
    let forget_at = out.iter().position(|thing| matches!(thing, Do::Forget(Forget::Saved))).unwrap();
    assert!(keep_at < forget_at, "a death between the two leaves the session endable");
    let note = kept_note(&out).unwrap();
    assert_eq!(note.session(), SESSION_ID);
    let written = serde_json::to_string(&note).unwrap();
    assert!(!written.contains(&hex(&SESSION)), "the note cannot sign anyone in");
    let tell = ask_to(&out, account::SIGN_OUT);
    assert!(tell.authorization.is_none(), "told without the session");
    assert_eq!(body_of(tell)["revoke"]["secret"], hex(&SIGN_OUT_SECRET));
    let tell = tell.id;
    assert_eq!(rig.shown().sign_in.state, SignInState::SignedOut);
    let out = rig.reply(tell, done(SignedOut {}, receipt(1)));
    assert_eq!(forgets(&out), vec![note_forget(SESSION_ID)]);
}

#[test]
fn a_note_is_cleared_only_by_its_own_backends_done_a_gone_session_or_its_age() {
    let keeps: Vec<(u16, Vec<u8>)> = vec![
        refused(Refusal::Busy { retry_after_seconds: Wait::new(3) }),
        refused(Refusal::NotDealtWith),
        refused(Refusal::Malformed),
        done(SignedOut {}, receipt_full(stranger(), account(), 1, 1, 1)),
        (502, Vec::new()),
    ];
    for answer in keeps {
        let mut rig = Rig::new(DeviceKind::Pc);
        rig.start_verified(kept_signed_in(1));
        let tell = ask_to(&rig.press(Press::SignOut), account::SIGN_OUT).id;
        let out = rig.reply(tell, answer.clone());
        assert!(forgets(&out).is_empty(), "kept after {:?}", String::from_utf8_lossy(&answer.1));
    }
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start_verified(kept_signed_in(1));
    let tell = ask_to(&rig.press(Press::SignOut), account::SIGN_OUT).id;
    assert_eq!(forgets(&rig.reply(tell, session_ended())), vec![note_forget(SESSION_ID)]);
}

#[test]
fn signing_out_offline_leaves_a_note_told_when_it_can_be() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let mut kept = kept_signed_in(1);
    kept.offline = true;
    rig.start(kept);
    rig.confirm = false;
    let out = rig.press(Press::SignOut);
    assert!(forgets(&out).contains(&Forget::Saved));
    assert!(only_ask(&out).url.ends_with(proto::HELLO), "sign-out leaves Offline and needs confirmation");
    let note = kept_note(&out).unwrap();
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(Kept { notes: vec![note.copy()], offline: true, ..Kept::default() });
    assert!(asks(&out).is_empty());
    rig.confirm = false;
    let out = rig.happen(Happened::Offline(false));
    let verify = only_ask(&out).id;
    let out = rig.reply(verify, hello());
    let tell = only_ask(&out);
    assert!(tell.url.ends_with(account::SIGN_OUT) && tell.authorization.is_none());
    let tell = tell.id;
    rig.confirm = true;
    rig.fail(tell, How::Connect);
    assert!(asks(&rig.happen(Happened::Tick)).is_empty());
    rig.now += TELL_EVERY_MS;
    let tell = only_ask(&rig.happen(Happened::Tick)).id;
    let out = rig.reply(tell, done(SignedOut {}, receipt(1)));
    assert_eq!(forgets(&out), vec![note_forget(SESSION_ID)]);
}

#[test]
fn a_note_is_never_told_to_another_backend() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let note = Note { request: 5, revoke: revoke(), nexus: NEXUS.to_owned(), backend_id: backend().to_hex(), restore: 1, made_ms: START_MS };
    let out = rig.start(Kept { notes: vec![note], ..Kept::default() });
    let verify = only_ask(&out).id;
    let out = rig.reply(verify, hello_from(stranger(), &["accounts"]));
    assert!(asks(&out).is_empty());
    assert!(forgets(&out).is_empty(), "kept, for its own backend");
}

#[test]
fn an_expired_or_unusable_note_is_forgotten_at_start() {
    for offline in [false, true] {
        let mut rig = Rig::new(DeviceKind::Pc);
        let old = Note { request: 5, revoke: revoke(), nexus: NEXUS.to_owned(), backend_id: backend().to_hex(), restore: 1, made_ms: START_MS - NOTE_LIFE_MS };
        let out = rig.start(Kept { notes: vec![old], offline, ..Kept::default() });
        assert_eq!(forgets(&out), vec![note_forget(SESSION_ID)]);
        assert!(asks(&out).is_empty());
    }
}

#[test]
fn notes_for_two_sessions_are_kept_apart_and_a_new_sign_in_settles_neither() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let mut kept = kept_signed_in(1);
    kept.offline = true;
    rig.start(kept);
    rig.press(Press::SignOut);
    rig.happen(Happened::Offline(false));
    let out = rig.press(sign_in(NEXUS, "grace@example.org"));
    let hello_ask = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(hello_ask, hello());
    let sign_in = ask_to(&out, account::SIGN_IN).id;
    let other = SignOutNote { session: SessionId::new(SESSION_ID + 1).unwrap(), secret: SignOutSecret::from_bytes([0x61; 32]) };
    let answer = done(
        SignedIn {
            session: Session::from_bytes([0x62; 32]),
            session_id: SessionId::new(SESSION_ID + 1).unwrap(),
            sign_out: other,
            person: person(),
            device: DeviceId::new(3).unwrap(),
            restore: 1,
            music: MusicLoginResult::Login(login(1)),
            notice: Notice::new("Recorded.").unwrap(),
        },
        receipt(1),
    );
    let out = rig.reply(sign_in, answer);
    assert!(!forgets(&out).iter().any(|forget| matches!(forget, Forget::Note { .. })), "B's sign-in proves nothing of A's session");
    let out = rig.press(Press::SignOut);
    assert!(!forgets(&out).contains(&note_forget(SESSION_ID)), "B's sign-out does not displace A's note");
    assert_eq!(kept_note(&out).map(|note| note.session()), Some(SESSION_ID + 1));
}

#[test]
fn a_late_sign_out_for_the_first_account_cannot_touch_the_second() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start_verified(kept_signed_in(1));
    let out = rig.press(Press::SignOut);
    let tell = ask_to(&out, account::SIGN_OUT).id;
    let out = rig.press(sign_in("other.example.net", "grace@example.org"));
    let hello_ask = only_ask(&out).id;
    let sign_in = only_ask(&rig.reply(hello_ask, hello())).id;
    rig.reply(sign_in, signed_in_body(1));
    assert_eq!(rig.shown().screen, Screen::SignedIn);
    let out = rig.reply(tell, session_ended());
    assert_eq!(forgets(&out), vec![note_forget(SESSION_ID)]);
    assert_eq!(rig.shown().screen, Screen::SignedIn);
}

// ---------------------------------------------------------------------------------------
// A refused music login (6.3): the one rule
// ---------------------------------------------------------------------------------------

#[test]
fn a_refused_music_login_is_asked_for_once() {
    let mut rig = running(4);
    let out = rig.refuse(4);
    assert!(matches!(handed(&out)[..], [Hand::Refused { count: 4, .. }]));
    let renew = only_ask(&out);
    assert!(renew.url.ends_with(account::MUSIC_LOGIN));
    let renew = renew.id;
    for _ in 0..9 {
        let out = rig.refuse(4);
        assert!(asks(&out).is_empty() && handed(&out).is_empty(), "{out:?}");
    }
    assert!(rig.shown().car.is_some());
    assert_eq!(rig.shown().screen, Screen::SignedIn, "a refusal never signs anyone out");
    let out = rig.reply(renew, music_body(5));
    assert_eq!(asks(&out).len(), 0, "the renewal's own answer asks nothing more");
    assert_eq!(kept_saved(&out)[0].music.as_ref().map(|login| login.count), Some(5));
    assert!(matches!(handed(&out)[..], [Hand::Login { login, .. }] if login.count == 5));
    assert!(rig.shown().car.is_none() && rig.shown().music.is_none());
    let out = rig.refuse(4);
    assert!(asks(&out).is_empty() && handed(&out).is_empty(), "not a second hand-over");
}

#[test]
fn a_late_report_after_the_new_login_was_itself_refused_hands_nothing_back() {
    let mut rig = running(4);
    let renew = only_ask(&rig.refuse(4)).id;
    rig.reply(renew, music_body(5));
    let out = rig.refuse(5);
    assert!(matches!(handed(&out)[..], [Hand::Refused { count: 5, .. }]));
    for _ in 0..5 {
        let out = rig.refuse(4);
        assert!(handed(&out).is_empty(), "5 is not reinstalled: {out:?}");
    }
}

#[test]
fn a_report_from_the_account_before_does_not_touch_the_next() {
    let mut rig = running(4);
    let before = rig.handed;
    rig.client.stop();
    // The sighting survives, but restart requires a new confirmation.
    let out = rig.start_verified(kept_signed_in(4));
    let check = ask_to(&out, account::LIST_DEVICES).id;
    rig.reply(check, devices_body(4, vec![this_device()]));
    assert_ne!(rig.handed, before);
    let out = rig.happen(Happened::MusicRefused { count: 4, generation: before });
    assert!(out.is_empty(), "B's login is not set aside by A's late report: {out:?}");
    let out = rig.happen(Happened::MusicLooked { look: Look { inside: Some(true), permission: Some(false) }, count: 4, generation: before });
    assert!(out.is_empty());
    assert!(!rig.shown().music_ask_permission);
}

#[test]
fn a_renewal_with_a_moved_number_in_its_own_answer_asks_nothing_more() {
    let mut rig = running(4);
    let renew = only_ask(&rig.refuse(4)).id;
    let out = rig.reply(renew, music_body(5));
    assert_eq!(asks(&out).len(), 0);
    // A stamped "busy" at a higher number, again and again: no ask from the answer itself.
    let mut rig = running(4);
    let mut renew = only_ask(&rig.refuse(4)).id;
    for _ in 0..3 {
        let out = rig.reply(renew, refused_stamped(Refusal::Busy { retry_after_seconds: None }, receipt(5)));
        assert_eq!(asks(&out).len(), 0, "{out:?}");
        let out = rig.happen(Happened::Network { up: true });
        assert_eq!(asks_to(&out, account::MUSIC_LOGIN), 1);
        renew = ask_to(&out, account::MUSIC_LOGIN).id;
        if let Some(check) = asks(&out).iter().find(|ask| ask.url.ends_with(account::LIST_DEVICES)).map(|ask| ask.id) {
            rig.reply(check, devices_body(4, vec![this_device()]));
        }
    }
}

#[test]
fn a_newer_number_learnt_while_a_renewal_is_under_way_is_asked_for_once_it_is_in() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    let renew = only_ask(&rig.refuse(4)).id;
    let out = rig.reply(check, devices_body(5, vec![this_device()]));
    assert_eq!(asks(&out).len(), 0, "one renewal at a time");
    let out = rig.reply(renew, music_body(4));
    let again = only_ask(&out);
    assert!(again.url.ends_with(account::MUSIC_LOGIN), "the announced 5 is asked for");
    let again = again.id;
    let out = rig.reply(again, music_body(5));
    assert!(matches!(handed(&out)[..], [Hand::Login { login, .. }] if login.count == 5));
    assert_eq!(asks(&out).len(), 0);
    // The other order: the renewal for 4 first (nothing newer), then the check at 5.
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    let renew = only_ask(&rig.refuse(4)).id;
    let out = rig.reply(renew, music_body(4));
    assert_eq!(asks(&out).len(), 0);
    let out = rig.reply(check, devices_body(5, vec![this_device()]));
    assert_eq!(asks_to(&out, account::MUSIC_LOGIN), 1);
}

#[test]
fn a_refused_login_with_nothing_newer_stays_aside_until_the_network_comes_back() {
    let mut rig = running(4);
    let renew = only_ask(&rig.refuse(4)).id;
    let out = rig.reply(renew, music_body(4));
    assert!(handed(&out).is_empty(), "the same number is not handed again: {out:?}");
    assert_eq!(asks(&out).len(), 0);
    assert!(rig.shown().music.as_deref().unwrap().contains("no newer one"));
    for _ in 0..5 {
        rig.now += DAY;
        assert!(asks(&rig.happen(Happened::Tick)).is_empty());
        assert!(asks(&rig.refuse(4)).is_empty());
    }
    // Offline off by itself does not count (the lead's ruling).
    rig.happen(Happened::Offline(true));
    let out = rig.happen(Happened::Offline(false));
    assert_eq!(asks_to(&out, account::MUSIC_LOGIN), 0);
    if let Some(check) = asks(&out).first().map(|ask| ask.id) {
        rig.reply(check, devices_body(4, vec![this_device()]));
    }
    let out = rig.happen(Happened::Network { up: true });
    let renew = ask_to(&out, account::MUSIC_LOGIN).id;
    let check = ask_to(&out, account::LIST_DEVICES).id;
    let out = rig.reply(renew, music_body(4));
    assert!(handed(&out).is_empty());
    let out = rig.reply(check, devices_body(6, vec![this_device()]));
    let renew = only_ask(&out).id;
    let out = rig.reply(renew, music_body(6));
    assert!(matches!(handed(&out)[..], [Hand::Login { login, .. }] if login.count == 6));
}

#[test]
fn a_refused_login_with_the_backend_down_plays_what_is_here_and_retries_nothing() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.confirm = false;
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    rig.fail(check, How::Connect);
    // C37: after that failure the renewal waits for a fresh check of the server (a hello, no
    // secret); the server is down, so the check fails, and the renewal with it.
    let refused = rig.refuse(4);
    let refused = rig.pace(refused);
    let renew = only_ask(&refused);
    assert!(renew.url.ends_with(proto::HELLO) && renew.authorization.is_none());
    let renew = renew.id;
    let out = rig.fail(renew, How::Connect);
    assert!(asks(&out).is_empty());
    assert!(forgets(&out).is_empty());
    assert!(rig.shown().music.as_deref().unwrap().contains("when your Nexus server can be reached"));
    assert!(rig.shown().plays);
    for _ in 0..20 {
        assert!(asks(&rig.refuse(4)).is_empty());
        rig.now += TICK_MS;
        assert!(asks(&rig.happen(Happened::Tick)).is_empty());
    }
    let out = rig.happen(Happened::Network { up: true });
    let check = ask_to(&out, proto::HELLO).id;
    assert_eq!(asks_to(&out, account::MUSIC_LOGIN), 0, "the check first");
    let out = rig.reply(check, hello());
    assert_eq!(asks_to(&out, account::MUSIC_LOGIN), 1);
}

#[test]
fn the_music_login_refused_mid_song_with_offline_on_is_renewed_when_it_goes_off() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let mut kept = kept_signed_in(4);
    kept.offline = true;
    rig.start(kept);
    let out = rig.refuse(4);
    assert!(matches!(handed(&out)[..], [Hand::Refused { count: 4, .. }]));
    assert!(asks(&out).is_empty());
    let out = rig.happen(Happened::Offline(false));
    let verify = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(verify, hello());
    assert_eq!(asks_to(&out, account::MUSIC_LOGIN), 1);
}

#[test]
fn a_moved_number_in_any_answer_is_one_renewal() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start_verified(kept_signed_in(2));
    let check = only_ask(&out).id;
    let out = rig.reply(check, devices_body(3, vec![this_device()]));
    let renew = only_ask(&out);
    assert!(renew.url.ends_with(account::MUSIC_LOGIN));
    let renew = renew.id;
    let out = rig.reply(renew, music_body(3));
    assert!(matches!(handed(&out)[..], [Hand::Login { login, .. }] if login.count == 3));
    assert_eq!(asks(&out).len(), 0);
}

#[test]
fn a_refusal_without_anyone_signed_in_asks_nothing_and_says_how_to_renew() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let mut kept = kept_signed_in(4);
    if let Some(saved) = kept.saved.as_mut() {
        saved.session = None;
        saved.sign_out = None;
    }
    rig.start(kept);
    let out = rig.refuse(4);
    assert!(asks(&out).is_empty());
    assert!(matches!(handed(&out)[..], [Hand::Refused { count: 4, .. }]));
    assert!(rig.shown().music.as_deref().unwrap().contains("Sign in"));
}

// ---------------------------------------------------------------------------------------
// The rules that hold across every sequence
// ---------------------------------------------------------------------------------------

/// Runs most of the sequences above on one rig and gives back everything it was told.
fn a_long_run() -> Rig {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(kept_signed_in(4));
    let verify = only_ask(&out).id;
    rig.fail(verify, How::Timeout);
    let out = rig.happen(Happened::Network { up: true });
    let verify = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(verify, hello());
    let check = ask_to(&out, account::LIST_DEVICES).id;
    rig.reply(check, devices_body(4, vec![this_device(), device(9, Some(90), false)]));
    rig.press(Press::OpenDevices);
    let renew = only_ask(&rig.refuse(4)).id;
    rig.reply(renew, (302, Vec::new()));
    let out = rig.happen(Happened::Network { up: true });
    for ask in asks(&out).iter().map(|ask| ask.id).collect::<Vec<_>>() {
        rig.reply(ask, music_body(5));
    }
    rig.happen(Happened::Offline(true));
    rig.happen(Happened::Offline(false));
    let out = rig.press(Press::ForceOut { device: 9 });
    if let Some(id) = asks(&out).first().map(|ask| ask.id) {
        rig.reply(id, done(ForcedOut { music_cut_off: false }, receipt(5)));
    }
    rig.press(Press::ChangePassword { current: Typed::new(PASSWORD), new: Typed::new("another long password"), again: Typed::new("another long password") });
    rig.press(Press::SignOut);
    rig.sign_in(6);
    rig.happen(Happened::Tick);
    rig
}

#[test]
fn the_machine_never_holds_the_player_back() {
    let rig = a_long_run();
    for line in &rig.log {
        let thing: serde_json::Value = serde_json::from_str(line).unwrap();
        let kind = thing.as_object().and_then(|object| object.keys().next().cloned()).unwrap();
        assert!(["ask", "keep", "forget", "show", "hand", "journal"].contains(&kind.as_str()), "{line}");
        if let Some(journal) = thing.get("journal") {
            let what = journal.as_object().and_then(|object| object.keys().next().cloned()).unwrap();
            assert!(["read_events", "read_diagnostics", "taken", "refused", "life_moved", "resend_all"].contains(&what.as_str()), "{line}");
        }
        if let Some(hand) = thing.get("hand") {
            assert!(hand.get("login").is_some() || hand.get("refused").is_some(), "{line}");
        }
    }
    let refused = rig.log.iter().filter(|line| line.contains("\"refused\":{\"count\"")).count();
    assert_eq!(refused, 1, "set aside once, on the one report");
}

#[test]
fn the_session_goes_to_the_backend_alone_and_the_music_login_to_the_player_alone() {
    let rig = a_long_run();
    let salt = hex(&SALT);
    for line in &rig.log {
        let thing: serde_json::Value = serde_json::from_str(line).unwrap();
        if let Some(ask) = thing.get("ask") {
            let url = ask["url"].as_str().unwrap();
            assert!(url.starts_with("https://nexus.example.org/nexus/api/"), "{url}");
            assert!(!url.contains("music.example.org"));
            for secret in [hex(&token(4)), hex(&token(5)), hex(&token(6)), salt.clone()] {
                assert!(!line.contains(&secret), "the music login is in an ask: {line}");
            }
            if let Some(authorization) = ask["authorization"].as_str() {
                assert!(authorization.starts_with("Bearer "));
            }
        }
        if let Some(hand) = thing.get("hand") {
            assert!(!hand.to_string().contains(&hex(&SESSION)), "the session is handed to the player: {line}");
        }
    }
}

#[test]
fn every_ask_is_one_request_with_its_own_number() {
    let rig = a_long_run();
    let ids: Vec<u64> = rig
        .log
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok()?.get("ask")?["id"].as_u64())
        .collect();
    assert!(!ids.is_empty());
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn no_secret_is_shown_by_debug() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let start = rig.start_verified(kept_signed_in(4));
    let mut debug = format!("{start:?}{:?}", kept_signed_in(4));
    debug.push_str(&format!("{:?}", sign_in(NEXUS, EMAIL)));
    let out = rig.press(Press::SignOut);
    let tell = ask_to(&out, account::SIGN_OUT).id;
    rig.fail(tell, How::Connect);
    let out = rig.sign_in(4);
    debug.push_str(&format!("{out:?}{:?}{:?}", rig.client, Random::new([0x42; 32])));
    let (_, body) = signed_in_body(4);
    debug.push_str(&format!("{:?}", AnswerBody::new(body)));
    for secret in [hex(&SESSION), hex(&token(4)), hex(&SALT), PASSWORD.to_owned(), hex(&[0xd5; 32]), hex(&[0x42; 32]), hex(&SIGN_OUT_SECRET)] {
        assert!(!debug.contains(&secret), "{secret} in {debug}");
    }
    assert!(!debug.contains("94, 94, 94"), "session bytes in {debug}");
}

#[test]
fn whatever_an_answer_holds_nothing_panics() {
    let bodies: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"{".to_vec(),
        vec![0xff, 0xfe],
        b"{\"done\":{}}".to_vec(),
        b"{\"done\":{\"result\":{},\"receipt\":{}}}".to_vec(),
        "[".repeat(10_000).into_bytes(),
        b"null".to_vec(),
        refused(Refusal::Malformed).1,
        refused(Refusal::NotAllowed(NotAllowed::Incompatible { speaks: Speaks::new(7, 9).unwrap() })).1,
    ];
    for status in [200, 204, 301, 400, 401, 403, 429, 500, 503] {
        for body in &bodies {
            let mut rig = Rig::new(DeviceKind::Phone);
            let out = rig.start(kept_signed_in(4));
            let verify = only_ask(&out).id;
            let out = rig.reply(verify, (status, body.clone()));
            for ask in asks(&out).iter().map(|ask| ask.id).collect::<Vec<_>>() {
                rig.reply(ask, (status, body.clone()));
            }
            let out = rig.refuse(4);
            for ask in asks(&out).iter().map(|ask| ask.id).collect::<Vec<_>>() {
                rig.reply(ask, (status, body.clone()));
            }
            rig.press(Press::SignOut);
            let hello_ask = asks(&rig.sign_in_press()).first().map(|ask| ask.id);
            if let Some(hello_ask) = hello_ask {
                rig.reply(hello_ask, (status, body.clone()));
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Devices and the password
// ---------------------------------------------------------------------------------------

#[test]
fn the_devices_list_and_forcing_one_out_by_its_session() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    assert!(asks(&rig.press(Press::OpenDevices)).is_empty());
    assert_eq!(rig.shown().devices.state, ListState::Working);
    rig.reply(check, devices_body(4, vec![this_device(), device(9, Some(90), false), device(12, None, false)]));
    let rows = &rig.shown().devices.rows;
    assert_eq!(rows.len(), 3);
    assert!(rows[0].this_one && !rows[0].can_force_out && rows[0].seen == "This device");
    assert!(rows[1].can_force_out && rows[1].seen == "Used yesterday" && rows[1].session == Some(90));
    assert!(!rows[2].can_force_out && rows[2].seen == "Signed out");
    assert!(asks(&rig.press(Press::ForceOut { device: 12 })).is_empty());
    assert!(asks(&rig.press(Press::ForceOut { device: 77 })).is_empty());
    let out = rig.press(Press::ForceOut { device: 9 });
    let force = only_ask(&out);
    assert!(force.url.ends_with(account::FORCE_OUT));
    assert_eq!(body_of(force)["session"], 90, "names the session it ends");
    let force = force.id;
    assert!(asks(&rig.press(Press::ForceOut { device: 9 })).is_empty(), "pressed twice: one request");
    rig.reply(force, done(ForcedOut { music_cut_off: false }, receipt(4)));
    let shown = rig.shown();
    assert!(!shown.devices.rows[1].can_force_out);
    assert!(shown.devices.words.contains("change that too"));
    let out = rig.press(Press::ForceOut { device: 3 });
    assert!(forgets(&out).contains(&Forget::Saved));
}

#[test]
fn changing_the_password() {
    let mut rig = running(4);
    let change = |current: &str, new: &str, again: &str| Press::ChangePassword { current: Typed::new(current), new: Typed::new(new), again: Typed::new(again) };
    assert!(asks(&rig.press(change(PASSWORD, "another long password", "another long passwor"))).is_empty());
    assert_eq!(rig.shown().password.state, PasswordState::Differ);
    assert!(asks(&rig.press(change(PASSWORD, "short", "short"))).is_empty());
    assert_eq!(rig.shown().password.state, PasswordState::NotAllowed);
    assert!(asks(&rig.press(change(PASSWORD, "ADA@example.org", "ADA@example.org"))).is_empty(), "not the email");
    let out = rig.press(change(PASSWORD, "another long password", "another long password"));
    let ask = only_ask(&out);
    assert!(ask.url.ends_with(account::CHANGE_PASSWORD));
    assert_eq!(body_of(ask)["new_password"], "another long password");
    let ask = ask.id;
    rig.reply(ask, refused(Refusal::NotAllowed(NotAllowed::WrongLogin)));
    assert_eq!(rig.shown().password.state, PasswordState::WrongCurrent);
    let ask = only_ask(&rig.press(change(PASSWORD, "another long password", "another long password"))).id;
    rig.reply(ask, refused(Refusal::Busy { retry_after_seconds: Wait::new(30) }));
    assert_eq!(rig.shown().password.words, "Your Nexus server is busy. Try again in 30 seconds.");
    let ask = only_ask(&rig.press(change(PASSWORD, "another long password", "another long password"))).id;
    rig.reply(ask, refused(Refusal::TooManyTries(Wait::new(30).unwrap())));
    assert_eq!(rig.shown().password.state, PasswordState::TooManyTries);
    assert_eq!(rig.shown().password.words, "Too many password attempts. Try again in 30 seconds.");
    let ask = only_ask(&rig.press(change(PASSWORD, "another long password", "another long password"))).id;
    rig.reply(ask, done(PasswordChanged {}, receipt(4)));
    assert_eq!(rig.shown().password.state, PasswordState::Changed);
    assert_eq!(rig.shown().screen, Screen::SignedIn);
}

// ---------------------------------------------------------------------------------------
// The phone's entry point and asks
// ---------------------------------------------------------------------------------------

fn start_json(saved: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"start": {
        "app": {"version": "0.41.0", "kind": "phone", "device_name": "Ada's phone"},
        "kept": {"device_secret": {"secret": hex(&[0xd5; 32]), "backend_id": backend().to_hex()}, "saved": saved, "notes": [], "offline": false},
        "given": {"now_ms": START_MS, "local_offset_minutes": 600, "random": hex(&[0x42; 32])}
    }})
}

fn call(client: &mut Client, value: &serde_json::Value) -> serde_json::Value {
    serde_json::from_slice(&client.call_json(value.to_string().as_bytes())).unwrap()
}

fn answer_json(ask: u64, (status, body): (u16, Vec<u8>)) -> serde_json::Value {
    serde_json::json!({"happened": {
        "event": {"answered": {"ask": ask, "status": status, "body": String::from_utf8(body).unwrap()}},
        "given": {"now_ms": START_MS + 1000}
    }})
}

fn first_ask(out: &serde_json::Value) -> u64 {
    out["do"].as_array().unwrap().iter().find_map(|thing| thing.get("ask")).unwrap()["id"].as_u64().unwrap()
}

#[test]
fn the_json_entry_point_makes_the_same_calls() {
    let mut client = Client::default();
    let out = call(&mut client, &start_json(serde_json::to_value(saved(4)).unwrap()));
    assert_eq!(out["do"][0]["hand"]["login"]["login"]["count"], 4);
    let verify = first_ask(&out);
    let out = call(&mut client, &answer_json(verify, hello()));
    let check = out["do"].as_array().unwrap().iter().find_map(|thing| thing.get("ask")).unwrap();
    assert_eq!(check["method"], "POST");
    assert_eq!(check["generation"], out["generation"]);
    let id = check["id"].as_u64().unwrap();
    // C37: an unstamped "session ended" is obeyed once a fresh check names our backend.
    let out = call(&mut client, &answer_json(id, session_ended()));
    assert!(!out["do"].as_array().unwrap().iter().any(|thing| thing["forget"] == "saved"));
    let out = call(&mut client, &serde_json::json!({"happened": {"event": {"wake": {}},
        "at_ms": 2000, "given": {"now_ms": START_MS + 2000}}}));
    let check = first_ask(&out);
    let out = call(&mut client, &answer_json(check, hello()));
    assert!(out["do"].as_array().unwrap().iter().any(|thing| thing["forget"] == "saved"));
    let out = call(&mut client, &serde_json::json!({"stop": {}}));
    assert_eq!(out["generation"], client.generation());
    assert_eq!(out["do"], serde_json::json!([]));
}

#[test]
fn json_sign_in_distinguishes_working_from_a_failure() {
    let mut client = Client::default();
    let out = call(&mut client, &start_json(serde_json::Value::Null));
    assert_eq!(out["is_signing_in"], false);
    assert_eq!(out["sign_in_is_error"], false);
    let mut press = serde_json::json!({"happened": {
        "event": {"pressed": {"sign_in": {"address": NEXUS, "email": EMAIL, "password": PASSWORD}}},
        "given": {"now_ms": START_MS}
    }});
    let out = call(&mut client, &press);
    assert_eq!(out["is_signing_in"], true);
    assert_eq!(out["sign_in_is_error"], false);
    let out = call(&mut client, &answer_json(first_ask(&out), hello()));
    assert_eq!(out["is_signing_in"], true);
    let out = call(&mut client, &answer_json(first_ask(&out), refused(Refusal::NotAllowed(NotAllowed::WrongLogin))));
    assert_eq!(out["is_signing_in"], false);
    assert_eq!(out["sign_in_is_error"], true);

    press["happened"]["event"]["pressed"]["sign_in"]["address"] = "invalid address".into();
    let out = call(&mut client, &press);
    assert_eq!(out["is_signing_in"], false);
    assert_eq!(out["sign_in_is_error"], true);
}

#[test]
fn json_projects_the_notice_acknowledgement_on_keep_and_restore() {
    let account = serde_json::json!({"backend_id": backend().to_hex(), "account": account(), "version": 1});
    let acknowledged = serde_json::to_value(saved(4)).unwrap();
    let mut pending = acknowledged.clone();
    pending["notice"] = "Recording notice".into();
    let mut client = Client::default();

    let out = call(&mut client, &start_json(pending));
    assert!(out.get("recording_notice_acknowledged").is_none());
    let out = call(&mut client, &serde_json::json!({"happened": {
        "event": {"pressed": {"notice_seen": {}}}, "given": {"now_ms": START_MS}
    }}));
    assert_eq!(out["recording_notice_acknowledged"], account);
    assert!(out["do"].as_array().unwrap().iter().any(|thing| thing["keep"]["saved"].is_object()));

    let out = call(&mut client, &start_json(acknowledged.clone()));
    assert_eq!(out["recording_notice_acknowledged"], account);
    let mut no_session = acknowledged;
    no_session["session"] = serde_json::Value::Null;
    let out = call(&mut client, &start_json(no_session));
    assert!(out.get("recording_notice_acknowledged").is_none());
}

#[test]
fn json_password_attempt_includes_the_wait_for_both_backoff_replies() {
    let mut rig = running(4);
    let chosen = format!("{PASSWORD}-changed");
    for (reason, state, attempt) in [
        (Refusal::Busy { retry_after_seconds: Wait::new(12) }, "busy", 1),
        (Refusal::TooManyTries(Wait::new(12).unwrap()), "too_many_tries", 2),
    ] {
        let out = call(&mut rig.client, &serde_json::json!({"happened": {
            "event": {"pressed": {"change_password": {"current": PASSWORD, "new": chosen, "again": chosen}}},
            "given": {"now_ms": START_MS, "random": hex(&[0x42; 32])}
        }}));
        let started = out["do"].as_array().unwrap().iter()
            .find_map(|thing| thing.get("show")).unwrap();
        assert_eq!(started["password"]["state"], "working");
        assert!(started["password"].get("wait_s").is_none());
        let out = call(&mut rig.client, &answer_json(first_ask(&out), refused(reason)));
        let password = out["do"].as_array().unwrap().iter()
            .find_map(|thing| thing.get("show")).unwrap().get("password").unwrap();
        assert_eq!(password["state"], state);
        assert_eq!(password["attempt"], attempt);
        assert_eq!(password["wait_s"], 12);
    }
}

#[test]
fn json_sharing_waits_a_full_interval_before_a_scoped_hello() {
    let mut rig = running(4);
    let scope = rig.client.app_session().unwrap().scope;
    let line = |client: &mut Client, at_ms, event| call(client, &serde_json::json!({"line": {
        "event": event, "at_ms": at_ms, "given": {"now_ms": START_MS + at_ms}
    }}));
    let client = &mut rig.client;
    let at = client.line_clock() + HELLO_FLOOR_MS;
    line(client, at, serde_json::json!({"configure": {
        "scope": scope, "steering": false, "sharing": false, "eligible_until_ms": u64::MAX
    }}));
    let waiting = |waiting| serde_json::json!({"sharing_waiting": {"scope": scope, "waiting": waiting}});
    let tick = serde_json::json!({"tick": {"scope": scope}});
    let out = line(client, at, waiting(true));
    let due = at + line::RECONCILE_MS;
    assert_eq!(out["line"]["next_ms"], due);
    assert_eq!(line(client, due - 1, tick.clone())["do"], serde_json::json!([]));
    let out = line(client, due, tick.clone());
    let ask = first_ask(&out);
    let mut answer = answer_json(ask, hello());
    answer["happened"]["at_ms"] = (due + 1).into();
    answer["happened"]["given"]["now_ms"] = (START_MS + due + 1).into();
    let out = call(client, &answer);
    assert_eq!(out["line"]["next_ms"], due + line::RECONCILE_MS);
    assert_eq!(line(client, due + line::RECONCILE_MS - 1, tick)["do"], serde_json::json!([]));
    assert!(line(client, due + line::RECONCILE_MS - 1, waiting(false))["line"]["next_ms"].is_null());
}

#[test]
fn json_hello_recheck_without_steering_is_scoped_and_rate_limited() {
    let mut rig = running(4);
    let scope = rig.client.app_session().unwrap().scope;
    let client = &mut rig.client;
    let check = |client: &mut Client, at_ms, scope| call(client, &serde_json::json!({"line": {
        "event": {"check_hello": {"scope": scope}}, "at_ms": at_ms, "given": {"now_ms": START_MS + at_ms}
    }}));
    let mut stale = scope;
    stale.life += 1;
    let at = client.line_clock() + HELLO_FLOOR_MS;
    assert_eq!(check(client, at, stale)["do"], serde_json::json!([]));
    let out = check(client, at, scope);
    let mut answer = answer_json(first_ask(&out), hello());
    answer["happened"]["at_ms"] = (at + 1).into();
    answer["happened"]["given"]["now_ms"] = (START_MS + at + 1).into();
    call(client, &answer);
    assert_eq!(check(client, at + line::RECONCILE_MS - 1, scope)["do"], serde_json::json!([]));
    let out = check(client, at + line::RECONCILE_MS, scope);
    assert!(out["do"][0]["ask"]["url"].as_str().unwrap().ends_with(proto::HELLO));
}

#[test]
fn input_the_entry_point_cannot_read_is_one_fixed_error_and_changes_nothing() {
    let mut client = Client::default();
    let started = call(&mut client, &start_json(serde_json::to_value(saved(4)).unwrap()));
    let generation = client.generation();
    let verify = first_ask(&started);
    let huge = format!(r#"{{"happened":{{"event":{{"answered":{{"ask":1,"status":200,"body_bytes":[{}0]}}}},"given":{{"now_ms":1}}}}}}"#, "0,".repeat(json::CALL_JSON_MAX_BYTES / 2));
    let inputs = [
        String::new(),
        "{".to_owned(),
        r#"{"start":{}}"#.to_owned(),
        huge,
        r#"{"happened":{"event":{"music_looked":{"look":{"inside":true,"permission":false,"unexpected":1},"count":4,"generation":1}},"given":{"now_ms":1}}}"#.to_owned(),
        r#"{"happened":{"event":{"failed":{"ask":1,"failure":{"how":"connect","extra":true}}},"given":{"now_ms":1}}}"#.to_owned(),
        r#"{"happened":{"event":{"tick":{}},"given":{"now_ms":1,"extra":1}}}"#.to_owned(),
        r#"{"happened":{"event":{"answered":{"ask":1,"status":200,"body":"a","body_bytes":[1]}},"given":{"now_ms":1}}}"#.to_owned(),
    ];
    for input in &inputs {
        assert_eq!(client.call_json(input.as_bytes()), br#"{"error":"input"}"#.to_vec());
        assert_eq!(client.generation(), generation, "state untouched");
        assert!(client.waits_for(verify), "the ask is still waited for");
    }
}

#[test]
fn the_backends_line_is_judged_for_the_local_network_before_connecting() {
    let blocked = Look { inside: Some(true), permission: Some(false) };
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let out = rig.press(Press::SignIn { address: NEXUS.to_owned(), email: EMAIL.to_owned(), password: Typed::new(PASSWORD), look: blocked });
    assert!(asks(&out).is_empty(), "nothing is asked: it would be dropped silently");
    assert_eq!(rig.shown().sign_in.state, SignInState::NeedsPermission);
    assert!(rig.shown().sign_in.ask_permission);
    for look in [Look { inside: Some(true), permission: Some(true) }, Look { inside: Some(false), permission: Some(false) }, Look::default()] {
        let mut rig = Rig::new(DeviceKind::Phone);
        rig.start(Kept::default());
        let out = rig.press(Press::SignIn { address: NEXUS.to_owned(), email: EMAIL.to_owned(), password: Typed::new(PASSWORD), look });
        assert_eq!(asks(&out).len(), 1, "{look:?}");
    }
}

#[test]
fn the_music_servers_address_is_judged_apart_from_the_backends() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(kept_signed_in(4));
    let generation = rig.handed;
    rig.happen(Happened::MusicLooked { look: Look { inside: Some(true), permission: Some(false) }, count: 4, generation });
    assert!(rig.shown().music_ask_permission);
    assert!(!rig.shown().ask_permission);
    assert!(rig.shown().music.as_deref().unwrap().contains("home network"));
    assert_eq!(rig.shown().screen, Screen::SignedIn);
    rig.happen(Happened::MusicLooked { look: Look { inside: Some(true), permission: Some(true) }, count: 3, generation });
    assert!(rig.shown().music_ask_permission, "a look at a login no longer held is dropped");
    rig.happen(Happened::MusicLooked { look: Look { inside: Some(true), permission: Some(true) }, count: 4, generation });
    assert!(!rig.shown().music_ask_permission && rig.shown().music.is_none());
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(kept_signed_in(4));
    let generation = rig.handed;
    rig.happen(Happened::MusicLooked { look: Look { inside: Some(true), permission: Some(false) }, count: 4, generation });
    assert!(!rig.shown().music_ask_permission);
}

#[test]
fn a_folder_carries_over_only_to_the_same_music_server_and_user() {
    let handed = login(1);
    assert!(carries_over("https://music.example.org/navidrome", "ada", &handed));
    assert!(carries_over("HTTPS://Music.Example.org/navidrome/", "ada", &handed));
    assert!(!carries_over("https://music.example.org/navidrome", "Ada", &handed));
    assert!(!carries_over("https://music.example.org/other", "ada", &handed));
    assert!(!carries_over("https://music.example.org:8443/navidrome", "ada", &handed));
    assert!(!carries_over("https://other.example.org/navidrome", "ada", &handed));
    assert!(!carries_over("music.example.org/navidrome", "ada", &handed));
    assert!(!carries_over("https://ada@music.example.org/navidrome", "ada", &handed));
}

#[test]
fn the_entry_point_says_whether_an_ask_is_waited_for() {
    let mut client = Client::default();
    let out = call(&mut client, &start_json(serde_json::to_value(saved(4)).unwrap()));
    let id = first_ask(&out);
    assert_eq!(call(&mut client, &serde_json::json!({"waits_for": {"ask": id}}))["waits"], true);
    client.stop();
    assert_eq!(call(&mut client, &serde_json::json!({"waits_for": {"ask": id}}))["waits"], false);
}

#[test]
fn what_keep_writes_is_what_start_reads() {
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start(Kept::default());
    let out = rig.sign_in(4);
    let saved_json = out
        .iter()
        .find_map(|thing| match thing {
            Do::Keep(Keep::Saved(_)) => Some(serde_json::to_value(thing).unwrap()["keep"]["saved"].clone()),
            _ => None,
        })
        .unwrap();
    let mut client = Client::default();
    let out = call(&mut client, &start_json(saved_json));
    assert_eq!(out["do"][0]["hand"]["login"]["login"]["count"], 4);
    let verify = first_ask(&out);
    let out = call(&mut client, &answer_json(verify, hello()));
    let check = out["do"].as_array().unwrap().iter().find_map(|thing| thing.get("ask")).unwrap();
    assert_eq!(check["authorization"], format!("Bearer {}", hex(&SESSION)));
    // And a note: written, read back, told.
    let out = rig.press(Press::SignOut);
    let note_json = out
        .iter()
        .find_map(|thing| match thing {
            Do::Keep(Keep::Note(_)) => Some(serde_json::to_value(thing).unwrap()["keep"]["note"].clone()),
            _ => None,
        })
        .unwrap();
    let mut client = Client::default();
    let start = serde_json::json!({"start": {
        "app": {"version": "0.41.0", "kind": "pc", "device_name": "Ada's PC"},
        "kept": {"notes": [note_json]},
        "given": {"now_ms": START_MS}
    }});
    let out = call(&mut client, &start);
    assert!(!out["do"].as_array().unwrap().iter().any(|thing| thing.get("forget").is_some()), "{out}");
    let verify = first_ask(&out);
    let out = call(&mut client, &answer_json(verify, hello()));
    // One fresh hello at the note's origin releases it.
    let tell = out["do"].as_array().unwrap().iter().find_map(|thing| thing.get("ask")).unwrap();
    assert!(tell["url"].as_str().unwrap().ends_with(account::SIGN_OUT));
}

// ---------------------------------------------------------------------------------------
// The second review (round 2, part B)
// ---------------------------------------------------------------------------------------

#[test]
fn b1_a_busy_renewal_with_a_failed_check_asks_no_renewal_from_its_own_answer() {
    let mut rig = Rig::new(DeviceKind::Phone);
    // (The server stays down here: the check owed after the failure is not answered, C37.)
    rig.confirm = false;
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    let renew = only_ask(&rig.refuse(4)).id;
    rig.fail(check, How::Connect);
    let mut owed = None;
    for _ in 0..3 {
        let out = rig.reply(renew, refused_stamped(Refusal::Busy { retry_after_seconds: None }, receipt(5)));
        assert_eq!(asks_to(&out, account::MUSIC_LOGIN), 0, "{out:?}");
        owed = owed.or(asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id));
    }
    // It is asked at the next reachability event, once: after the fresh check that is out
    // (C37), not before.
    let out = rig.happen(Happened::Network { up: true });
    let out = rig.pace(out);
    assert_eq!(asks_to(&out, account::MUSIC_LOGIN), 0);
    let check = owed.or_else(|| asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)).map(|ask| ask.id)).expect("the check");
    assert_eq!(asks_to(&rig.reply(check, hello()), account::MUSIC_LOGIN), 1);
}

/// Signed in to A at the address; the person signs in again there and B answers.
fn signed_out_at_a_then_b_answers() -> (Rig, Vec<Do>) {
    let mut rig = Rig::new(DeviceKind::Phone);
    let mut kept = kept_signed_in(4);
    if let Some(saved) = kept.saved.as_mut() {
        saved.session = None;
        saved.sign_out = None;
    }
    rig.start(kept);
    let hello_ask = only_ask(&rig.sign_in_press()).id;
    let out = rig.reply(hello_ask, hello_from(stranger(), &["accounts"]));
    (rig, out)
}

#[test]
fn b2_a_sign_in_where_another_backend_now_answers_is_made_as_a_new_device() {
    let (mut rig, out) = signed_out_at_a_then_b_answers();
    let sign_in = ask_to(&out, account::SIGN_IN);
    let body = body_of(sign_in);
    assert_ne!(body["device_secret"], hex(&[0xd5; 32]), "the old secret never goes to the new id");
    assert_eq!(body["device_secret"], hex(&[0x42; 32]), "a new one, from this call's random bytes");
    assert_eq!(body["restore"], serde_json::Value::Null);
    assert!(!out.iter().any(|thing| matches!(thing, Do::Keep(_))), "nothing kept until it succeeds");
    let sign_in = sign_in.id;
    // It succeeds: B's secret is kept, for B.
    let answer = done(
        SignedIn {
            session: Session::from_bytes(SESSION),
            session_id: SessionId::new(SESSION_ID).unwrap(),
            sign_out: revoke(),
            person: person(),
            device: DeviceId::new(3).unwrap(),
            restore: 1,
            music: MusicLoginResult::Login(login(1)),
            notice: Notice::new("Recorded.").unwrap(),
        },
        receipt_full(stranger(), account(), 1, 1, 1),
    );
    let out = rig.reply(sign_in, answer);
    let key = out.iter().find_map(|thing| match thing {
        Do::Keep(Keep::DeviceSecret(key)) => Some(key.clone()),
        _ => None,
    });
    let key = key.unwrap();
    assert_eq!(key.secret.expose_bytes(), &[0x42; 32]);
    assert_eq!(key.backend_id, Some(stranger().to_hex()));
    // Failed instead: nothing of it is kept.
    let (mut rig, out) = signed_out_at_a_then_b_answers();
    let sign_in = ask_to(&out, account::SIGN_IN).id;
    let out = rig.reply(sign_in, refused(Refusal::NotAllowed(NotAllowed::WrongLogin)));
    assert!(!out.iter().any(|thing| matches!(thing, Do::Keep(_))));
}

#[test]
fn b2_a_note_is_refused_once_its_address_names_another_backend() {
    // Queued, then a form's hello at that address names B: the queued telling is no longer
    // waited for, and no new one is made.
    let note = || Note { request: 5, revoke: revoke(), nexus: NEXUS.to_owned(), backend_id: backend().to_hex(), restore: 1, made_ms: START_MS };
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start(Kept { notes: vec![note()], ..Kept::default() });
    let verify = only_ask(&out).id;
    let tell = ask_to(&rig.reply(verify, hello()), account::SIGN_OUT).id;
    assert!(rig.client.waits_for(tell));
    let hello_ask = ask_to(&rig.sign_in_press(), proto::HELLO).id;
    rig.reply(hello_ask, hello_from(stranger(), &["accounts"]));
    assert!(!rig.client.waits_for(tell), "a queued note");
    rig.confirm = false;
    rig.now += TELL_EVERY_MS;
    let out = rig.happen(Happened::Tick);
    assert_eq!(asks_to(&out, account::SIGN_OUT), 0, "a new one");
    if let Some(check) = asks(&out).into_iter().find(|ask| ask.url.ends_with(proto::HELLO)) {
        let out = rig.reply(check.id, hello_from(stranger(), &["accounts"]));
        assert_eq!(asks_to(&out, account::SIGN_OUT), 0);
        assert!(forgets(&out).is_empty());
    }
    // The same across stop: a parted telling is refused after a mismatching hello.
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start(Kept { notes: vec![note()], ..Kept::default() });
    let verify = only_ask(&out).id;
    let tell = ask_to(&rig.reply(verify, hello()), account::SIGN_OUT).id;
    rig.client.stop();
    assert!(!rig.client.waits_for(tell));
    rig.start(Kept::default());
    let hello_ask = ask_to(&rig.sign_in_press(), proto::HELLO).id;
    rig.reply(hello_ask, hello_from(stranger(), &["accounts"]));
    assert!(!rig.client.waits_for(tell));
    // And after a stamped answer from another backend: a note made then is not told there.
    let mut rig = running(4);
    let out = rig.press(Press::OpenDevices);
    let list = ask_to(&out, account::LIST_DEVICES).id;
    rig.reply(list, done(DevicePage::new(vec![], false).unwrap(), receipt_full(stranger(), account(), 1, 1, 4)));
    rig.confirm = false;
    let out = rig.press(Press::SignOut);
    assert!(kept_note(&out).is_some(), "the sign-out is still lasting on the device");
    assert_eq!(asks_to(&out, account::SIGN_OUT), 0, "but its note is not told where B answers");
    rig.confirm = false;
    rig.now += TELL_EVERY_MS;
    assert_eq!(asks_to(&rig.happen(Happened::Tick), account::SIGN_OUT), 0);
}

#[test]
fn b3_a_sign_out_cut_short_is_finished_at_start_and_its_login_not_handed() {
    for offline in [false, true] {
        let mut rig = Rig::new(DeviceKind::Phone);
        let note = Note { request: 5, revoke: revoke(), nexus: NEXUS.to_owned(), backend_id: backend().to_hex(), restore: 1, made_ms: START_MS };
        let mut kept = kept_signed_in(4);
        kept.notes = vec![note];
        kept.offline = offline;
        let out = rig.start(kept);
        assert!(matches!(&out[0], Do::Forget(Forget::Saved)), "{out:?}");
        assert!(handed(&out).is_empty(), "the signed-out login is not handed");
        assert!(asks(&out).iter().all(|ask| ask.authorization.is_none()), "the session is not checked");
        assert_eq!(rig.shown().screen, Screen::SignIn);
    }
}

#[test]
fn b3_notes_are_keyed_by_backend_and_session() {
    let a = Note { request: 5, revoke: revoke(), nexus: NEXUS.to_owned(), backend_id: backend().to_hex(), restore: 1, made_ms: START_MS };
    let b = Note { request: 6, revoke: revoke(), nexus: "https://other.example.net".to_owned(), backend_id: stranger().to_hex(), restore: 1, made_ms: START_MS };
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start(Kept { notes: vec![a, b], ..Kept::default() });
    assert!(forgets(&out).is_empty(), "the same session number at two backends is two notes");
    let mut tells = Vec::new();
    for verify in asks(&out).iter().map(|ask| (ask.id, ask.url.clone())).collect::<Vec<_>>() {
        let answer = if verify.1.contains("other.example.net") { hello_from(stranger(), &["accounts"]) } else { hello() };
        tells.extend(asks(&rig.reply(verify.0, answer)).iter().map(|ask| (ask.id, ask.url.clone())));
    }
    assert_eq!(tells.len(), 2, "both are told");
    // The unstamped "session ended" for A's settles A's alone.
    let a_tell = tells.iter().find(|(_, url)| url.starts_with(NEXUS)).unwrap().0;
    let out = rig.reply(a_tell, session_ended());
    assert_eq!(forgets(&out), vec![note_forget(SESSION_ID)]);
}

#[test]
fn b3_past_four_the_new_note_is_kept_first_and_the_oldest_retired() {
    let notes: Vec<Note> = (1..=4)
        .map(|n| Note {
            request: n,
            revoke: SignOutNote { session: SessionId::new(100 + n).unwrap(), secret: SignOutSecret::from_bytes([n as u8; 32]) },
            nexus: NEXUS.to_owned(),
            backend_id: backend().to_hex(),
            restore: 1,
            made_ms: START_MS - 1000 * n,
        })
        .collect();
    let mut rig = Rig::new(DeviceKind::Pc);
    let mut kept = kept_signed_in(4);
    kept.notes = notes;
    let out = rig.start(kept);
    let verify = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(verify, hello());
    let oldest = asks(&out).iter().find(|ask| ask.url.ends_with(account::SIGN_OUT) && body_of(ask)["revoke"]["session"] == 104).map(|ask| ask.id).unwrap();
    let out = rig.press(Press::SignOut);
    let keep_at = out.iter().position(|thing| matches!(thing, Do::Keep(Keep::Note(_)))).unwrap();
    let forget_at = out.iter().position(|thing| matches!(thing, Do::Forget(forget) if *forget == note_forget(104))).unwrap();
    assert!(keep_at < forget_at, "the new one is kept before the oldest goes");
    assert!(!rig.client.waits_for(oldest), "its telling is retired");
    assert!(rig.reply(oldest, done(SignedOut {}, receipt(1))).iter().all(|thing| !matches!(thing, Do::Forget(_))));
    // More than four at start: trimmed, oldest first.
    let six: Vec<Note> = (1..=6)
        .map(|n| Note {
            request: n,
            revoke: SignOutNote { session: SessionId::new(200 + n).unwrap(), secret: SignOutSecret::from_bytes([n as u8; 32]) },
            nexus: NEXUS.to_owned(),
            backend_id: backend().to_hex(),
            restore: 1,
            made_ms: START_MS - 1000 * n,
        })
        .collect();
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start(Kept { notes: six, ..Kept::default() });
    assert_eq!(forgets(&out), vec![note_forget(205), note_forget(206)]);
}

fn json_start(kept: serde_json::Value) -> (Client, serde_json::Value) {
    let mut client = Client::default();
    let start = serde_json::json!({"start": {
        "app": {"version": "0.41.0", "kind": "phone", "device_name": "Ada's phone"},
        "kept": kept,
        "given": {"now_ms": START_MS, "local_offset_minutes": 600, "random": hex(&[0x42; 32])}
    }});
    let out = call(&mut client, &start);
    (client, out)
}

fn has_forget(out: &serde_json::Value, forget: serde_json::Value) -> bool {
    out["do"].as_array().unwrap().iter().any(|thing| thing.get("forget") == Some(&forget))
}

fn hands_a_login(out: &serde_json::Value) -> bool {
    out["do"].as_array().unwrap().iter().any(|thing| thing["hand"].get("login").is_some())
}

#[test]
fn take3_an_unknown_member_in_the_kept_music_login_forgets_what_was_saved() {
    let mut saved_json = serde_json::to_value(saved(4)).unwrap();
    saved_json["music"]["unexpected"] = serde_json::json!(1);
    let (_, out) = json_start(serde_json::json!({"saved": saved_json}));
    assert!(out.get("error").is_none(), "the start is never refused for what was kept: {out}");
    assert!(has_forget(&out, serde_json::json!("saved")));
    assert!(!hands_a_login(&out), "nothing is handed");
    let shown = out["do"].as_array().unwrap().iter().find_map(|thing| thing.get("show")).unwrap();
    assert_eq!(shown["screen"], "sign_in");
    // An older form of it, likewise.
    let mut saved_json = serde_json::to_value(saved(4)).unwrap();
    saved_json["music"]["token"] = serde_json::json!("not hex");
    let (_, out) = json_start(serde_json::json!({"saved": saved_json}));
    assert!(has_forget(&out, serde_json::json!("saved")) && !hands_a_login(&out));
}

#[test]
fn take3_an_unreadable_device_key_beside_a_good_saved_is_forgotten_and_the_music_handed() {
    let saved_json = serde_json::to_value(saved(4)).unwrap();
    // The form of 763325d: the key as a bare hex string.
    let (_, out) = json_start(serde_json::json!({"device_secret": hex(&[0xd5; 32]), "saved": saved_json}));
    assert!(out.get("error").is_none(), "{out}");
    assert_eq!(out["do"][0]["hand"]["login"]["login"]["count"], 4, "the player first");
    assert!(has_forget(&out, serde_json::json!("device_secret")));
    // A new one is made, for whichever backend is signed in to next.
    assert!(out["do"].as_array().unwrap().iter().any(|thing| thing["keep"].get("device_secret").is_some()));
}

#[test]
fn take3_an_unreadable_note_beside_a_good_saved_is_forgotten_by_its_place() {
    let saved_json = serde_json::to_value(saved(4)).unwrap();
    let good = serde_json::to_value(Note { request: 5, revoke: SignOutNote { session: SessionId::new(99).unwrap(), secret: SignOutSecret::from_bytes([3; 32]) }, nexus: NEXUS.to_owned(), backend_id: backend().to_hex(), restore: 1, made_ms: START_MS }).unwrap();
    let (_, out) = json_start(serde_json::json!({"saved": saved_json, "notes": [good, {"older": "form"}]}));
    assert!(out.get("error").is_none(), "{out}");
    assert_eq!(out["do"][0]["hand"]["login"]["login"]["count"], 4);
    assert!(has_forget(&out, serde_json::json!({"unreadable_note": {"index": 1}})));
    assert!(!has_forget(&out, serde_json::json!({"note": {"backend_id": backend().to_hex(), "session": 99}})), "the good one is kept");
}

#[test]
fn take1_two_spellings_of_an_address_are_one_address() {
    // Saved with the trailing slash; the note without: one hello, and both trusted from it.
    let mut kept = kept_signed_in(4);
    if let Some(saved) = kept.saved.as_mut() {
        saved.nexus = format!("{NEXUS}/");
    }
    kept.notes = vec![Note { request: 5, revoke: SignOutNote { session: SessionId::new(99).unwrap(), secret: SignOutSecret::from_bytes([3; 32]) }, nexus: NEXUS.to_owned(), backend_id: backend().to_hex(), restore: 1, made_ms: START_MS }];
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start(kept);
    assert_eq!(asks_to(&out, proto::HELLO), 1, "{out:?}");
    let verify = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(verify, hello());
    assert_eq!(asks_to(&out, account::LIST_DEVICES), 1);
    let tell = ask_to(&out, account::SIGN_OUT).id;
    // A sign-in hello typed the other way that names another backend refuses the note too.
    rig.press(Press::SignOut);
    let hello_ask = ask_to(&rig.press(sign_in("nexus.example.org", EMAIL)), proto::HELLO).id;
    rig.reply(hello_ask, hello_from(stranger(), &["accounts"]));
    assert!(!rig.client.waits_for(tell));
}

#[test]
fn take2_a_clock_set_back_does_not_make_a_sign_out_drop_its_own_note() {
    let notes: Vec<Note> = (1..=4)
        .map(|n| Note {
            request: n,
            revoke: SignOutNote { session: SessionId::new(100 + n).unwrap(), secret: SignOutSecret::from_bytes([n as u8; 32]) },
            nexus: NEXUS.to_owned(),
            backend_id: backend().to_hex(),
            restore: 1,
            made_ms: START_MS + 1000 * n,
        })
        .collect();
    let mut rig = Rig::new(DeviceKind::Pc);
    let mut kept = kept_signed_in(4);
    kept.notes = notes;
    rig.start(kept);
    // The clock is now before all four.
    let out = rig.press(Press::SignOut);
    let new = kept_note(&out).unwrap();
    assert_eq!(new.session(), SESSION_ID);
    assert!(!forgets(&out).contains(&note_forget(SESSION_ID)), "its own note is kept: {out:?}");
    assert!(forgets(&out).contains(&note_forget(101)), "the oldest of the four before it goes");
}

#[test]
fn b4_an_answer_larger_than_its_ask_allows_is_refused_and_the_ask_still_waited_for() {
    let mut client = Client::default();
    let out = call(&mut client, &start_json(serde_json::to_value(saved(4)).unwrap()));
    let verify = first_ask(&out);
    let big = "x".repeat(proto::HELLO_MAX_BYTES + 1);
    let answer = serde_json::json!({"happened": {"event": {"answered": {"ask": verify, "status": 200, "body": big}}, "given": {"now_ms": START_MS}}});
    assert_eq!(client.call_json(answer.to_string().as_bytes()), br#"{"error":"input"}"#.to_vec());
    assert!(client.waits_for(verify));
    let out = call(&mut client, &answer_json(verify, hello()));
    assert!(out["do"].as_array().unwrap().iter().any(|thing| thing.get("ask").is_some()), "the right answer is still taken");
}

#[test]
fn b8_a_different_account_with_no_music_login_takes_the_old_one_from_the_player() {
    for music in [MusicLoginResult::NoneSetYet, MusicLoginResult::UnusableNow] {
        let mut rig = Rig::new(DeviceKind::Phone);
        let out = rig.start_verified(kept_signed_in(4));
        let check = only_ask(&out).id;
        rig.reply(check, refused(Refusal::NotSignedIn(NotSignedIn::DataPutBack)));
        rig.happen(Happened::MusicLooked { look: Look { inside: Some(true), permission: Some(false) }, count: 4, generation: rig.handed });
        assert!(rig.shown().music_ask_permission);
        assert!(rig.shown().plays, "A's login still plays after start again");
        let hello_ask = only_ask(&rig.sign_in_press()).id;
        let sign_in = only_ask(&rig.reply(hello_ask, hello())).id;
        let out = rig.reply(sign_in, signed_in_as(0, music));
        assert!(handed(&out).iter().any(|hand| matches!(hand, Hand::NoLogin { .. })), "{out:?}");
        assert!(!rig.shown().plays);
        assert!(!rig.shown().music_ask_permission, "the old permission decision is reset");
    }
}

#[test]
fn b11_too_old_belongs_to_the_backend_that_said_it() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    rig.reply(check, refused(Refusal::NotAllowed(NotAllowed::Incompatible { speaks: Speaks::new(7, 9).unwrap() })));
    rig.press(Press::SignOut);
    let hello_ask = only_ask(&rig.press(sign_in("other.example.net", EMAIL))).id;
    let sign_in = only_ask(&rig.reply(hello_ask, hello())).id;
    rig.reply(sign_in, signed_in_body(1));
    assert!(!rig.shown().row.contains("too old"), "{}", rig.shown().row);
}

#[test]
fn b12_a_force_out_answer_clears_only_a_row_still_naming_its_session() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    rig.reply(check, devices_body(4, vec![this_device(), device(9, Some(90), false)]));
    let force = only_ask(&rig.press(Press::ForceOut { device: 9 })).id;
    let refresh = ask_to(&rig.press(Press::OpenDevices), account::LIST_DEVICES).id;
    rig.reply(refresh, devices_body(4, vec![this_device(), device(9, Some(91), false)]));
    rig.reply(force, done(ForcedOut { music_cut_off: true }, receipt(4)));
    let row = rig.shown().devices.rows.iter().find(|row| row.id == 9).unwrap().clone();
    assert_eq!(row.session, Some(91));
    assert!(row.can_force_out, "the newer session is left as it is");
}

#[test]
fn b10_after_a_mismatch_the_music_line_says_sign_in_and_a_notes_address_is_not_the_rows() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(kept_signed_in(4));
    let verify = only_ask(&out).id;
    rig.refuse(4);
    rig.reply(verify, hello_from(stranger(), &["accounts"]));
    assert!(rig.shown().music.as_deref().unwrap().contains("Sign in"), "{:?}", rig.shown().music);
    // A note at another address reached, the active one not: the row does not say connected.
    let note = Note { request: 5, revoke: revoke(), nexus: "https://other.example.net".to_owned(), backend_id: stranger().to_hex(), restore: 1, made_ms: START_MS };
    let mut kept = kept_signed_in(4);
    kept.notes = vec![note];
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start(kept);
    let ours = asks(&out).iter().find(|ask| ask.url.starts_with(NEXUS)).unwrap().id;
    let theirs = asks(&out).iter().find(|ask| ask.url.contains("other.example.net")).unwrap().id;
    rig.fail(ours, How::Connect);
    rig.reply(theirs, hello_from(stranger(), &["accounts"]));
    assert!(rig.shown().row.contains("not reachable"), "{}", rig.shown().row);
}

// ---------------------------------------------------------------------------------------
// The sending half (13.3, 14.4): events and Diagnostics, by the same rules as every ask
// ---------------------------------------------------------------------------------------

use crate::nexus::events::{self as ev, Kind, SearchedIn};

fn ours() -> JournalAccount {
    JournalAccount { backend_id: backend(), account: account() }
}

fn event_id(n: u64) -> EventId {
    let mut bytes = [0xe0; 16];
    bytes[..8].copy_from_slice(&n.to_le_bytes());
    EventId::from_bytes(bytes)
}

/// A small event, numbered in the device's order.
fn placed(n: u64) -> Placed {
    ev::Record::new(event_id(n), START_MS, Kind::Search { words: format!("words {n}"), found: 1, where_: SearchedIn::Library }).unwrap().place(n).unwrap()
}

/// A large one: three texts of 200 two-byte characters.
fn big(n: u64) -> Placed {
    let text = "é".repeat(200);
    let kind = Kind::Start {
        genres: Vec::new(),
        song_id: format!("song-{n}"),
        title: text.clone(),
        artist: text.clone(),
        album: text,
        from: ev::PlayedFrom::Queue,
        began: ev::Began::NextInQueue,
        sound: ev::Sound::Streamed,
        position_ms: 0,
    };
    ev::Record::new(event_id(n), START_MS, kind).unwrap().place(n).unwrap()
}

fn journal(out: &[Do]) -> Vec<&JournalDo> {
    out.iter()
        .filter_map(|thing| match thing {
            Do::Journal(journal) => Some(journal),
            _ => None,
        })
        .collect()
}

/// The read of events asked in `out`: its number, where it starts, and its life.
fn read_asked(out: &[Do]) -> Option<(u64, u64, u64)> {
    journal(out).into_iter().find_map(|journal| match journal {
        JournalDo::ReadEvents { read, from_sequence, life, account, max_events, max_bytes } => {
            assert_eq!((*account, *max_events, *max_bytes), (ours(), ev::BATCH_EVENTS, ev::BATCH_BYTES));
            Some((*read, *from_sequence, *life))
        }
        _ => None,
    })
}

fn diag_read_asked(out: &[Do]) -> Option<u64> {
    journal(out).into_iter().find_map(|journal| match journal {
        JournalDo::ReadDiagnostics { read } => Some(*read),
        _ => None,
    })
}

fn index_of(out: &[Do], what: impl Fn(&Do) -> bool) -> usize {
    out.iter().position(what).unwrap_or_else(|| panic!("not in {out:?}"))
}

impl Rig {
    fn waiting(&mut self, life: u64, pending: u64, from_sequence: u64) -> Vec<Do> {
        self.happen(Happened::EventsWaiting { account: ours(), life, pending, from_sequence })
    }

    fn events_read(&mut self, read: u64, life: u64, events: Vec<Placed>) -> Vec<Do> {
        self.happen(Happened::EventsRead { read, account: ours(), life, events })
    }

    /// Events waiting, read, and sent: the batch's ask.
    fn send(&mut self, events: Vec<Placed>) -> u64 {
        let out = self.waiting(1, events.len() as u64, events[0].sequence());
        let (read, _, life) = read_asked(&out).expect("a read");
        let out = self.events_read(read, life, events);
        ask_to(&out, ev::SEND_PATH).id
    }
}

fn batch_done(answers: &[(u64, ev::Outcome)], life: u64) -> (u16, Vec<u8>) {
    let answers = answers.iter().map(|(n, outcome)| ev::Answered { id: event_id(*n), outcome: *outcome }).collect();
    done(ev::BatchAnswer::new(answers).unwrap(), receipt_full(backend(), account(), 1, life, 4))
}

fn report_text() -> String {
    let about = diag::About {
        version: Version { major: 0, minor: 41, patch: 0 },
        device: DeviceKind::Phone,
        os: Version { major: 14, minor: 0, patch: 0 },
        signed_in: true,
        https: true,
        offline: false,
        local_permission: Some(true),
        android_auto: Some(false),
        loss: ev::LossCounts::default(),
        pc: None,
    };
    diag::Report { about, record: diag::Record::default() }.text().unwrap()
}

#[test]
fn events_waiting_are_sent_in_batches_answered_one_by_one() {
    let mut rig = running(4);
    let out = rig.waiting(1, 3, 1);
    // Read by the journal's reader, the signed-in account's, in its life, from the oldest.
    let (read, from, life) = read_asked(&out).unwrap();
    assert_eq!((from, life), (1, 1));
    assert!(asks(&out).is_empty(), "nothing is sent before it is read");
    let out = rig.events_read(read, 1, vec![placed(1), placed(2), placed(3)]);
    let ask = ask_to(&out, ev::SEND_PATH);
    assert_eq!(ask.url, format!("{NEXUS}{}", ev::SEND_PATH));
    assert_eq!(ask.authorization.as_ref().unwrap().expose(), format!("Bearer {}", hex(&SESSION)));
    assert_eq!(ask.max_body, ev::BATCH_REPLY_BYTES);
    let body = body_of(ask);
    assert_eq!(body["life"], 1);
    assert_eq!(body["events"].as_array().unwrap().len(), 3);
    let id = ask.id;
    assert!(rig.client.waits_for(id));
    // Each answered by itself: taken, refused (final), not dealt with (later).
    let out = rig.reply(id, batch_done(&[(1, ev::Outcome::Taken), (2, ev::Outcome::Refused)], 1));
    let changed = journal(&out);
    assert!(matches!(changed[0], JournalDo::Taken { ids, life: 1, at_ms, .. } if ids == &vec![event_id(1)] && *at_ms == rig.now), "{out:?}");
    assert!(matches!(changed[1], JournalDo::Refused { ids, life: 1, .. } if ids == &vec![event_id(2)]), "{out:?}");
    // More may wait: read on from after what was sent, in this same round.
    let (read, from, _) = read_asked(&out).unwrap();
    assert_eq!(from, 4);
    // Nothing more: the round is over, and nothing is read or asked again by itself.
    let out = rig.events_read(read, 1, Vec::new());
    assert!(journal(&out).is_empty() && asks(&out).is_empty(), "{out:?}");
    rig.now += 2 * TICK_MS;
    let out = rig.happen(Happened::Tick);
    assert!(read_asked(&out).is_none() && asks_to(&out, ev::SEND_PATH) == 0, "{out:?}");
}

#[test]
fn a_bare_tick_never_sends_events() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start(kept_signed_in(4));
    // Events wait before the hello is read: nothing is read or sent yet.
    let verify = ask_to(&out, proto::HELLO).id;
    let out = rig.waiting(1, 5, 1);
    assert!(read_asked(&out).is_none(), "{out:?}");
    for _ in 0..3 {
        rig.now += TICK_MS;
        assert!(read_asked(&rig.happen(Happened::Tick)).is_none());
    }
    // That first hello expired. Events go only after a fresh confirmation.
    assert!(!rig.client.knows_ask(verify));
    let out = rig.happen(Happened::Look { origin: NEXUS.to_owned() });
    let out = rig.pace(out);
    let check = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(check, hello());
    assert!(read_asked(&out).is_some(), "{out:?}");
}

#[test]
fn an_event_written_while_a_batch_is_out_is_not_lost_and_is_sent_next() {
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1), placed(2)]);
    // A flush meanwhile: noted, and nothing more is read while the batch is out.
    let out = rig.waiting(1, 3, 1);
    assert!(read_asked(&out).is_none() && asks(&out).is_empty(), "{out:?}");
    let out = rig.reply(batch, batch_done(&[(1, ev::Outcome::Taken), (2, ev::Outcome::Taken)], 1));
    let (read, from, _) = read_asked(&out).unwrap();
    assert_eq!(from, 3);
    let out = rig.events_read(read, 1, vec![placed(3)]);
    let ask = ask_to(&out, ev::SEND_PATH);
    assert_eq!(body_of(ask)["events"][0]["id"], event_id(3).to_hex());
}

#[test]
fn a_batch_is_500_events_and_512_kib_at_most() {
    let mut rig = running(4);
    let many: Vec<Placed> = (1..=600).map(placed).collect();
    let out = rig.waiting(1, 600, 1);
    let (read, _, _) = read_asked(&out).unwrap();
    let out = rig.events_read(read, 1, many);
    let ask = ask_to(&out, ev::SEND_PATH);
    assert_eq!(body_of(ask)["events"].as_array().unwrap().len(), ev::BATCH_EVENTS);
    let ask = ask.id;
    // All taken: the next read starts after the 500th.
    let answers: Vec<(u64, ev::Outcome)> = (1..=500).map(|n| (n, ev::Outcome::Taken)).collect();
    let out = rig.reply(ask, batch_done(&answers, 1));
    assert_eq!(read_asked(&out).unwrap().1, 501);

    let mut rig = running(4);
    let large: Vec<Placed> = (1..=500).map(big).collect();
    let out = rig.waiting(1, 500, 1);
    let (read, _, _) = read_asked(&out).unwrap();
    let out = rig.events_read(read, 1, large);
    let ask = ask_to(&out, ev::SEND_PATH);
    let bytes = ask.body.as_ref().unwrap().expose().len();
    let sent = body_of(ask)["events"].as_array().unwrap().len();
    assert!(bytes <= ev::BATCH_BYTES && sent < 500 && sent > 100, "{bytes} bytes, {sent} events");
}

#[test]
fn start_again_sends_every_event_still_held() {
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    let out = rig.reply(batch, refused(Refusal::NotSignedIn(NotSignedIn::DataPutBack)));
    // Every event held for this backend is to be sent again, told before the session goes.
    let resend = index_of(&out, |thing| matches!(thing, Do::Journal(JournalDo::ResendAll { backend_id }) if *backend_id == backend()));
    let dropped = index_of(&out, |thing| matches!(thing, Do::Keep(Keep::Saved(saved)) if saved.session.is_none()));
    assert!(resend < dropped, "{out:?}");
    // Not signed in: nothing goes, whatever waits.
    assert!(read_asked(&rig.waiting(1, 1, 1)).is_none());
    // Signed in again: the journal is told the life, after it is kept; then what waits goes,
    // from that answer.
    let out = rig.sign_in(4);
    let kept = index_of(&out, |thing| matches!(thing, Do::Keep(Keep::Saved(saved)) if saved.session.is_some()));
    let life = index_of(&out, |thing| matches!(thing, Do::Journal(JournalDo::LifeMoved { life: 1, .. })));
    let read = index_of(&out, |thing| matches!(thing, Do::Journal(JournalDo::ReadEvents { life: 1, .. })));
    assert!(kept < life && life < read, "{out:?}");
}

#[test]
fn events_of_an_earlier_life_are_not_sent() {
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1), placed(2)]);
    // The answer's stamp shows a new life: "the life has moved", not refusals.
    let out = rig.reply(batch, batch_done(&[(1, ev::Outcome::Refused), (2, ev::Outcome::Refused)], 2));
    let kept = index_of(&out, |thing| matches!(thing, Do::Keep(Keep::Saved(saved)) if saved.life == 2));
    let moved = index_of(&out, |thing| matches!(thing, Do::Journal(JournalDo::LifeMoved { life: 2, account }) if *account == ours()));
    assert!(kept < moved, "nothing is removed before the new life is kept: {out:?}");
    assert!(!journal(&out).iter().any(|journal| matches!(journal, JournalDo::Taken { .. } | JournalDo::Refused { .. })), "{out:?}");
    // What the journal still says of the earlier life is not read or sent.
    assert!(read_asked(&rig.waiting(1, 2, 1)).is_none());
    // The new life's events are, read under it.
    let out = rig.waiting(2, 1, 9);
    let (read, from, life) = read_asked(&out).unwrap();
    assert_eq!((from, life), (9, 2));
    // A read handed back under the earlier life is dropped.
    let out = rig.happen(Happened::EventsRead { read, account: ours(), life: 1, events: vec![placed(9)] });
    assert_eq!(asks_to(&out, ev::SEND_PATH), 0, "{out:?}");
}

#[test]
fn an_events_read_for_another_account_or_after_a_stop_is_dropped() {
    let mut rig = running(4);
    let out = rig.waiting(1, 1, 1);
    let (read, _, _) = read_asked(&out).unwrap();
    // Another account's read under the same number: dropped.
    let other = JournalAccount { backend_id: backend(), account: AccountId::new(ACCOUNT + 1).unwrap() };
    let out = rig.happen(Happened::EventsRead { read, account: other, life: 1, events: vec![placed(1)] });
    assert_eq!(asks_to(&out, ev::SEND_PATH), 0);
    // And the read is over: the right one now is not waited for either.
    let out = rig.events_read(read, 1, vec![placed(1)]);
    assert_eq!(asks_to(&out, ev::SEND_PATH), 0);

    let mut rig = running(4);
    let out = rig.waiting(1, 1, 1);
    let (read, _, _) = read_asked(&out).unwrap();
    rig.client.stop();
    // The backend at this address was read this run: no second hello (as built).
    rig.start(kept_signed_in(4));
    let out = rig.events_read(read, 1, vec![placed(1)]);
    assert_eq!(asks_to(&out, ev::SEND_PATH), 0, "a read asked before the stop: {out:?}");
    // A summary for an account not signed in is not acted on.
    let out = rig.happen(Happened::EventsWaiting { account: other, life: 1, pending: 4, from_sequence: 1 });
    assert!(read_asked(&out).is_none());
}

#[test]
fn the_sending_half_keeps_the_fence() {
    // Offline: nothing read, nothing asked, and a queued batch fails waits_for.
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    rig.happen(Happened::Offline(true));
    assert!(!rig.client.waits_for(batch));
    let out = rig.waiting(1, 2, 1);
    assert!(read_asked(&out).is_none() && asks(&out).is_empty(), "{out:?}");
    // Offline off: what waits goes again.
    let out = rig.happen(Happened::Offline(false));
    assert!(read_asked(&out).is_some(), "{out:?}");

    // A read answered after Offline went on asks nothing.
    let mut rig = running(4);
    let (read, _, _) = read_asked(&rig.waiting(1, 1, 1)).unwrap();
    rig.happen(Happened::Offline(true));
    assert!(asks(&rig.events_read(read, 1, vec![placed(1)])).is_empty());

    // A sign-out: a batch out is no longer waited for, and nothing more is read.
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    rig.press(Press::SignOut);
    assert!(!rig.client.waits_for(batch));
    assert!(read_asked(&rig.waiting(1, 2, 1)).is_none());

    // An account switch: Diagnostics read before it is not sent after it.
    let mut rig = running(4);
    rig.happen(Happened::InUse(true));
    rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
    rig.now += diag::FAULT_WAIT_MS;
    let read = diag_read_asked(&rig.happen(Happened::Tick)).unwrap();
    rig.client.stop();
    rig.start(kept_signed_in(4));
    let out = rig.happen(Happened::DiagnosticsRead { read, text: Some(report_text()) });
    assert_eq!(asks_to(&out, diag::SEND_PATH), 0, "{out:?}");
}

#[test]
fn a_busy_events_answer_with_a_failed_check_asks_nothing_from_its_own_answer() {
    let mut rig = running(4);
    // The backend could not be reached a moment ago.
    let devices = only_ask(&rig.press(Press::OpenDevices)).id;
    rig.fail(devices, How::Connect);
    let batch = rig.send(vec![placed(1)]);
    let busy = refused_stamped(Refusal::Busy { retry_after_seconds: None }, receipt(4));
    let out = rig.reply(batch, busy);
    assert!(read_asked(&out).is_none() && asks_to(&out, ev::SEND_PATH) == 0, "not from its own answer: {out:?}");
    // The same number of events waiting is no change.
    assert!(read_asked(&rig.waiting(1, 1, 1)).is_none());
    // The network coming back is: it is read and sent again, once.
    let out = rig.happen(Happened::Network { up: true });
    assert!(read_asked(&out).is_some(), "{out:?}");
}

#[test]
fn a_held_batch_waits_for_more_events_and_for_the_wait_the_backend_asked() {
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    let busy = refused_stamped(Refusal::Busy { retry_after_seconds: Wait::new(30) }, receipt(4));
    assert!(read_asked(&rig.reply(batch, busy)).is_none());
    assert!(read_asked(&rig.waiting(1, 1, 1)).is_none(), "nothing changed");
    rig.now += 10_000;
    assert!(read_asked(&rig.waiting(1, 2, 1)).is_none(), "more, but before the 30 seconds");
    rig.now += 25_000;
    assert!(read_asked(&rig.happen(Happened::Tick)).is_none(), "a tick is not a change");
    assert!(read_asked(&rig.waiting(1, 3, 1)).is_some(), "more, after the 30 seconds");

    // All "not dealt with" (the backend is full, 13.4): held the same way.
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1), placed(2)]);
    let out = rig.reply(batch, batch_done(&[(1, ev::Outcome::NotDealtWith)], 1));
    assert!(journal(&out).is_empty(), "{out:?}");
    assert!(read_asked(&rig.waiting(1, 2, 1)).is_none());
    assert!(read_asked(&rig.waiting(1, 3, 1)).is_some());

    // A failure: held until the backend may be reachable, more events or not.
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    rig.fail(batch, How::Timeout);
    assert!(read_asked(&rig.waiting(1, 5, 1)).is_none());
    assert!(read_asked(&rig.happen(Happened::Network { up: true })).is_some());

    // An answer that does not read: held.
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    rig.reply(batch, (200, b"{\"result\":".to_vec()));
    assert!(read_asked(&rig.waiting(1, 1, 1)).is_none());
}

#[test]
fn a_hold_is_lifted_only_by_more_of_the_signed_in_accounts_events() {
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    rig.reply(batch, batch_done(&[(1, ev::Outcome::NotDealtWith)], 1));
    let other = JournalAccount { backend_id: backend(), account: AccountId::new(ACCOUNT + 1).unwrap() };
    rig.happen(Happened::EventsWaiting { account: other, life: 1, pending: 50, from_sequence: 1 });
    // Our own summary, the same as when it held: still held.
    assert!(read_asked(&rig.waiting(1, 1, 1)).is_none());

    // A stamp naming an earlier life than the batch's is not "the life moved on": held.
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    let older = done(ev::BatchAnswer::new(Vec::new()).unwrap(), receipt_full(backend(), account(), 1, 0, 4));
    rig.reply(batch, older);
    assert!(read_asked(&rig.waiting(1, 1, 1)).is_none());
}

#[test]
fn diagnostics_are_sent_at_their_own_pace() {
    let mut rig = running(4);
    rig.happen(Happened::InUse(true));
    // Spend the first report so that the next one is due only from the fault.
    rig.now += diag::FIRST_REPORT_WAIT_MS;
    let first = rig.now;
    let read = diag_read_asked(&rig.happen(Happened::Tick)).unwrap();
    rig.happen(Happened::DiagnosticsRead { read, text: None });
    rig.now += diag::MIN_GAP_MS;
    // A fault: a few minutes after it, not before.
    let fault = rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
    assert!(matches!(&fault[..], [Do::Keep(Keep::DiagSchedule(schedule))] if schedule.fault_ms == Some(rig.now)), "{fault:?}");
    rig.now += diag::FAULT_WAIT_MS - 1;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_none());
    rig.now += 1;
    let out = rig.happen(Happened::Tick);
    // The attempt is kept before anything is read or sent (C6).
    let kept = index_of(&out, |thing| matches!(thing, Do::Keep(Keep::DiagSchedule(schedule)) if schedule.attempts == vec![first, rig.now]));
    let read_at = index_of(&out, |thing| matches!(thing, Do::Journal(JournalDo::ReadDiagnostics { .. })));
    assert!(kept < read_at);
    assert!(asks(&out).is_empty());
    let read = diag_read_asked(&out).unwrap();
    // The text read: one request, under the session, what was read and nothing more.
    let text = report_text();
    let out = rig.happen(Happened::DiagnosticsRead { read, text: Some(text.clone()) });
    let ask = ask_to(&out, diag::SEND_PATH);
    assert_eq!(ask.authorization.as_ref().unwrap().expose(), format!("Bearer {}", hex(&SESSION)));
    assert!(ask.body.as_ref().unwrap().expose().len() <= diag::CALL_BYTES);
    assert_eq!(body_of(ask)["text"], text);
    let id = ask.id;
    rig.reply(id, done(diag::Uploaded {}, receipt(4)));
    // Never sooner than ten minutes after, whatever went wrong meanwhile.
    rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
    rig.now += diag::MIN_GAP_MS - 1;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_none());
    rig.now += 1;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_some());
}

#[test]
fn diagnostics_are_thirty_a_day_at_most_and_not_tried_again_outside_the_schedule() {
    let mut rig = running(4);
    rig.happen(Happened::InUse(true));
    let mut sent = 0;
    for _ in 0..40 {
        rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
        rig.now += diag::MIN_GAP_MS;
        let out = rig.happen(Happened::Tick);
        if let Some(read) = diag_read_asked(&out) {
            sent += 1;
            let out = rig.happen(Happened::DiagnosticsRead { read, text: Some(report_text()) });
            // Each attempt fails: none is tried again by itself.
            let id = ask_to(&out, diag::SEND_PATH).id;
            rig.fail(id, How::Timeout);
            assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_none());
            rig.happen(Happened::Network { up: true });
        }
    }
    // 40 tries ten minutes apart are within a day: thirty went.
    assert_eq!(sent, diag::MAX_PER_DAY);
}

#[test]
fn whether_diagnostics_are_sent_is_the_devices_choice_then_the_servers_default() {
    fn attempt(server: Option<bool>, device: Option<bool>) -> bool {
        let mut rig = Rig::new(DeviceKind::Phone);
        let out = rig.start(Kept { diagnostics: device, ..kept_signed_in(4) });
        let verify = ask_to(&out, proto::HELLO).id;
        let hello = Hello::for_accounts(Version { major: 0, minor: 2, patch: 0 }, backend(), SPEAKS);
        let hello = match server {
            Some(on) => hello.with_diagnostics_default(on),
            None => hello,
        };
        rig.reply(verify, (200, hello.to_json().into_bytes()));
        rig.happen(Happened::InUse(true));
        rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
        rig.now += diag::FAULT_WAIT_MS;
        diag_read_asked(&rig.happen(Happened::Tick)).is_some()
    }
    assert!(attempt(None, None), "on unless turned off");
    assert!(attempt(Some(true), None));
    assert!(!attempt(Some(false), None), "the server's default, while the person has not chosen");
    assert!(attempt(Some(false), Some(true)), "the person's choice wins");
    assert!(!attempt(Some(true), Some(false)), "the person's choice wins");
    assert!(!attempt(None, Some(false)));

    // The switch turned off while running: nothing; back on: the fault waiting is sent.
    let mut rig = running(4);
    rig.happen(Happened::InUse(true));
    rig.happen(Happened::DiagnosticsSwitch(Some(false)));
    rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
    rig.now += diag::FAULT_WAIT_MS;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_none());
    rig.happen(Happened::DiagnosticsSwitch(Some(true)));
    rig.now += TICK_MS;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_some());
    // Not in use: nothing, whatever is due.
    let mut rig = running(4);
    rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
    rig.now += diag::FAULT_WAIT_MS;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_none());
}

#[test]
fn diagnostics_wait_for_the_hello_and_send_only_a_report() {
    // Before the hello is read: nothing is due, and the schedule is not spent.
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(kept_signed_in(4));
    let verify = ask_to(&out, proto::HELLO).id;
    rig.happen(Happened::InUse(true));
    rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
    rig.now += diag::FAULT_WAIT_MS;
    let out = rig.happen(Happened::Tick);
    assert!(diag_read_asked(&out).is_none() && !out.iter().any(|thing| matches!(thing, Do::Keep(Keep::DiagSchedule(_)))), "{out:?}");
    assert!(!rig.client.knows_ask(verify));
    let out = rig.happen(Happened::Look { origin: NEXUS.to_owned() });
    let out = rig.pace(out);
    rig.reply(ask_to(&out, proto::HELLO).id, hello());
    let read = diag_read_asked(&rig.happen(Happened::Tick)).unwrap();
    // A text that is not a report, or none: that attempt is spent, nothing is asked.
    let out = rig.happen(Happened::DiagnosticsRead { read, text: Some("Song: Secret Title by Someone".to_owned()) });
    assert!(asks(&out).is_empty(), "{out:?}");
    // Offline: nothing at all.
    let mut rig = running(4);
    rig.happen(Happened::InUse(true));
    rig.happen(Happened::Offline(true));
    rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
    rig.now += diag::FAULT_WAIT_MS;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_none());
}

#[test]
fn diagnostics_wait_five_minutes_from_first_sign_in_not_app_start() {
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(Kept::default());
    assert!(!out.iter().any(|thing| matches!(thing, Do::Keep(Keep::DiagSchedule(_)))));
    rig.happen(Happened::InUse(true));
    rig.now += DAY;
    let out = rig.sign_in(4);
    let saved = out.iter().position(|thing| matches!(thing, Do::Keep(Keep::Saved(_)))).unwrap();
    let schedule = out.iter().position(|thing| matches!(thing, Do::Keep(Keep::DiagSchedule(schedule)) if schedule.started_ms == rig.now)).unwrap();
    assert!(saved < schedule);
    rig.now += 5 * 60 * 1000 - 1;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_none());
    rig.now += 1;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_some());
}

#[test]
fn the_diagnostics_schedule_is_kept_per_device_and_read_back() {
    // None kept: one is made and kept at once.
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(kept_signed_in(4));
    assert!(out.iter().any(|thing| matches!(thing, Do::Keep(Keep::DiagSchedule(schedule)) if schedule.started_ms == START_MS)));
    // Kept with an attempt a minute ago: the next waits its ten minutes, across the restart.
    let kept = DiagSchedule { started_ms: START_MS - DAY, fault_ms: None, attempts: vec![START_MS - 60_000] };
    let mut rig = Rig::new(DeviceKind::Phone);
    rig.start_verified(Kept { diag_schedule: Some(kept), ..kept_signed_in(4) });
    rig.happen(Happened::InUse(true));
    rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
    rig.now += diag::FAULT_WAIT_MS;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_none());
    rig.now += diag::MIN_GAP_MS;
    assert!(diag_read_asked(&rig.happen(Happened::Tick)).is_some());
    // One that does not hold together (attempts closer than ten minutes): forgotten, a new one.
    let bad = DiagSchedule { started_ms: START_MS, fault_ms: None, attempts: vec![START_MS, START_MS + 1] };
    let mut rig = Rig::new(DeviceKind::Phone);
    let out = rig.start(Kept { diag_schedule: Some(bad), ..kept_signed_in(4) });
    assert!(forgets(&out).contains(&Forget::DiagSchedule), "{out:?}");
}

#[test]
fn the_sending_half_in_json_is_the_same_calls() {
    let mut client = Client::default();
    let mut start = start_json(serde_json::to_value(saved(4)).unwrap());
    start["start"]["kept"]["diagnostics"] = serde_json::json!(true);
    start["start"]["kept"]["diag_schedule"] = serde_json::json!({"started_ms": START_MS, "fault_ms": null, "attempts": []});
    let out = call(&mut client, &start);
    assert!(!out["do"].as_array().unwrap().iter().any(|thing| thing.get("forget").is_some() || thing.get("keep").is_some_and(|keep| keep.get("diag_schedule").is_some())), "{out}");
    let verify = first_ask(&out);
    let out = call(&mut client, &answer_json(verify, hello()));
    let check = first_ask(&out);
    call(&mut client, &answer_json(check, devices_body(4, vec![this_device()])));
    let given = serde_json::json!({"now_ms": START_MS + 2000, "random": hex(&[0x42; 32])});
    let account = serde_json::json!({"backend_id": backend().to_hex(), "account": ACCOUNT});
    let out = call(&mut client, &serde_json::json!({"happened": {"event": {"events_waiting": {"account": account, "life": 1, "pending": 2, "from_sequence": 1}}, "given": given}}));
    let read = &out["do"][0]["journal"]["read_events"];
    assert_eq!(read["account"], account);
    assert_eq!((read["life"].as_u64(), read["from_sequence"].as_u64(), read["max_events"].as_u64()), (Some(1), Some(1), Some(500)));
    // The journal's lines as written, and one that does not read (left out).
    let line = |n: u64| -> serde_json::Value {
        let bytes = placed(n).line().unwrap();
        serde_json::from_slice(&bytes[..bytes.len() - 1]).unwrap()
    };
    let out = call(
        &mut client,
        &serde_json::json!({"happened": {"event": {"events_read": {"read": read["read"], "account": account, "life": 1, "events": [line(1), {"id": "nonsense"}, line(2)]}}, "given": given}}),
    );
    let ask = out["do"].as_array().unwrap().iter().find_map(|thing| thing.get("ask")).unwrap();
    assert!(ask["url"].as_str().unwrap().ends_with(ev::SEND_PATH));
    let body: serde_json::Value = serde_json::from_str(ask["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["events"].as_array().unwrap().len(), 2);
    let id = ask["id"].as_u64().unwrap();
    let out = call(&mut client, &answer_json(id, batch_done(&[(1, ev::Outcome::Taken), (2, ev::Outcome::Refused)], 1)));
    let things = out["do"].as_array().unwrap();
    assert_eq!(things[0]["journal"]["taken"]["ids"], serde_json::json!([event_id(1).to_hex()]));
    assert_eq!(things[0]["journal"]["taken"]["account"], account);
    assert_eq!(things[1]["journal"]["refused"]["ids"], serde_json::json!([event_id(2).to_hex()]));
    // The other events, each in its form.
    for event in [
        serde_json::json!({"diagnostics_switch": null}),
        serde_json::json!({"diagnostics_switch": false}),
        serde_json::json!({"diagnostics_fault": {"at_ms": START_MS}}),
        serde_json::json!({"in_use": true}),
        serde_json::json!({"diagnostics_read": {"read": 99, "text": null}}),
    ] {
        let out = call(&mut client, &serde_json::json!({"happened": {"event": event, "given": given}}));
        assert!(out.get("error").is_none(), "{event}: {out}");
    }
    // A bad account is a malformed envelope: nothing changes.
    let out = call(&mut client, &serde_json::json!({"happened": {"event": {"events_waiting": {"account": {"backend_id": "x", "account": 1}, "life": 1, "pending": 1, "from_sequence": 1}}, "given": given}}));
    assert_eq!(out, serde_json::json!({"error": "input"}));
    // What Keep wrote of the schedule is what start reads; one that does not read is forgotten.
    let mut start = start_json(serde_json::to_value(saved(4)).unwrap());
    start["start"]["kept"]["diag_schedule"] = serde_json::json!({"started_ms": START_MS, "unknown": 1});
    let out = call(&mut Client::default(), &start);
    let things = out["do"].as_array().unwrap();
    assert!(things.iter().any(|thing| thing["forget"] == "diag_schedule"), "{out}");
    assert!(things.iter().any(|thing| thing["keep"]["diag_schedule"]["started_ms"] == START_MS), "{out}");
    // ResendAll and LifeMoved, as the phone reads them.
    let resend = serde_json::to_value(Do::Journal(JournalDo::ResendAll { backend_id: backend() })).unwrap();
    assert_eq!(resend, serde_json::json!({"journal": {"resend_all": {"backend_id": backend().to_hex()}}}));
    let moved = serde_json::to_value(Do::Journal(JournalDo::LifeMoved { account: ours(), life: 2 })).unwrap();
    assert_eq!(moved, serde_json::json!({"journal": {"life_moved": {"account": account, "life": 2}}}));
}

// ---------------------------------------------------------------------------------------
// The review of `334b9fb` (`briefs/review-nexus-c10s-result.md`), each as its sequence
// ---------------------------------------------------------------------------------------

/// The journal as an app keeps it, to apply the machine's changes to and read from.
struct Journal {
    /// Each event, and whether it is waiting (0), taken (1) or refused (2).
    events: Vec<(Placed, u8)>,
}

impl Journal {
    fn apply(&mut self, out: &[Do]) {
        for change in journal(out) {
            match change {
                JournalDo::Taken { ids, .. } => self.mark(ids, 1),
                JournalDo::Refused { ids, .. } => self.mark(ids, 2),
                JournalDo::ResendAll { .. } => self.events.iter_mut().filter(|(_, state)| *state == 1).for_each(|(_, state)| *state = 0),
                _ => {}
            }
        }
    }

    fn mark(&mut self, ids: &[EventId], to: u8) {
        for (event, state) in &mut self.events {
            if ids.contains(&event.record().id()) {
                *state = to;
            }
        }
    }

    fn read(&self, from: u64) -> Vec<Placed> {
        self.events.iter().filter(|(event, state)| *state == 0 && event.sequence() >= from).map(|(event, _)| event.clone()).collect()
    }
}

fn life_stamped_devices(life: u64) -> (u16, Vec<u8>) {
    done(DevicePage::new(vec![this_device()], false).unwrap(), receipt_full(backend(), account(), 1, life, 4))
}

#[test]
fn r1_diagnostics_turned_off_lets_nothing_of_them_leave() {
    fn due(rig: &mut Rig) -> u64 {
        rig.happen(Happened::InUse(true));
        rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
        rig.now += diag::FAULT_WAIT_MS;
        diag_read_asked(&rig.happen(Happened::Tick)).unwrap()
    }
    // Off while the read is out: its answer asks nothing.
    let mut rig = running(4);
    let read = due(&mut rig);
    rig.happen(Happened::DiagnosticsSwitch(Some(false)));
    let out = rig.happen(Happened::DiagnosticsRead { read, text: Some(report_text()) });
    assert_eq!(asks_to(&out, diag::SEND_PATH), 0, "{out:?}");
    // Off with the upload queued: it fails waits_for.
    let mut rig = running(4);
    let read = due(&mut rig);
    let upload = ask_to(&rig.happen(Happened::DiagnosticsRead { read, text: Some(report_text()) }), diag::SEND_PATH).id;
    assert!(rig.client.waits_for(upload));
    rig.happen(Happened::DiagnosticsSwitch(Some(false)));
    assert!(!rig.client.waits_for(upload));
    // The choice cleared where the server's default is off: off too, both ways.
    let off_by_default = || {
        let mut rig = Rig::new(DeviceKind::Phone);
        let out = rig.start(Kept { diagnostics: Some(true), ..kept_signed_in(4) });
        let verify = ask_to(&out, proto::HELLO).id;
        let off = Hello::for_accounts(Version { major: 0, minor: 2, patch: 0 }, backend(), SPEAKS).with_diagnostics_default(false);
        rig.reply(verify, (200, off.to_json().into_bytes()));
        rig
    };
    let mut rig = off_by_default();
    let read = due(&mut rig);
    let upload = ask_to(&rig.happen(Happened::DiagnosticsRead { read, text: Some(report_text()) }), diag::SEND_PATH).id;
    rig.happen(Happened::DiagnosticsSwitch(None));
    assert!(!rig.client.waits_for(upload));
    let mut rig = off_by_default();
    let read = due(&mut rig);
    rig.happen(Happened::DiagnosticsSwitch(None));
    assert_eq!(asks_to(&rig.happen(Happened::DiagnosticsRead { read, text: Some(report_text()) }), diag::SEND_PATH), 0);
}

#[test]
fn r2_no_debug_shows_the_diagnostics_text_or_what_an_event_says() {
    let text = format!("{}\n  marker-7f3a", report_text());
    let shown = format!("{:?}", Happened::DiagnosticsRead { read: 1, text: Some(text.clone()) });
    assert!(!shown.contains("marker-7f3a") && !shown.contains("Nexus Music") && shown.contains(&text.len().to_string()), "{shown}");
    let words = ev::Record::new(event_id(1), START_MS, Kind::Search { words: "secret-words-91c".into(), found: 0, where_: SearchedIn::Library }).unwrap().place(1).unwrap();
    let shown = format!("{:?}", Happened::EventsRead { read: 1, account: ours(), life: 1, events: vec![words, big(2)] });
    assert!(!shown.contains("secret-words-91c") && !shown.contains("éé") && !shown.contains("song-2"), "{shown}");
    // And what the machine hands back about them.
    let mut rig = running(4);
    let batch = rig.send(vec![big(1)]);
    let out = rig.reply(batch, batch_done(&[(1, ev::Outcome::Taken)], 1));
    let shown = format!("{out:?} {:?}", rig.client);
    assert!(!shown.contains("éé") && !shown.contains("song-1"), "{shown}");
}

#[test]
fn r3_a_life_that_moves_retires_what_was_read_queued_or_held_under_the_old_one() {
    // A batch queued under life 1; a devices answer stamped life 2: the batch fails waits_for.
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    let devices = only_ask(&rig.press(Press::OpenDevices)).id;
    let out = rig.reply(devices, life_stamped_devices(2));
    let kept = index_of(&out, |thing| matches!(thing, Do::Keep(Keep::Saved(saved)) if saved.life == 2));
    let moved = index_of(&out, |thing| matches!(thing, Do::Journal(JournalDo::LifeMoved { life: 2, .. })));
    assert!(kept < moved, "{out:?}");
    assert!(!rig.client.waits_for(batch), "nothing of a deleted life is posted");
    // Its late answer applies nothing.
    let late = rig.reply(batch, batch_done(&[(1, ev::Outcome::Taken)], 1));
    assert!(journal(&late).is_empty(), "{late:?}");

    // A read out under life 1: the new life's report reads at once; the old read is dropped.
    let mut rig = running(4);
    let (old, _, _) = read_asked(&rig.waiting(1, 1, 1)).unwrap();
    let devices = only_ask(&rig.press(Press::OpenDevices)).id;
    rig.reply(devices, life_stamped_devices(2));
    let (read, from, life) = read_asked(&rig.waiting(2, 1, 5)).expect("the new life's events go");
    assert_eq!((from, life), (5, 2));
    assert!(asks(&rig.events_read(old, 1, vec![placed(1)])).is_empty());
    assert_eq!(asks_to(&rig.events_read(read, 2, vec![placed(5)]), ev::SEND_PATH), 1);

    // A hold made under life 1 does not hold life 2's events.
    let mut rig = running(4);
    let ten: Vec<Placed> = (1..=10).map(placed).collect();
    let batch = rig.send(ten);
    rig.reply(batch, refused_stamped(Refusal::Busy { retry_after_seconds: None }, receipt(4)));
    let devices = only_ask(&rig.press(Press::OpenDevices)).id;
    rig.reply(devices, life_stamped_devices(2));
    assert!(read_asked(&rig.waiting(2, 1, 11)).is_some());

    // A batch's own "busy", stamped with the new life: no hold over the new life.
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    let busy = reply(Reply::<SignedOut>::RefusedWithReceipt(RefusedWithReceipt::new(Refusal::Busy { retry_after_seconds: None }, receipt_full(backend(), account(), 1, 2, 4)).unwrap()));
    let out = rig.reply(batch, busy);
    assert!(out.iter().any(|thing| matches!(thing, Do::Journal(JournalDo::LifeMoved { life: 2, .. }))), "{out:?}");
    assert!(read_asked(&rig.waiting(2, 1, 3)).is_some());
}

#[test]
fn r4_a_restore_learnt_only_from_a_sign_out_notes_answer_sends_everything_again() {
    let mut rig = running(4);
    let mut kept = Journal { events: vec![(placed(1), 0)] };
    let batch = rig.send(kept.read(1));
    let out = rig.reply(batch, batch_done(&[(1, ev::Outcome::Taken)], 1));
    kept.apply(&out);
    let (read, from, _) = read_asked(&out).unwrap();
    rig.events_read(read, 1, kept.read(from));
    // Signed out; the note's answer is the one to say the data was put back.
    let out = rig.press(Press::SignOut);
    let tell = ask_to(&out, account::SIGN_OUT).id;
    let out = rig.reply(tell, refused(Refusal::NotSignedIn(NotSignedIn::DataPutBack)));
    let resend = index_of(&out, |thing| matches!(thing, Do::Journal(JournalDo::ResendAll { backend_id }) if *backend_id == backend()));
    let forgot = index_of(&out, |thing| matches!(thing, Do::Forget(Forget::Note { .. })));
    assert!(resend < forgot, "{out:?}");
    kept.apply(&out);
    // The next sign-in reads the taken event again, and sends it.
    let out = rig.sign_in(4);
    let (read, from, life) = read_asked(&out).or_else(|| read_asked(&rig.waiting(1, 1, 1))).unwrap();
    let out = rig.events_read(read, life, kept.read(from));
    assert_eq!(body_of(ask_to(&out, ev::SEND_PATH))["events"][0]["id"], event_id(1).to_hex());
}

#[test]
fn r5_a_summary_of_another_account_or_life_sets_no_baseline_and_lifts_nothing() {
    let other = JournalAccount { backend_id: backend(), account: AccountId::new(ACCOUNT + 1).unwrap() };
    let busy = || refused_stamped(Refusal::Busy { retry_after_seconds: None }, receipt(4));
    // A lower count from elsewhere before the busy answer: our same one does not lift it.
    for foreign in [Happened::EventsWaiting { account: other, life: 1, pending: 0, from_sequence: 0 }, Happened::EventsWaiting { account: ours(), life: 0, pending: 0, from_sequence: 0 }] {
        let mut rig = running(4);
        let batch = rig.send(vec![placed(1)]);
        rig.happen(foreign);
        rig.reply(batch, busy());
        assert!(read_asked(&rig.waiting(1, 1, 1)).is_none(), "the same one event, again");
    }
    // A higher count from elsewhere: real growth of ours still lifts it.
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    rig.happen(Happened::EventsWaiting { account: other, life: 1, pending: 900, from_sequence: 1 });
    rig.reply(batch, busy());
    assert!(read_asked(&rig.waiting(1, 2, 1)).is_some());
}

#[test]
fn r6_a_flush_reported_while_a_read_was_out_is_read_once_more() {
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    let out = rig.reply(batch, batch_done(&[(1, ev::Outcome::Taken)], 1));
    let (read, from, _) = read_asked(&out).unwrap();
    // The writer flushed E2 after the reader's snapshot, and that was reported first.
    assert!(read_asked(&rig.waiting(1, 1, 2)).is_none());
    let out = rig.events_read(read, 1, Vec::new());
    let (again, again_from, _) = read_asked(&out).expect("read once more");
    assert_eq!(again_from, from);
    // Once: empty again with nothing new, and the round is over.
    let out = rig.events_read(again, 1, Vec::new());
    assert!(journal(&out).is_empty(), "{out:?}");
}

#[test]
fn r7_a_whole_batch_not_dealt_with_is_busy_not_down() {
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1)]);
    rig.reply(batch, refused(Refusal::NotDealtWith));
    assert!(rig.shown().row.contains("connected"), "{}", rig.shown().row);
    assert!(read_asked(&rig.waiting(1, 1, 1)).is_none(), "not from its own answer, nor the same count");
    assert!(read_asked(&rig.waiting(1, 2, 1)).is_some(), "later growth lifts it");
}

#[test]
fn r8_a_kept_diagnostics_choice_that_does_not_read_is_no_choice_and_forgotten() {
    for bad in [serde_json::json!("off"), serde_json::json!(1), serde_json::json!({"on": true})] {
        let mut start = start_json(serde_json::to_value(saved(4)).unwrap());
        start["start"]["kept"]["diagnostics"] = bad.clone();
        let out = call(&mut Client::default(), &start);
        let things = out["do"].as_array().unwrap_or_else(|| panic!("{bad}: {out}"));
        assert_eq!(things[0]["hand"]["login"]["login"]["count"], 4, "{out}");
        assert!(things.iter().any(|thing| thing["forget"] == "diagnostics"), "{out}");
    }
    // A choice that reads is kept as it is; the switch itself stays strict.
    let mut start = start_json(serde_json::to_value(saved(4)).unwrap());
    start["start"]["kept"]["diagnostics"] = serde_json::json!(false);
    let mut client = Client::default();
    let out = call(&mut client, &start);
    assert!(!out["do"].as_array().unwrap().iter().any(|thing| thing.get("forget").is_some()), "{out}");
    let switch = serde_json::json!({"happened": {"event": {"diagnostics_switch": "off"}, "given": {"now_ms": START_MS}}});
    assert_eq!(call(&mut client, &switch), serde_json::json!({"error": "input"}));
}

#[test]
fn r9_a_verified_device_sends_no_events_on_a_tick_either() {
    let mut rig = running(4);
    let batch = rig.send(vec![placed(1), placed(2)]);
    let out = rig.reply(batch, batch_done(&[(1, ev::Outcome::Taken)], 1));
    let (read, _, _) = read_asked(&out).unwrap();
    rig.events_read(read, 1, Vec::new());
    // Event 2 still waits, the backend is up and verified: ticks send nothing.
    for _ in 0..5 {
        rig.now += TICK_MS;
        let out = rig.happen(Happened::Tick);
        assert!(read_asked(&out).is_none() && asks_to(&out, ev::SEND_PATH) == 0, "{out:?}");
    }
}

#[test]
fn r10_an_old_read_after_a_restart_does_not_answer_the_new_one() {
    let mut rig = running(4);
    let (old, _, _) = read_asked(&rig.waiting(1, 1, 1)).unwrap();
    rig.client.stop();
    let ready = rig.start_verified(kept_signed_in(4));
    rig.reply(ask_to(&ready, account::LIST_DEVICES).id, devices_body(4, vec![this_device()]));
    let (new, _, _) = read_asked(&rig.waiting(1, 1, 1)).unwrap();
    assert_ne!(old, new);
    assert!(asks(&rig.events_read(old, 1, vec![placed(1)])).is_empty());
    assert_eq!(asks_to(&rig.events_read(new, 1, vec![placed(1)]), ev::SEND_PATH), 1);

    let mut rig = running(4);
    let due = |rig: &mut Rig| {
        rig.happen(Happened::InUse(true));
        rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
        rig.now += diag::MIN_GAP_MS;
        diag_read_asked(&rig.happen(Happened::Tick)).unwrap()
    };
    let old = due(&mut rig);
    rig.client.stop();
    let ready = rig.start_verified(kept_signed_in(4));
    rig.reply(ask_to(&ready, account::LIST_DEVICES).id, devices_body(4, vec![this_device()]));
    let new = due(&mut rig);
    assert_ne!(old, new);
    assert!(asks(&rig.happen(Happened::DiagnosticsRead { read: old, text: Some(report_text()) })).is_empty());
    assert_eq!(asks_to(&rig.happen(Happened::DiagnosticsRead { read: new, text: Some(report_text()) }), diag::SEND_PATH), 1);
}

#[test]
fn r11_the_schedule_keep_wrote_is_read_back_and_keeps_the_gap() {
    let mut rig = running(4);
    rig.happen(Happened::InUse(true));
    rig.happen(Happened::DiagnosticsFault { at_ms: rig.now });
    rig.now += diag::FAULT_WAIT_MS;
    let out = rig.happen(Happened::Tick);
    let written = out
        .iter()
        .find_map(|thing| match thing {
            Do::Keep(Keep::DiagSchedule(_)) => Some(serde_json::to_value(thing).unwrap()["keep"]["diag_schedule"].clone()),
            _ => None,
        })
        .unwrap();
    let spent = rig.now;
    // A fresh client, from what was written, a minute later.
    let mut client = Client::default();
    let mut start = start_json(serde_json::to_value(saved(4)).unwrap());
    start["start"]["kept"]["diag_schedule"] = written;
    start["start"]["given"]["now_ms"] = serde_json::json!(spent + 60_000);
    let out = call(&mut client, &start);
    assert!(!out["do"].as_array().unwrap().iter().any(|thing| thing.get("forget").is_some() || thing["keep"].get("diag_schedule").is_some()), "{out}");
    let verify = first_ask(&out);
    let at = |ms: u64| serde_json::json!({"now_ms": ms});
    call(&mut client, &serde_json::json!({"happened": {"event": {"answered": {"ask": verify, "status": 200, "body": String::from_utf8(hello().1).unwrap()}}, "given": at(spent + 60_000)}}));
    let happen = |client: &mut Client, event: serde_json::Value, ms: u64| call(client, &serde_json::json!({"happened": {"event": event, "given": at(ms)}}));
    happen(&mut client, serde_json::json!({"in_use": true}), spent + 60_000);
    happen(&mut client, serde_json::json!({"diagnostics_fault": {"at_ms": spent + 60_000}}), spent + 60_000);
    let reads = |out: &serde_json::Value| out["do"].as_array().unwrap().iter().any(|thing| thing["journal"].get("read_diagnostics").is_some());
    let soon = happen(&mut client, serde_json::json!({"tick": {}}), spent + diag::MIN_GAP_MS - 1);
    assert!(!reads(&soon), "within ten minutes of the kept attempt: {soon}");
    let later = happen(&mut client, serde_json::json!({"tick": {}}), spent + diag::MIN_GAP_MS);
    assert!(reads(&later), "{later}");
}

fn feature_post(rig: &mut Rig, request: u64, scope: AppScope, path: &str, body: &account::WireBody) -> Vec<Do> {
    rig.happen(Happened::AppPost {
        request, scope, path: path.into(), body: Typed::new(std::str::from_utf8(body.bytes()).unwrap()),
    })
}

fn app_result(out: &[Do], number: u64) -> Option<AppResult> {
    out.iter().find_map(|thing| match thing {
        Do::AppResult { request, result } if *request == number => Some(*result),
        _ => None,
    })
}

#[test]
fn app_feature_sends_are_fenced_by_hello_offline_cancel_and_session() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let opening = rig.start(kept_signed_in(1));
    let hello_ask = ask_to(&opening, proto::HELLO).id;
    let scope = rig.client.app_session().unwrap().scope;
    let stats = account::encode(&events::StatsRequest { head: scope.head(), after: None }).unwrap();
    let blocked = feature_post(&mut rig, 1, scope, events::STATS_PATH, &stats);
    assert!(asks(&blocked).is_empty());
    assert_eq!(app_result(&blocked, 1), Some(AppResult::Unreachable));
    rig.reply(hello_ask, hello());
    assert!(rig.client.app_session().unwrap().verified);

    let out = feature_post(&mut rig, 2, scope, events::STATS_PATH, &stats);
    let ask = only_ask(&out);
    assert_eq!((ask.app_request, ask.max_body), (Some(2), events::STATS_REPLY_BYTES));
    assert_eq!(ask.authorization.as_ref().unwrap().expose(), Session::from_bytes(SESSION).authorization().as_str());
    assert!(rig.client.waits_for(ask.id));
    let offline = rig.happen(Happened::Offline(true));
    assert_eq!(app_result(&offline, 2), Some(AppResult::Stopped));
    assert!(!rig.client.waits_for(ask.id));
    let blocked = feature_post(&mut rig, 3, scope, events::STATS_PATH, &stats);
    assert_eq!(app_result(&blocked, 3), Some(AppResult::Stopped));

    rig.happen(Happened::Offline(false));
    let out = feature_post(&mut rig, 4, scope, events::STATS_PATH, &stats);
    let ask = only_ask(&out).id;
    rig.happen(Happened::AppCancelled { request: 4 });
    assert!(!rig.client.waits_for(ask));
    let replaced = AppScope { session: SessionId::new(12).unwrap(), ..scope };
    let blocked = feature_post(&mut rig, 5, replaced, events::STATS_PATH, &stats);
    assert_eq!(app_result(&blocked, 5), Some(AppResult::Stopped));
    let forbidden = feature_post(&mut rig, 6, scope, account::FORCE_OUT, &stats);
    assert_eq!(app_result(&forbidden, 6), Some(AppResult::Invalid));
    rig.press(Press::SignOut);
    let blocked = feature_post(&mut rig, 7, scope, events::STATS_PATH, &stats);
    assert_eq!(app_result(&blocked, 7), Some(AppResult::Stopped));
}

#[test]
fn app_delete_publishes_only_after_keeping_the_new_life_and_moving_the_journal() {
    let mut rig = running(1);
    let scope = rig.client.app_session().unwrap().scope;
    let delete = account::encode(&account::DeleteListeningData {
        head: scope.head(), request_id: account::RequestId::new(72).unwrap(),
        grant: account::GrantSecret::from_bytes([4; 32]),
        change: account::DeleteListeningDataTarget { account: scope.account, target_revision: 9 },
    }).unwrap();
    let first = feature_post(&mut rig, 1, scope, account::DELETE_LISTENING_DATA, &delete);
    let other = feature_post(&mut rig, 2, scope, account::DELETE_LISTENING_DATA, &delete);
    let out = rig.reply(only_ask(&first).id, done(SignedOut {}, receipt_full(backend(), account(), scope.restore, scope.life + 1, 1)));
    let kept = index_of(&out, |item| matches!(item, Do::Keep(Keep::Saved(saved)) if saved.life == scope.life + 1));
    let journal = index_of(&out, |item| matches!(item, Do::Journal(JournalDo::LifeMoved { life, .. }) if *life == scope.life + 1));
    let completion = index_of(&out, |item| matches!(item, Do::AppResult { request: 1, result: AppResult::Checked }));
    assert!(kept < journal && journal < completion);
    assert!(!rig.client.waits_for(only_ask(&other).id));
    let stale = feature_post(&mut rig, 3, scope, account::DELETE_LISTENING_DATA, &delete);
    assert_eq!(app_result(&stale, 3), Some(AppResult::Stopped));
}

#[test]
fn feature_replies_cannot_bypass_type_receipt_or_terminal_refusal_checks() {
    let mut rig = running(1);
    let scope = rig.client.app_session().unwrap().scope;
    let stats = account::encode(&events::StatsRequest { head: scope.head(), after: None }).unwrap();
    let read = feature_post(&mut rig, 1, scope, events::STATS_PATH, &stats);
    let invalid = rig.reply(only_ask(&read).id, done(SignedOut {}, receipt(1)));
    assert_eq!(app_result(&invalid, 1), Some(AppResult::Invalid));
    let page = || events::StatsPage { starts: 0, recent: Vec::new(), next: None, account_revision: Some(1) };
    let read = feature_post(&mut rig, 2, scope, events::STATS_PATH, &stats);
    let wrong_account = done(page(), receipt_full(backend(), AccountId::new(999).unwrap(), scope.restore, scope.life + 1, 1));
    let invalid = rig.reply(only_ask(&read).id, wrong_account);
    assert_eq!(app_result(&invalid, 2), Some(AppResult::Stopped));
    assert!(kept_saved(&invalid).is_empty());
    let read = feature_post(&mut rig, 3, scope, events::STATS_PATH, &stats);
    let ended = rig.reply(only_ask(&read).id, session_ended());
    assert!(forgets(&ended).contains(&Forget::Saved));
    assert_eq!(app_result(&ended, 3), Some(AppResult::Stopped));
    assert!(rig.client.app_session().is_none());
}

#[test]
fn feature_post_and_completion_use_the_existing_json_entry() {
    let mut rig = running(1);
    let session = rig.client.app_session().unwrap();
    let stats = account::encode(&events::StatsRequest { head: session.scope.head(), after: None }).unwrap();
    let ask = serde_json::json!({"happened":{
        "event":{"app_post":{"request":5, "scope":session.scope, "path":events::STATS_PATH,
            "body":std::str::from_utf8(stats.bytes()).unwrap()}},
        "given":{"now_ms":START_MS}
    }});
    let out = rig.client.call_json(&serde_json::to_vec(&ask).unwrap());
    let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(value["do"][0]["ask"]["app_request"], 5);
    assert_eq!(value["app_session"], serde_json::to_value(session).unwrap());
    let cancel = serde_json::json!({"happened":{"event":{"app_cancelled":{"request":5}},"given":{"now_ms":START_MS}}});
    rig.client.call_json(&serde_json::to_vec(&cancel).unwrap());
    assert!(!rig.client.waits_for(value["do"][0]["ask"]["id"].as_u64().unwrap()));
}

#[path = "sharing_tests.rs"]
mod sharing;

#[path = "deed_tests.rs"]
mod deeds;

#[test]
fn password_confirmation_is_live_and_requires_a_nonempty_exact_match() {
    use words::PasswordConfirmation as Confirmation;
    for (two, choice, words, can_submit) in [
        ("", Confirmation::Empty, "", false),
        ("chosen", Confirmation::Mismatch, "The new password and its confirmation don't match.", false),
        ("Chosen ", Confirmation::Mismatch, "The new password and its confirmation don't match.", false),
        ("Chosen", Confirmation::Match, "Passwords match.", true),
    ] {
        let result = Confirmation::compare("Chosen", two);
        assert_eq!((result, result.words(), result.can_submit()), (choice, words, can_submit));
    }
    assert!(!Confirmation::compare("", "").can_submit());
    assert_eq!(words::password_visibility(false), "Show password");
    assert_eq!(words::password_visibility(true), "Hide password");
}

#[test]
fn marked_backoff_and_legacy_busy_have_distinct_messages_and_the_same_countdown() {
    for (body, state, line) in [
        (br#"{"refused":{"busy":{"retry_after_seconds":12,"too_many_tries":true}}}"#.as_slice(),
            SignInState::TooManyTries, "Too many password attempts. Try again in 12 seconds."),
        (br#"{"refused":{"busy":{"retry_after_seconds":12}}}"#.as_slice(),
            SignInState::Busy, "Your Nexus server is busy. Try again in 12 seconds."),
    ] {
        let mut rig = Rig::new(DeviceKind::Pc);
        rig.start(Kept::default());
        let check = only_ask(&rig.sign_in_press()).id;
        let signin = only_ask(&rig.reply(check, hello())).id;
        assert_eq!(rig.shown().sign_in.state, SignInState::Working);
        assert!(rig.shown().sign_in.words.is_empty());
        rig.happen(Happened::Answered { ask: signin, status: 429, body: AnswerBody::new(body.to_vec()) });
        assert_eq!(rig.shown().sign_in.state, state);
        assert_eq!(rig.shown().sign_in.words, line);
        assert_eq!(rig.shown().sign_in.wait_s, Some(12));
    }
    assert_eq!(words::sign_in_button(false, 12), "Try again in 12 s");
    assert_eq!(words::sign_in_button(false, 0), "Sign in");
}

#[test]
fn a_recording_notice_waits_for_ok_and_is_seen_once_per_account_on_the_device() {
    fn sign_in(rig: &mut Rig) {
        let hello_ask = ask_to(&rig.sign_in_press(), proto::HELLO).id;
        let sign_in = ask_to(&rig.reply(hello_ask, hello()), account::SIGN_IN).id;
        rig.reply(sign_in, signed_in_body(1));
    }
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept::default());
    sign_in(&mut rig);
    assert!(rig.shown().notice.is_some());
    assert_eq!(rig.client.live.as_ref().unwrap().saved.as_ref().unwrap().recording_scope(), RecordingScope::None);
    rig.happen(Happened::Tick);
    assert!(rig.shown().notice.is_some());
    let acknowledged = rig.press(Press::NoticeSeen);
    assert!(rig.shown().notice.is_none());
    let seen = kept_saved(&acknowledged)[0].recording_notice_acknowledged().unwrap();
    rig.press(Press::SignOut);
    sign_in(&mut rig);
    assert!(rig.shown().notice.is_none());

    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept { notice_seen: vec![seen], ..Kept::default() });
    sign_in(&mut rig);
    assert!(rig.shown().notice.is_none());

    let mut rig = Rig::new(DeviceKind::Pc);
    let other = NoticeSeen { owner: JournalAccount { backend_id: stranger(), ..seen.owner }, ..seen };
    rig.start(Kept { notice_seen: vec![other], ..Kept::default() });
    sign_in(&mut rig);
    assert!(rig.shown().notice.is_some());
}

#[test]
fn an_upgraded_backend_shows_the_new_recording_notice_to_an_existing_sign_in() {
    let owner = JournalAccount { backend_id: backend(), account: account() };
    let legacy = serde_json::json!({"backend_id": owner.backend_id.to_hex(), "account": owner.account});
    let legacy: NoticeSeen = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.version, 1);
    for (prior, capability, version, scope) in [
        (legacy, Notice::GENRES_CAPABILITY, Notice::GENRES_VERSION, RecordingScope::Listening),
        (legacy, Notice::RECORDING_CAPABILITY, Notice::RECORDING_VERSION, RecordingScope::Listening),
        (NoticeSeen { version: Notice::GENRES_VERSION, ..legacy }, Notice::RECORDING_CAPABILITY,
            Notice::RECORDING_VERSION, RecordingScope::ListeningWithGenres),
    ] {
        let verified = || hello_from(owner.backend_id, &[proto::HAS_ACCOUNTS, capability]);
        let mut old = kept_signed_in(1);
        old.saved.as_mut().unwrap().notice_version = prior.version;
        old.notice_seen = vec![prior];

        let mut rig = Rig::new(DeviceKind::Pc);
        let start = rig.start(old);
        assert_eq!(rig.shown().recording_notice_version, Some(prior.version));
        assert!(rig.shown().recording_notice_last_known);
        let updated = rig.reply(ask_to(&start, proto::HELLO).id, verified());
        let kept = kept_saved(&updated);
        let upgraded = kept.last().unwrap();
        assert_eq!(upgraded.notice_version, version);
        assert_eq!(upgraded.recording_scope(), scope);
        assert_eq!(rig.shown().recording_notice_version, Some(version));
        assert_eq!(rig.shown().notice.as_deref(), Some(Notice::recording_at(version).as_str()));
        rig.happen(Happened::Tick);
        assert!(rig.shown().notice.is_some());

        let pending = serde_json::to_value(upgraded).unwrap();
        let mut client = Client::default();
        let started = call(&mut client, &start_json(pending));
        assert!(started.get("recording_notice_acknowledged").is_none());
        let pending = client.live.as_ref().unwrap().saved.as_ref().unwrap();
        assert!(pending.notice.is_some());
        assert_eq!(pending.recording_scope(), scope);
        let accepted = call(&mut client, &serde_json::json!({"happened": {
            "event": {"pressed": {"notice_seen": {}}}, "given": {"now_ms": START_MS}
        }}));
        assert_eq!(accepted["recording_notice_acknowledged"], serde_json::json!({
            "backend_id": owner.backend_id.to_hex(), "account": owner.account, "version": version,
        }));
        assert_eq!(client.live.as_ref().unwrap().saved.as_ref().unwrap().recording_scope(),
            RecordingScope::ListeningWithGenres);

        let accepted = rig.press(Press::NoticeSeen);
        let kept = kept_saved(&accepted);
        let seen = kept[0].recording_notice_acknowledged().unwrap();
        let mut saved = saved(1);
        saved.notice_version = version;
        let mut rig = Rig::new(DeviceKind::Pc);
        let start = rig.start(Kept { saved: Some(saved), notice_seen: vec![prior, seen], ..Kept::default() });
        rig.reply(ask_to(&start, proto::HELLO).id, verified());
        assert!(rig.shown().notice.is_none());
        assert_eq!(rig.shown().recording_notice_version, Some(version));
        assert!(!rig.shown().recording_notice_last_known);
        rig.happen(Happened::Offline(true));
        assert_eq!(rig.shown().recording_notice_version, Some(version));
        assert!(rig.shown().recording_notice_last_known);
    }
}

#[test]
fn a_new_notice_preserves_the_highest_acknowledgement_for_this_account_only() {
    let mut kept = kept_signed_in(1);
    let saved = kept.saved.as_mut().unwrap();
    saved.notice_version = 3;
    saved.notice = Some("New notice".into());
    let owner = saved.recording_notice().unwrap().owner;
    kept.notice_seen = vec![
        NoticeSeen { owner, version: 2 },
        NoticeSeen { owner: JournalAccount { backend_id: stranger(), ..owner }, version: 3 },
        NoticeSeen { owner, version: 1 },
    ];

    let mut rig = Rig::new(DeviceKind::Pc);
    let started = rig.start(kept);
    let kept = kept_saved(&started);
    assert_eq!(kept[0].prior_notice_version, 2);
    assert_eq!(kept[0].recording_scope(), RecordingScope::ListeningWithGenres);
    assert!(rig.shown().notice.is_some());

    let mut saved = kept[0].copy();
    saved.session = None;
    assert_eq!(saved.recording_scope(), RecordingScope::None);
}

#[test]
fn notice_three_uses_verified_hello_on_sign_in_and_keeps_notice_two_compatible() {
    for (capabilities, expected) in [
        (vec![proto::HAS_ACCOUNTS], Notice::INITIAL_VERSION),
        (vec![proto::HAS_ACCOUNTS, Notice::GENRES_CAPABILITY], Notice::GENRES_VERSION),
        (vec![proto::HAS_ACCOUNTS, Notice::GENRES_CAPABILITY, Notice::RECORDING_CAPABILITY], Notice::RECORDING_VERSION),
    ] {
        let mut rig = Rig::new(DeviceKind::Pc);
        rig.start(Kept::default());
        let ask = ask_to(&rig.sign_in_press(), proto::HELLO).id;
        let send = ask_to(&rig.reply(ask, hello_from(backend(), &capabilities)), account::SIGN_IN).id;
        let out = rig.reply(send, signed_in_body(1));
        let saved = kept_saved(&out);
        assert_eq!(saved[0].notice_version, expected);
        assert_eq!(rig.shown().recording_notice_version, Some(expected));
        assert_eq!(saved[0].recording_scope(), RecordingScope::None);
        assert_eq!(
            rig.shown().notice.as_deref().unwrap().contains(Notice::REMOVED_HISTORY_SENTENCE),
            expected == Notice::RECORDING_VERSION,
        );
        let accepted = rig.press(Press::NoticeSeen);
        assert_eq!(kept_saved(&accepted)[0].recording_genres_acknowledged(),
            expected >= Notice::GENRES_VERSION);
    }
}

#[test]
fn pressing_sign_out_while_already_signed_out_does_not_change_offline_mode() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept { offline: true, ..Kept::default() });
    rig.press(Press::SignOut);
    assert!(asks(&rig.sign_in_press()).is_empty());
    assert_eq!(rig.shown().sign_in.state, SignInState::Offline);
}


#[test]
fn a_cleared_pc_name_uses_the_same_default_as_a_new_device() {
    assert_eq!(App::pc_name("  Studio  ", "MUSIC-PC").as_str(), "Studio");
    assert_eq!(App::pc_name("   ", "MUSIC-PC").as_str(), "MUSIC-PC");
    assert_eq!(App::pc_name("", "").as_str(), "Windows PC");
}

#[test]
fn the_list_of_devices_names_the_account_by_its_email_or_else_its_name() {
    assert_eq!(super::machine::signed_in_as("Ada", "ada@example.org"), "ada@example.org");
    assert_eq!(super::machine::signed_in_as("Ada", ""), "Ada");
    assert_eq!(super::machine::signed_in_as("Ada", "  "), "Ada");
}

/// C32: the list of devices opened while the person's check of the session is out waits for
/// its answer ("working", not "can't reach"): the server's hello lists them as looked at; a
/// check that fails says the server can't be reached.
#[test]
fn the_devices_list_opened_while_the_person_s_check_is_out_waits_for_it() {
    for server_back in [true, false] {
        let mut rig = Rig::new(DeviceKind::Pc);
        let opening = rig.start(kept_signed_in(4));
        let hello_ask = ask_to(&opening, proto::HELLO).id;
        rig.now += 1_000;
        rig.happen_lined(Happened::Failed { ask: hello_ask, failure: Failure { how: How::Connect, inside: None, permission: None } });
        // Past 15 s since the start's check: the person waiting asks it again at once.
        rig.now += RECHECK_QUICK_MS;
        let out = rig.happen_lined(Happened::Pressed(Press::WaitingForServer));
        let check = ask_to(&out, proto::HELLO).id;
        // The devices list, made automatic, asks nothing more and waits for that check.
        assert!(asks(&rig.happen_lined(Happened::Pressed(Press::OpenDevices))).is_empty());
        assert_eq!(rig.shown().devices.state, ListState::Working, "waits for the check");
        assert!(rig.shown().devices.words.is_empty());
        if server_back {
            let (status, body) = hello();
            let out = rig.happen_lined(Happened::Answered { ask: check, status, body: AnswerBody::new(body) });
            let list = ask_to(&out, account::LIST_DEVICES).id;
            let (status, body) = devices_body(4, vec![this_device(), device(9, Some(90), false)]);
            rig.happen_lined(Happened::Answered { ask: list, status, body: AnswerBody::new(body) });
            assert_eq!(rig.shown().devices.state, ListState::Listed);
            assert_eq!(rig.shown().devices.rows.len(), 2);
        } else {
            rig.happen_lined(Happened::Failed { ask: check, failure: Failure { how: How::Connect, inside: None, permission: None } });
            // C34: the next check is due within 15 s (the series' quick spacing): still waiting.
            assert!(rig.client.app_session().unwrap().checking);
            assert_eq!(rig.shown().devices.state, ListState::Working, "a check due within 15 s");
            // Every check fails; once the series has left its quick phase and the next is more
            // than 15 s off, the list says the server can't be reached.
            let mut checks = 0;
            while rig.client.app_session().unwrap().checking {
                let due = rig.client.recheck_look().due_ms.expect("a check due");
                rig.now = rig.now.max(due);
                let out = rig.happen_lined(Happened::Tick);
                if let Some(ask) = out.iter().find_map(|thing| match thing { Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id), _ => None }) {
                    checks += 1;
                    rig.happen_lined(Happened::Failed { ask, failure: Failure { how: How::Connect, inside: None, permission: None } });
                }
                assert!(checks < 40, "never left the quick phase");
            }
            assert_eq!(rig.shown().devices.state, ListState::Failed);
            assert_eq!(rig.shown().devices.words, words::devices(words::Devices::CantReach));
        }
    }
}

/// C32: the person waiting asks nothing when there is nothing to wait for: verified, Offline,
/// signed out.
#[test]
fn the_person_waiting_asks_nothing_verified_offline_or_signed_out() {
    let mut rig = Rig::new(DeviceKind::Pc);
    // The line's clock with the rig's from the start: verified means confirmed in this epoch,
    // which a jump of the clock past five quiet minutes ends (C53).
    rig.client.advance_line_clock(rig.now);
    let out = rig.start_verified(kept_signed_in(4));
    rig.reply(only_ask(&out).id, devices_body(4, vec![this_device()]));
    rig.now += 60_000;
    assert!(asks(&rig.happen_lined(Happened::Pressed(Press::WaitingForServer))).is_empty(), "verified");
    let mut rig = Rig::new(DeviceKind::Pc);
    let mut kept = kept_signed_in(4);
    kept.offline = true;
    rig.start(kept);
    rig.now += 60_000;
    assert!(asks(&rig.happen_lined(Happened::Pressed(Press::WaitingForServer))).is_empty(), "Offline");
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept::default());
    rig.now += 60_000;
    assert!(asks(&rig.happen_lined(Happened::Pressed(Press::WaitingForServer))).is_empty(), "signed out");
}

/// C34 (the review's LATER 3, the lead's M3): the devices list opened while the session is not
/// verified follows `checking` both ways in the series' long phase: "can't reach" while no
/// check is near, "working" from 15 s before a check and while it is out, "can't reach" again
/// when it fails, and the list itself once a check names the backend.
/// W28: Connect's reason follows `checking` both ways, from the same state the devices list
/// follows: "Connecting…" while a check is out or near, "can't reach" between checks in the
/// long phase.
#[test]
fn connects_reason_follows_checking_both_ways() {
    let reason = |rig: &Rig| rig.client.connect_shows(false);
    let connecting = ConnectShows::Reason(ConnectReason::Connecting);
    let cant = ConnectShows::Reason(ConnectReason::CantReach);
    let fail = |rig: &mut Rig, ask: u64| {
        rig.happen_lined(Happened::Failed { ask, failure: Failure { how: How::Connect, inside: None, permission: None } });
    };
    let hello_in = |out: &[Do]| out.iter().find_map(|thing| match thing { Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id), _ => None });
    let mut rig = Rig::new(DeviceKind::Pc);
    let opening = rig.start(kept_signed_in(4));
    assert_eq!(reason(&rig), connecting, "a start: the first check is out");
    let first = ask_to(&opening, proto::HELLO).id;
    rig.now += 1_000;
    fail(&mut rig, first);
    let mut guard = 0;
    while rig.client.app_session().unwrap().checking {
        assert_eq!(reason(&rig), connecting);
        rig.now = rig.now.max(rig.client.recheck_look().due_ms.unwrap());
        let out = rig.happen_lined(Happened::Tick);
        if let Some(ask) = hello_in(&out) {
            fail(&mut rig, ask);
        }
        guard += 1;
        assert!(guard < 40);
    }
    assert_eq!(reason(&rig), cant, "no check near: can't reach");
    let due = rig.client.recheck_look().due_ms.unwrap();
    rig.now = due - RECHECK_QUICK_MS;
    rig.happen_lined(Happened::Tick);
    assert_eq!(reason(&rig), connecting, "15 s before the next check: connecting");
    rig.now = due;
    let out = rig.happen_lined(Happened::Tick);
    let check = hello_in(&out).expect("the check at its due time");
    assert_eq!(reason(&rig), connecting, "the check out: connecting");
    fail(&mut rig, check);
    assert_eq!(reason(&rig), cant, "the check failed, the next far off: can't reach");
}

#[test]
fn the_devices_list_follows_checking_both_ways() {
    let fail = |rig: &mut Rig, ask: u64| {
        rig.happen_lined(Happened::Failed { ask, failure: Failure { how: How::Connect, inside: None, permission: None } });
    };
    let hello_in = |out: &[Do]| out.iter().find_map(|thing| match thing { Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id), _ => None });
    let mut rig = Rig::new(DeviceKind::Pc);
    let opening = rig.start(kept_signed_in(4));
    let first = ask_to(&opening, proto::HELLO).id;
    rig.now += 1_000;
    fail(&mut rig, first);
    // Into the long phase: every check fails until the next is more than 15 s off.
    let mut guard = 0;
    while rig.client.app_session().unwrap().checking {
        rig.now = rig.now.max(rig.client.recheck_look().due_ms.unwrap());
        let out = rig.happen_lined(Happened::Tick);
        if let Some(ask) = hello_in(&out) {
            fail(&mut rig, ask);
        }
        guard += 1;
        assert!(guard < 40);
    }
    assert!(asks(&rig.happen_lined(Happened::Pressed(Press::OpenDevices))).is_empty());
    assert_eq!(rig.shown().devices.state, ListState::Failed, "no check near: can't reach");
    assert_eq!(rig.shown().devices.words, words::devices(words::Devices::CantReach));
    // 15 s before the next check: working.
    let due = rig.client.recheck_look().due_ms.unwrap();
    rig.now = due - RECHECK_QUICK_MS;
    rig.happen_lined(Happened::Tick);
    assert!(rig.client.app_session().unwrap().checking);
    assert_eq!(rig.shown().devices.state, ListState::Working, "a check near: working");
    // The check is out, and fails: can't reach again.
    rig.now = due;
    let out = rig.happen_lined(Happened::Tick);
    let check = hello_in(&out).expect("the check at its due time");
    assert_eq!(rig.shown().devices.state, ListState::Working, "the check out: working");
    fail(&mut rig, check);
    assert!(!rig.client.app_session().unwrap().checking);
    assert_eq!(rig.shown().devices.state, ListState::Failed, "the check failed, the next far off: can't reach");
    // The next check names the backend: the list is asked and shown.
    let due = rig.client.recheck_look().due_ms.unwrap();
    rig.now = due;
    let out = rig.happen_lined(Happened::Tick);
    let check = hello_in(&out).expect("the next check");
    let (status, body) = hello();
    let out = rig.happen_lined(Happened::Answered { ask: check, status, body: AnswerBody::new(body) });
    let list = ask_to(&out, account::LIST_DEVICES).id;
    assert_eq!(rig.shown().devices.state, ListState::Working);
    let (status, body) = devices_body(4, vec![this_device(), device(9, Some(90), false)]);
    rig.happen_lined(Happened::Answered { ask: list, status, body: AnswerBody::new(body) });
    assert_eq!(rig.shown().devices.state, ListState::Listed);
}

/// C36 (item 5): force out never says the server can't be reached when nothing failed. A
/// second row forced out while the first's is out is asked too (one at a time per device, not
/// one for all rows); the same row pressed again asks nothing more.
#[test]
fn a_second_force_out_while_one_is_out_is_asked_not_called_unreachable() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let out = rig.start_verified(kept_signed_in(4));
    let check = only_ask(&out).id;
    rig.reply(check, devices_body(4, vec![this_device(), device(9, Some(90), false), device(10, Some(100), false)]));
    let first = only_ask(&rig.press(Press::ForceOut { device: 9 })).id;
    assert!(asks(&rig.press(Press::ForceOut { device: 9 })).is_empty(), "the same row: nothing more");
    let second = rig.press(Press::ForceOut { device: 10 });
    let second = ask_to(&second, account::FORCE_OUT).id;
    assert!(rig.shown().devices.words.is_empty(), "{}", rig.shown().devices.words);
    assert!(rig.shown().devices.rows.iter().filter(|row| row.id == 9 || row.id == 10).all(|row| row.working));
    rig.reply(first, done(ForcedOut { music_cut_off: true }, receipt(4)));
    rig.reply(second, done(ForcedOut { music_cut_off: true }, receipt(4)));
    assert!(rig.shown().devices.rows.iter().filter(|row| row.id == 9 || row.id == 10).all(|row| !row.can_force_out && !row.working));
}

/// C36 (item 5): while the session is not verified there is no row to force out: a list is
/// asked only of a verified session, and once verified this run a session stays so. So force
/// out cannot be pressed while a check is near; the list's own wait (C34) is the one there is.
#[test]
fn an_unverified_session_offers_no_row_to_force_out() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let opening = rig.start(kept_signed_in(4));
    let hello_ask = ask_to(&opening, proto::HELLO).id;
    rig.now += 1_000;
    rig.happen_lined(Happened::Failed { ask: hello_ask, failure: Failure { how: How::Connect, inside: None, permission: None } });
    rig.happen_lined(Happened::Pressed(Press::OpenDevices));
    assert!(rig.shown().devices.rows.is_empty());
    assert!(asks(&rig.happen_lined(Happened::Pressed(Press::ForceOut { device: 9 }))).is_empty());
    assert!(rig.shown().devices.words.is_empty() || rig.shown().devices.words == words::devices(words::Devices::CantReach));
}


// ---------------------------------------------------------------------------------------
// C37: the session never goes to a server that has not just shown it is ours
// ---------------------------------------------------------------------------------------

/// Verified, then a call fails: anything carrying the session is held until a fresh hello (no
/// secret) names our backend, and goes the moment it does; nothing new is shown for it.
#[test]
fn c37_after_a_failure_the_session_waits_for_a_fresh_check() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.confirm = false;
    let out = rig.start_verified(kept_signed_in(4));
    let list = only_ask(&out).id;
    rig.fail(list, How::Connect);
    let shown = rig.shown().clone();
    // The person opens the devices list: the check goes in its place, carrying nothing.
    let out = rig.press(Press::OpenDevices);
    let out = rig.pace(out);
    let only = only_ask(&out);
    assert!(only.url.ends_with(proto::HELLO) && only.authorization.is_none(), "{only:?}");
    let check = only.id;
    assert_eq!(rig.shown().row, shown.row, "nothing new shown for the check");
    // Ours: the held call goes now, with the session, under a fresh number.
    let out = rig.reply(check, hello());
    let sent = ask_to(&out, account::LIST_DEVICES);
    assert!(sent.authorization.is_some() && sent.id > check);
    // Once confirmed, nothing more is held.
    assert!(asks(&rig.reply(sent.id, devices_body(4, vec![this_device()]))).iter().all(|ask| !ask.url.ends_with(proto::HELLO)));
}

/// The check fails (the server still down, or a proxy's page): what was held fails as an
/// unanswered call does, and none of it was sent.
#[test]
fn c37_a_check_that_fails_fails_what_was_held_and_sends_none_of_it() {
    for proxy in [false, true] {
        let mut rig = Rig::new(DeviceKind::Pc);
        rig.confirm = false;
        let out = rig.start_verified(kept_signed_in(4));
        let list = only_ask(&out).id;
        rig.fail(list, How::Connect);
        let pressed = rig.press(Press::OpenDevices);
        let pressed = rig.pace(pressed);
        assert!(asks(&pressed).iter().all(|ask| ask.authorization.is_none()), "the list is not sent before the check: {pressed:?}");
        let check = only_ask(&pressed).id;
        let out = if proxy { rig.reply(check, (502, b"<html>Bad Gateway</html>".to_vec())) } else { rig.fail(check, How::Connect) };
        assert!(asks(&out).iter().all(|ask| ask.authorization.is_none()), "nothing sent: {out:?}");
        assert_eq!(rig.shown().devices.state, ListState::Failed);
        assert_eq!(rig.shown().devices.words, words::devices(words::Devices::CantReach));
    }
}

/// Another backend answers at the address after a failure: nothing carrying the session goes to
/// it, ever; its "session ended" is not obeyed; the session and the music login are kept, the
/// different-server words are shown; and our server coming back restores everything with no
/// sign-in.
#[test]
fn c37_a_different_server_after_a_failure_is_sent_nothing_and_our_return_restores_all() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.confirm = false;
    let out = rig.start_verified(kept_signed_in(4));
    let list = only_ask(&out).id;
    let mut sent_after = Vec::new();
    // A call answered by whatever now answers there: an unstamped "session ended".
    let out = rig.reply(list, session_ended());
    let out = rig.pace(out);
    assert!(forgets(&out).is_empty(), "not obeyed yet: {out:?}");
    let check = ask_to(&out, proto::HELLO).id;
    // The check: another backend.
    let out = rig.reply(check, hello_from(stranger(), &["accounts"]));
    sent_after.extend(asks(&out).iter().map(|ask| (ask.url.clone(), ask.authorization.is_some())).collect::<Vec<_>>());
    assert!(forgets(&out).is_empty(), "nothing forgotten");
    assert_eq!(rig.shown().sign_in.state, SignInState::StartAgain);
    assert!(rig.shown().sign_in.words.contains("A different server") && rig.shown().sign_in.words.contains("sign in again")
        && rig.shown().sign_in.words.contains("Nothing is forgotten"), "{}", rig.shown().sign_in.words);
    assert!(rig.shown().row.contains("a different server"), "{}", rig.shown().row);
    assert!(rig.shown().devices.rows.is_empty(), "nothing can be asked of the old rows");
    assert!(rig.shown().plays, "the music plays on");
    // Whatever the person does meanwhile, nothing carrying the session goes there.
    for press in [Press::OpenDevices, Press::WaitingForServer] {
        sent_after.extend(asks(&rig.press(press)).iter().map(|ask| (ask.url.clone(), ask.authorization.is_some())).collect::<Vec<_>>());
    }
    sent_after.extend(asks(&rig.happen(Happened::Network { up: true })).iter().map(|ask| (ask.url.clone(), ask.authorization.is_some())).collect::<Vec<_>>());
    // The address is watched on the slow series (a hello, no secret) until ours is back.
    let mut ours_back = None;
    for _ in 0..40 {
        let out = rig.happen_lined(Happened::Tick);
        sent_after.extend(asks(&out).iter().map(|ask| (ask.url.clone(), ask.authorization.is_some())).collect::<Vec<_>>());
        if let Some(ask) = asks(&out).iter().find(|ask| ask.url.ends_with(proto::HELLO)) {
            ours_back = Some(ask.id);
            break;
        }
        let due = rig.client.recheck_look().due_ms.expect("watched on the series");
        assert!(due - rig.now <= super::recheck::RECHECK_STRANGE_MAX_MS);
        rig.now = rig.now.max(due);
    }
    assert!(sent_after.iter().all(|(_, session)| !session), "no session to the other server: {sent_after:?}");
    let out = rig.reply(ours_back.expect("a check"), hello());
    assert!(forgets(&out).is_empty());
    assert_eq!(rig.shown().screen, Screen::SignedIn, "restored without a sign-in");
    assert_eq!(rig.shown().sign_in.state, SignInState::Idle);
    assert!(rig.client.app_session().is_some_and(|session| session.verified));
    // And the session goes again, to ours. The rejected devices caller can already
    // have left a refresh owed when the original backend returns.
    let mut out = out;
    out.extend(rig.press(Press::OpenDevices));
    let out = rig.pace(out);
    assert!(ask_to(&out, account::LIST_DEVICES).authorization.is_some());
}

/// The same refusal, and the check names our backend: obeyed as before (signed out).
#[test]
fn c37_session_ended_is_obeyed_once_our_backend_is_confirmed() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.confirm = false;
    let out = rig.start_verified(kept_signed_in(4));
    let list = only_ask(&out).id;
    let out = rig.reply(list, session_ended());
    let out = rig.pace(out);
    assert!(forgets(&out).is_empty());
    assert_eq!(rig.shown().screen, Screen::SignedIn, "nothing changes before the check");
    let check = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(check, hello());
    assert_eq!(forgets(&out), vec![Forget::Saved]);
    assert_eq!(rig.shown().sign_in.state, SignInState::ForcedOut);
}

// ---------------------------------------------------------------------------------------
// C37's review: the musts
// ---------------------------------------------------------------------------------------

fn old_note(session: u64) -> Note {
    Note {
        request: 5, revoke: SignOutNote { session: SessionId::new(session).unwrap(), secret: SignOutSecret::from_bytes(SIGN_OUT_SECRET) },
        nexus: NEXUS.to_owned(), backend_id: backend().to_hex(), restore: 1, made_ms: START_MS,
    }
}

fn forgets_a_note(out: &[Do]) -> bool {
    forgets(out).iter().any(|forget| matches!(forget, Forget::Note { .. }))
}

/// M1 (1): a call fails, the person signs out, and another backend answers the hello asked
/// before the telling: no sign-out with its secret is sent, and the note is kept.
#[test]
fn m1_a_sign_out_after_a_failure_tells_nothing_to_another_server() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.confirm = false;
    let out = rig.start_verified(kept_signed_in(4));
    let list = only_ask(&out).id;
    rig.fail(list, How::Connect);
    let out = rig.press(Press::SignOut);
    let out = rig.pace(out);
    assert_eq!(asks_to(&out, account::SIGN_OUT), 0, "held behind a hello: {out:?}");
    let check = ask_to(&out, proto::HELLO);
    assert!(check.authorization.is_none() && check.body.is_none());
    let check = check.id;
    let out = rig.reply(check, hello_from(stranger(), &["accounts"]));
    assert_eq!(asks_to(&out, account::SIGN_OUT), 0, "nothing to the other server: {out:?}");
    assert!(!forgets_a_note(&out), "the note is kept");
    // Told again later: still a hello first, never the secret.
    let out = rig.happen(Happened::Network { up: true });
    assert_eq!(asks_to(&out, account::SIGN_OUT), 0);
}

/// M1 (2): a telling that went after a hello named our backend, then something failed at that
/// origin before its answer: an unstamped "ended" from it does not settle the note.
#[test]
fn m1_an_unstamped_end_after_a_failure_keeps_the_note() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.confirm = false;
    let mut kept = kept_signed_in(4);
    kept.notes = vec![old_note(77)];
    let out = rig.start(kept);
    let verify = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(verify, hello());
    let list = ask_to(&out, account::LIST_DEVICES).id;
    let tell = ask_to(&out, account::SIGN_OUT).id;
    rig.fail(list, How::Connect);
    let out = rig.reply(tell, session_ended());
    assert!(!forgets_a_note(&out), "kept: not confirmed since the failure");
}

/// An unstamped note settlement waits for a second hello naming its backend.
#[test]
fn m1_with_ours_confirmed_the_telling_goes_and_settles() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.confirm = false;
    let mut kept = kept_signed_in(4);
    kept.notes = vec![old_note(77)];
    let out = rig.start(kept);
    let verify = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(verify, hello());
    let tell = ask_to(&out, account::SIGN_OUT);
    assert!(tell.body.is_some());
    let tell = tell.id;
    let out = rig.reply(tell, session_ended());
    assert!(!forgets_a_note(&out));
    let out = rig.pace(out);
    let check = ask_to(&out, proto::HELLO).id;
    assert!(forgets_a_note(&rig.reply(check, hello())), "settled");
}

/// M6: a held app call dropped (a different server found, or the session ended) is answered at
/// once, not left to the app's own time limit.
#[test]
fn m6_a_held_app_call_dropped_is_answered_at_once() {
    for stranger_found in [true, false] {
        let mut rig = Rig::new(DeviceKind::Pc);
        rig.confirm = false;
        let out = rig.start_verified(kept_signed_in(4));
        let list = only_ask(&out).id;
        rig.fail(list, How::Connect);
        let scope = rig.client.app_session().unwrap().scope;
        let stats = account::encode(&events::StatsRequest { head: scope.head(), after: None }).unwrap();
        let out = feature_post(&mut rig, 9, scope, events::STATS_PATH, &stats);
        let out = rig.pace(out);
        assert_eq!(app_result(&out, 9), None, "held, not answered yet");
        let check = ask_to(&out, proto::HELLO).id;
        let out = if stranger_found {
            rig.reply(check, hello_from(stranger(), &["accounts"]))
        } else {
            rig.press(Press::SignOut)
        };
        assert_eq!(app_result(&out, 9), Some(AppResult::Unreachable), "answered at once (stranger {stranger_found})");
    }
}

/// M7: a "session ended" kept for a check that fails is dropped: a later confirmation does not
/// sign out on it.
#[test]
fn m7_an_end_kept_through_a_failed_check_is_dropped() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.confirm = false;
    let out = rig.start_verified(kept_signed_in(4));
    let list = only_ask(&out).id;
    let out = rig.reply(list, session_ended());
    let out = rig.pace(out);
    let check = ask_to(&out, proto::HELLO).id;
    rig.fail(check, How::Connect);
    // Later, ours is confirmed (the person opens the list: a hello first).
    let out = rig.press(Press::OpenDevices);
    let out = rig.pace(out);
    let check = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(check, hello());
    assert!(forgets(&out).is_empty(), "not signed out on the dropped refusal: {out:?}");
    assert_eq!(rig.shown().screen, Screen::SignedIn);
    assert!(ask_to(&out, account::LIST_DEVICES).authorization.is_some(), "the list goes, and our server can say it again");
}

#[path = "epoch_search.rs"]
mod epoch_search;

#[path = "recap_accept_tests.rs"]
mod recap_accept_tests;

#[path = "held_history_tests.rs"]
mod held_history_tests;

#[path = "recap_choice_tests.rs"]
mod recap_choice_tests;

fn recap_hello() -> (u16, Vec<u8>) {
    hello_from(backend(), &[proto::HAS_ACCOUNTS, ev::recap::CAPABILITY, ev::recap::NOTICE_CAPABILITY])
}

fn recap_client() -> (Rig, u64) {
    let mut rig = Rig::new(DeviceKind::Pc);
    let start = rig.start(Kept { saved: Some(saved(4)), device_secret: Some(our_key()), ..Kept::default() });
    rig.happen(Happened::Recap(RecapInput::Enable));
    let out = rig.reply(ask_to(&start, proto::HELLO).id, recap_hello());
    let notice = ask_to(&out, ev::recap::NOTICE_PATH).id;
    (rig, notice)
}

fn recap_notice(version: u64, restore: u64) -> (u16, Vec<u8>) {
    done(ev::recap::NoticeStatus { version, account_full: false }, receipt_full(backend(), account(), restore, 1, 4))
}

fn recap_waiting() -> Happened {
    Happened::Recap(RecapInput::Waiting { account: ours(), life: 1, pending: 1, from_sequence: 1 })
}

fn recap_row() -> ev::recap::Row {
    let original = br#"{ "id":"0100000000000000e0e0e0e0e0e0e0e0", "at_ms":1800000000000, "sequence":1, "event":{"kind":"future","value":1e999} }"#;
    ev::recap::Row::read(original).unwrap()
}

fn send_recap_row(rig: &mut Rig) -> u64 {
    let effects = rig.client.take_recap_journal();
    let [RecapJournalDo::Read { read, .. }] = effects.as_slice() else {
        panic!("expected recap journal read");
    };
    let row = recap_row();
    let out = rig.happen(Happened::Recap(RecapInput::Read { read: *read, account: ours(), life: 1, rows: vec![row.clone()] }));
    let upload = ask_to(&out, ev::recap::PATH);
    assert!(upload.body.as_ref().unwrap().expose().contains(row.original()));
    upload.id
}

#[test]
fn recap_accept_pressed_during_a_notice_refresh_waits_for_that_reply() {
    let (mut rig, notice) = recap_client();
    rig.reply(notice, recap_notice(0, 1));
    let refresh = rig.happen(Happened::Recap(RecapInput::Refresh));
    let notice = ask_to(&refresh, ev::recap::NOTICE_PATH).id;

    let pressed = rig.happen(Happened::Recap(RecapInput::Accept));
    assert!(!pressed.iter().any(|action| matches!(action, Do::Ask(_))));
    let state = rig.client.recap_status().unwrap();
    assert!(state.accepting && !state.confirmed);

    let refreshed = rig.reply(notice, recap_notice(0, 1));
    let acceptance = ask_to(&refreshed, ev::recap::NOTICE_PATH);
    let request: ev::recap::NoticeRequest = account::read(acceptance.body.as_ref().unwrap().expose().as_bytes()).unwrap();
    assert_eq!(request.version, Some(ev::recap::NOTICE_VERSION));
    assert!(!rig.client.recap_status().unwrap().confirmed);

    rig.fail(acceptance.id, How::Timeout);
    let state = rig.client.recap_status().unwrap();
    assert!(!state.accepting && !state.confirmed);
}

#[test]
fn recap_tap_is_not_acceptance_when_the_ask_fails() {
    let (mut rig, notice) = recap_client();
    rig.reply(notice, recap_notice(0, 1));
    let shown = rig.client.recap_status().unwrap();
    assert!(!shown.confirmed && shown.notice.is_some());
    let out = rig.happen(Happened::Recap(RecapInput::Accept));
    let accept = ask_to(&out, ev::recap::NOTICE_PATH).id;
    assert!(!rig.client.recap_status().unwrap().confirmed);
    rig.fail(accept, How::Timeout);
    assert!(!rig.client.recap_status().unwrap().confirmed);
    assert_eq!(ev::recap::recording_form(1, None, false), ev::recap::RecordingForm::Legacy);
    rig.happen(recap_waiting());
    assert!(rig.client.take_recap_journal().is_empty());
}

#[test]
fn recap_restore_reopens_notice_and_retries_unchanged_rows_after_acceptance() {
    let (mut rig, notice) = recap_client();
    rig.reply(notice, recap_notice(4, 1));
    rig.waiting(1, 0, 1);
    rig.happen(recap_waiting());
    let upload = send_recap_row(&mut rig);
    let actions = rig.reply(upload, refused(Refusal::NotSignedIn(NotSignedIn::DataPutBack)));
    assert!(journal(&actions).iter().any(|command| matches!(command, JournalDo::ResendAll { .. })));
    let restored = rig.client.take_recap_journal();
    let [RecapJournalDo::ResendAll { after, .. }] = restored.as_slice() else { panic!("expected paired resend"); };
    assert!(matches!(actions[*after - 1], Do::Journal(JournalDo::ResendAll { .. })));
    let out = rig.sign_in_press();
    let verify = ask_to(&out, proto::HELLO).id;
    let out = rig.reply(verify, recap_hello());
    let sign_in = ask_to(&out, account::SIGN_IN).id;
    let reply = done(SignedIn {
        session: Session::from_bytes(SESSION), session_id: SessionId::new(SESSION_ID).unwrap(), sign_out: revoke(),
        person: person(), device: DeviceId::new(3).unwrap(), restore: 2,
        music: MusicLoginResult::Login(login(4)), notice: Notice::recording_at(3),
    }, receipt_full(backend(), account(), 2, 1, 4));
    let out = rig.reply(sign_in, reply);
    for effect in rig.client.take_recap_journal() {
        let RecapJournalDo::LifeMoved { after, .. } = effect else { panic!("unexpected journal effect"); };
        assert!(matches!(out[after - 1], Do::Journal(JournalDo::LifeMoved { .. })));
    }
    let notice = ask_to(&out, ev::recap::NOTICE_PATH).id;
    rig.reply(notice, recap_notice(0, 2));
    rig.waiting(1, 0, 1);
    rig.happen(recap_waiting());
    let shown = rig.client.recap_status().unwrap();
    assert!(!shown.confirmed && shown.notice.is_some());
    assert!(rig.client.take_recap_journal().is_empty());
    let out = rig.happen(Happened::Recap(RecapInput::Accept));
    rig.reply(ask_to(&out, ev::recap::NOTICE_PATH).id, recap_notice(4, 2));
    let upload = send_recap_row(&mut rig);
    rig.reply(upload, done(ev::recap::ResultOfUpload::Events {
        result: ev::BatchAnswer::new(vec![ev::Answered { id: recap_row().id(), outcome: ev::Outcome::Taken }]).unwrap(),
    }, receipt_full(backend(), account(), 2, 1, 4)));
    assert!(rig.client.take_recap_journal().iter().any(|effect|
        matches!(effect, RecapJournalDo::Taken { ids, .. } if ids == &[recap_row().id()])
    ));
}

#[test]
fn recap_whole_call_notice_does_not_settle_rows_and_legacy_can_drain_first() {
    let (mut rig, notice) = recap_client();
    rig.reply(notice, recap_notice(4, 1));
    let out = rig.waiting(1, 1, 1);
    let (read, _, _) = read_asked(&out).unwrap();
    rig.happen(recap_waiting());
    assert!(rig.client.take_recap_journal().is_empty());
    let out = rig.events_read(read, 1, vec![placed(1)]);
    let old = ask_to(&out, ev::SEND_PATH).id;
    let out = rig.reply(old, batch_done(&[(1, ev::Outcome::Taken)], 1));
    let (read, _, _) = read_asked(&out).unwrap();
    rig.events_read(read, 1, vec![]);
    let upload = send_recap_row(&mut rig);
    rig.reply(upload, done(ev::recap::ResultOfUpload::NoticeNeeded { version: 4 }, receipt(4)));
    assert!(rig.client.recap_status().unwrap().notice.is_some());
    assert!(rig.client.take_recap_journal().is_empty());
    let out = rig.waiting(1, 1, 2);
    let (read, _, _) = read_asked(&out).unwrap();
    let out = rig.events_read(read, 1, vec![placed(2)]);
    assert!(ask_to(&out, ev::SEND_PATH).body.is_some());
}

#[test]
fn recap_capability_loss_holds_only_recap_and_leaves_the_switch_in_place() {
    let (mut rig, notice) = recap_client();
    rig.reply(notice, recap_notice(4, 1));
    rig.confirm = false;
    rig.client.advance_line_clock(rig.client.line_clock() + HELLO_FLOOR_MS);
    let out = rig.happen(Happened::TransportChanged);
    let verify = ask_to(&out, proto::HELLO).id;
    rig.reply(verify, hello());
    assert!(rig.client.recap_status().is_none());
    rig.happen(recap_waiting());
    assert!(rig.client.take_recap_journal().is_empty());
    assert_eq!(ev::recap::recording_form(1, Some(ev::recap::Switch { life: 1 }), false),
        ev::recap::RecordingForm::Recap);
    let out = rig.waiting(1, 1, 3);
    let (read, _, _) = read_asked(&out).unwrap();
    let out = rig.events_read(read, 1, vec![placed(3)]);
    assert!(ask_to(&out, ev::SEND_PATH).body.is_some());
}

#[test]
fn recap_read_waits_when_the_flight_table_fills() {
    let (mut rig, notice) = recap_client();
    rig.reply(notice, recap_notice(4, 1));
    rig.waiting(1, 0, 1);
    rig.happen(recap_waiting());
    let effects = rig.client.take_recap_journal();
    let [RecapJournalDo::Read { read, .. }] = effects.as_slice() else {
        panic!("expected exactly one recap read");
    };

    let mut asks = Vec::new();
    let session = rig.client.session().unwrap();
    while rig.client.live.as_ref().unwrap().flight.len() < FLIGHT_MAX {
        let device = 100 + rig.client.live.as_ref().unwrap().flight.len() as u64;
        assert!(rig.client.ask(Purpose::ForceOut { device, session: device },
            account::FORCE_OUT, Some(&session), Some(Hidden(Zeroizing::new("{}".to_owned()))), &mut asks));
    }
    let finished = ask_to(&asks, account::FORCE_OUT).id;
    rig.happen(Happened::Recap(RecapInput::Read {
        read: *read, account: ours(), life: 1, rows: vec![recap_row()],
    }));
    assert!(rig.client.take_recap_journal().is_empty());
    rig.happen(Happened::Wake);
    assert!(rig.client.take_recap_journal().is_empty());

    rig.reply(finished, refused(Refusal::NotAllowed(NotAllowed::Denied)));
    assert!(matches!(rig.client.take_recap_journal().as_slice(), [RecapJournalDo::Read { .. }]));
}

#[test]
fn recap_storage_holds_do_not_retry_with_the_clock() {
    for full in [ev::recap::ResultOfUpload::AccountFull, ev::recap::ResultOfUpload::DataFull] {
        let (mut rig, notice) = recap_client();
        rig.reply(notice, recap_notice(4, 1));
        rig.waiting(1, 0, 1);
        rig.happen(recap_waiting());
        let upload = send_recap_row(&mut rig);
        rig.reply(upload, done(full, receipt(4)));
        assert!(rig.client.take_recap_journal().is_empty());
        for advance in 1..=4 {
            let given = Given { now_ms: rig.now + advance * 30_000, ..rig.given() };
            rig.client.recap_due(&given, &mut Vec::new());
            assert!(rig.client.take_recap_journal().is_empty());
        }

        rig.happen(Happened::Recap(RecapInput::Waiting { account: ours(), life: 1, pending: 2, from_sequence: 1 }));
        assert!(matches!(rig.client.take_recap_journal().as_slice(), [RecapJournalDo::Read { from_sequence: 1, .. }]));
    }
}

#[test]
fn recap_life_move_retires_the_old_upload_and_sends_only_the_new_life() {
    let (mut rig, notice) = recap_client();
    rig.reply(notice, recap_notice(4, 1));
    rig.waiting(1, 0, 1);
    rig.happen(recap_waiting());
    let old = send_recap_row(&mut rig);
    let out = rig.reply(old, refused_stamped(Refusal::NotAllowed(NotAllowed::Denied),
        receipt_full(backend(), account(), 1, 2, 4)));
    let effects = rig.client.take_recap_journal();
    let [RecapJournalDo::LifeMoved { account, life: 2, after }] = effects.as_slice()
        else { panic!("expected one recap life move, got {effects:?}"); };
    assert_eq!(*account, ours());
    assert!(matches!(out[*after - 1], Do::Journal(JournalDo::LifeMoved { life: 2, .. })));
    let query = ask_to(&out, ev::recap::NOTICE_PATH).id;
    rig.reply(query, done(ev::recap::NoticeStatus { version: 4, account_full: false },
        receipt_full(backend(), self::account(), 1, 2, 4)));
    rig.happen(recap_waiting());
    assert!(rig.client.take_recap_journal().is_empty());
    rig.waiting(2, 0, 1);
    rig.happen(Happened::Recap(RecapInput::Waiting { account: ours(), life: 2, pending: 1, from_sequence: 1 }));
    let effects = rig.client.take_recap_journal();
    let [RecapJournalDo::Read { read, life: 2, .. }] = effects.as_slice()
        else { panic!("expected a recap read for the new life"); };
    let out = rig.happen(Happened::Recap(RecapInput::Read {
        read: *read, account: ours(), life: 2, rows: vec![recap_row()],
    }));
    let body = ask_to(&out, ev::recap::PATH).body.as_ref().unwrap();
    assert_eq!(ev::recap::Incoming::read(body.0.as_bytes()).unwrap().life, 2);
}

#[test]
fn recap_enabled_legacy_lane_retries_a_deferred_row_before_marking_drained() {
    let (mut rig, notice) = recap_client();
    rig.reply(notice, recap_notice(4, 1));
    let out = rig.waiting(1, 2, 1);
    let (read, _, _) = read_asked(&out).unwrap();
    let out = rig.events_read(read, 1, vec![placed(1), placed(2)]);
    let ask = ask_to(&out, ev::SEND_PATH).id;
    let out = rig.reply(ask, batch_done(&[(1, ev::Outcome::NotDealtWith), (2, ev::Outcome::Taken)], 1));
    let (read, _, _) = read_asked(&out).unwrap();
    let out = rig.events_read(read, 1, vec![]);
    let (read, from, _) = read_asked(&out).expect("rewind before the lane is marked drained");
    assert_eq!(from, 1);
    let out = rig.events_read(read, 1, vec![placed(1)]);
    let ask = ask_to(&out, ev::SEND_PATH).id;
    let out = rig.reply(ask, batch_done(&[(1, ev::Outcome::Taken)], 1));
    let (read, _, _) = read_asked(&out).unwrap();
    let out = rig.events_read(read, 1, vec![]);
    assert!(read_asked(&out).is_none());
}

#[test]
fn recap_notice_is_queried_after_a_fresh_password_sign_in() {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.start(Kept::default());
    rig.happen(Happened::Recap(RecapInput::Enable));
    let hello = ask_to(&rig.sign_in_press(), proto::HELLO).id;
    let out = rig.reply(hello, recap_hello());
    let ask = ask_to(&out, account::SIGN_IN).id;
    let out = rig.reply(ask, done(SignedIn {
        session: Session::from_bytes(SESSION), session_id: SessionId::new(SESSION_ID).unwrap(), sign_out: revoke(),
        person: person(), device: DeviceId::new(3).unwrap(), restore: 1,
        music: MusicLoginResult::Login(login(4)), notice: Notice::recording_at(3),
    }, receipt(4)));
    let notice = ask_to(&out, ev::recap::NOTICE_PATH).id;
    rig.reply(notice, recap_notice(0, 1));
    assert_eq!(rig.client.recap_status().unwrap().notice, Some(Notice::RECAP_TEXT));
}

// C54: the one Settings row that leads to the recap notice says what core knows, in the phone's
// words: checking until the server answers, offered (Later and Accept) while this account has not
// taken the current notice, Later leaves it offered, and accepted only on the server's yes.
#[test]
fn the_recap_row_says_checking_offered_or_accepted_from_cores_state_alone() {
    let (mut rig, notice) = recap_client();
    let status = rig.client.recap_status().expect("offered by this server");
    assert_eq!(status.row(), Some(RecapRow::Checking));
    assert_eq!(status.row().unwrap().words(), "Checking for a recording notice…");
    rig.reply(notice, recap_notice(0, 1));
    let status = rig.client.recap_status().unwrap();
    assert_eq!(status.row(), Some(RecapRow::Offered));
    assert_eq!(status.row().unwrap().words(), "New recording notice. Read it when you are ready.");
    rig.happen(Happened::Recap(RecapInput::Later));
    assert_eq!(rig.client.recap_status().unwrap().row(), Some(RecapRow::Offered), "Later is not a yes");
}

#[test]
fn the_recap_row_says_accepted_only_on_the_servers_yes() {
    let (mut rig, notice) = recap_client();
    rig.reply(notice, recap_notice(4, 1));
    let status = rig.client.recap_status().unwrap();
    assert!(status.confirmed && status.notice.is_none());
    assert_eq!(status.row(), Some(RecapRow::Accepted));
    assert_eq!(status.row().unwrap().words(), "Yearly recap recording accepted.");
}

#[test]
fn lyrics_search_requires_the_current_hello_and_checks_the_unstamped_answer() {
    use crate::nexus::lyrics;
    let mut rig = Rig::new(DeviceKind::Pc);
    let opening = rig.start(kept_signed_in(1));
    let scope = rig.client.app_session().unwrap().scope;
    let body = account::encode(&lyrics::Request { head: scope.head(), words: "blue lantern".into() }).unwrap();
    let send = |rig: &mut Rig, number| feature_post(rig, number, scope, lyrics::PATH, &body);
    assert!(asks(&send(&mut rig, 1)).is_empty());
    rig.reply(ask_to(&opening, proto::HELLO).id, hello());
    assert_eq!(app_result(&send(&mut rig, 2), 2), Some(AppResult::NotAvailable));
    let mut rig = Rig::new(DeviceKind::Pc);
    let opening = rig.start(kept_signed_in(1));
    rig.reply(ask_to(&opening, proto::HELLO).id, hello_from(backend(), &[proto::HAS_ACCOUNTS, lyrics::CAPABILITY]));
    let out = send(&mut rig, 3);
    let ask = only_ask(&out);
    assert_eq!((ask.within_ms, ask.max_body), (800, lyrics::ANSWER_BYTES));
    let reply = rig.reply(ask.id, (200, br#"{"hits":[{"id":"one","line":"Blue lantern"}]}"#.to_vec()));
    assert_eq!(app_result(&reply, 3), Some(AppResult::Checked));
    let ask = only_ask(&send(&mut rig, 4)).id;
    let reply = rig.reply(ask, (200, br#"{"hits":[{"id":"not an id"}]}"#.to_vec()));
    assert_eq!(app_result(&reply, 4), Some(AppResult::Invalid));
    let ask = only_ask(&send(&mut rig, 5)).id;
    rig.happen(Happened::AppCancelled { request: 5 });
    assert!(!rig.client.waits_for(ask));
    let ask = only_ask(&send(&mut rig, 6)).id;
    assert!(rig.client.waits_for(ask));
    let capabilities = |has: &[&str]| Hello::new(Version { major: 0, minor: 2, patch: 0 }, backend(), SPEAKS, has).unwrap();
    rig.client.heard_search_and_overview_hello(NEXUS, &capabilities(&[proto::HAS_ACCOUNTS]));
    assert!(!rig.client.waits_for(ask));
    assert_eq!(app_result(&send(&mut rig, 7), 7), Some(AppResult::NotAvailable));
    rig.client.heard_search_and_overview_hello(NEXUS, &capabilities(&[proto::HAS_ACCOUNTS, lyrics::CAPABILITY]));
    assert!(rig.client.lyrics_search_supported());
    rig.happen(Happened::Offline(true));
    assert!(!rig.client.lyrics_search_supported());
    assert!(asks(&send(&mut rig, 8)).is_empty());
}

#[test]
fn stats_lookback_supported_tracks_hello_capability() {
    let mut rig = Rig::new(DeviceKind::Pc);
    let opening = rig.start(kept_signed_in(1));
    assert!(!rig.client.stats_lookback_supported());
    rig.reply(
        ask_to(&opening, proto::HELLO).id,
        hello_from(backend(), &[proto::HAS_ACCOUNTS, events::stats::CAPABILITY]),
    );
    assert!(rig.client.stats_overview_supported());
    assert!(!rig.client.stats_lookback_supported());

    let capabilities = |has: &[&str]| Hello::new(Version { major: 0, minor: 2, patch: 0 }, backend(), SPEAKS, has).unwrap();
    rig.client.heard_search_and_overview_hello(
        NEXUS,
        &capabilities(&[proto::HAS_ACCOUNTS, events::stats::CAPABILITY, events::lookback::CAPABILITY]),
    );
    assert!(rig.client.stats_lookback_supported());

    rig.client.heard_search_and_overview_hello(
        NEXUS,
        &capabilities(&[proto::HAS_ACCOUNTS, events::stats::CAPABILITY]),
    );
    assert!(!rig.client.stats_lookback_supported());
}

#[test]
fn lyrics_search_cancellation_is_not_a_report_about_the_server() {
    use crate::nexus::lyrics;
    for transport_first in [false, true] {
        let mut rig = Rig::new(DeviceKind::Pc);
        let opening = rig.start(kept_signed_in(1));
        rig.reply(ask_to(&opening, proto::HELLO).id, hello_from(backend(), &[proto::HAS_ACCOUNTS, lyrics::CAPABILITY]));
        let scope = rig.client.app_session().unwrap().scope;
        let body = account::encode(&lyrics::Request { head: scope.head(), words: "blue lantern".into() }).unwrap();
        let send = |rig: &mut Rig, number| only_ask(&feature_post(rig, number, scope, lyrics::PATH, &body)).id;
        let ask = send(&mut rig, 1);
        let before = rig.client.live.as_ref().unwrap().reach;
        assert!(!matches!(before, Reach::Down { .. }));
        let mut order = [Happened::AppCancelled { request: 1 }, Happened::AskCancelled { ask }];
        if transport_first { order.reverse(); }
        let mut results = 0;
        for event in order {
            let out = rig.happen(event);
            results += usize::from(app_result(&out, 1).is_some());
            assert!(rig.client.live.as_ref().unwrap().reach == before, "reach changed, transport first = {transport_first}");
            assert!(rig.client.lyrics_search_supported());
            assert!(asks(&out).is_empty());
            assert!(!rig.client.waits_for(ask));
        }
        assert_eq!(results, 1);
        let next = send(&mut rig, 2);
        rig.fail(next, How::Connect);
        assert!(matches!(rig.client.live.as_ref().unwrap().reach, Reach::Down { .. }));
    }
}

#[test]
fn the_list_of_what_files_hold_is_asked_for_where_it_is_offered() {
    use crate::nexus::quality::{self, Answer, Book, Looks};
    let mut rig = Rig::new(DeviceKind::Pc);
    let opening = rig.start(kept_signed_in(1));
    let scope = rig.client.app_session().unwrap().scope;
    let (mut looks, mut book) = (Looks::default(), Book::default());
    assert!(looks.begin(&book, scope.head(), rig.client.song_quality_supported(), 0).is_none(), "the server has said nothing yet");
    rig.reply(ask_to(&opening, proto::HELLO).id, hello_from(backend(), &[proto::HAS_ACCOUNTS, quality::CAPABILITY]));
    let (number, request) = looks.begin(&book, scope.head(), rig.client.song_quality_supported(), 0).expect("offered");
    let body = account::encode(&request).unwrap();
    let send = |rig: &mut Rig, number| feature_post(rig, number, scope, quality::PATH, &body);
    let out = send(&mut rig, 1);
    let ask = only_ask(&out);
    assert!(ask.url.ends_with("/nexus/api/song-quality"));
    assert_eq!((ask.within_ms, ask.max_body), (CALL_WITHIN_MS, quality::ANSWER_BYTES));
    let id = ask.id;
    let isobar = "song:recording:bc26c623-4555-44ca-ac53-ea8d9851c0d9";
    let answer = format!(r#"{{"list":"0123456789abcdef","upto":1,"more":false,"kinds":[{{"format":"ALAC","hz":96000,"bits":24,"lossless":true}}],"songs":[["{isobar}",900,0]]}}"#);
    let out = rig.reply(id, (200, answer.clone().into_bytes()));
    assert_eq!(app_result(&out, 1), Some(AppResult::Checked));
    assert!(looks.ended(&mut book, number, account::read::<Answer>(answer.as_bytes()).ok(), 0));
    assert_eq!(book.of(isobar, 900).and_then(|quality| quality.bits), Some(24));
    // An answer that contradicts itself, and a server that has the list no longer.
    let id = only_ask(&send(&mut rig, 2)).id;
    assert_eq!(app_result(&rig.reply(id, (200, answer.replace(",900,0]", ",900,1]").into_bytes())), 2), Some(AppResult::Invalid));
    let id = only_ask(&send(&mut rig, 3)).id;
    let without = Hello::new(Version { major: 0, minor: 2, patch: 0 }, backend(), SPEAKS, &[proto::HAS_ACCOUNTS]).unwrap();
    rig.client.heard_search_and_overview_hello(NEXUS, &without);
    assert!(!rig.client.waits_for(id) && !rig.client.song_quality_supported());
    assert_eq!(app_result(&send(&mut rig, 4), 4), Some(AppResult::NotAvailable));
}

/// The requests page of both apps asks through here.
#[test]
fn a_requests_call_is_sent_and_its_answer_read() {
    use crate::nexus::{asks as wants, proto::SPEAKS};
    let mut rig = Rig::new(DeviceKind::Pc);
    let opening = rig.start(kept_signed_in(1));
    let scope = rig.client.app_session().unwrap().scope;
    let body = wants::write_call(&wants::Message { head: scope.head(), call: wants::Call::Mine { before: None, which: wants::Which::All } }).unwrap();
    let send = |rig: &mut Rig, number| feature_post(rig, number, scope, wants::PATH, &body);
    rig.reply(ask_to(&opening, proto::HELLO).id, hello_from(backend(), &[proto::HAS_ACCOUNTS, "asks"]));
    let out = send(&mut rig, 1);
    assert_eq!(app_result(&out, 1), None, "on its way, and nothing to say of it yet");
    let ask = only_ask(&out);
    assert!(ask.url.ends_with("/nexus/api/asks"));
    assert_eq!((ask.within_ms, ask.max_body), (REQUESTS_WITHIN_MS, crate::nexus::wire::BODY_MAX_BYTES));
    let id = ask.id;
    let answer = |answer| Reply::Done { result: answer, receipt: receipt(1) };
    let out = rig.reply(id, reply(answer(wants::Answer::Mine { rows: Vec::new(), more: false })));
    assert_eq!(app_result(&out, 1), Some(AppResult::Checked));
    let id = only_ask(&send(&mut rig, 2)).id;
    assert_eq!(app_result(&rig.reply(id, (200, b"{}".to_vec())), 2), Some(AppResult::Invalid));
    // Suggestions and 30 seconds of a song came later than the rest.
    assert!(rig.client.asks_supported() && !rig.client.asks_more_supported());
    let more = |does: &[&str]| Hello::new(Version { major: 0, minor: 2, patch: 0 }, backend(), SPEAKS, does).unwrap();
    rig.client.heard_search_and_overview_hello(NEXUS, &more(&[proto::HAS_ACCOUNTS, wants::CAPABILITY, wants::MORE_CAPABILITY]));
    assert!(rig.client.asks_more_supported());
    rig.client.heard_search_and_overview_hello(NEXUS, &more(&[proto::HAS_ACCOUNTS, wants::MORE_CAPABILITY]));
    assert!(!rig.client.asks_more_supported());
    // A server that has no requests is not asked.
    let capabilities = Hello::new(Version { major: 0, minor: 2, patch: 0 }, backend(), SPEAKS, &[proto::HAS_ACCOUNTS]).unwrap();
    rig.client.heard_search_and_overview_hello(NEXUS, &capabilities);
    let out = send(&mut rig, 3);
    assert!(asks(&out).is_empty());
    assert_eq!(app_result(&out, 3), Some(AppResult::NotAvailable));
}
