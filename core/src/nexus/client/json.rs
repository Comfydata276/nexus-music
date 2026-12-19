//! The one entry point the phone's binding calls (5.5: "one function for each call, taking
//! and giving JSON"): the same four calls as the Windows app makes directly, as one call
//! taking a JSON envelope and giving one back. The phone's `native/` layer is then one
//! function, `nexusClient(bytes) -> bytes`, holding one [`Client`] per handle.
//!
//! In (at most [`CALL_JSON_MAX_BYTES`]; every object refuses a field it does not know):
//!
//! ```text
//! {"start":{"app":{"version":"0.41.0","kind":"phone","device_name":"…"},
//!           "kept":{"device_secret":{"secret":"<64 hex>","backend_id":"<32 hex>"|null}|null,
//!                   "saved":{…}|null,"notes":[{…}…],"offline":false,
//!                   "diagnostics":true|false|null,
//!                   "diag_schedule":{"started_ms":…,"fault_ms":…|null,"attempts":[…]}|null},
//!           "given":{"now_ms":…,"local_offset_minutes":600,"random":"<64 hex>"|null}}}
//! {"happened":{"event":EVENT,"given":{…}}}
//! {"stop":{}}
//! {"waits_for":{"ask":7,"at_ms":TIME}} gives {"generation":N,"do":[],"waits":true|false}
//! Pass TIME at the first write and serialize the write with account steps. The
//! legacy check without TIME uses the last sample. Start also accepts "at_ms".
//! {"line":{"event":LINE_EVENT,"at_ms":TIME,"given":{…}}}
//! {"waits_for":{"permit":PERMIT,"at_ms":TIME}} consumes a line permit and returns
//! "waits" plus "line_send" if allowed. TIME is monotonic milliseconds.
//! Account and line steps give "line":{"effects":[…],"next_ms":TIME|null} beside
//! the usual "do". Replace the wake after every step, including with linking off.
//! A missing line field means no wake is due. Deliver {"wake":{}} when one arrives. Pass "at_ms" beside "event" and "given"
//! in ordinary "happened" calls. The legacy form uses the last line clock sample.
//! One-host mode uses `{"host":{"configure":{…}}}` as LINE_EVENT, with `report` in
//! place of `steering`. Use `{"host":{"report":{"scope":SCOPE,"report":…}}}`
//! for an updated state. `line_send.report` carries the body and the claim's
//! `write` metadata, including the exclusive `write_by_ms` for every report.
//! Return `{"host":{"written":{"permit":PERMIT}}}` after
//! each successful report write, or `{"host":{"not_written":{"permit":PERMIT}}}` when
//! the worker could not attempt a report write. `{"line_latest_claim":{"line":LINE_ID,
//! "act":ACT}}` gives `{"seq":NUMBER_OR_NULL}` for the current socket and activation.
//!
//! EVENT: {"pressed":PRESS}
//!        {"app_post":{"request":9,"scope":SCOPE,"path":"…","body":"<the typed request as text>"}}
//!        {"app_cancelled":{"request":9}}
//!        {"answered":{"ask":7,"status":200,"body":"<the body as text>"}}   (or "body_bytes":[…]
//!                                                                         when it is not UTF-8)
//!        {"failed":{"ask":7,"failure":{"how":"connect","inside":true,"permission":false}}}
//!        {"ask_cancelled":{"ask":7}} when an emitted ask was dropped unsent
//!        {"network":{"up":true}}  {"transport_changed":{}} (e.g. resume)
//!        {"offline":true}  {"tick":{}}  {"wake":{}}
//! Pass an optional "backend" (32 lowercase hex digits from X-Nexus-Backend)
//! in answered, upgraded and rejected. A missing header uses the old-server path.
//!        {"music_refused":{"count":3,"generation":5}}
//!        {"music_looked":{"look":{"inside":true,"permission":false},"count":3,"generation":5}}
//!        {"events_waiting":{"account":ACCOUNT,"life":1,"pending":12,"from_sequence":40}}
//!        {"events_read":{"read":4,"account":ACCOUNT,"life":1,"events":[LINE…]}}
//!        {"diagnostics_read":{"read":5,"text":"Nexus Music 0.41.0 on phone …"|null}}
//!        {"diagnostics_switch":true|false|null}  {"diagnostics_fault":{"at_ms":…}}
//!        {"in_use":true|false}
//! SCOPE: The scope in the latest output app_session, without any secret.
//! ACCOUNT: {"backend_id":"<32 hex>","account":21}
//! LINE:    one journal line's JSON object, exactly as `events::Placed::line` wrote it (without
//!          its LF); a line that does not read is left out of the batch
//! PRESS: {"sign_in":{"address":…,"email":…,"password":…,"look":{…}}}
//!        {"sign_in_with_code":{"address":…,"code":…,"password":…,"again":…,"look":{…}}}
//!        {"form_closed":{}}  {"sign_out":{}}  {"open_devices":{}}  {"force_out":{"device":12}}
//!        {"change_password":{"current":…,"new":…,"again":…}}  {"notice_seen":{}}
//!        {"waiting_for_server":{}}  {"check_music_now":{}}
//! ```
//!
//! `saved`, each of `notes` and `diag_schedule` are what [`Do::Keep`] gave as
//! `{"saved":{…}}`, `{"note":{…}}` and `{"diag_schedule":{…}}`, written back as they were
//! given. `diagnostics` is the app's own setting (the person's choice, `null` until made).
//!
//! The sending half's things to do come as `{"journal":{"read_events":{…}}}`,
//! `{"journal":{"read_diagnostics":{"read":5}}}`, `{"journal":{"taken":{…}}}`,
//! `{"journal":{"refused":{…}}}`, `{"journal":{"life_moved":{…}}}` and
//! `{"journal":{"resend_all":{"backend_id":"<32 hex>"}}}` ([`JournalDo`]), event ids as 32
//! lower-case hex digits.
//!
//! A feature POST yields an ask tagged with app_request. Wait for app_result with that
//! request after handing the answer back, and use the answer only if result is "checked".
//! The same `app_post` event takes a `SharingPost::path()` and the corresponding
//! C13/C14 request JSON as text. Sharing requires `live_supported: true` from the
//! verified hello. Before verification the result is "hello_pending" and the app can
//! submit a fresh request after verification. A verified hello without the offer yields
//! "not_available". Check the ask with `waits_for` immediately before sending and use
//! its `max_body` limit.
//! When the account machine retires an in-flight sharing ask after a life change,
//! session end, data restore, incompatible version or foreign backend, it completes with "stopped"
//! in that same turn.
//! Out: `{"generation":N,"do":[…]}`, with app_session when present and each effect as
//! [`Do`] serialises it. State changes also report `is_signing_in`, and a Show includes
//! the verdict in `sign_in_is_error`. At start or with Keep Saved, an acknowledged
//! account is reported in `recording_notice_acknowledged` as `{backend_id, account, version}`.
//! Input this cannot read gives `{"error":"input"}`, which names no part of it and changes
//! nothing: an envelope that is not one of these, and an answer larger than its ask allows
//! (the ask is still waited for). **What was kept never stops a start**: a part of it that
//! is there and does not read (the music login with a member it does not know, a session
//! that is not 64 hex digits, an older form) is treated as absent and given back as a
//! `Forget` (`saved`, `device_secret`, or `unreadable_note` by its place in `notes`).
//!
//! Secrets read here (passwords, a session, the music login, an answer's body) go straight
//! into buffers that are wiped when dropped, on the error path too. What the JVM side holds
//! (its strings and byte arrays) cannot be wiped from here, and is not. Nor is what the JSON
//! decoder keeps while it reads: the same bytes are already in the JVM's memory, which
//! cannot be wiped, so wiping that would buy nothing (ruled).

use super::*;
use serde::Deserialize;
use serde_json::value::RawValue;

/// The most one call's JSON may be: room for the largest answer an ask allows (account's
/// list ceiling), written as text with every byte escaped.
pub const CALL_JSON_MAX_BYTES: usize = 6 * account::LIST_REPLY_MAX_BYTES + 64 * 1024;

impl<'de> Deserialize<'de> for Typed {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|text| Typed(Zeroizing::new(text)))
    }
}

/// A secret written as hex, wiped once read.
struct Hex(Zeroizing<String>);

impl<'de> Deserialize<'de> for Hex {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|text| Hex(Zeroizing::new(text)))
    }
}

/// An answer's body as text, wiped once read.
struct BodyText(Zeroizing<String>);

impl<'de> Deserialize<'de> for BodyText {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|text| BodyText(Zeroizing::new(text)))
    }
}

/// An answer's body as bytes, wiped once read.
struct BodyBytes(Zeroizing<Vec<u8>>);

impl<'de> Deserialize<'de> for BodyBytes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<u8>::deserialize(deserializer).map(|bytes| BodyBytes(Zeroizing::new(bytes)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Call<'a> {
    Start {
        app: AppIn,
        #[serde(borrow)]
        kept: KeptIn<'a>,
        given: GivenIn,
        at_ms: Option<u64>,
    },
    Happened {
        event: EventIn,
        given: GivenIn,
        at_ms: Option<u64>,
    },
    Stop {},
    Line { event: LineIn, at_ms: u64, given: GivenIn },
    LineLatestClaim { line: LineId, act: u64 },
    WaitsFor(WaitIn),
    /// C61: whether the machine still holds this app call, and whether its ask was written.
    AppCall { request: u64 },
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum WaitIn {
    Ask { ask: u64, at_ms: Option<u64> },
    Line { permit: LinePermit, at_ms: u64 },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum LineIn {
    Host(HostLineIn),
    Configure {
        scope: AppScopeIn,
        steering: bool,
        sharing: bool,
        eligible_until_ms: Option<u64>,
        #[serde(default)]
        cursors: LineCursors,
    },
    Reconnect { scope: AppScopeIn },
    CheckHello { scope: AppScopeIn },
    Refresh { scope: AppScopeIn },
    SharingWaiting { scope: AppScopeIn, waiting: bool },
    Tick { scope: AppScopeIn },
    Upgraded { line: LineId, backend: Option<String> },
    Rejected { line: LineId, status: u16, body: BodyText, backend: Option<String> },
    Closed { line: LineId },
    Text { line: LineId, body: BodyText },
    Malformed { line: LineId },
    Peer { line: LineId, frame: BodyText, until_ms: Option<u64> },
    Fetched { scope: AppScopeIn, fetch: u64, page: Option<LinePage> },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum HostLineIn {
    Configure {
        scope: AppScopeIn,
        sharing: bool,
        eligible_until_ms: Option<u64>,
        #[serde(default)]
        cursors: LineCursors,
        report: LineReport,
    },
    Report { scope: AppScopeIn, report: LineReport },
    NotWritten { permit: LinePermit },
    Written { permit: LinePermit },
}

impl HostLineIn {
    fn checked(self) -> Option<HostLineEvent> {
        Some(match self {
            Self::Configure { scope, sharing, eligible_until_ms, cursors, report } =>
                HostLineEvent::Configure { scope: scope.checked()?, sharing, eligible_until_ms, cursors, report },
            Self::Report { scope, report } => HostLineEvent::Report { scope: scope.checked()?, report },
            Self::NotWritten { permit } => HostLineEvent::NotWritten { permit },
            Self::Written { permit } => HostLineEvent::Written { permit },
        })
    }
}

impl LineIn {
    fn checked(self) -> Option<LineEvent> {
        fn body(mut text: BodyText) -> AnswerBody {
            AnswerBody(Zeroizing::new(std::mem::take(&mut *text.0).into_bytes()), None)
        }

        Some(match self {
            Self::Host(event) => LineEvent::Host(event.checked()?),
            Self::Configure { scope, steering, sharing, eligible_until_ms, cursors } =>
                LineEvent::Configure { scope: scope.checked()?, steering, sharing, eligible_until_ms, cursors },
            Self::Reconnect { scope } => LineEvent::Reconnect { scope: scope.checked()? },
            Self::CheckHello { scope } => LineEvent::CheckHello { scope: scope.checked()? },
            Self::Refresh { scope } => LineEvent::Refresh { scope: scope.checked()? },
            Self::SharingWaiting { scope, waiting } => LineEvent::SharingWaiting { scope: scope.checked()?, waiting },
            Self::Tick { scope } => LineEvent::Tick { scope: scope.checked()? },
            Self::Upgraded { line, backend } => match backend {
                Some(id) => LineEvent::IdentifiedUpgrade { line, backend: BackendId::from_hex(&id)? },
                None => LineEvent::Upgraded { line },
            },
            Self::Rejected { line, status, body: text, backend } => LineEvent::Rejected {
                line, status, body: body(text).with_backend(optional_backend(backend).ok()?),
            },
            Self::Closed { line } => LineEvent::Closed { line },
            Self::Text { line, body: text } => LineEvent::Text { line, body: body(text) },
            Self::Malformed { line } => LineEvent::Malformed { line },
            Self::Peer { line, frame, until_ms } => {
                let crate::nexus::line::ClientFrame::Peer(peer) =
                    crate::nexus::line::ClientFrame::read(frame.0.as_bytes()).ok()? else { return None };
                LineEvent::Peer { line, peer, until_ms }
            }
            Self::Fetched { scope, fetch, page } => LineEvent::Fetched { scope: scope.checked()?, fetch, page },
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppIn {
    version: String,
    kind: KindIn,
    device_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum KindIn {
    Pc,
    Phone,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GivenIn {
    now_ms: u64,
    #[serde(default)]
    local_offset_minutes: i32,
    #[serde(default)]
    random: Option<Hex>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptIn<'a> {
    /// Each part is taken as it was kept and read by itself, so that one that does not read
    /// is forgotten and never stops the start.
    #[serde(default, borrow)]
    device_secret: Option<&'a RawValue>,
    #[serde(default, borrow)]
    saved: Option<&'a RawValue>,
    #[serde(default, borrow)]
    notice_seen: Vec<&'a RawValue>,
    #[serde(default, borrow)]
    notes: Vec<&'a RawValue>,
    #[serde(default)]
    offline: bool,
    #[serde(default, borrow)]
    diagnostics: Option<&'a RawValue>,
    #[serde(default, borrow)]
    diag_schedule: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountIn {
    backend_id: String,
    account: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceKeyIn {
    secret: Hex,
    #[serde(default)]
    backend_id: Option<String>,
}

/// The music login as kept: every member named, nothing else, before account reads it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct MusicIn<'a> {
    #[serde(borrow)]
    address: &'a RawValue,
    #[serde(borrow)]
    name: &'a RawValue,
    #[serde(borrow)]
    salt: &'a RawValue,
    #[serde(borrow)]
    token: &'a RawValue,
    count: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeIn {
    session: u64,
    secret: Hex,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedIn<'a> {
    nexus: String,
    backend_id: String,
    account: u64,
    email: String,
    name: String,
    device: u64,
    restore: u64,
    life: u64,
    change: u64,
    #[serde(default)]
    notice: Option<String>,
    #[serde(default = "initial_notice_version")]
    notice_version: u32,
    #[serde(default)]
    prior_notice_version: u32,
    #[serde(default)]
    session: Option<Hex>,
    #[serde(default)]
    sign_out: Option<RevokeIn>,
    /// Borrowed from the input, so no owned copy of the salt and token is made here.
    #[serde(default, borrow)]
    music: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteIn {
    request: u64,
    revoke: RevokeIn,
    nexus: String,
    backend_id: String,
    restore: u64,
    made_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum EventIn {
    Pressed(PressIn),
    AppPost { request: u64, scope: AppScopeIn, path: String, body: Typed },
    AppCancelled { request: u64 },
    AppTaken { request: u64 },
    AskCancelled { ask: u64 },
    TransportChanged {},
    ResponseHead { ask: u64, backend: String },
    Wake {},
    Answered {
        ask: u64,
        status: u16,
        #[serde(default)]
        body: Option<BodyText>,
        #[serde(default)]
        body_bytes: Option<BodyBytes>,
        backend: Option<String>,
    },
    Failed {
        ask: u64,
        failure: Failure,
    },
    Network {
        up: bool,
    },
    Offline(bool),
    Tick {},
    MusicRefused {
        count: u64,
        generation: u64,
    },
    MusicChecked { count: u64, generation: u64, outcome: MusicCheckOutcome },
    MusicLooked {
        look: Look,
        count: u64,
        generation: u64,
    },
    EventsWaiting {
        account: AccountIn,
        life: u64,
        pending: u64,
        from_sequence: u64,
    },
    EventsRead {
        read: u64,
        account: AccountIn,
        life: u64,
        events: Vec<Box<RawValue>>,
    },
    DiagnosticsRead {
        read: u64,
        #[serde(default)]
        text: Option<String>,
    },
    DiagnosticsSwitch(Option<bool>),
    DiagnosticsFault {
        at_ms: u64,
    },
    InUse(bool),
    /// H1: the app can put the question about a held history to the person.
    HeldEnable {},
    HeldKeep {},
    HeldDeleteAgain { password: Typed },
    HeldLater {},
    HeldOpen {},
    HeldTurned {},
    RecapEnable {},
    RecapRefresh {},
    RecapWanted {},
    /// C64: the row that showed the notice's state left the screen.
    RecapUnwanted {},
    RecapAccept {},
    RecapLater {},
    RecapHidden {},
    RecapShown {},
    RecapWaiting { account: AccountIn, life: u64, pending: u64, from_sequence: u64 },
    RecapRead { read: u64, account: AccountIn, life: u64, rows: Vec<Box<RawValue>> },
    /// A2: `{"recap_choose":{"press":"ok"}}` (`ok`, `switch_off`, `switch_on`,
    /// `leave_comparisons`, `rejoin_comparisons`, `closed`).
    RecapChoose { press: RecapPress },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppScopeIn {
    generation: u64,
    backend: String,
    account: u64,
    session: u64,
    restore: u64,
    life: u64,
}

impl AppScopeIn {
    fn checked(self) -> Option<AppScope> {
        Some(AppScope {
            generation: self.generation,
            backend: BackendId::from_hex(&self.backend)?,
            account: AccountId::new(self.account)?,
            session: SessionId::new(self.session)?,
            restore: self.restore,
            life: self.life,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum PressIn {
    SignIn {
        address: String,
        email: String,
        password: Typed,
        #[serde(default)]
        look: Look,
    },
    SignInWithCode {
        address: String,
        code: Typed,
        password: Typed,
        again: Typed,
        #[serde(default)]
        look: Look,
    },
    FormClosed {},
    SignOut {},
    OpenDevices {},
    ForceOut {
        device: u64,
    },
    ChangePassword {
        current: Typed,
        new: Typed,
        again: Typed,
    },
    NoticeSeen {},
    WaitingForServer {},
    CheckMusicNow {},
}

fn random(hex: Option<Hex>) -> Result<Option<Random>, ()> {
    let Some(hex) = hex else { return Ok(None) };
    let secret = DeviceSecret::from_hex(&hex.0).ok_or(())?;
    Ok(Some(Random::new(*secret.expose_bytes())))
}

fn given(given: GivenIn) -> Result<Given, ()> {
    Ok(Given { now_ms: given.now_ms, local_offset_minutes: given.local_offset_minutes, random: random(given.random)? })
}

fn app(app: AppIn) -> Result<App, ()> {
    Ok(App {
        version: Version::parse(&app.version).ok_or(())?,
        kind: match app.kind {
            KindIn::Pc => DeviceKind::Pc,
            KindIn::Phone => DeviceKind::Phone,
        },
        device_name: Name::for_device(&app.device_name).ok_or(())?,
    })
}

fn journal_account(account: AccountIn) -> Result<JournalAccount, ()> {
    Ok(JournalAccount { backend_id: BackendId::from_hex(&account.backend_id).ok_or(())?, account: AccountId::new(account.account).ok_or(())? })
}

fn revoke(revoke: RevokeIn) -> Option<SignOutNote> {
    Some(SignOutNote { session: SessionId::new(revoke.session)?, secret: account::SignOutSecret::from_hex(&revoke.secret.0)? })
}

fn device_key(raw: &RawValue) -> Option<DeviceKey> {
    let key: DeviceKeyIn = serde_json::from_str(raw.get()).ok()?;
    if key.backend_id.as_deref().is_some_and(|id| BackendId::from_hex(id).is_none()) {
        return None;
    }
    Some(DeviceKey { secret: DeviceSecret::from_hex(&key.secret.0)?, backend_id: key.backend_id })
}

/// What signing in left, read strictly, its music login included: all of it or nothing.
fn saved(raw: &RawValue) -> Option<Saved> {
    let saved: SavedIn<'_> = serde_json::from_str(raw.get()).ok()?;
    let music = match saved.music {
        Some(raw) => {
            serde_json::from_str::<MusicIn<'_>>(raw.get()).ok()?;
            Some(account::read::<MusicLogin>(raw.get().as_bytes()).ok()?)
        }
        None => None,
    };
    Some(Saved {
        nexus: saved.nexus,
        backend_id: saved.backend_id,
        account: AccountId::new(saved.account)?,
        email: saved.email,
        name: saved.name,
        device: saved.device,
        restore: saved.restore,
        life: saved.life,
        change: saved.change,
        notice: saved.notice,
        notice_version: saved.notice_version,
        prior_notice_version: saved.prior_notice_version,
        session: match saved.session {
            Some(hex) => Some(Session::from_hex(&hex.0)?),
            None => None,
        },
        sign_out: match saved.sign_out {
            Some(note) => Some(revoke(note)?),
            None => None,
        },
        music,
    })
}

fn note(raw: &RawValue) -> Option<Note> {
    let note: NoteIn = serde_json::from_str(raw.get()).ok()?;
    Some(Note {
        request: note.request,
        revoke: revoke(note.revoke)?,
        nexus: note.nexus,
        backend_id: note.backend_id,
        restore: note.restore,
        made_ms: note.made_ms,
    })
}

/// What was kept, read back: each part strictly and by itself (as ruled). A part that is
/// there and does not read (an unknown member, a wrong or older form) is treated as absent
/// and forgotten; what does read is used, whatever the others are.
fn kept(kept: KeptIn<'_>) -> Kept {
    let mut unreadable = Vec::new();
    let device_secret = kept.device_secret.filter(|raw| raw.get() != "null").and_then(|raw| {
        let key = device_key(raw);
        if key.is_none() {
            unreadable.push(Forget::DeviceSecret);
        }
        key
    });
    let saved = kept.saved.filter(|raw| raw.get() != "null").and_then(|raw| {
        let found = saved(raw);
        if found.is_none() {
            unreadable.push(Forget::Saved);
        }
        found
    });
    let mut notes = Vec::new();
    for (index, raw) in kept.notes.into_iter().enumerate() {
        match note(raw) {
            Some(found) => notes.push(found),
            None => unreadable.push(Forget::UnreadableNote { index }),
        }
    }
    let diag_schedule = kept.diag_schedule.filter(|raw| raw.get() != "null").and_then(|raw| {
        let schedule = serde_json::from_str::<DiagSchedule>(raw.get()).ok();
        if schedule.is_none() {
            unreadable.push(Forget::DiagSchedule);
        }
        schedule
    });
    // The person's choice: `true`, `false`, or none made. Anything else is no choice made,
    // and forgotten (as every kept part is).
    let diagnostics = kept.diagnostics.and_then(|raw| match serde_json::from_str::<Option<bool>>(raw.get()) {
        Ok(choice) => choice,
        Err(_) => {
            unreadable.push(Forget::Diagnostics);
            None
        }
    });
    let notice_seen = kept.notice_seen.into_iter().filter_map(|entry| serde_json::from_str(entry.get()).ok()).collect();
    Kept { device_secret, saved, notice_seen, notes, offline: kept.offline, unreadable, diagnostics, diag_schedule }
}

fn optional_backend(id: Option<String>) -> Result<Option<BackendId>, ()> {
    id.map(|encoded| BackendId::from_hex(&encoded).ok_or(())).transpose()
}

fn event(event: EventIn) -> Result<Happened, ()> {
    Ok(match event {
        EventIn::Pressed(press) => Happened::Pressed(match press {
            PressIn::SignIn { address, email, password, look } => Press::SignIn { address, email, password, look },
            PressIn::SignInWithCode { address, code, password, again, look } => Press::SignInWithCode { address, code, password, again, look },
            PressIn::FormClosed {} => Press::FormClosed,
            PressIn::SignOut {} => Press::SignOut,
            PressIn::OpenDevices {} => Press::OpenDevices,
            PressIn::ForceOut { device } => Press::ForceOut { device },
            PressIn::ChangePassword { current, new, again } => Press::ChangePassword { current, new, again },
            PressIn::NoticeSeen {} => Press::NoticeSeen,
            PressIn::WaitingForServer {} => Press::WaitingForServer,
            PressIn::CheckMusicNow {} => Press::CheckMusicNow,
        }),
        EventIn::AppPost { request, scope, path, body } => Happened::AppPost {
            request, scope: scope.checked().ok_or(())?, path, body,
        },
        EventIn::AppCancelled { request } => Happened::AppCancelled { request },
        EventIn::AppTaken { request } => Happened::AppTaken { request },
        EventIn::AskCancelled { ask } => Happened::AskCancelled { ask },
        EventIn::TransportChanged {} => Happened::TransportChanged,
        EventIn::ResponseHead { ask, backend } => Happened::ResponseHead { ask, backend: BackendId::from_hex(&backend).ok_or(())? },
        EventIn::Wake {} => Happened::Wake,
        EventIn::Answered { ask, status, body, body_bytes, backend } => {
            let bytes = match (body, body_bytes) {
                // Moved, not copied: the wiping buffer is handed on whole.
                (Some(mut text), None) => Zeroizing::new(std::mem::take(&mut *text.0).into_bytes()),
                (None, Some(bytes)) => bytes.0,
                (None, None) => Zeroizing::new(Vec::new()),
                (Some(_), Some(_)) => return Err(()),
            };
            Happened::Answered { ask, status, body: AnswerBody(bytes, optional_backend(backend)?) }
        }
        EventIn::Failed { ask, failure } => Happened::Failed { ask, failure },
        EventIn::Network { up } => Happened::Network { up },
        EventIn::Offline(on) => Happened::Offline(on),
        EventIn::Tick {} => Happened::Tick,
        EventIn::MusicRefused { count, generation } => Happened::MusicRefused { count, generation },
        EventIn::MusicChecked { count, generation, outcome } => Happened::MusicChecked { count, generation, outcome },
        EventIn::MusicLooked { look, count, generation } => Happened::MusicLooked { look, count, generation },
        EventIn::EventsWaiting { account, life, pending, from_sequence } => {
            Happened::EventsWaiting { account: journal_account(account)?, life, pending, from_sequence }
        }
        EventIn::EventsRead { read, account, life, events } => Happened::EventsRead {
            read,
            account: journal_account(account)?,
            life,
            events: events.iter().filter_map(|line| Placed::read(line.get().as_bytes()).ok()).collect(),
        },
        EventIn::HeldEnable {} => Happened::Held(HeldInput::Enable),
        EventIn::HeldKeep {} => Happened::Held(HeldInput::Keep),
        EventIn::HeldDeleteAgain { password } => Happened::Held(HeldInput::DeleteAgain { password }),
        EventIn::HeldLater {} => Happened::Held(HeldInput::Later),
        EventIn::HeldOpen {} => Happened::Held(HeldInput::Open),
        EventIn::HeldTurned {} => Happened::Held(HeldInput::Turned),
        EventIn::RecapChoose { press } => Happened::Recap(RecapInput::Choose(press)),
        EventIn::RecapEnable {} => Happened::Recap(RecapInput::Enable),
        EventIn::RecapRefresh {} => Happened::Recap(RecapInput::Refresh),
        EventIn::RecapWanted {} => Happened::Recap(RecapInput::Wanted),
        EventIn::RecapUnwanted {} => Happened::Recap(RecapInput::Unwanted),
        EventIn::RecapAccept {} => Happened::Recap(RecapInput::Accept),
        EventIn::RecapLater {} => Happened::Recap(RecapInput::Later),
        EventIn::RecapHidden {} => Happened::Recap(RecapInput::Hidden),
        EventIn::RecapShown {} => Happened::Recap(RecapInput::Shown),
        EventIn::RecapWaiting { account, life, pending, from_sequence } => Happened::Recap(RecapInput::Waiting {
            account: journal_account(account)?, life, pending, from_sequence,
        }),
        EventIn::RecapRead { read, account, life, rows } => Happened::Recap(RecapInput::Read {
            read, account: journal_account(account)?, life,
            rows: rows.iter().filter_map(|row| events::recap::Row::read(row.get().as_bytes()).ok()).collect(),
        }),
        EventIn::DiagnosticsRead { read, text } => Happened::DiagnosticsRead { read, text },
        EventIn::DiagnosticsSwitch(choice) => Happened::DiagnosticsSwitch(choice),
        EventIn::DiagnosticsFault { at_ms } => Happened::DiagnosticsFault { at_ms },
        EventIn::InUse(on) => Happened::InUse(on),
    })
}

#[derive(Serialize)]
struct Out<'a> {
    generation: u64,
    #[serde(rename = "do")]
    things: &'a [Do],
    #[serde(skip_serializing_if = "Option::is_none")]
    waits: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_session: Option<AppSession>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<LineOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_send: Option<LineSend>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live_supported: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_signing_in: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sign_in_is_error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recording_notice_acknowledged: Option<NoticeSeen>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recap_status: Option<RecapStatus>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    recap_journal: Vec<RecapJournalDo>,
    /// A2: only from a server with the choice capability.
    #[serde(skip_serializing_if = "Option::is_none")]
    recap_choice: Option<RecapChoiceView>,
    /// H1: only while the server holds the account's history.
    #[serde(skip_serializing_if = "Option::is_none")]
    held_status: Option<HeldStatus>,
    /// How the question ended, to say once.
    #[serde(skip_serializing_if = "Option::is_none")]
    held_said: Option<&'static str>,
}

#[derive(Serialize)]
struct LineOut {
    effects: Vec<LineEffect>,
    next_ms: Option<u64>,
}

fn error() -> Vec<u8> {
    br#"{"error":"input"}"#.to_vec()
}

impl Client {
    /// The four calls as one: a JSON envelope in, the things to do out (see the module).
    /// Input this cannot read changes nothing and is never echoed back.
    pub fn call_json(&mut self, input: &[u8]) -> Vec<u8> {
        if input.len() > CALL_JSON_MAX_BYTES {
            return error();
        }
        let Ok(text) = std::str::from_utf8(input) else { return error() };
        let Ok(call) = serde_json::from_str::<Call<'_>>(text) else { return error() };
        let explicit_line = matches!(call, Call::Line { .. });
        let mut restored_notice = None;
        let update = match call {
            Call::Start { app: app_in, kept: kept_in, given: given_in, at_ms } => {
                let (Ok(app), Ok(given)) = (app(app_in), given(given_in)) else { return error() };
                let kept = kept(kept_in);
                restored_notice = kept.saved.as_ref().and_then(Saved::recording_notice_acknowledged);
                self.start_with_line_at(app, kept, at_ms.unwrap_or_else(|| self.line_clock()), &given)
            }
            Call::Happened { event: event_in, given: given_in, at_ms } => {
                let (Ok(event), Ok(given)) = (event(event_in), given(given_in)) else { return error() };
                // An answer larger than its ask allows is refused before the ask is touched,
                // so that the right one can still be handed in for it.
                if let Happened::Answered { ask, body, .. } = &event
                    && self.max_body_for(*ask).is_some_and(|max_body| body.0.len() > max_body)
                {
                    return error();
                }
                // Without the line's clock, it is worked out from the wall clock (C31, C32).
                let at_ms = at_ms.unwrap_or_else(|| self.line_clock_by_wall(given.now_ms));
                self.happened_with_line(event, at_ms, &given)
            }
            Call::Stop {} => self.stop_with_line(),
            Call::Line { event, at_ms, given: given_in } => {
                let (Some(event), Ok(given)) = (event.checked(), given(given_in)) else { return error() };
                self.line_happened(event, at_ms, &given)
            }
            Call::AppCall { request } => {
                return serde_json::to_vec(&serde_json::json!({
                    "waiting": self.app_call_waiting(request),
                    "written": self.app_call_written(request),
                })).unwrap_or_else(|_| error());
            }
            Call::LineLatestClaim { line, act } => {
                let Some(act) = crate::nexus::line::Act::new(act) else { return error() };
                return serde_json::to_vec(&serde_json::json!({ "seq": self.line_latest_claim(line, act) }))
                    .unwrap_or_else(|_| error());
            }
            Call::WaitsFor(check) => {
                let mut line = None;
                let (waits, line_send) = match check {
                    WaitIn::Ask { ask, at_ms } => (match at_ms { Some(at) => self.grant_ask(ask, at), None => self.grant_ask(ask, self.line_clock()) }, None),
                    WaitIn::Line { permit, at_ms } => {
                        let send = self.waits_for_line(permit, at_ms);
                        let effects = self.take_line_deliveries();
                        if !effects.is_empty() {
                            line = Some(LineOut { effects, next_ms: self.next_line_ms() });
                        }
                        (send.is_some(), send)
                    }
                };
                return serde_json::to_vec(&Out {
                    generation: self.generation, things: &[], waits: Some(waits), app_session: None, line, line_send, live_supported: None,
                    is_signing_in: None, sign_in_is_error: None, recording_notice_acknowledged: None, recap_status: None, recap_journal: Vec::new(), recap_choice: None,
                    held_status: None, held_said: None,
                }).unwrap_or_else(|_| error());
            }
        };
        let LineUpdate { effects, things, next_ms } = update;
        let line = (explicit_line || !effects.is_empty() || next_ms.is_some()).then_some(LineOut { effects, next_ms });
        let sign_in_is_error = things.iter().rev().find_map(|thing| match thing {
            Do::Show(shown) => Some(shown.sign_in.state.is_error()),
            _ => None,
        });
        let recording_notice_acknowledged = things.iter().rev().find_map(|thing| match thing {
            Do::Keep(Keep::Saved(saved)) => saved.recording_notice_acknowledged(),
            _ => None,
        }).or(restored_notice);
        serde_json::to_vec(&Out {
            generation: self.generation, things: &things, waits: None, app_session: self.app_session(), line, line_send: None,
            live_supported: self.line_supported().then_some(true), is_signing_in: Some(self.is_signing_in()),
            sign_in_is_error, recording_notice_acknowledged,
            recap_status: self.recap_status(), recap_journal: self.take_recap_journal(), recap_choice: self.recap_choice(),
            held_status: self.held_status(), held_said: self.take_held_said(),
        }).unwrap_or_else(|_| error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A2: each press of the phone reaches core as the Windows one does.
    #[test]
    fn recap_presses_reach_core() {
        for (text, want) in [("ok", RecapPress::Ok), ("switch_off", RecapPress::SwitchOff), ("switch_on", RecapPress::SwitchOn),
            ("leave_comparisons", RecapPress::LeaveComparisons), ("rejoin_comparisons", RecapPress::RejoinComparisons), ("closed", RecapPress::Closed)]
        {
            let input = serde_json::from_str::<EventIn>(&format!(r#"{{"recap_choose":{{"press":"{text}"}}}}"#)).unwrap();
            assert!(matches!(event(input), Ok(Happened::Recap(RecapInput::Choose(press))) if press == want), "{text}");
        }
        let input = serde_json::from_str::<EventIn>(r#"{"recap_choose":{"press":"accept"}}"#);
        assert!(input.is_err(), "an unknown press is not taken");
    }

    /// C53: the phone's Later reaches core as the Windows one does.
    #[test]
    fn recap_later_reaches_core() {
        let input = serde_json::from_str::<EventIn>(r#"{"recap_later":{}}"#).unwrap();
        assert!(matches!(event(input), Ok(Happened::Recap(RecapInput::Later))));
        let input = serde_json::from_str::<EventIn>(r#"{"recap_hidden":{}}"#).unwrap();
        assert!(matches!(event(input), Ok(Happened::Recap(RecapInput::Hidden))));
        let input = serde_json::from_str::<EventIn>(r#"{"recap_shown":{}}"#).unwrap();
        assert!(matches!(event(input), Ok(Happened::Recap(RecapInput::Shown))));
        let input = serde_json::from_str::<EventIn>(r#"{"recap_wanted":{}}"#).unwrap();
        assert!(matches!(event(input), Ok(Happened::Recap(RecapInput::Wanted))));
        let input = serde_json::from_str::<EventIn>(r#"{"recap_unwanted":{}}"#).unwrap();
        assert!(matches!(event(input), Ok(Happened::Recap(RecapInput::Unwanted))));
    }

    #[test]
    fn recap_read_bridge_skips_unreadable_rows_without_losing_the_read() {
        let row = r#"{ "id":"00000000000000000000000000000001","sequence":3,"at_ms":10,"event":{"kind":"future"}}"#;
        let input = format!(r#"{{"recap_read":{{"read":7,"account":{{"backend_id":"00000000000000000000000000000001","account":1}},"life":2,"rows":[{{"bad":true}},{row}]}}}}"#);
        let input = serde_json::from_str::<EventIn>(&input).unwrap();
        let Ok(Happened::Recap(RecapInput::Read { read: 7, life: 2, rows, .. })) = event(input)
            else { panic!("the readable row and its read id must survive"); };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].original(), row);
    }
}
