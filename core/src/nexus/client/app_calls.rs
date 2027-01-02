//! App-session features use the same checked origin, ask fence and receipt handling as sign-in.

use super::*;
use crate::nexus::lyrics;
use crate::nexus::{account::ReplyResult, asks, jam::history::past, line::{Kind, SharingPost}, playlist_owners, quality, queue, recommended, record, write};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AppScope {
    pub generation: u64,
    #[serde(serialize_with = "hex_id")]
    pub backend: BackendId,
    pub account: AccountId,
    pub session: SessionId,
    pub restore: u64,
    pub life: u64,
}

impl AppScope {
    pub fn head(self) -> RequestHead {
        RequestHead { speaks: SPEAKS, restore: self.restore }
    }

    /// Check the signed position of a sharing reply against this request scope.
    /// Used after decoding a typed reply on the verified Nexus origin.
    pub fn accepts_receipt(self, receipt: &Receipt) -> bool {
        let stamp = &receipt.stamp;
        stamp.backend == self.backend
            && stamp.account == self.account
            && stamp.restore == self.restore
            && stamp.life == self.life
    }

    pub fn same_session(self, other: Self) -> bool {
        Self { life: other.life, ..self } == other
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AppSession {
    pub scope: AppScope,
    pub offline: bool,
    /// This run identified the expected backend and no call ruled it incompatible.
    pub verified: bool,
    /// Not verified, and core's check of the session is out or due within its quick spacing
    /// (15 s): a screen waiting for the session says it is checking; once false, that the
    /// server can't be reached (C34: the one source for Stats, Requests and the devices list).
    pub checking: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppResult {
    /// The transport may publish the whole answer it handed to the machine.
    Checked,
    Invalid,
    Stopped,
    Unreachable,
    /// C86: never sent: the server is checked and near, and every place for an app call is
    /// taken. Asked again soon under a new number ([`app_room_wait_ms`]), it is sent once.
    /// Told as "unreachable" to an app that reads the JSON, until that app asks again too.
    #[serde(rename = "unreachable")]
    NoRoom,
    /// The verified hello does not offer this feature.
    NotAvailable,
    /// This run has yet to verify the hello for the session's backend.
    HelloPending,
    /// C61: a deed that changes data for good was written to the server, its answer could not
    /// be read or never came, and nothing since could establish whether it was done (for a
    /// delete, core's reconciliation found no read it could trust within its limit, K6). Said
    /// as not known, never done or not done on a guess.
    Unsure,
    /// C61 (K6): a written delete whose answer was lost, and the life core holds for the
    /// session has since moved past the one it was made under: it was done. The life now.
    Done { life: u64 },
    /// C61 (K6): a written delete whose answer was lost, and every read core trusted up to its
    /// limit still showed the life it was made under: the server shows nothing deleted yet.
    /// Said as what was seen, never as "nothing was deleted".
    NotYet,
}

/// How long a caller told [`AppResult::NoRoom`] waits before it asks again, `waited_ms` after
/// its first try; `None` once it has waited [`APP_ROOM_WITHIN_MS`]: it then says "can't reach".
pub fn app_room_wait_ms(waited_ms: u64) -> Option<u64> {
    (waited_ms < APP_ROOM_WITHIN_MS).then_some(if waited_ms < 1_000 { 100 } else { 500 })
}

#[derive(Clone, Copy)]
pub(super) enum Endpoint {
    Stats,
    StatsOverview,
    StatsLookback,
    Lyrics,
    SongQuality,
    Recommended,
    PlaylistOwners,
    Grant,
    Delete,
    Asks,
    PastJams,
    PastJam,
    DeletePastJam,
    Sharing(SharingPost),
}

impl Endpoint {
    fn at(path: &str) -> Option<Self> {
        Some(match path {
            events::STATS_PATH => Self::Stats,
            events::stats::PATH => Self::StatsOverview,
            events::lookback::PATH => Self::StatsLookback,
            lyrics::PATH => Self::Lyrics,
            quality::PATH => Self::SongQuality,
            recommended::PATH => Self::Recommended,
            playlist_owners::PATH => Self::PlaylistOwners,
            account::GRANT => Self::Grant,
            account::DELETE_LISTENING_DATA => Self::Delete,
            asks::PATH => Self::Asks,
            past::LIST_PATH => Self::PastJams,
            past::ONE_PATH => Self::PastJam,
            past::DELETE_PATH => Self::DeletePastJam,
            _ => Self::Sharing(
                Kind::ALL.into_iter().map(SharingPost::Read)
                    .chain([SharingPost::RecordWrite, SharingPost::QueueSave])
                    .find(|post| post.path() == path)?,
            ),
        })
    }

    fn path(self) -> &'static str {
        match self {
            Self::Stats => events::STATS_PATH,
            Self::StatsOverview => events::stats::PATH,
            Self::StatsLookback => events::lookback::PATH,
            Self::Lyrics => lyrics::PATH,
            Self::SongQuality => quality::PATH,
            Self::Recommended => recommended::PATH,
            Self::PlaylistOwners => playlist_owners::PATH,
            Self::Grant => account::GRANT,
            Self::Delete => account::DELETE_LISTENING_DATA,
            Self::Asks => asks::PATH,
            Self::PastJams => past::LIST_PATH,
            Self::PastJam => past::ONE_PATH,
            Self::DeletePastJam => past::DELETE_PATH,
            Self::Sharing(post) => post.path(),
        }
    }

    pub(super) fn limits(self) -> (u64, usize) {
        match self {
            Self::Stats => (CALL_WITHIN_MS, events::STATS_REPLY_BYTES),
            Self::StatsOverview => (CALL_WITHIN_MS, events::stats::REPLY_BYTES),
            Self::StatsLookback => (CALL_WITHIN_MS, events::lookback::REPLY_BYTES),
            Self::Lyrics => (lyrics::WITHIN_MS, lyrics::ANSWER_BYTES),
            Self::SongQuality => (CALL_WITHIN_MS, quality::ANSWER_BYTES),
            Self::Recommended => (CALL_WITHIN_MS, recommended::ANSWER_BYTES),
            Self::PlaylistOwners => (CALL_WITHIN_MS, playlist_owners::ANSWER_BYTES),
            Self::Grant | Self::Delete | Self::DeletePastJam => (CALL_WITHIN_MS, account::SMALL_REPLY_MAX_BYTES),
            Self::PastJams => (CALL_WITHIN_MS, past::Pasts::MAX_DONE_BYTES),
            Self::PastJam => (CALL_WITHIN_MS, past::Told::MAX_DONE_BYTES),
            Self::Asks => (REQUESTS_WITHIN_MS, asks::Answer::MAX_DONE_BYTES),
            Self::Sharing(SharingPost::Read(_)) => (CALL_WITHIN_MS, account::LIST_REPLY_MAX_BYTES),
            Self::Sharing(SharingPost::RecordWrite) => (CALL_WITHIN_MS, record::WriteAnswer::MAX_DONE_BYTES),
            Self::Sharing(SharingPost::QueueSave) => (CALL_WITHIN_MS, queue::SaveAnswer::MAX_DONE_BYTES),
        }
    }

    fn read(self, scope: AppScope, device: u64, bytes: &[u8]) -> Result<Option<write::Identity>, account::BadMessage> {
        let head = match self {
            Self::Stats => account::read::<events::StatsRequest>(bytes)?.head,
            Self::StatsOverview => account::read::<events::stats::Request>(bytes)?.head,
            Self::StatsLookback => account::read::<events::lookback::Request>(bytes)?.head,
            Self::Lyrics => account::read::<lyrics::Request>(bytes)?.head,
            Self::SongQuality => account::read::<quality::Request>(bytes)?.head,
            Self::Recommended => account::read::<recommended::Request>(bytes)?.head,
            Self::PlaylistOwners => account::read::<playlist_owners::Request>(bytes)?.head,
            Self::Grant => {
                let ask = account::read::<account::GrantRequest>(bytes)?;
                let account::GrantChange::DeleteListeningData { account, .. } = ask.change;
                if account != scope.account {
                    return Err(account::BadMessage::Form);
                }
                ask.head
            }
            Self::Delete => {
                let ask = account::read::<account::DeleteListeningData>(bytes)?;
                if ask.change.account != scope.account {
                    return Err(account::BadMessage::Form);
                }
                ask.head
            }
            Self::PastJams => account::read::<past::List>(bytes)?.head,
            Self::PastJam => account::read::<past::One>(bytes)?.head,
            Self::DeletePastJam => account::read::<past::Delete>(bytes)?.head,
            Self::Asks => asks::read_call(bytes)?.head,
            Self::Sharing(SharingPost::Read(Kind::Record)) => account::read::<record::ReadRequest>(bytes)?.head,
            Self::Sharing(SharingPost::Read(Kind::Queue)) => account::read::<queue::ReadRequest>(bytes)?.head,
            Self::Sharing(SharingPost::Read(Kind::Recent)) => account::read::<record::RecentRequest>(bytes)?.head,
            Self::Sharing(SharingPost::RecordWrite) => {
                let ask = account::read::<record::WriteRequest>(bytes)?;
                return bind_write(scope, device, ask.head, &ask.write).map(Some);
            }
            Self::Sharing(SharingPost::QueueSave) => {
                let ask = account::read::<queue::SaveRequest>(bytes)?;
                return bind_write(scope, device, ask.head, &ask.write).map(Some);
            }
        };
        if head != scope.head() {
            return Err(account::BadMessage::Form);
        }
        Ok(None)
    }

    fn answer(self, status: u16, body: &[u8], scope: AppScope) -> (Outcome<Option<write::Identity>>, bool) {
        let scope = self.sharing().then_some(scope);
        match self {
            Self::Stats => app_answer(events::read_stats_reply(status, body), scope, |_| None),
            Self::StatsOverview => app_answer(events::stats::read_reply(status, body), scope, |_| None),
            Self::StatsLookback => app_answer(events::lookback::read_reply(status, body), scope, |_| None),
            Self::Grant => app_answer(account::read_reply::<account::GrantIssued>(status, body), scope, |_| None),
            // Successes without a receipt ([`Endpoint::unstamped`]) are checked in
            // answer_for_app. Refusals use the same account envelope as other calls.
            Self::Lyrics | Self::SongQuality | Self::Recommended | Self::PlaylistOwners | Self::Delete => app_answer(account::read_reply::<SignedOut>(status, body), scope, |_| None),
            Self::PastJams => app_answer(account::read_reply::<past::Pasts>(status, body), scope, |_| None),
            Self::PastJam => app_answer(account::read_reply::<past::Told>(status, body), scope, |_| None),
            Self::DeletePastJam => app_answer(account::read_reply::<past::Deleted>(status, body), scope, |_| None),
            Self::Asks => app_answer(asks::read_reply(status, body), scope, |_| None),
            Self::Sharing(SharingPost::Read(Kind::Record)) => app_answer(account::read_reply::<record::Page>(status, body), scope, |_| None),
            Self::Sharing(SharingPost::Read(Kind::Queue)) => app_answer(account::read_reply::<queue::ReadAnswer>(status, body), scope, |_| None),
            Self::Sharing(SharingPost::Read(Kind::Recent)) => app_answer(account::read_reply::<record::RecentPage>(status, body), scope, |_| None),
            Self::Sharing(SharingPost::RecordWrite) => {
                app_answer(account::read_reply::<record::WriteAnswer>(status, body), scope, |answer| Some(answer.identity))
            }
            Self::Sharing(SharingPost::QueueSave) => {
                app_answer(account::read_reply::<queue::SaveAnswer>(status, body), scope, |answer| Some(answer.identity))
            }
        }
    }

    /// Whether a call to `path` is sharing's (its result follows sharing's permit).
    pub(super) fn sharing_path(path: &str) -> bool {
        Self::at(path).is_some_and(Self::sharing)
    }

    pub(super) fn sharing(self) -> bool {
        matches!(self, Self::Sharing(_))
    }

    /// Whether its answer has no receipt to tell whose it is: it is taken only while the
    /// session that asked is the one there is.
    pub(super) fn unstamped(self) -> bool {
        matches!(self, Self::Lyrics | Self::SongQuality | Self::Recommended | Self::PlaylistOwners)
    }

    pub(super) fn life_bound(self) -> bool {
        matches!(self, Self::Grant | Self::Delete | Self::Sharing(_))
    }

    /// C61: once written, it may have changed data for good whatever came back: an answer
    /// that cannot be read, or none, is [`AppResult::Unsure`], not "not reached".
    pub(super) fn written_deed(self) -> bool {
        matches!(self, Self::Delete)
    }
}

fn bind_write<P: write::Semantic>(scope: AppScope, device: u64, head: RequestHead, write: &write::Numbered<P>) -> Result<write::Identity, account::BadMessage> {
    let expected = write::Scope {
        backend: scope.backend, account: scope.account, restore: scope.restore,
        device: DeviceId::new(device).ok_or(account::BadMessage::Form)?,
    };
    if head != scope.head() || write.scope != expected {
        return Err(account::BadMessage::Form);
    }
    write.identity()
}

fn app_answer<T>(
    reply: Result<Reply<T>, account::BadMessage>,
    scope: Option<AppScope>,
    identity: impl FnOnce(T) -> Option<write::Identity>,
) -> (Outcome<Option<write::Identity>>, bool) {
    let receipt = match &reply {
        Ok(Reply::Done { receipt, .. }) => Some(receipt),
        Ok(Reply::RefusedWithReceipt(refused)) => Some(refused.receipt()),
        _ => None,
    };
    let scoped = scope.zip(receipt).is_none_or(|(scope, receipt)| scope.accepts_receipt(receipt));
    let answer = match outcome(reply) {
        Outcome::Done(result, seen) => Outcome::Done(identity(result), seen),
        Outcome::Refused(why, seen) => Outcome::Refused(why, seen),
        Outcome::Nothing => Outcome::Nothing,
    };
    (answer, scoped)
}

impl Client {
    /// The name on the account of the app session: what a Jam's name box begins with.
    pub fn account_name(&self) -> Option<&str> {
        self.app_session()?;
        self.live.as_ref()?.saved.as_ref().map(|saved| saved.name.as_str())
    }

    /// The public identity of the app session. Send authority stays inside the machine.
    pub fn app_session(&self) -> Option<AppSession> {
        let live = self.live.as_ref()?;
        let saved = live.saved.as_ref()?;
        saved.session.as_ref()?;
        let backend = BackendId::from_hex(&saved.backend_id)?;
        let verified = !live.stranger && live.too_old.is_none() && self.seen(&saved.nexus) == Some(backend);
        Some(AppSession {
            scope: AppScope {
                generation: self.generation,
                backend,
                account: saved.account,
                session: saved.sign_out.as_ref()?.session,
                restore: saved.restore,
                life: saved.life,
            },
            offline: live.offline,
            verified,
            checking: !verified && self.session_checking(),
        })
    }

    /// Whether the current, verified server offers the account stats overview.
    pub fn stats_overview_supported(&self) -> bool {
        let Some(session) = self.app_session().filter(|session| session.verified) else { return false };
        self.live.as_ref().and_then(|live| live.saved.as_ref()).is_some_and(|saved|
            self.overview_hello.iter().any(|(origin, backend)| *origin == saved.nexus && *backend == session.scope.backend)
        )
    }

    /// Whether the current, verified server offers the look-back listening answer.
    pub fn stats_lookback_supported(&self) -> bool {
        let Some(session) = self.app_session().filter(|session| session.verified) else { return false };
        self.live.as_ref().and_then(|live| live.saved.as_ref()).is_some_and(|saved|
            self.lookback_hello.iter().any(|(origin, backend)| *origin == saved.nexus && *backend == session.scope.backend)
        )
    }

    /// Whether the current, verified server can be asked for music ([`asks`]). Whether this
    /// person may ask is in its answer to `status`.
    pub fn asks_supported(&self) -> bool {
        let Some(session) = self.app_session().filter(|session| session.verified) else { return false };
        self.live.as_ref().and_then(|live| live.saved.as_ref()).is_some_and(|saved|
            self.asks_hello.iter().any(|(origin, backend)| *origin == saved.nexus && *backend == session.scope.backend)
        )
    }

    /// Whether it also has suggestions and 30 seconds of a song ([`asks::MORE_CAPABILITY`]).
    pub fn asks_more_supported(&self) -> bool {
        let Some(session) = self.app_session().filter(|_| self.asks_supported()) else { return false };
        self.live.as_ref().and_then(|live| live.saved.as_ref()).is_some_and(|saved|
            self.asks_more_hello.iter().any(|(origin, backend)| *origin == saved.nexus && *backend == session.scope.backend)
        )
    }

    /// The current online session has a confirmed origin offering lyric search.
    /// Never ask for a hello just to service an optional typeahead lookup.
    pub fn lyrics_search_supported(&self) -> bool {
        let Some(session) = self.app_session().filter(|s| s.verified && !s.offline) else { return false };
        self.active_confirmed() && self.live.as_ref().and_then(|live| live.saved.as_ref()).is_some_and(|saved|
            self.lyrics_hello.iter().any(|(at, id)| *at == saved.nexus && *id == session.scope.backend)
        )
    }

    /// The current online session has a confirmed origin with the list of what sound each file
    /// holds ([`quality::Looks::begin`]'s `offered`).
    pub fn song_quality_supported(&self) -> bool {
        let Some(session) = self.app_session().filter(|s| s.verified && !s.offline) else { return false };
        self.active_confirmed() && self.live.as_ref().and_then(|live| live.saved.as_ref()).is_some_and(|saved|
            self.quality_hello.iter().any(|(at, id)| *at == saved.nexus && *id == session.scope.backend)
        )
    }

    /// The current online session has a confirmed origin that keeps the songs recommended under a
    /// playlist ([`recommended`]). Where it does not, an app shows what it has, or none.
    pub fn recommended_supported(&self) -> bool {
        let Some(session) = self.app_session().filter(|s| s.verified && !s.offline) else { return false };
        self.active_confirmed() && self.live.as_ref().and_then(|live| live.saved.as_ref()).is_some_and(|saved|
            self.recommended_hello.iter().any(|(at, id)| *at == saved.nexus && *id == session.scope.backend)
        )
    }

    /// The current online session has a confirmed origin that says whose other people's playlists
    /// are ([`playlist_owners`]). Where it does not, an app shows their logins.
    pub fn playlist_owners_supported(&self) -> bool {
        let Some(session) = self.app_session().filter(|s| s.verified && !s.offline) else { return false };
        self.active_confirmed() && self.live.as_ref().and_then(|live| live.saved.as_ref()).is_some_and(|saved|
            self.playlist_owners_hello.iter().any(|(at, id)| *at == saved.nexus && *id == session.scope.backend)
        )
    }

    /// Whether an answer without a receipt is still for the session that asked: for the calls
    /// whose answers have none.
    pub(super) fn unstamped_current(&self, endpoint: Endpoint, scope: AppScope) -> bool {
        match endpoint {
            Endpoint::SongQuality => self.song_quality_supported() && self.app_session().is_some_and(|s| s.scope.same_session(scope)),
            Endpoint::Recommended => self.recommended_supported() && self.app_session().is_some_and(|s| s.scope.same_session(scope)),
            Endpoint::PlaylistOwners => self.playlist_owners_supported() && self.app_session().is_some_and(|s| s.scope.same_session(scope)),
            _ => self.lyrics_current(scope),
        }
    }

    pub(super) fn lyrics_current(&self, scope: AppScope) -> bool {
        self.lyrics_search_supported() && self.app_session().is_some_and(|s| s.scope.same_session(scope))
    }

    pub(super) fn heard_search_and_overview_hello(&mut self, origin: &str, hello: &super::proto::Hello) {
        self.lyrics_hello.retain(|(at, _)| at != origin);
        if hello.does(lyrics::CAPABILITY) {
            self.lyrics_hello.push((origin.to_owned(), hello.id));
        }
        self.quality_hello.retain(|(at, _)| at != origin);
        if hello.does(quality::CAPABILITY) {
            self.quality_hello.push((origin.to_owned(), hello.id));
        }
        self.recommended_hello.retain(|(at, _)| at != origin);
        if hello.does(recommended::CAPABILITY) {
            self.recommended_hello.push((origin.to_owned(), hello.id));
        }
        self.playlist_owners_hello.retain(|(at, _)| at != origin);
        if hello.does(playlist_owners::CAPABILITY) {
            self.playlist_owners_hello.push((origin.to_owned(), hello.id));
        }
        self.overview_hello.retain(|(at, _)| at != origin);
        if hello.does(events::stats::CAPABILITY) {
            self.overview_hello.push((origin.to_owned(), hello.id));
        }
        self.asks_hello.retain(|(at, _)| at != origin);
        if hello.does(asks::CAPABILITY) {
            self.asks_hello.push((origin.to_owned(), hello.id));
        }
        self.asks_more_hello.retain(|(at, _)| at != origin);
        if hello.does(asks::MORE_CAPABILITY) {
            self.asks_more_hello.push((origin.to_owned(), hello.id));
        }
        self.lookback_hello.retain(|(at, _)| at != origin);
        if hello.does(events::lookback::CAPABILITY) {
            self.lookback_hello.push((origin.to_owned(), hello.id));
        }
    }

    pub(super) fn post_for_app(&mut self, request: u64, scope: AppScope, path: &str, body: Typed, out: &mut Vec<Do>) -> AppResult {
        let Some(endpoint) = Endpoint::at(path) else { return AppResult::Invalid };
        let Some(now) = self.app_session().filter(|now| !now.offline) else { return AppResult::Stopped };
        if !now.scope.same_session(scope) || (endpoint.life_bound() && now.scope.life != scope.life) {
            return AppResult::Stopped;
        }
        let Some(saved) = self.live.as_ref().and_then(|live| live.saved.as_ref()) else { return AppResult::Stopped };
        if matches!(endpoint, Endpoint::Lyrics) && !self.lyrics_search_supported() {
            return AppResult::NotAvailable;
        }
        if matches!(endpoint, Endpoint::SongQuality) && !self.song_quality_supported() {
            return AppResult::NotAvailable;
        }
        if matches!(endpoint, Endpoint::Recommended) && !self.recommended_supported() {
            return AppResult::NotAvailable;
        }
        if matches!(endpoint, Endpoint::PlaylistOwners) && !self.playlist_owners_supported() {
            return AppResult::NotAvailable;
        }
        if matches!(endpoint, Endpoint::Asks) && now.verified && !self.asks_supported() {
            return AppResult::NotAvailable;
        }
        if endpoint.sharing() {
            if !now.verified {
                return if self.seen(&saved.nexus).is_none() { AppResult::HelloPending } else { AppResult::Stopped };
            }
            if !self.line_supported() {
                return AppResult::NotAvailable;
            }
        }
        let Ok(write) = endpoint.read(scope, saved.device, body.expose().as_bytes()) else { return AppResult::Invalid };
        let secret = self.session();
        let what = Purpose::App { request, endpoint, scope, write };
        if secret.is_some() && self.ask(what, endpoint.path(), secret.as_ref(), Some(Hidden(body.0)), out) {
            AppResult::Checked
        } else if now.verified && !self.line_network_down && self.active_confirmed() && self.live.as_ref().is_some_and(Live::app_full) {
            AppResult::NoRoom
        } else {
            AppResult::Unreachable
        }
    }

    pub(super) fn sharing_current(&self, scope: AppScope) -> bool {
        self.line_supported() && self.app_session().is_some_and(|now| !now.offline && now.scope == scope)
    }

    pub(super) fn answer_for_app(&mut self, endpoint: Endpoint, scope: AppScope, write: Option<write::Identity>, status: u16, body: &[u8], from: AnswerContext, given: &Given, out: &mut Vec<Do>) -> AppResult {
        if endpoint.sharing() && if from.current { !self.sharing_current(scope) } else {
            self.app_session().is_none_or(|now| now.scope != scope)
        } {
            return AppResult::Stopped;
        }
        if endpoint.unstamped() && status == 200 {
            if !from.current || !self.unstamped_current(endpoint, scope) || from.stamp.is_some_and(|id| id != scope.backend) {
                return AppResult::Stopped;
            }
            let read = match endpoint {
                Endpoint::SongQuality => account::read::<quality::Answer>(body).is_ok(),
                Endpoint::Recommended => account::read::<recommended::Answer>(body).is_ok(),
                Endpoint::PlaylistOwners => account::read::<playlist_owners::Answer>(body).is_ok(),
                _ => account::read::<lyrics::Answer>(body).is_ok(),
            };
            return if read { AppResult::Checked } else { AppResult::Invalid };
        }
        let (answer, scoped) = endpoint.answer(status, body, scope);
        if scoped && matches!(&answer, Outcome::Done(identity, _) if *identity != write) {
            return AppResult::Invalid;
        }
        // An earlier stamp is stale even if it carries a refusal. Newer stamps can
        // advance the account machine, but their body belongs to a different scope.
        let seen = match &answer {
            Outcome::Done(_, seen) | Outcome::Refused(_, Some(seen)) => Some(seen),
            _ => None,
        };
        if !scoped && seen.is_some_and(|seen| seen.backend == scope.backend && seen.account == scope.account
            && (seen.restore, seen.life) < (scope.restore, scope.life))
        {
            return AppResult::Stopped;
        }
        let account_off = endpoint.sharing() && matches!(answer, Outcome::Refused(Why::AccountOff, _));
        // L3: a written deed's own "too old" is the server's definite refusal: the app reads it.
        let too_old = from.current && matches!(answer, Outcome::Refused(Why::Incompatible { .. }, _));
        match self.common(answer, from, given, out) {
            None if endpoint.written_deed() && too_old => AppResult::Checked,
            // L3 (MUST 3): a written deed whose answer cannot be taken for its scope (another
            // account, an older restore, another server, an ending): not known, never "not done".
            None if endpoint.written_deed() => AppResult::Unsure,
            None => AppResult::Stopped,
            Some(_) if !scoped || account_off => AppResult::Stopped,
            // C61 (R5): the delete went out and its answer cannot be read: it may be done.
            Some(Outcome::Nothing) if endpoint.written_deed() => AppResult::Unsure,
            // C61 (K8): "not dealt with" is the one refusal the server can give after it has
            // saved the deed (its receipt is built after the save): for a deed written, not
            // known. Every other refusal is given before anything is saved, and stands.
            Some(Outcome::Refused(Why::NotDealtWith, _)) if endpoint.written_deed() => AppResult::Unsure,
            Some(Outcome::Nothing) => AppResult::Invalid,
            Some(_) => AppResult::Checked,
        }
    }
}
