//! Administration calls and the rules for password-backed grants.
//! Time and random bytes come from the caller. The backend authenticates the
//! session, checks the password and applies each mutation under its write lock.

use super::account::{
    self, AccountId, DeviceId, DeviceKind, Email, GrantRequest, GrantedChange, MusicAddress,
    Name, NotSignedIn, OneTimeCode, RequestHead, RequestId, SessionId, Wait,
};
pub use super::account::{GrantIssued, GrantSecret};
use super::kept::{self, AccountState, AdminAction, AdminTarget, GrantIntent, LeaveFor};
use super::proto::Version;
use super::wire::{self, Fields, object, plain_json, read_text, write_version};
pub use super::wire::{BadMessage, WireBody, encode, read};
use serde::{Serialize, Serializer};
use serde_json::value::RawValue;
use zeroize::Zeroizing;

mod lidarr;
pub mod listening;
pub use lidarr::{
    LIDARR_KEY_MAX_BYTES, LIDARR_NONCE_BYTES, LidarrBinding, LidarrKey, LidarrSealingKey,
    SealedLidarrKey,
};

pub const PAGE: &str = "/nexus/admin/";
pub const LIST_ACCOUNTS: &str = "/nexus/api/admin/accounts";
pub const CREATE_ACCOUNT: &str = "/nexus/api/admin/create-account";
pub const SET_ACCOUNT_ENABLED: &str = "/nexus/api/admin/set-account-enabled";
pub const SET_ADMIN: &str = "/nexus/api/admin/set-admin";
pub const DELETE_ACCOUNT: &str = "/nexus/api/admin/delete-account";
pub const DELETE_REMOVED_HISTORY: &str = "/nexus/api/admin/delete-removed-history";
pub const RESET_PASSWORD: &str = "/nexus/api/admin/reset-password";
pub const GET_MUSIC_SERVER: &str = "/nexus/api/admin/music-server";
pub const SET_MUSIC_SERVER: &str = "/nexus/api/admin/set-music-server";
pub const SET_MUSIC_LOGIN: &str = "/nexus/api/admin/set-music-login";
pub const LIST_DEVICES: &str = "/nexus/api/admin/devices";
pub const FORCE_OUT: &str = "/nexus/api/admin/force-out";
pub const GET_DIAGNOSTICS_DEFAULT: &str = "/nexus/api/admin/diagnostics-default";
pub const SET_DIAGNOSTICS_DEFAULT: &str = "/nexus/api/admin/set-diagnostics-default";
pub const SET_LIDARR: &str = "/nexus/api/admin/set-lidarr";
pub const GET_LIDARR_SETTING: &str = "/nexus/api/admin/lidarr";
pub const SET_REQUESTS_ENABLED: &str = "/nexus/api/admin/set-requests-enabled";
pub const GET_NAVIDROME: &str = "/nexus/api/admin/navidrome";
pub const CHANGE_NAVIDROME: &str = "/nexus/api/admin/change-navidrome";
pub const REQUEST_GRANT: &str = "/nexus/api/admin/grant";
/// A1: one bounded look at one of the music server's two addresses, for the page's "Check now".
pub const CHECK_MUSIC_SERVER: &str = "/nexus/api/admin/check-music-server";

// the design does not say the POST spellings. The document alone takes GET.
pub const POST_PATHS: &[&str] = &[
    LIST_ACCOUNTS, CREATE_ACCOUNT, SET_ACCOUNT_ENABLED, SET_ADMIN, DELETE_ACCOUNT, DELETE_REMOVED_HISTORY,
    RESET_PASSWORD, GET_MUSIC_SERVER, SET_MUSIC_SERVER, SET_MUSIC_LOGIN, LIST_DEVICES,
    FORCE_OUT, GET_DIAGNOSTICS_DEFAULT, SET_DIAGNOSTICS_DEFAULT, SET_REQUESTS_ENABLED,
    GET_LIDARR_SETTING, SET_LIDARR, REQUEST_GRANT, listening::PATH,
    GET_NAVIDROME, CHANGE_NAVIDROME, CHECK_MUSIC_SERVER,
];

// §7.2 bounds password-bearing calls at 4 KiB. Use that ceiling for all admin
// requests. §7.1 gives list replies their larger ceiling.
pub const REQUEST_MAX_BYTES: usize = account::PASSWORD_REQUEST_MAX_BYTES;
pub const REPLY_MAX_BYTES: usize = account::SMALL_REPLY_MAX_BYTES;
pub const LIST_REPLY_MAX_BYTES: usize = account::LIST_REPLY_MAX_BYTES;
pub const ACCOUNTS_PER_PAGE: usize = 500;
pub const DEVICES_PER_PAGE: usize = 500;
pub const REQUESTS_DEFAULT_ENABLED: bool = true;
pub const DIAGNOSTICS_DEFAULT_ENABLED: bool = true;
pub const PAGE_SESSION_IDLE_MS: u64 = 30 * 60 * 1000;

// the design does not say the typed-in music password's bounds. Permit existing
// short passwords and spaces. Bound the input to 512 UTF-8 bytes and reject controls.
pub const MUSIC_PASSWORD_MAX_BYTES: usize = 512;

pub struct MusicPassword(Zeroizing<String>);

impl MusicPassword {
    pub fn new(text: &str) -> Option<Self> {
        (!text.is_empty()
            && text.len() <= MUSIC_PASSWORD_MAX_BYTES
            && !text.chars().any(char::is_control))
        .then(|| Self(Zeroizing::new(text.to_owned())))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for MusicPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MusicPassword(..)")
    }
}

impl PartialEq for MusicPassword {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_bytes() == other.0.as_bytes()
    }
}

impl Eq for MusicPassword {}

impl Serialize for MusicPassword {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.expose())
    }
}

impl wire::Value for MusicPassword {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_text(raw, Self::new)
    }
}

// the design does not say the internal address's ceiling. Accept HTTP for the
// container's route, with the same credential-free syntax as the public address.
pub const INTERNAL_ADDRESS_MAX_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct InternalAddress(String);

impl InternalAddress {
    pub fn new(text: &str) -> Option<Self> {
        if text.len() > INTERNAL_ADDRESS_MAX_BYTES {
            return None;
        }
        match text.strip_prefix("http://") {
            Some(tail) => MusicAddress::new(&format!("https://{tail}"))?,
            None => MusicAddress::new(text)?,
        };
        Some(Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl wire::Value for InternalAddress {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_text(raw, Self::new)
    }
}

/// What an administrator needs to know about a saved music sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicState {
    NoneSet,
    Set,
    TypeAgain,
    Managed,
    ManagedUnavailable,
}

impl wire::Value for MusicState {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_text(raw, |tag| match tag {
            "none_set" => Some(Self::NoneSet),
            "set" => Some(Self::Set),
            "type_again" => Some(Self::TypeAgain),
            "managed" => Some(Self::Managed),
            "managed_unavailable" => Some(Self::ManagedUnavailable),
            _ => None,
        })
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Account {
    pub id: AccountId,
    pub email: Email,
    pub name: Name,
    pub admin: bool,
    pub enabled: bool,
    pub requests_enabled: bool,
    pub music: MusicState,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub recap_full: bool,
}

impl wire::Value for Account {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self {
            id: fields.get("id")?, email: fields.get("email")?, name: fields.get("name")?,
            admin: fields.get("admin")?, enabled: fields.get("enabled")?, requests_enabled: fields.get("requests_enabled")?,
            music: fields.get("music")?,
            recap_full: fields.0.get("recap_full").map(|value| bool::read(value)).transpose()?.unwrap_or(false),
        })
    }
}

object! { ListAccounts { head: RequestHead, after: Option<AccountId> } }

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct DeviceCursor {
    pub account: AccountId,
    pub device: DeviceId,
}

impl wire::Value for DeviceCursor {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self { account: fields.get("account")?, device: fields.get("device")? })
    }
}

object! {
    AdminDevice {
        account: AccountId,
        device: DeviceId,
        name: Name,
        kind: DeviceKind,
        #[serde(serialize_with = "write_version")]
        app_version: Version,
        last_seen_ms: u64,
        session: Option<SessionId>,
        page: bool,
    }
}

object! { ListDevices { head: RequestHead, after: Option<DeviceCursor> } }

/// the design does not say how rows advance. Request strictly after the final
/// key from the previous page. Empty pages end the listing.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Page<T> {
    rows: Vec<T>,
    more: bool,
}

pub trait Row {
    type Cursor: Ord;
    const LIMIT: usize;
    fn cursor(&self) -> Self::Cursor;
}

impl Row for Account {
    type Cursor = AccountId;
    const LIMIT: usize = ACCOUNTS_PER_PAGE;

    fn cursor(&self) -> AccountId {
        self.id
    }
}

impl Row for AdminDevice {
    type Cursor = DeviceCursor;
    const LIMIT: usize = DEVICES_PER_PAGE;

    fn cursor(&self) -> DeviceCursor {
        DeviceCursor { account: self.account, device: self.device }
    }
}

impl<T: Row> Page<T> {
    pub fn new(rows: Vec<T>, more: bool) -> Option<Self> {
        if rows.len() > T::LIMIT
            || (more && rows.is_empty())
            || !rows.iter().zip(rows.iter().skip(1)).all(|(a, b)| a.cursor() < b.cursor())
        {
            return None;
        }
        Some(Self { rows, more })
    }

    pub fn rows(&self) -> &[T] {
        &self.rows
    }

    pub fn next(&self) -> Option<T::Cursor> {
        self.rows.last().filter(|_| self.more).map(Row::cursor)
    }
}

impl<T: Row + wire::Value> wire::Value for Page<T> {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        // Borrow row slices and check the count before constructing any typed rows.
        let rows: Vec<T> = fields.get::<Rows<T>>("rows")?.0;
        Self::new(rows, fields.get("more")?).ok_or(BadMessage::Form)
    }
}

struct Rows<T>(Vec<T>);

impl<T: Row + wire::Value> wire::Value for Rows<T> {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let rows: Vec<&RawValue> = plain_json(raw.get())?;
        if rows.len() > T::LIMIT {
            return Err(BadMessage::Form);
        }
        rows.into_iter().map(T::read).collect::<Result<_, _>>().map(Self)
    }
}

pub type Accounts = Page<Account>;
pub type Devices = Page<AdminDevice>;

object! { GetMusicServer { head: RequestHead } }
object! { MusicServer { internal: InternalAddress, public: Option<MusicAddress> } }

/// A1 (the lead's ruling for the redesigned page): which of the music server's two addresses
/// the page asks the server to look at. The address itself is never taken from the page: the
/// container's is `NEXUS_MUSIC_SERVER`, the other the one saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicCheckTarget {
    /// The address the server itself uses (`NEXUS_MUSIC_SERVER`).
    Server,
    /// The address the apps use, as saved.
    Apps,
}

impl wire::Value for MusicCheckTarget {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_text(raw, |tag| match tag {
            "server" => Some(Self::Server),
            "apps" => Some(Self::Apps),
            _ => None,
        })
    }
}

/// What one look found. Nothing of the answer's body is carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicReach {
    /// A whole Subsonic answer came back: a music server answers there.
    MusicServer,
    /// Something answered, but not as a music server (another page, a redirect, too large).
    NotMusicServer,
    /// Nothing answered in time (refused, unknown name, no route, certificate not trusted).
    Unreachable,
    /// The address the apps use is not saved yet.
    NotSet,
}

impl wire::Value for MusicReach {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_text(raw, |tag| match tag {
            "music_server" => Some(Self::MusicServer),
            "not_music_server" => Some(Self::NotMusicServer),
            "unreachable" => Some(Self::Unreachable),
            "not_set" => Some(Self::NotSet),
            _ => None,
        })
    }
}

object! { CheckMusicServer { head: RequestHead, target: MusicCheckTarget } }
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct MusicServerChecked {
    pub target: MusicCheckTarget,
    pub reach: MusicReach,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_stream_received_ms: Option<u64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub awaiting_devices: bool,
}

impl wire::Value for MusicServerChecked {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self {
            target: fields.get("target")?,
            reach: fields.get("reach")?,
            last_stream_received_ms: fields.0.get("last_stream_received_ms")
                .map(|raw| Option::<u64>::read(raw)).transpose()?.flatten(),
            awaiting_devices: fields.0.get("awaiting_devices")
                .map(|raw| bool::read(raw)).transpose()?.unwrap_or(false),
        })
    }
}

/// The path and query of the one look: the Subsonic ping, unsigned, asking for JSON. Without a
/// name it is refused, and the refusal is itself a Subsonic answer, so no credential is sent.
pub const MUSIC_CHECK_PATH: &str = "/rest/ping?v=1.16.1&c=nexus-music&f=json";
/// The largest answer the look reads; more is "not a music server".
pub const MUSIC_CHECK_MAX_BYTES: usize = 64 * 1024;
/// The whole look, from connecting to the last byte.
pub const MUSIC_CHECK_WITHIN_MS: u64 = 5_000;

/// Whether an answer to [`MUSIC_CHECK_PATH`] is a music server's: HTTP 200 and a JSON object
/// whose one member is `subsonic-response`, itself an object with a string `status` of `ok` or
/// `failed` and a string `version`. Anything else that answered is [`MusicReach::NotMusicServer`].
pub fn music_answer(status: u16, body: &[u8]) -> MusicReach {
    let subsonic = || -> Option<()> {
        if status != 200 {
            return None;
        }
        let value: serde_json::Value = serde_json::from_slice(body).ok()?;
        let root = value.as_object()?;
        if root.len() != 1 {
            return None;
        }
        let response = root.get("subsonic-response")?.as_object()?;
        let state = response.get("status")?.as_str()?;
        response.get("version")?.as_str()?;
        matches!(state, "ok" | "failed").then_some(())
    };
    match subsonic() {
        Some(()) => MusicReach::MusicServer,
        None => MusicReach::NotMusicServer,
    }
}
object! { GetDiagnosticsDefault { head: RequestHead } }
object! { GetLidarrSetting { head: RequestHead } }
/// The configured container address and whether a key is saved for it.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct LidarrSetting {
    pub address: Option<InternalAddress>,
    pub configured: bool,
    pub checked: bool,
}

impl wire::Value for LidarrSetting {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let address: Option<InternalAddress> = fields.get("address")?;
        let configured = fields.get("configured")?;
        let checked = fields.0.get("checked").map(|value| bool::read(value)).transpose()?.unwrap_or(false);
        if (configured && address.is_none()) || (checked && !configured) {
            return Err(BadMessage::Form);
        }
        Ok(Self { address, configured, checked })
    }
}
object! { DiagnosticsDefault { enabled: bool } }

object! { NewAccount { email: Email, name: Name } }
object! { GetNavidrome { head: RequestHead } }
object! { NavidromeSetting { name: Option<Name>, pending: NavidromeJobs, available: bool } }
object! {
    NavidromeJob {
        account: AccountId,
        name: Option<Name>,
        waiting: bool,
        cutoff: bool,
        retained: bool,
        trying_minutes: u64,
        problem: Option<NavidromeProblem>,
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct NavidromeJobs(pub Vec<NavidromeJob>);

impl wire::Value for NavidromeJobs {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let rows = serde_json::from_str::<Vec<Box<RawValue>>>(raw.get()).map_err(|_| BadMessage::Form)?;
        rows.iter().map(|row| NavidromeJob::read(row)).collect::<Result<_, _>>().map(Self)
    }
}
object! { NavidromeAdmin { name: Name, password: MusicPassword } }
object! { NavidromeNewAccount { email: Email, name: Name, username: Name } }
object! { NavidromeNewUser { account: AccountId, username: Name } }

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NavidromeChange {
    Save(NavidromeAdmin),
    Forget(()),
    Add(NavidromeNewAccount),
    Create(NavidromeNewUser),
    Renew(AccountId),
    Remove(AccountId),
    Resume(AccountId),
    Abandon(AccountId),
}

impl wire::Value for NavidromeChange {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let (tag, value) = Fields::read(raw)?.select(&[
            "save", "forget", "add", "create", "renew", "remove", "resume", "abandon",
        ])?;
        match tag {
            "save" => NavidromeAdmin::read(value).map(Self::Save),
            "forget" => plain_json::<()>(value.get()).map(Self::Forget),
            "add" => NavidromeNewAccount::read(value).map(Self::Add),
            "create" => NavidromeNewUser::read(value).map(Self::Create),
            "renew" => AccountId::read(value).map(Self::Renew),
            "remove" => AccountId::read(value).map(Self::Remove),
            "resume" => AccountId::read(value).map(Self::Resume),
            "abandon" => AccountId::read(value).map(Self::Abandon),
            _ => Err(BadMessage::Form),
        }
    }
}

impl NavidromeChange {
    pub fn account(&self) -> Option<AccountId> {
        match self {
            Self::Create(user) => Some(user.account),
            Self::Renew(account) | Self::Remove(account) | Self::Resume(account) | Self::Abandon(account) => Some(*account),
            _ => None,
        }
    }
}

pub type ChangeNavidrome = GrantedChange<NavidromeChange>;

// A combined add always returns the Nexus account and its one-time code.
object! { NavidromeAdded { account: AccountId, code: CodeDelivery, navidrome: Option<NavidromeProblem> } }
object! { NavidromeApplied { navidrome: Option<NavidromeProblem>, nexus_changed: bool } }
object! { NavidromePasswordReset { code: CodeDelivery, navidrome: Option<NavidromeProblem> } }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavidromeProblem {
    LoginRefused,
    AdminRequired,
    AddressChanged,
    Unreachable,
    Incompatible,
    NameTaken,
    InvalidName,
    NeedsAdmin,
    UserChanged,
    Pending,
    SaveFailed,
    Busy,
    StillFinishing,
    Rejected,
    Unrecoverable,
    Uncertain,
    Abandoned,
}

impl wire::Value for NavidromeProblem {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_text(raw, |tag| match tag {
            "login_refused" => Some(Self::LoginRefused),
            "admin_required" => Some(Self::AdminRequired),
            "address_changed" => Some(Self::AddressChanged),
            "unreachable" => Some(Self::Unreachable),
            "incompatible" => Some(Self::Incompatible),
            "name_taken" => Some(Self::NameTaken),
            "invalid_name" => Some(Self::InvalidName),
            "needs_admin" => Some(Self::NeedsAdmin),
            "user_changed" => Some(Self::UserChanged),
            "pending" => Some(Self::Pending),
            "save_failed" => Some(Self::SaveFailed),
            "busy" => Some(Self::Busy),
            "still_finishing" => Some(Self::StillFinishing),
            "rejected" => Some(Self::Rejected),
            "unrecoverable" => Some(Self::Unrecoverable),
            "uncertain" => Some(Self::Uncertain),
            "abandoned" => Some(Self::Abandoned),
            _ => None,
        })
    }
}

object! { AccountEnabled { account: AccountId, enabled: bool } }
object! { AdminRole { account: AccountId, admin: bool } }
object! { AccountTarget { account: AccountId } }
object! {
    /// The address people use. The backend's internal address is set by NEXUS_MUSIC_SERVER.
    MusicServerAddress { public: MusicAddress }
}
object! { TypedMusicLogin { account: AccountId, name: Name, password: MusicPassword } }
object! { SessionTarget { account: AccountId, device: DeviceId, session: SessionId } }
object! { RequestsEnabled { account: AccountId, enabled: bool } }
/// Only the key comes from the page. The server supplies the endpoint and
/// revision from its container settings and the store kept apart.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct LidarrKeyChange {
    pub key: LidarrKey,
}

impl wire::Value for LidarrKeyChange {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        if fields.0.len() != 1 {
            return Err(BadMessage::Form);
        }
        Ok(Self { key: fields.get("key")? })
    }
}

object! { Applied {} }

/// A saved key was either accepted by Lidarr or could not be checked. A refused
/// key is a denial, with no successful save.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LidarrKeyCheck {
    Works,
    Unreachable,
}

impl wire::Value for LidarrKeyCheck {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_text(raw, |tag| match tag {
            "works" => Some(Self::Works),
            "unreachable" => Some(Self::Unreachable),
            _ => None,
        })
    }
}

object! { LidarrKeySaved { check: LidarrKeyCheck } }

/// the design does not say how a code-bearing reply is retried without showing
/// the code twice. Persist only the result with the code set to AlreadyShown.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeDelivery {
    Issued(OneTimeCode),
    AlreadyShown,
}

impl CodeDelivery {
    pub fn take(&mut self) -> Option<OneTimeCode> {
        match std::mem::replace(self, Self::AlreadyShown) {
            Self::Issued(code) => Some(code),
            Self::AlreadyShown => None,
        }
    }
}

impl wire::Value for CodeDelivery {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        if raw.get().starts_with('"') {
            return read_text(raw, |s| (s == "already_shown").then_some(Self::AlreadyShown));
        }
        let (_, code) = Fields::read(raw)?.select(&["issued"])?;
        OneTimeCode::read(code).map(Self::Issued)
    }
}

object! { AccountCreated { account: AccountId, code: CodeDelivery } }
object! { PasswordReset { code: CodeDelivery } }

/// The operation and target the password check authorizes. Changing the
/// session, target, operation, or request number needs another grant.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    CreateAccount(Email),
    SetAccountEnabled(AccountEnabled),
    SetAdmin(AdminRole),
    DeleteAccount(AccountId),
    DeleteRemovedHistory(listening::RemovedId),
    ResetPassword(AccountId),
    SetMusicServer(MusicAddress),
    SetMusicLogin(AccountId),
    ForceOut(SessionTarget),
    SetDiagnosticsDefault(DiagnosticsDefault),
    SetRequestsEnabled(RequestsEnabled),
    SetLidarr(LidarrKeyChange),
    Navidrome(NavidromeChange),
}

impl Action {
    /// Select the stored account whose current revision the grant must fence.
    pub fn target_account(&self) -> Option<AccountId> {
        match self {
            Self::SetAccountEnabled(change) => Some(change.account),
            Self::SetAdmin(change) => Some(change.account),
            Self::DeleteAccount(account) | Self::ResetPassword(account) |
            Self::SetMusicLogin(account) => Some(*account),
            Self::ForceOut(change) => Some(change.account),
            Self::SetRequestsEnabled(change) => Some(change.account),
            Self::CreateAccount(_) | Self::SetMusicServer(_) | Self::SetDiagnosticsDefault(_) |
            Self::SetLidarr(_) | Self::DeleteRemovedHistory(_) => None,
            Self::Navidrome(change) => change.account(),
        }
    }

    fn kept_action(&self) -> Option<AdminAction> {
        Some(match self {
            Self::CreateAccount(_) => AdminAction::CreateAccount,
            Self::SetAccountEnabled(change) => AdminAction::SetOn(change.enabled),
            Self::SetAdmin(change) => AdminAction::SetAdmin(change.admin),
            Self::DeleteAccount(_) => AdminAction::DeleteAccount,
            Self::DeleteRemovedHistory(id) => AdminAction::DeleteRemovedHistory(*id),
            Self::ResetPassword(_) => AdminAction::ResetPassword,
            Self::SetMusicServer(address) => AdminAction::SetMusicAddress(address.clone()),
            Self::SetMusicLogin(_) => AdminAction::MusicLoginChanged,
            Self::ForceOut(change) => AdminAction::ForceOut(kept::SessionTarget {
                device: change.device, session: change.session,
            }),
            Self::SetDiagnosticsDefault(change) => AdminAction::SetDiagnosticsDefault(change.enabled),
            Self::SetRequestsEnabled(_) | Self::SetLidarr(_) | Self::Navidrome(_) => return None,
        })
    }
}

impl wire::Value for Action {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let (action, value) = Fields::read(raw)?.select(&[
            "create_account", "set_account_enabled", "set_admin", "delete_account",
            "reset_password", "set_music_server", "set_music_login", "force_out",
            "set_diagnostics_default", "set_requests_enabled", "set_lidarr", "navidrome", "delete_removed_history",
        ])?;
        match action {
            "create_account" => Email::read(value).map(Self::CreateAccount),
            "set_account_enabled" => AccountEnabled::read(value).map(Self::SetAccountEnabled),
            "set_admin" => AdminRole::read(value).map(Self::SetAdmin),
            "delete_account" => AccountId::read(value).map(Self::DeleteAccount),
            "delete_removed_history" => listening::RemovedId::read(value).map(Self::DeleteRemovedHistory),
            "reset_password" => AccountId::read(value).map(Self::ResetPassword),
            "set_music_server" => MusicAddress::read(value).map(Self::SetMusicServer),
            "set_music_login" => AccountId::read(value).map(Self::SetMusicLogin),
            "force_out" => SessionTarget::read(value).map(Self::ForceOut),
            "set_diagnostics_default" => DiagnosticsDefault::read(value).map(Self::SetDiagnosticsDefault),
            "set_requests_enabled" => RequestsEnabled::read(value).map(Self::SetRequestsEnabled),
            "set_lidarr" => LidarrKeyChange::read(value).map(Self::SetLidarr),
            "navidrome" => NavidromeChange::read(value).map(Self::Navidrome),
            _ => Err(BadMessage::Form),
        }
    }
}

object! { NamedChange { request_id: RequestId, action: Action } }

impl NamedChange {
    /// Derive the named change again from the actual mutation at spend time.
    pub fn for_request<T: Change>(request: &Granted<T>) -> Self {
        Self { request_id: request.request_id, action: request.change.action() }
    }

    /// Resolve an account target under the store lock using its authoritative
    /// current state. The caller supplies no account for create or global edits.
    /// Kept is responsible for both issuance and consumption of the intent.
    pub fn grant_intent(&self, selected: Option<&AccountState>) -> Option<GrantIntent> {
        let target = match (self.action.target_account(), selected) {
            (Some(id), Some(state)) if state.id == id => state.admin_target(),
            (None, None) => match &self.action {
                Action::CreateAccount(email) => AdminTarget::NewAccount(email.clone()),
                _ => AdminTarget::Backend,
            },
            _ => return None,
        };
        Some(GrantIntent {
            request_id: self.request_id,
            change: LeaveFor::Admin { action: self.action.kept_action()?, target },
        })
    }

    /// For this switch, the store supplies its own revision alongside the
    /// account's revision. The browser offers only the account and desired value.
    pub fn requests_grant_intent(
        &self,
        selected: &AccountState,
        switch_revision: u64,
    ) -> Option<GrantIntent> {
        let Action::SetRequestsEnabled(change) = &self.action else {
            return None;
        };
        if change.account != selected.id {
            return None;
        }
        Some(GrantIntent {
            request_id: self.request_id,
            change: LeaveFor::Admin {
                action: AdminAction::SetRequests { enabled: change.enabled, revision: switch_revision },
                target: selected.admin_target(),
            },
        })
    }

    /// Use the configured NEXUS_LIDARR address and current revision from the
    /// apart store. The password check and grant are then issued by kept.
    pub fn lidarr_grant_intent(&self, current: &LidarrBinding) -> Option<GrantIntent> {
        let Action::SetLidarr(change) = &self.action else {
            return None;
        };
        Some(GrantIntent {
            request_id: self.request_id,
            change: LeaveFor::Admin {
                action: AdminAction::lidarr(&change.key, current),
                target: AdminTarget::Backend,
            },
        })
    }
}

pub type RequestGrant = GrantRequest<NamedChange>;

pub trait Change {
    fn action(&self) -> Action;
}

macro_rules! change {
    ($kind:ty, $value:ident => $action:expr) => {
        impl Change for $kind {
            fn action(&self) -> Action {
                let $value = self;
                $action
            }
        }
    };
}

change!(NewAccount, v => Action::CreateAccount(v.email.clone()));
change!(AccountEnabled, v => Action::SetAccountEnabled(AccountEnabled { account: v.account, enabled: v.enabled }));
change!(AdminRole, v => Action::SetAdmin(AdminRole { account: v.account, admin: v.admin }));
impl Change for MusicServerAddress {
    fn action(&self) -> Action {
        Action::SetMusicServer(self.public.clone())
    }
}
change!(TypedMusicLogin, v => Action::SetMusicLogin(v.account));
change!(SessionTarget, v => Action::ForceOut(SessionTarget { account: v.account, device: v.device, session: v.session }));
change!(DiagnosticsDefault, v => Action::SetDiagnosticsDefault(DiagnosticsDefault { enabled: v.enabled }));
change!(RequestsEnabled, v => Action::SetRequestsEnabled(RequestsEnabled { account: v.account, enabled: v.enabled }));

object! { DeleteTarget { account: AccountId } }
change!(DeleteTarget, v => Action::DeleteAccount(v.account));
object! { DeleteRemovedTarget { listener: listening::RemovedId } }
change!(DeleteRemovedTarget, v => Action::DeleteRemovedHistory(v.listener));
change!(AccountTarget, v => Action::ResetPassword(v.account));

/// Mutations use C7's grant envelope with a typed admin payload.
pub type Granted<T> = GrantedChange<T>;

pub type CreateAccount = Granted<NewAccount>;
pub type SetAccountEnabled = Granted<AccountEnabled>;
pub type SetAdmin = Granted<AdminRole>;
pub type DeleteAccount = Granted<DeleteTarget>;
pub type DeleteRemovedHistory = Granted<DeleteRemovedTarget>;
pub type ResetPassword = Granted<AccountTarget>;
pub type SetMusicServer = Granted<MusicServerAddress>;
pub type SetMusicLogin = Granted<TypedMusicLogin>;
pub type ForceOut = Granted<SessionTarget>;
pub type SetDiagnosticsDefault = Granted<DiagnosticsDefault>;
pub type SetRequestsEnabled = Granted<RequestsEnabled>;
pub type SetLidarr = Granted<LidarrKeyChange>;

/// the design does not say each admin denial's tag. Use fixed reasons and
/// C7's response status classes.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Denial {
    Denied,
    WrongPassword,
    GrantRequired,
    NoSuchAccount,
    NoSuchSession,
    MusicLoginRefused,
    LidarrLoginRefused,
    Conflict,
}

impl wire::Value for Denial {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        read_text(raw, |tag| match tag {
            "denied" => Some(Self::Denied),
            "wrong_password" => Some(Self::WrongPassword),
            "grant_required" => Some(Self::GrantRequired),
            "no_such_account" => Some(Self::NoSuchAccount),
            "no_such_session" => Some(Self::NoSuchSession),
            "music_login_refused" => Some(Self::MusicLoginRefused),
            "lidarr_login_refused" => Some(Self::LidarrLoginRefused),
            "conflict" => Some(Self::Conflict),
            _ => None,
        })
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    Malformed,
    NotSignedIn(NotSignedIn),
    NotAllowed(Denial),
    Busy { retry_after_seconds: Option<Wait> },
    /// The admin's own password was typed wrong too often to confirm a change: the same
    /// `busy` object with its wait, and the additive mark the account calls carry
    /// (`account::Refusal::TooManyTries`), so the page can say what it is and count the wait
    /// down. A reader that does not know the mark still reads a busy answer and its wait.
    #[serde(rename = "busy", serialize_with = "write_password_backoff")]
    TooManyTries(Wait),
    NotDealtWith,
}

fn write_password_backoff<S: Serializer>(wait: &Wait, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Backoff<'a> {
        retry_after_seconds: &'a Wait,
        too_many_tries: bool,
    }
    Backoff { retry_after_seconds: wait, too_many_tries: true }.serialize(serializer)
}

impl Refusal {
    pub fn status(&self) -> u16 {
        match self {
            Self::Malformed => 400,
            Self::NotSignedIn(_) => 401,
            Self::NotAllowed(_) => 403,
            Self::Busy { .. } | Self::TooManyTries(_) => 429,
            Self::NotDealtWith => 503,
        }
    }
}

impl wire::Value for Refusal {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        if raw.get().starts_with('"') {
            return read_text(raw, |tag| match tag {
                "malformed" => Some(Self::Malformed),
                "not_dealt_with" => Some(Self::NotDealtWith),
                _ => None,
            });
        }
        match Fields::read(raw)?.select(&["not_signed_in", "not_allowed", "busy"])? {
            ("not_signed_in", raw) => NotSignedIn::read(raw).map(Self::NotSignedIn),
            ("not_allowed", raw) => Denial::read(raw).map(Self::NotAllowed),
            ("busy", raw) => {
                let fields = Fields::read(raw)?;
                let retry_after_seconds = fields.get("retry_after_seconds")?;
                match (fields.0.get("too_many_tries").map(|value| bool::read(value)).transpose()?, retry_after_seconds) {
                    (Some(true), Some(wait)) => Ok(Self::TooManyTries(wait)),
                    (Some(true), None) => Err(BadMessage::Form),
                    _ => Ok(Self::Busy { retry_after_seconds }),
                }
            }
            _ => Err(BadMessage::Form),
        }
    }
}

/// Admin answers carry no device receipt, which is for synchronizing a device's
/// own kept data. The only credentials returned are a newly issued code or grant.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply<T> {
    Done(T),
    Refused(Refusal),
}

impl<T> Reply<T> {
    pub fn status(&self) -> u16 {
        match self {
            Self::Done(_) => 200,
            Self::Refused(reason) => reason.status(),
        }
    }
}

impl<T: wire::Value> wire::Value for Reply<T> {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        match Fields::read(raw)?.select(&["done", "refused"])? {
            ("done", raw) => T::read(raw).map(Self::Done),
            ("refused", raw) => Refusal::read(raw).map(Self::Refused),
            _ => Err(BadMessage::Form),
        }
    }
}

macro_rules! read_requests {
    ($($kind:ty),* $(,)?) => {
        $(impl wire::Message for $kind {
            const MAX_BYTES: usize = account::SMALL_REQUEST_MAX_BYTES;
        })*
    };
}

read_requests!(ListAccounts, ListDevices, GetMusicServer, GetDiagnosticsDefault, GetLidarrSetting, GetNavidrome, CheckMusicServer);

pub trait ResultBody: wire::Value + Serialize {
    const MAX_BYTES: usize = REPLY_MAX_BYTES;
}
impl ResultBody for Applied {}
impl ResultBody for AccountCreated {}
impl ResultBody for PasswordReset {}
impl ResultBody for Accounts {
    const MAX_BYTES: usize = LIST_REPLY_MAX_BYTES;
}
impl ResultBody for Devices {
    const MAX_BYTES: usize = LIST_REPLY_MAX_BYTES;
}
impl ResultBody for MusicServer {}
impl ResultBody for MusicServerChecked {}
impl ResultBody for NavidromeSetting { const MAX_BYTES: usize = LIST_REPLY_MAX_BYTES; }
impl ResultBody for NavidromePasswordReset {}
impl ResultBody for NavidromeAdded {}
impl ResultBody for NavidromeApplied {}
impl ResultBody for LidarrSetting {}
impl ResultBody for LidarrKeySaved {}
impl ResultBody for DiagnosticsDefault {}
impl ResultBody for GrantIssued {}

impl<T: ResultBody> wire::Message for Reply<T> {
    const MAX_BYTES: usize = T::MAX_BYTES;

    fn max_bytes(&self) -> usize {
        match self {
            Self::Done(_) => T::MAX_BYTES,
            Self::Refused(_) => REPLY_MAX_BYTES,
        }
    }
}

pub fn read_reply<T: ResultBody>(status: u16, body: &[u8]) -> Result<Reply<T>, BadMessage> {
    let reply: Reply<T> = match status {
        account::DONE_STATUS => read(body)?,
        400 | 401 | 403 | 429 | 503 => wire::read_bounded(body, REPLY_MAX_BYTES)?,
        _ => return Err(BadMessage::Status(status)),
    };
    if status != reply.status() {
        return Err(BadMessage::Status(status));
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::account::Password;
    use super::super::proto::{self, SPEAKS};

    fn round_trip<T: wire::Message + std::fmt::Debug + PartialEq>(message: T) {
        assert_eq!(read::<T>(encode(&message).unwrap().bytes()).unwrap(), message);
    }

    fn head() -> RequestHead {
        RequestHead { speaks: SPEAKS, restore: 1 }
    }

    fn granted<T>(change: T) -> Granted<T> {
        GrantedChange {
            head: head(),
            request_id: RequestId::new(41).unwrap(),
            grant: GrantSecret::from_bytes([3; account::SECRET_BYTES]),
            change,
        }
    }

    fn account_id() -> AccountId {
        AccountId::new(7).unwrap()
    }

    fn email() -> Email {
        Email::new(" SAMPLE@example.test ").unwrap()
    }

    fn internal() -> InternalAddress {
        InternalAddress::new("http://music.test:4533/").unwrap()
    }

    fn public() -> MusicAddress {
        MusicAddress::new("https://music.example.test/").unwrap()
    }

    fn session_target() -> SessionTarget {
        SessionTarget {
            account: account_id(),
            device: DeviceId::new(26).unwrap(),
            session: SessionId::new(28).unwrap(),
        }
    }

    #[test]
    fn lidarr_setting_shows_only_the_configured_address_and_key_status() {
        round_trip(GetLidarrSetting { head: head() });
        round_trip(Reply::Done(LidarrSetting { address: None, configured: false, checked: false }));
        let address = InternalAddress::new("http://lidarr.example.test:8686").unwrap();
        let reply = Reply::Done(LidarrSetting { address: Some(address.clone()), configured: true, checked: true });
        let body = encode(&reply).unwrap();
        assert_eq!(
            body.bytes(),
            br#"{"done":{"address":"http://lidarr.example.test:8686","configured":true,"checked":true}}"#
        );
        assert_eq!(read_reply(200, body.bytes()), Ok(reply));
        let legacy = br#"{"done":{"address":"http://lidarr.example.test:8686","configured":true}}"#;
        assert_eq!(read_reply(200, legacy), Ok(Reply::Done(LidarrSetting {
            address: Some(address), configured: true, checked: false,
        })));
        assert_eq!(
            read_reply::<LidarrSetting>(200, br#"{"done":{"address":null,"configured":true}}"#),
            Err(BadMessage::Form)
        );
    }

    #[test]
    fn lidarr_key_save_distinguishes_checked_and_unchecked_success() {
        for (check, body) in [
            (LidarrKeyCheck::Works, br#"{"done":{"check":"works"}}"#.as_slice()),
            (LidarrKeyCheck::Unreachable, br#"{"done":{"check":"unreachable"}}"#.as_slice()),
        ] {
            let reply = Reply::Done(LidarrKeySaved { check });
            assert_eq!(encode(&reply).unwrap().bytes(), body);
            assert_eq!(read_reply(200, body), Ok(reply));
        }
        let refused = br#"{"refused":{"not_allowed":"lidarr_login_refused"}}"#;
        assert_eq!(
            read_reply::<LidarrKeySaved>(403, refused),
            Ok(Reply::Refused(Refusal::NotAllowed(Denial::LidarrLoginRefused))),
        );
        assert_eq!(
            read_reply::<LidarrKeySaved>(200, br#"{"done":{"check":"refused"}}"#),
            Err(BadMessage::Form),
        );
    }

    #[test]
    fn routes_are_unique_and_plain() {
        assert_eq!(proto::plain(PAGE), Ok(()));
        let mut seen = std::collections::BTreeSet::new();
        for path in POST_PATHS {
            assert_eq!(proto::plain(path), Ok(()));
            assert!(path.starts_with(proto::API));
            assert!(seen.insert(*path));
        }
    }

    #[test]
    fn every_request_and_grant_action_round_trips() {
        round_trip(ListAccounts { head: head(), after: Some(account_id()) });
        round_trip(ListDevices {
            head: head(),
            after: Some(DeviceCursor { account: account_id(), device: session_target().device }),
        });
        round_trip(GetMusicServer { head: head() });
        round_trip(GetDiagnosticsDefault { head: head() });

        fn write_change<T>(change: T)
        where
            T: Change + wire::Value + Serialize + std::fmt::Debug + PartialEq,
        {
            let request = granted(change);
            round_trip(RequestGrant {
                head: head(),
                change: NamedChange::for_request(&request),
                password: Password::presented("example admin password").unwrap(),
            });
            round_trip(request);
        }

        write_change(NewAccount { email: email(), name: Name::new("Example").unwrap() });
        write_change(AccountEnabled { account: account_id(), enabled: false });
        write_change(AdminRole { account: account_id(), admin: true });
        write_change(DeleteTarget { account: account_id() });
        write_change(AccountTarget { account: account_id() });
        write_change(MusicServerAddress { public: public() });
        write_change(TypedMusicLogin {
            account: account_id(),
            name: Name::new("sample music user").unwrap(),
            password: MusicPassword::new("A💜\\\"").unwrap(),
        });
        write_change(session_target());
        write_change(DiagnosticsDefault { enabled: true });
        write_change(RequestsEnabled { account: account_id(), enabled: false });
    }

    #[test]
    fn every_reply_shape_round_trips_and_status_must_agree() {
        round_trip(Reply::Done(Applied {}));
        round_trip(Reply::Done(GrantIssued { grant: GrantSecret::from_bytes([4; account::SECRET_BYTES]) }));
        round_trip(Reply::Done(MusicServer { internal: internal(), public: Some(public()) }));
        round_trip(Reply::Done(DiagnosticsDefault { enabled: true }));
        let mut code = CodeDelivery::Issued(OneTimeCode::new("CDFHJKMNPRVW").unwrap());
        assert!(code.take().is_some());
        assert!(code.take().is_none());
        round_trip(Reply::Done(AccountCreated { account: account_id(), code }));
        round_trip(Reply::Done(PasswordReset {
            code: CodeDelivery::Issued(OneTimeCode::new("CDFHJKMNPRVW").unwrap()),
        }));

        for reason in [
            Refusal::Malformed,
            Refusal::NotSignedIn(NotSignedIn::SessionEnded),
            Refusal::NotSignedIn(NotSignedIn::DataPutBack),
            Refusal::NotAllowed(Denial::Denied),
            Refusal::NotAllowed(Denial::WrongPassword),
            Refusal::NotAllowed(Denial::GrantRequired),
            Refusal::NotAllowed(Denial::NoSuchAccount),
            Refusal::NotAllowed(Denial::NoSuchSession),
            Refusal::NotAllowed(Denial::MusicLoginRefused),
            Refusal::NotAllowed(Denial::LidarrLoginRefused),
            Refusal::NotAllowed(Denial::Conflict),
            Refusal::Busy { retry_after_seconds: Wait::new(1) },
            Refusal::Busy { retry_after_seconds: None },
            Refusal::TooManyTries(Wait::new(12).unwrap()),
            Refusal::NotDealtWith,
        ] {
            let reply = Reply::<Applied>::Refused(reason);
            let bytes = encode(&reply).unwrap();
            assert_eq!(read_reply(reply.status(), bytes.bytes()), Ok(reply));
            assert_eq!(read_reply::<Applied>(200, bytes.bytes()), Err(BadMessage::Status(200)));
        }

        // A password back-off is the busy answer with one member more, exactly as the account
        // calls write it: a page that does not know the mark still reads the wait.
        let backoff = Reply::<Applied>::Refused(Refusal::TooManyTries(Wait::new(12).unwrap()));
        assert_eq!(backoff.status(), 429);
        assert_eq!(encode(&backoff).unwrap().bytes(), br#"{"refused":{"busy":{"retry_after_seconds":12,"too_many_tries":true}}}"#);
        assert_eq!(read_reply::<Applied>(429, br#"{"refused":{"busy":{"retry_after_seconds":12,"too_many_tries":false}}}"#),
            Ok(Reply::Refused(Refusal::Busy { retry_after_seconds: Wait::new(12) })));
        assert_eq!(read_reply::<Applied>(429, br#"{"refused":{"busy":{"retry_after_seconds":null,"too_many_tries":true}}}"#),
            Err(BadMessage::Form), "a mark with no wait says nothing a page could count down");
    }

    fn account_row(id: usize) -> Account {
        let email = format!("{}@x", "\"".repeat(account::EMAIL_MAX_BYTES - 2));
        Account {
            id: AccountId::new(u64::MAX - id as u64).unwrap(),
            email: Email::new(&email).unwrap(),
            name: Name::new(&"\"".repeat(account::NAME_MAX_BYTES)).unwrap(),
            admin: true, enabled: false, requests_enabled: false, music: MusicState::TypeAgain, recap_full: false,
        }
    }

    fn device_row(id: usize, signed_in: bool) -> AdminDevice {
        AdminDevice {
            account: AccountId::new(u64::MAX).unwrap(),
            device: DeviceId::new(u64::MAX - id as u64).unwrap(),
            name: Name::new(&"\"".repeat(account::NAME_MAX_BYTES)).unwrap(),
            kind: DeviceKind::Phone,
            app_version: Version { major: u32::MAX, minor: u32::MAX, patch: u32::MAX },
            last_seen_ms: u64::MAX,
            session: signed_in.then(|| SessionId::new(u64::MAX).unwrap()),
            page: signed_in,
        }
    }

    #[test]
    fn paged_replies_bound_rows_and_serialized_size_and_always_advance() {
        assert!(Accounts::new(Vec::new(), true).is_none());
        assert!(Accounts::new(vec![account_row(0), account_row(1)], false).is_none());
        assert!(Accounts::new(vec![account_row(0), account_row(0)], false).is_none());
        assert!(Accounts::new((0..=ACCOUNTS_PER_PAGE).rev().map(account_row).collect(), false).is_none());
        assert!(Devices::new((0..=DEVICES_PER_PAGE).rev().map(|id| device_row(id, true)).collect(), false).is_none());
        round_trip(Reply::Done(Devices::new(vec![device_row(0, false)], false).unwrap()));

        let accounts = Accounts::new((0..ACCOUNTS_PER_PAGE).rev().map(account_row).collect(), true).unwrap();
        assert_eq!(accounts.next(), AccountId::new(u64::MAX));
        round_trip(Reply::Done(accounts));

        let devices = Devices::new((0..DEVICES_PER_PAGE).rev().map(|id| device_row(id, true)).collect(), false).unwrap();
        assert_eq!(devices.next(), None);
        round_trip(Reply::Done(devices));
    }

    #[test]
    fn wire_rejects_bad_whole_json_and_enforces_field_bounds() {
        let valid = r#"{"head":{"speaks":[1,1],"restore":0},"after":null}"#;
        assert!(read::<ListAccounts>(valid.as_bytes()).is_ok());
        assert!(read::<ListAccounts>(valid[..valid.len() - 1].as_bytes()).is_err());
        let unknown = r#"{"head":{"speaks":[1,1],"restore":0},"after":null,"extra":{"value":[]}}"#;
        assert!(read::<ListAccounts>(unknown.as_bytes()).is_ok());
        let duplicated = r#"{"head":{"speaks":[1,1],"restore":0},"after":null,"extra":{"value":0,"\u0076alue":1}}"#;
        assert!(read::<ListAccounts>(duplicated.as_bytes()).is_err());
        let nested = format!(r#"{{"head":{{"speaks":[1,1],"restore":0}},"after":null,"extra":{}}}"#,
            format!("{}0{}", "[".repeat(proto::HELLO_MAX_DEPTH), "]".repeat(proto::HELLO_MAX_DEPTH)));
        assert!(read::<ListAccounts>(nested.as_bytes()).is_err());
        assert!(read::<ListAccounts>(&[0xff]).is_err());
        assert_eq!(read::<ListAccounts>(&vec![b' '; REQUEST_MAX_BYTES + 1]), Err(BadMessage::TooLarge));
        assert_eq!(read::<Reply<Applied>>(&vec![b' '; REPLY_MAX_BYTES + 1]), Err(BadMessage::TooLarge));
        assert!(read::<ListAccounts>(valid.replace("null", "0").as_bytes()).is_err());
        assert!(GrantSecret::from_hex(&"AA".repeat(account::SECRET_BYTES)).is_none());
        assert!(GrantSecret::from_hex("abcd").is_none());
        assert!(MusicPassword::new("").is_none());
        assert!(MusicPassword::new("line\nbreak").is_none());
        assert!(MusicPassword::new(&"x".repeat(MUSIC_PASSWORD_MAX_BYTES + 1)).is_none());
        assert!(InternalAddress::new(&format!("http://music.test/{}", "a".repeat(INTERNAL_ADDRESS_MAX_BYTES))).is_none());
        assert!(InternalAddress::new("http://admin:password@music.test").is_none());
        assert!(MusicAddress::new("http://music.example.test").is_none());
    }

    #[test]
    fn a_list_can_exceed_four_kib_but_its_refusals_cannot() {
        let list = Accounts::new((0..ACCOUNTS_PER_PAGE).rev().map(account_row).collect(), true)
            .unwrap();
        let list = Reply::Done(list);
        let body = encode(&list).unwrap();
        assert!(body.bytes().len() > REPLY_MAX_BYTES);
        assert_eq!(read_reply::<Accounts>(200, body.bytes()), Ok(list));

        let refusal = format!(r#"{{"refused":{{"busy":{{"retry_after_seconds":null}}}},"extra":"{}"}}"#, "x".repeat(REPLY_MAX_BYTES));
        assert_eq!(read::<Reply<Accounts>>(refusal.as_bytes()), Err(BadMessage::TooLarge));
        assert_eq!(read_reply::<Accounts>(429, refusal.as_bytes()), Err(BadMessage::TooLarge));
    }

    #[test]
    fn the_largest_grant_request_and_music_setter_fit_their_bounds() {
        let email = format!("{}@x", "\"".repeat(account::EMAIL_MAX_BYTES - 2));
        let grant = RequestGrant {
            head: head(),
            change: NamedChange {
                request_id: RequestId::new(u64::MAX).unwrap(),
                action: Action::CreateAccount(Email::new(&email).unwrap()),
            },
            password: Password::presented(&"\0".repeat(account::PASSWORD_MAX_CHARS)).unwrap(),
        };
        round_trip(grant);

        let public_prefix = "https://music.example.test/";
        let public = format!("{public_prefix}{}", "a".repeat(account::MUSIC_ADDRESS_MAX_BYTES - public_prefix.len()));
        let request = granted(MusicServerAddress {
            public: MusicAddress::new(&public).unwrap(),
        });
        assert!(encode(&request).unwrap().bytes().len() > account::SMALL_REQUEST_MAX_BYTES);
        round_trip(request);
    }

    #[test]
    fn wire_grant_targets_distinguish_addresses_accounts_and_toggle_values() {
        let public = |address| MusicServerAddress { public: MusicAddress::new(address).unwrap() }.action();
        assert_ne!(public("https://one.example.test"), public("https://two.example.test"));
        assert_ne!(Action::ResetPassword(account_id()), Action::ResetPassword(AccountId::new(8).unwrap()));
        assert_ne!(
            AdminRole { account: account_id(), admin: true }.action(),
            AdminRole { account: account_id(), admin: false }.action(),
        );
        assert_ne!(
            RequestsEnabled { account: account_id(), enabled: true }.action(),
            RequestsEnabled { account: account_id(), enabled: false }.action(),
        );

        let first = NewAccount { email: email(), name: Name::new("One").unwrap() };
        let second = NewAccount {
            email: Email::new("someone-else@example.test").unwrap(),
            name: Name::new("Two").unwrap(),
        };
        assert_ne!(first.action(), second.action());
    }

    fn stored_account(id: AccountId, admin: bool) -> kept::Account {
        let mut account = AccountState::new(
            proto::BackendId::from_bytes([0x51; 16]),
            1,
            id,
            Email::new("sample@example.test").unwrap(),
            None,
        );
        account.admin = admin;
        account.password_reset_required = false;
        let apart = kept::Apart { account: account.clone(), devices: Default::default() };
        let data = kept::Rows { account, devices: Default::default() };
        kept::Account::load(&apart, Some(&data))
    }

    fn step<T>(
        account: &mut kept::Account,
        now: u64,
        operation: impl FnOnce(kept::Turn<'_>) -> Result<T, kept::Denied>,
    ) -> Result<T, kept::Denied> {
        account.request(1, kept::Clock::new(now, now), operation)
            .apply(|_| Ok::<(), std::convert::Infallible>(())).unwrap()
    }

    fn signed_in_admin() -> (kept::Account, DeviceId, kept::Fingerprint) {
        signed_in_admin_as(AccountId::new(1).unwrap())
    }

    fn signed_in_admin_as(id: AccountId) -> (kept::Account, DeviceId, kept::Fingerprint) {
        let mut actor = stored_account(id, true);
        let device = DeviceId::new(1).unwrap();
        let secret = account::DeviceSecret::from_bytes([0x61; account::SECRET_BYTES]);
        let verifier = kept::Fingerprint::of(&[0x62; account::SECRET_BYTES]);
        let bearer = kept::Fingerprint::of(&[0x63; account::SECRET_BYTES]);
        let proof = step(&mut actor, 1, |turn| turn.check_sign_in(&secret, device, verifier.clone()))
            .unwrap().check(verifier, kept::Clock::new(1, 1)).unwrap();
        step(&mut actor, 1, |turn| turn.sign_in_as(kept::SessionKind::AdminPage, proof, kept::FreshSession {
            id: SessionId::new(1).unwrap(),
            hash: bearer.clone(),
            sign_out: kept::Fingerprint::of(&[0x64; account::SECRET_BYTES]),
        }, None)).unwrap();
        (actor, device, bearer)
    }

    fn authorize(
        actor: &mut kept::Account,
        device: DeviceId,
        bearer: &kept::Fingerprint,
        intent: GrantIntent,
        secret: &GrantSecret,
    ) {
        let verifier = kept::Fingerprint::of(&[0x62; account::SECRET_BYTES]);
        let proof = step(actor, 2, |turn| {
            turn.check_leave(kept::Bearer { device, hash: bearer, grant: None }, intent, verifier.clone())
        }).unwrap().check(verifier, kept::Clock::new(2, 2)).unwrap();
        step(actor, 2, |turn| turn.grant_leave(proof, secret)).unwrap();
    }

    fn spend(
        actor: &mut kept::Account,
        device: DeviceId,
        hash: &kept::Fingerprint,
        secret: &GrantSecret,
        change: &NamedChange,
        target: Option<&mut kept::Account>,
    ) -> Result<(), kept::Denied> {
        let selected = target.as_deref().map(|account| account.rows().account);
        let intent = change.grant_intent(selected.as_ref()).unwrap();
        let LeaveFor::Admin { action, target: named } = intent.change else {
            unreachable!("an admin mutation");
        };
        let bearer = kept::Bearer {
            device, hash, grant: Some(kept::GrantUse { request_id: intent.request_id, secret }),
        };
        step(actor, 3, |turn| {
            if action == AdminAction::MusicLoginChanged {
                return turn.authorize_music(bearer, target.as_deref()).map(|_| ());
            }
            turn.administer(bearer, action, named, target)
        })
    }

    #[test]
    fn lidarr_key_requests_are_bounded_key_only_and_redacted() {
        let request = granted(LidarrKeyChange { key: LidarrKey::new("made-up-key").unwrap() });
        let body = encode(&request).unwrap();
        assert_eq!(read::<SetLidarr>(body.bytes()).as_ref(), Ok(&request));
        assert!(!format!("{request:?}").contains("made-up-key"));

        let grant = RequestGrant {
            head: head(),
            password: Password::presented(&"\0".repeat(account::PASSWORD_MAX_CHARS)).unwrap(),
            change: NamedChange {
                request_id: RequestId::new(9).unwrap(),
                action: Action::SetLidarr(LidarrKeyChange {
                    key: LidarrKey::new(&"\"".repeat(LIDARR_KEY_MAX_BYTES)).unwrap(),
                }),
            },
        };
        round_trip(grant);

        let mut extra = serde_json::to_value(&request).unwrap();
        extra["change"]["address"] = serde_json::json!("http://unexpected.example.test:8686");
        assert_eq!(read::<SetLidarr>(extra.to_string().as_bytes()), Err(BadMessage::Form));
        for invalid in ["", "has space", "line\r\nbreak", "é", &"a".repeat(LIDARR_KEY_MAX_BYTES + 1)] {
            assert!(LidarrKey::new(invalid).is_none());
        }
    }

    #[test]
    fn lidarr_grants_bind_the_key_endpoint_revision_and_request_number() {
        use kept::{Bearer, DataChange, Denied, GrantUse};
        let (mut actor, device, hash) = signed_in_admin();
        let current = LidarrBinding {
            backend: actor.state().backend,
            address: InternalAddress::new("http://lidarr.example.test:8686").unwrap(),
            revision: 1,
        };
        let request_id = RequestId::new(8).unwrap();
        let key_text = "made-up-key";
        let key = LidarrKey::new(key_text).unwrap();
        let named = NamedChange {
            request_id,
            action: Action::SetLidarr(LidarrKeyChange { key: LidarrKey::new(key_text).unwrap() }),
        };
        assert!(named.grant_intent(None).is_none());
        let secret = GrantSecret::from_bytes([0x65; account::SECRET_BYTES]);
        let intent = named.lidarr_grant_intent(&current).unwrap();
        assert!(!format!("{intent:?} {named:?}").contains(key_text));
        authorize(&mut actor, device, &hash, intent, &secret);

        let sealing = LidarrSealingKey::new([0x66; 32]);
        let bearer = |request_id| Bearer {
            device, hash: &hash, grant: Some(GrantUse { request_id, secret: &secret }),
        };
        let other_key = LidarrKey::new("another-made-up-key").unwrap();
        let other_address = LidarrBinding {
            address: InternalAddress::new("http://next.example.test:8686").unwrap(),
            ..current.clone()
        };
        let other_revision = LidarrBinding { revision: 2, ..current.clone() };
        for (binding, candidate, request) in [
            (&current, &other_key, request_id),
            (&other_address, &key, request_id),
            (&other_revision, &key, request_id),
            (&current, &key, RequestId::new(9).unwrap()),
        ] {
            actor.request(1, kept::Clock::new(3, 3), |turn| {
                turn.set_lidarr(bearer(request), binding, candidate, &sealing, [0x67; LIDARR_NONCE_BYTES])
            }).apply(|effects| {
                assert!(effects.updates.iter().all(|update| update.change == DataChange::Keep));
                Ok::<_, std::convert::Infallible>(())
            }).map(|answer| assert_eq!(answer, Err(Denied::LeaveRequired))).unwrap();
        }

        let authorized = actor.request(1, kept::Clock::new(3, 3), |mut turn| {
            turn.authorize_lidarr(bearer(request_id), &current, &key)
        }).apply(|effects| {
            let [update] = effects.updates.as_slice() else { panic!("expected a consumed grant") };
            assert_eq!(update.change, DataChange::Keep);
            assert!(update.apart_first.devices.get(&device).unwrap().permit.as_ref().unwrap().leave.is_none());
            Ok::<_, std::convert::Infallible>(())
        }).unwrap().unwrap();
        actor.request(1, kept::Clock::new(4, 4), |turn| {
            turn.install_lidarr(bearer(request_id), authorized, &current, &key, LidarrKeyCheck::Works, &sealing, [0x68; LIDARR_NONCE_BYTES])
        }).apply(|effects| {
            let [update] = effects.updates.as_slice() else { panic!("expected one update") };
            let DataChange::InstallLidarrKey { binding, sealed, check } = &update.change else {
                panic!("expected the sealed key effect");
            };
            assert_eq!(binding, &other_revision);
            assert_eq!(*check, LidarrKeyCheck::Works);
            assert!(sealing.open(&current, sealed).is_none());
            assert_eq!(sealing.open(binding, sealed).as_ref(), Some(&key));
            assert!(update.apart_first.devices.get(&device).unwrap().permit.as_ref().unwrap().leave.is_none());
            assert_eq!(format!("{:?}", update.change), "InstallLidarrKey");
            Ok::<_, std::convert::Infallible>(())
        }).unwrap().unwrap();
        assert_eq!(
            step(&mut actor, 4, |turn| turn.set_lidarr(bearer(request_id), &current, &key, &sealing, [0x69; LIDARR_NONCE_BYTES])),
            Err(Denied::LeaveRequired)
        );
    }

    #[test]
    fn requests_switch_grants_from_two_admins_cannot_both_spend_the_same_revision() {
        use kept::{Bearer, DataChange, Denied, GrantUse};
        let (mut first, first_device, first_hash) = signed_in_admin();
        let (mut second, second_device, second_hash) = signed_in_admin_as(AccountId::new(2).unwrap());
        let id = account_id();
        let mut target = stored_account(id, false);
        let request_id = RequestId::new(8).unwrap();
        let initial_revision = 4;
        let named = NamedChange {
            request_id,
            action: Action::SetRequestsEnabled(RequestsEnabled { account: id, enabled: false }),
        };
        let opposite = NamedChange {
            request_id,
            action: Action::SetRequestsEnabled(RequestsEnabled { account: id, enabled: true }),
        };
        assert!(named.grant_intent(Some(target.state())).is_none());
        assert!(named.requests_grant_intent(second.state(), initial_revision).is_none());

        let first_secret = GrantSecret::from_bytes([0x65; account::SECRET_BYTES]);
        let second_secret = GrantSecret::from_bytes([0x66; account::SECRET_BYTES]);
        authorize(
            &mut first, first_device, &first_hash,
            named.requests_grant_intent(target.state(), initial_revision).unwrap(), &first_secret,
        );
        authorize(
            &mut second, second_device, &second_hash,
            opposite.requests_grant_intent(target.state(), initial_revision).unwrap(), &second_secret,
        );
        let first_bearer = |request_id| Bearer {
            device: first_device, hash: &first_hash,
            grant: Some(GrantUse { request_id, secret: &first_secret }),
        };
        let second_bearer = || Bearer {
            device: second_device, hash: &second_hash,
            grant: Some(GrantUse { request_id, secret: &second_secret }),
        };
        assert_eq!(
            step(&mut first, 3, |turn| turn.set_requests_enabled(
                first_bearer(RequestId::new(9).unwrap()), id, false, initial_revision, Some(&mut target),
            )),
            Err(Denied::LeaveRequired)
        );
        assert_eq!(
            step(&mut first, 3, |turn| turn.set_requests_enabled(
                first_bearer(request_id), id, true, initial_revision, Some(&mut target),
            )),
            Err(Denied::LeaveRequired)
        );
        assert_eq!(
            step(&mut first, 3, |turn| turn.set_requests_enabled(
                first_bearer(request_id), AccountId::new(9).unwrap(), false, initial_revision, Some(&mut target),
            )),
            Err(Denied::WrongPurpose)
        );
        assert_eq!(
            step(&mut second, 3, |turn| turn.set_requests_enabled(
                first_bearer(request_id), id, false, initial_revision, Some(&mut target),
            )),
            Err(Denied::LeaveRequired)
        );

        let mut kept_revision = None;
        first.request(1, kept::Clock::new(3, 3), |turn| {
            turn.set_requests_enabled(first_bearer(request_id), id, false, initial_revision, Some(&mut target))
        }).apply(|effects| {
            let update = effects.updates.iter().find(|row| row.data.account.id == id).unwrap();
            let DataChange::SetRequestsEnabled { enabled, revision } = update.change else {
                panic!("expected the switch write");
            };
            assert!(!enabled);
            kept_revision = Some(revision);
            Ok::<_, std::convert::Infallible>(())
        }).unwrap().unwrap();
        let revision = kept_revision.unwrap();
        assert_eq!(revision, initial_revision + 1);
        second.request(1, kept::Clock::new(3, 3), |turn| {
            turn.set_requests_enabled(second_bearer(), id, true, revision, Some(&mut target))
        }).apply(|effects| {
            assert!(effects.updates.iter().all(|update| update.change == DataChange::Keep));
            Ok::<_, std::convert::Infallible>(())
        }).map(|answer| assert_eq!(answer, Err(Denied::LeaveRequired))).unwrap();
    }

    #[test]
    fn every_admin_mutation_only_spends_its_numbered_kept_grant() {
        let id = account_id();
        let cases = [
            Action::CreateAccount(email()),
            AccountEnabled { account: id, enabled: false }.action(),
            AdminRole { account: id, admin: true }.action(),
            DeleteTarget { account: id }.action(),
            AccountTarget { account: id }.action(),
            MusicServerAddress { public: public() }.action(),
            Action::SetMusicLogin(id),
            session_target().action(),
            DiagnosticsDefault { enabled: true }.action(),
        ];
        for action in cases {
            let (mut actor, device, hash) = signed_in_admin();
            let mut target = action.target_account().map(|id| stored_account(id, false));
            let selected = target.as_ref().map(|account| account.rows().account);
            let secret = GrantSecret::from_bytes([0x65; account::SECRET_BYTES]);
            let mut change = NamedChange { action, request_id: RequestId::new(7).unwrap() };
            authorize(&mut actor, device, &hash, change.grant_intent(selected.as_ref()).unwrap(), &secret);
            change.request_id = RequestId::new(8).unwrap();
            assert_eq!(
                spend(&mut actor, device, &hash, &secret, &change, target.as_mut()),
                Err(kept::Denied::LeaveRequired),
            );
            change.request_id = RequestId::new(7).unwrap();
            assert_eq!(spend(&mut actor, device, &hash, &secret, &change, target.as_mut()), Ok(()));
            assert_eq!(
                spend(&mut actor, device, &hash, &secret, &change, target.as_mut()),
                Err(kept::Denied::LeaveRequired),
            );
        }
    }

    #[test]
    fn kept_rejects_other_addresses_emails_accounts_revisions_and_toggle_values() {
        let id = account_id();
        let other = AccountId::new(8).unwrap();
        let request_id = RequestId::new(7).unwrap();
        let secret = GrantSecret::from_bytes([0x65; account::SECRET_BYTES]);
        let (mut actor, device, hash) = signed_in_admin();

        for (approved, changed) in [
            (Action::SetMusicServer(public()), Action::SetMusicServer(MusicAddress::new("https://elsewhere.example.test").unwrap())),
            (Action::CreateAccount(email()), Action::CreateAccount(Email::new("other@example.test").unwrap())),
            (DiagnosticsDefault { enabled: true }.action(), DiagnosticsDefault { enabled: false }.action()),
        ] {
            let approved = NamedChange { request_id, action: approved };
            authorize(&mut actor, device, &hash, approved.grant_intent(None).unwrap(), &secret);
            let changed = NamedChange { request_id, action: changed };
            assert_eq!(spend(&mut actor, device, &hash, &secret, &changed, None), Err(kept::Denied::LeaveRequired));
            assert_eq!(spend(&mut actor, device, &hash, &secret, &approved, None), Ok(()));
        }

        let mut original = stored_account(id, false);
        let mut elsewhere = stored_account(other, false);
        let approved = NamedChange { request_id, action: AdminRole { account: id, admin: true }.action() };
        assert!(approved.grant_intent(Some(&elsewhere.rows().account)).is_none());
        authorize(&mut actor, device, &hash, approved.grant_intent(Some(&original.rows().account)).unwrap(), &secret);
        for changed in [
            AdminRole { account: id, admin: false },
            AdminRole { account: other, admin: true },
        ] {
            let selected = if changed.account == id { &mut original } else { &mut elsewhere };
            let changed = NamedChange { request_id, action: changed.action() };
            assert_eq!(
                spend(&mut actor, device, &hash, &secret, &changed, Some(selected)),
                Err(kept::Denied::LeaveRequired),
            );
        }
        let mut row = original.rows();
        row.account.revision += 1;
        let apart = kept::Apart { account: row.account.clone(), devices: Default::default() };
        let mut revised = kept::Account::load(&apart, Some(&row));
        assert_eq!(
            spend(&mut actor, device, &hash, &secret, &approved, Some(&mut revised)),
            Err(kept::Denied::LeaveRequired),
        );
        assert_eq!(spend(&mut actor, device, &hash, &secret, &approved, Some(&mut original)), Ok(()));
    }

    #[test]
    fn a_music_check_names_its_target_and_carries_only_the_outcome() {
        for target in [MusicCheckTarget::Server, MusicCheckTarget::Apps] {
            round_trip(CheckMusicServer { head: head(), target });
        }
        for reach in [MusicReach::MusicServer, MusicReach::NotMusicServer, MusicReach::Unreachable, MusicReach::NotSet] {
            round_trip(Reply::Done(MusicServerChecked { target: MusicCheckTarget::Apps, reach, last_stream_received_ms: None, awaiting_devices: false }));
        }
        assert!(read::<CheckMusicServer>(br#"{"head":{"speaks":[1,1],"restore":1},"target":"https://elsewhere.example.test"}"#).is_err());
        assert!(read::<CheckMusicServer>(br#"{"head":{"speaks":[1,1],"restore":1}}"#).is_err());
        assert!(POST_PATHS.contains(&CHECK_MUSIC_SERVER));
    }

    #[test]
    fn only_a_whole_subsonic_answer_is_a_music_server() {
        let ok = br#"{"subsonic-response":{"status":"ok","version":"1.16.1","type":"navidrome"}}"#;
        let refused = br#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":10,"message":"missing"}}}"#;
        assert_eq!(music_answer(200, ok), MusicReach::MusicServer);
        assert_eq!(music_answer(200, refused), MusicReach::MusicServer);
        for (status, body) in [
            (302, &ok[..]),
            (404, &ok[..]),
            (200, &b"<html>a sign-in page</html>"[..]),
            (200, &br#"{"subsonic-response":{"status":"maybe","version":"1"}}"#[..]),
            (200, &br#"{"subsonic-response":{"status":"ok"}}"#[..]),
            (200, &br#"{"subsonic-response":{"status":"ok","version":"1"},"other":1}"#[..]),
            (200, &b""[..]),
        ] {
            assert_eq!(music_answer(status, body), MusicReach::NotMusicServer, "{status}");
        }
    }
}
