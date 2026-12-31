//! The music-server login (§9). S9 supplies the configured internal address,
//! fresh random bytes and the transport. The public address goes to devices.

use super::account::{
    AccountId, MusicAddress, MusicLogin, MusicLoginResult, MusicSalt, MusicToken, Name, SALT_LENGTH,
};
use super::kept::{AccountState, MusicAuthorization, SessionKind, Status};
use super::proto::{self, BackendId};
use super::wire::{self, BadMessage, Fields, Value};
use serde_json::value::RawValue;
use std::fmt;
use zeroize::Zeroizing;

mod md5;
mod seal;
pub use seal::{CredentialBinding, NONCE_BYTES, SealedCredential, SealingKey};

/// The design does not say how large an upstream answer may be. Use the bounded
/// hello size for these small responses, including their unknown fields.
pub const ANSWER_MAX_BYTES: usize = proto::HELLO_MAX_BYTES;

/// §9.4. The only constructor requires C7's nonempty salt and the password bytes.
pub struct SaltedToken {
    salt: MusicSalt,
    token: MusicToken,
}

impl SaltedToken {
    pub fn from_password(password: &[u8], salt: MusicSalt) -> Self {
        let digest = md5::with_salt(password, &salt);
        Self {
            salt,
            token: MusicToken::from_bytes(*digest),
        }
    }

    pub fn salt(&self) -> &MusicSalt {
        &self.salt
    }

    pub fn token(&self) -> &MusicToken {
        &self.token
    }
}

impl fmt::Debug for SaltedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SaltedToken(..)")
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Outcome {
    Refused,
    NameDiffers,
    Unusable,
    CouldNotAsk,
}

/// A POST to the backend's configured internal endpoint. The transport must disable redirects,
/// cookies and caller-supplied headers and use application/x-www-form-urlencoded.
pub struct Post<'a> {
    address: &'a str,
    path: &'static str,
    form: Zeroizing<String>,
}

impl Post<'_> {
    pub fn address(&self) -> &str {
        self.address
    }

    pub fn path(&self) -> &'static str {
        self.path
    }

    pub fn form(&self) -> &str {
        &self.form
    }
}

impl fmt::Debug for Post<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Post")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct MusicInstallation {
    pub binding: CredentialBinding,
    pub sealed: SealedCredential,
}

/// Hand out a login using the current account authority from the apart store.
/// The authority supplies the count. Use the kind from sign-in or from
/// an authenticated session lookup, and never from the request body. Take
/// `internal` from NEXUS_MUSIC_SERVER. The public address is only for the device.
pub fn hand_out(
    state: &AccountState,
    kind: SessionKind,
    install: Option<&MusicInstallation>,
    key: &SealingKey,
    internal: &str,
    public: Option<&MusicAddress>,
    salt: MusicSalt,
) -> MusicLoginResult {
    if kind == SessionKind::AdminPage || state.music_login == 0 {
        return MusicLoginResult::NoneSetYet;
    }
    // The design does not say what to return when a login exists but the
    // device address is unset. Withhold it until the device has an address.
    let Some(public) = public else {
        return MusicLoginResult::UnusableNow;
    };
    let Some((login, password)) = opened(state, install, key, internal) else {
        return MusicLoginResult::UnusableNow;
    };
    let SaltedToken { salt, token } = SaltedToken::from_password(&password, salt);
    MusicLoginResult::Login(MusicLogin {
        address: public.clone(),
        name: login.binding.name.clone(),
        salt,
        token,
        count: state.music_login,
    })
}

/// The account's music login with its password, if it is the account's current one, for this
/// very music server, and the account is on and not being recovered.
fn opened<'a>(
    state: &AccountState,
    install: Option<&'a MusicInstallation>,
    key: &SealingKey,
    internal: &str,
) -> Option<(&'a MusicInstallation, Zeroizing<Vec<u8>>)> {
    let login = install.filter(|login| {
        let binding = &login.binding;
        state.status == Status::On
            && state.music_recovery.is_none()
            && state.music_login != 0
            && binding.backend == state.backend
            && binding.account == state.id
            && binding.count == state.music_login
            && binding.internal == internal
    })?;
    Some((login, key.open(&login.binding, &login.sealed)?))
}

/// The means to ask Aurral as one person, for the calls that take no salt and token (its
/// `/api`: asking for music, and taking that back). It is as good as the person's password, so
/// it is kept as narrow as its use:
///
/// * it is made for one call, from the account as it stands in the store now, by the same tests
///   as [`hand_out`]: an account switched off, under recovery or with a newer login has none;
/// * it gives one thing, the header, and only for the music server it was checked with;
/// * it can be neither copied, nor written to a file or a message, nor printed, and what it
///   holds is wiped when it goes.
///
/// Make it for the call, use it and let it go: never keep it in a table, a queue or a log.
pub struct OwnLogin {
    internal: String,
    basic: Zeroizing<String>,
}

pub fn own_login(state: &AccountState, install: Option<&MusicInstallation>, key: &SealingKey, internal: &str) -> Option<OwnLogin> {
    let (login, password) = opened(state, install, key, internal)?;
    let name = login.binding.name.as_str();
    // RFC 7617: the name ends at the first colon.
    if name.contains(':') {
        return None;
    }
    let mut pair = Zeroizing::new(Vec::with_capacity(name.len() + 1 + password.len()));
    pair.extend_from_slice(name.as_bytes());
    pair.push(b':');
    pair.extend_from_slice(&password);
    let plain = Zeroizing::new(crate::link::text::base64(&pair));
    // The common alphabet, and filled up to whole fours.
    let mut basic = Zeroizing::new(String::with_capacity(6 + plain.len() + 3));
    basic.push_str("Basic ");
    basic.extend(plain.chars().map(|c| match c {
        '-' => '+',
        '_' => '/',
        c => c,
    }));
    basic.extend(std::iter::repeat_n('=', (4 - plain.len() % 4) % 4));
    Some(OwnLogin { internal: internal.to_owned(), basic })
}

impl OwnLogin {
    /// The `Authorization` header of a call to `address`, which is the configured address of
    /// the music server and nothing else.
    pub fn authorization(&self, address: &str) -> Option<&str> {
        (address == self.internal).then_some(self.basic.as_str())
    }
}

impl fmt::Debug for OwnLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OwnLogin(..)")
    }
}

/// The means to ask Aurral's `/rest` as one person: whose playlist it is, and what is like the
/// songs in it. It holds the name with a salt and a token of its own, as an app does, and never
/// the password. Made as [`OwnLogin`] is, by the same tests, and for as short a time: the few
/// calls that answer one question of that person's.
pub struct OwnRest {
    internal: String,
    name: Name,
    pair: SaltedToken,
}

pub fn own_rest(state: &AccountState, install: Option<&MusicInstallation>, key: &SealingKey, internal: &str, salt: MusicSalt) -> Option<OwnRest> {
    let (login, password) = opened(state, install, key, internal)?;
    Some(OwnRest { internal: internal.to_owned(), name: login.binding.name.clone(), pair: SaltedToken::from_password(&password, salt) })
}

impl OwnRest {
    /// The form of a call to `address`, which is the configured address of the music server and
    /// nothing else, with these names and values besides who asks.
    pub fn form(&self, address: &str, more: &[(&str, &str)]) -> Option<Zeroizing<String>> {
        if address != self.internal {
            return None;
        }
        let token = self.pair.token().expose_hex();
        let mut parts = vec![("u", crate::text::encode(self.name.as_str())), ("s", self.pair.salt().as_str().to_owned())];
        parts.extend(more.iter().map(|&(name, value)| (name, crate::text::encode(value))));
        // Made once at its whole length: the token is in it, and is wiped with it.
        let length = parts.iter().map(|(name, value)| name.len() + value.len() + 2).sum::<usize>();
        let mut form = Zeroizing::new(String::with_capacity(FORM.len() + length + 3 + token.len()));
        form.push_str(FORM);
        for (name, value) in &parts {
            form.push('&');
            form.push_str(name);
            form.push('=');
            form.push_str(value);
        }
        form.push_str("&t=");
        form.push_str(&token);
        Some(form)
    }

    /// Whether this is the name the person signs in to the music server with. (It keeps every
    /// name in small letters.)
    pub fn is(&self, name: &str) -> bool {
        self.name.as_str().eq_ignore_ascii_case(name)
    }
}

impl fmt::Debug for OwnRest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OwnRest(..)")
    }
}

/// The only input kept accepts to install a typed-in login. It requires a
/// successful ping and an exact user reply from the configured internal address.
pub struct VerifiedLogin {
    authorization: MusicAuthorization,
    install: MusicInstallation,
}

impl VerifiedLogin {
    pub(in crate::nexus) fn into_parts(
        self,
        internal: &str,
    ) -> Option<(MusicAuthorization, MusicInstallation)> {
        (self.install.binding.internal == internal).then_some((self.authorization, self.install))
    }
}

pub struct Provisioning<'a> {
    /// The trusted address from backend configuration. Private HTTP is allowed.
    pub internal: &'a str,
    pub name: Name,
    pub password: Zeroizing<Vec<u8>>,
    pub salt: MusicSalt,
    pub nonce: [u8; NONCE_BYTES],
}

struct Check {
    authorization: MusicAuthorization,
    install: MusicInstallation,
    pair: SaltedToken,
}

/// The check starts only after a grant has been consumed for this account.
pub struct Ping(Check);

impl Ping {
    pub fn provision(
        authorization: MusicAuthorization,
        input: Provisioning<'_>,
        key: &SealingKey,
    ) -> Result<Self, Outcome> {
        let internal = internal_address(input.internal).ok_or(Outcome::Unusable)?;
        let binding = CredentialBinding {
            backend: authorization.backend(),
            account: authorization.account(),
            internal,
            // Aurral keeps every name in small letters, and answers with it so.
            name: Name::new(&input.name.as_str().to_lowercase()).ok_or(Outcome::Unusable)?,
            count: authorization.next_count(),
        };
        let sealed = key
            .seal(&binding, &input.password, input.nonce)
            .ok_or(Outcome::Unusable)?;
        let pair = SaltedToken::from_password(&input.password, input.salt);
        Ok(Self(Check {
            authorization,
            install: MusicInstallation { binding, sealed },
            pair,
        }))
    }

    pub fn post(&self) -> Post<'_> {
        login_post(
            &self.0.install.binding.internal,
            self.0.install.binding.name.as_str(),
            &self.0.pair,
            false,
        )
    }

    pub fn answer(self, reply: Option<(u16, &[u8])>) -> Result<GetUser, Outcome> {
        ping_answer(reply)?;
        Ok(GetUser(self.0))
    }
}

pub struct GetUser(Check);

impl GetUser {
    pub fn post(&self) -> Post<'_> {
        login_post(
            &self.0.install.binding.internal,
            self.0.install.binding.name.as_str(),
            &self.0.pair,
            true,
        )
    }

    pub fn answer(self, reply: Option<(u16, &[u8])>) -> Result<VerifiedLogin, Outcome> {
        let check = self.0;
        user_answer(reply, check.install.binding.name.as_str())?;
        Ok(VerifiedLogin {
            authorization: check.authorization,
            install: check.install,
        })
    }
}

fn internal_address(address: &str) -> Option<String> {
    // The design does not say what is allowed in the backend-only address.
    // Accept only an absolute HTTP(S) base without credentials, query or fragment.
    if address.len() > ANSWER_MAX_BYTES
        || address.contains(['\\', '@'])
        || address.chars().any(char::is_whitespace)
    {
        return None;
    }
    let url = url::Url::parse(address).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !address.starts_with(&format!("{}://", url.scheme()))
        || url.host().is_none()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(address.to_owned())
}

// The design does not say which client label or protocol version to put in forms.
// Use E3's measured protocol version and a fixed backend label.
const FORM: &str = "v=1.16.1&c=nexus-music&f=json";
const NOT_ALLOWED: u64 = 50;

/// The codes that say the sign-in itself was refused. Aurral answers a wrong token with 41
/// ("token authentication not supported" to other servers), a wrong password with 40 and a
/// wrong API key with 44. A person whose sign-in was refused is told the same in each case.
pub fn sign_in_refused(code: u64) -> bool {
    matches!(code, 40 | 41 | 44)
}

fn login_post<'a>(address: &'a str, name: &str, pair: &SaltedToken, user: bool) -> Post<'a> {
    let name = crate::text::encode(name);
    let salt = pair.salt().as_str();
    let token = pair.token().expose_hex();
    let mut form = Zeroizing::new(String::with_capacity(
        FORM.len() + name.len() * 2 + salt.len() + token.len() + 21,
    ));
    form.push_str(FORM);
    if user {
        form.push_str("&username=");
        form.push_str(&name);
    }
    form.push_str("&u=");
    form.push_str(&name);
    form.push_str("&s=");
    form.push_str(salt);
    form.push_str("&t=");
    form.push_str(&token);
    Post {
        address,
        path: if user { "/rest/getUser" } else { "/rest/ping" },
        form,
    }
}

/// How long to leave the music server alone, in seconds, if that is what this answer asks.
/// Aurral takes 5,000 calls in 15 minutes from one account, songs and covers included and all
/// of the person's devices together, and then says 429 with `Retry-After`. Whatever is not for
/// the ear now (downloads, covers) waits this long and goes on: nothing of it has failed.
pub fn wait_s(status: u16, retry_after: Option<&str>) -> Option<u64> {
    (status == 429).then(|| retry_after.and_then(|text| text.trim().parse().ok()).unwrap_or(30).clamp(1, 15 * 60))
}

fn ping_answer(reply: Option<(u16, &[u8])>) -> Result<(), Outcome> {
    match read_reply(reply) {
        Some(Envelope::Ok(None)) => Ok(()),
        Some(Envelope::Error(code)) if sign_in_refused(code) => Err(Outcome::Refused),
        _ => Err(Outcome::CouldNotAsk),
    }
}

fn user_answer(reply: Option<(u16, &[u8])>, name: &str) -> Result<(), Outcome> {
    match read_reply(reply) {
        Some(Envelope::Ok(Some(found))) if found.as_str() == name => Ok(()),
        Some(Envelope::Ok(Some(_))) => Err(Outcome::NameDiffers),
        Some(Envelope::Error(code)) if sign_in_refused(code) => Err(Outcome::Refused),
        _ => Err(Outcome::CouldNotAsk),
    }
}

/// §6.3. Only a complete, bounded Subsonic envelope can mark a login refused.
/// A caller can inspect the prefix of a stream without buffering its media.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ReplyStart {
    Refused,
    NotAllowed,
    Busy,
    RangeUnavailable,
    Other,
}

pub fn classify_start(status: u16, prefix: &[u8], complete: bool) -> ReplyStart {
    // The design does not say which HTTP statuses separate these failures.
    // Use only the explicit HTTP meanings and measured Subsonic codes.
    match status {
        403 => ReplyStart::NotAllowed,
        416 => ReplyStart::RangeUnavailable,
        429 | 503 => ReplyStart::Busy,
        200 if complete => match read_reply(Some((status, prefix))) {
            Some(Envelope::Error(code)) if sign_in_refused(code) => ReplyStart::Refused,
            Some(Envelope::Error(NOT_ALLOWED)) => ReplyStart::NotAllowed,
            _ => ReplyStart::Other,
        },
        _ => ReplyStart::Other,
    }
}

enum Envelope {
    Ok(Option<Zeroizing<String>>),
    Error(u64),
}

impl Value for Envelope {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let root = Fields::read(raw)?;
        if root.0.len() != 1 {
            return Err(BadMessage::Form);
        }
        let response = root.0.get("subsonic-response").ok_or(BadMessage::Form)?;
        let body = Fields::read(response)?;
        // The design does not say which extra envelope payloads are safe.
        // Permit observed metadata and only the expected success/error members.
        for (key, raw) in &body.0 {
            match key.as_str() {
                "version" | "type" | "serverVersion" => {
                    wire::json_string(raw)?;
                }
                "openSubsonic" => {
                    bool::read(raw)?;
                }
                "status" | "user" | "error" => {}
                _ => return Err(BadMessage::Form),
            }
        }
        let status = wire::json_string(body.0.get("status").ok_or(BadMessage::Form)?)?;
        match status.as_str() {
            "ok" if !body.0.contains_key("error") => {
                let name = if let Some(raw) = body.0.get("user") {
                    let user = Fields::read(raw)?;
                    let name = wire::json_string(user.0.get("username").ok_or(BadMessage::Form)?)?;
                    if name.is_empty() {
                        return Err(BadMessage::Form);
                    }
                    Some(name)
                } else {
                    None
                };
                Ok(Self::Ok(name))
            }
            "failed" if !body.0.contains_key("user") => {
                let error = Fields::read(body.0.get("error").ok_or(BadMessage::Form)?)?;
                wire::json_string(error.0.get("message").ok_or(BadMessage::Form)?)?;
                Ok(Self::Error(error.get("code")?))
            }
            _ => Err(BadMessage::Form),
        }
    }
}

fn read_reply(reply: Option<(u16, &[u8])>) -> Option<Envelope> {
    let (status, bytes) = reply?;
    // The design does not say what a convincing body at an unmeasured status
    // means. Treat only a complete measured HTTP 200 envelope as authoritative.
    if status != 200 {
        return None;
    }
    wire::read_value(bytes, ANSWER_MAX_BYTES).ok()
}

#[cfg(test)]
mod e3;
#[cfg(test)]
mod tests;
