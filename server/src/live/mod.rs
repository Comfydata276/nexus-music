//! Ephemeral steering places, scoped to one account and one session.

mod mailbox;
pub(crate) mod socket;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

use axum::body::Bytes;
use nexus_core::nexus::account::{AccountId, DeviceId, Refusal, SessionId};
use nexus_core::nexus::host::{self, Happened, Kept, LineId, Time};
use nexus_core::nexus::kept::{Effects, SessionKind, Status};
use nexus_core::nexus::line::{
    Delivery, End, Epoch, Kind, MAX_LINES, MAX_MESSAGES_PER_SECOND, MAX_PLACES, Notice, Place, PlaceId, PlaceList, Places,
    Ready, Reply, Revisions, ServerFrame, Sound, ToPeer,
};

use crate::store::keeper::Keeper;
use mailbox::{Mailbox, OutputKind, Stop};

/// Read the account's committed watermarks in the same writer turn as the opening.
pub type ReadRevisions = fn(&Keeper, AccountId) -> Result<Revisions, Refusal>;

/// An opt-in listener configuration. The capability is advertised by the caller's hello.
pub struct Config {
    pub registry: Arc<Registry>,
    pub read_revisions: ReadRevisions,
}

impl Config {
    pub fn new(cap: usize, read_revisions: ReadRevisions) -> Self {
        Self { registry: Arc::new(Registry::new(cap)), read_revisions }
    }
}

pub struct Registry {
    cap: usize,
    clock: Clock,
    state: Mutex<State>,
}

/// The judge's time: milliseconds since this registry was made, and the server's epoch.
#[derive(Clone, Copy)]
struct Clock {
    base: Instant,
    epoch: Epoch,
}

impl Clock {
    fn at(&self, instant: Instant) -> Time {
        Time::try_from(instant.saturating_duration_since(self.base).as_millis()).unwrap_or(Time::MAX)
    }
}

pub(crate) type RegistrySlot = Arc<OnceLock<Arc<Registry>>>;

#[derive(Default)]
struct State {
    accounts: HashMap<AccountId, AccountLines>,
    /// The judge's record of an account with no line open now. It lasts for the epoch, so a
    /// retired activation stays retired however its lines come and go (D2, 4.3).
    parked: HashMap<AccountId, Kept>,
    /// The number the judge gives the next line that asks for words.
    next_line: u64,
    // Keep a device's last second through replacement or reconnect, even if
    // it was closed for going over the limit.
    rates: HashMap<(AccountId, DeviceId), VecDeque<Instant>>,
    prune_rates_at: Option<Instant>,
}

const RATE_WINDOW: Duration = Duration::from_secs(1);
const RATE_DEVICES_MAX: usize = MAX_LINES * 4;

struct AccountLines {
    places: BTreeMap<DeviceId, Entry>,
    revisions: Revisions,
    /// The judge's record (D2, 4.3). Only lines that sent `X-Nexus-Host` are in it.
    judge: Option<Kept>,
    clock: Clock,
}

struct Entry {
    key: LineKey,
    place: Place,
    output: Arc<Mailbox>,
    /// The judge's number for a line that asked for words; None for a line that did not,
    /// which is never sent a word and never judged.
    host: Option<LineId>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineKey {
    pub account: AccountId,
    pub device: DeviceId,
    pub session: SessionId,
    pub restore: u64,
    pub place: PlaceId,
}

pub(crate) struct Registration {
    registry: Arc<Registry>,
    pub key: LineKey,
    place: Place,
    output: Arc<Mailbox>,
    /// The line asked for words with `X-Nexus-Host`.
    pub host: bool,
}

impl Drop for Registration {
    fn drop(&mut self) {
        // A line that was never served: its connection failed after the opening.
        self.registry.close(self.key, Stop::Transport);
    }
}

#[derive(Default)]
pub(crate) struct SessionFence {
    endings: Vec<(Arc<Mailbox>, End)>,
}

impl SessionFence {
    pub(crate) fn confirm(mut self) {
        for (output, reason) in self.endings.drain(..) {
            output.ended(Stop::Ended(reason));
        }
    }
}

impl Drop for SessionFence {
    fn drop(&mut self) {
        for (output, _) in &self.endings {
            // An unconfirmed ending retires the transport without signing the app out.
            output.ended(Stop::Refused);
        }
    }
}

fn encode(frame: ServerFrame) -> Option<Bytes> {
    frame.encode().ok().map(|body| Bytes::copy_from_slice(body.bytes()))
}

impl Registry {
    /// The setting parser bounds the cap. A direct construction must use the same range.
    pub fn new(cap: usize) -> Self {
        assert!((1..=MAX_LINES).contains(&cap));
        let mut epoch = [0; nexus_core::nexus::line::PLACE_BYTES];
        getrandom::fill(&mut epoch).expect("the system's random source");
        let clock = Clock { base: Instant::now(), epoch: Epoch::from_bytes(epoch) };
        Self { cap, clock, state: Mutex::default() }
    }

    /// The server's epoch: a random id made when it starts (D2, 4.2).
    pub fn epoch(&self) -> Epoch {
        self.clock.epoch
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Check inside the writer turn that judges a queue's sound claim.
    pub fn is_current(&self, account: AccountId, device: DeviceId, place: PlaceId) -> bool {
        self.current_place(account, device) == Some(place)
    }

    pub(crate) fn current_place(&self, account: AccountId, device: DeviceId) -> Option<PlaceId> {
        Some(self.state().accounts.get(&account)?.places.get(&device)?.key.place)
    }

    /// Call in the writer turn after a successful commit. The next opening reads
    /// the committed revision from storage even if there are no listeners now.
    pub fn notice(&self, account: AccountId, kind: Kind, revision: u64) {
        let mut state = self.state();
        let accounts = &mut state.accounts;
        let Some(lines) = accounts.get_mut(&account) else { return };
        let high = match kind {
            Kind::Record => &mut lines.revisions.record,
            Kind::Queue => &mut lines.revisions.queue,
            Kind::Recent => &mut lines.revisions.recent,
        };
        if revision <= *high {
            return;
        }
        let Some(text) = encode(ServerFrame::Notice(Notice { kind, revision })) else { return };
        *high = revision;
        for entry in lines.places.values() {
            entry.output.notice(text.clone());
        }
    }

    #[cfg(test)]
    pub(crate) fn register(
        self: &Arc<Self>,
        account: AccountId,
        session: SessionId,
        restore: u64,
        place: Place,
        revisions: Revisions,
    ) -> Result<Registration, Refusal> {
        self.register_line(account, session, restore, place, revisions, false)
    }

    /// As [`Self::register`]; a line with `host` asked for words (D2, 4.10). It is judged,
    /// and its first word is queued after Ready under the same lock.
    pub(crate) fn register_line(
        self: &Arc<Self>,
        account: AccountId,
        session: SessionId,
        restore: u64,
        place: Place,
        revisions: Revisions,
        host: bool,
    ) -> Result<Registration, Refusal> {
        let mut state = self.state();
        let state = &mut *state;
        let accounts = &mut state.accounts;
        let device = place.device;
        let old = accounts.get(&account);
        if !old.is_some_and(|lines| lines.places.contains_key(&device))
            && (old.is_some_and(|lines| lines.places.len() >= MAX_PLACES)
                || accounts.values().map(|lines| lines.places.len()).sum::<usize>() >= self.cap)
        {
            return Err(Refusal::Busy { retry_after_seconds: None });
        }
        if old.is_some_and(|lines| lines.places.values().any(|entry| entry.key.place == place.place)) {
            return Err(Refusal::NotDealtWith);
        }
        let clock = self.clock;
        let parked = &mut state.parked;
        let lines = accounts.entry(account).or_insert_with(|| AccountLines {
            places: BTreeMap::new(),
            revisions: revisions.clone(),
            judge: parked.remove(&account),
            clock,
        });
        lines.revisions.record = lines.revisions.record.max(revisions.record);
        lines.revisions.queue = lines.revisions.queue.max(revisions.queue);
        lines.revisions.recent = lines.revisions.recent.max(revisions.recent);
        let key = LineKey { account, device, session, restore, place: place.place };
        let output = Arc::new(Mailbox::default());
        output.heard(Instant::now());
        let line = host.then(|| {
            state.next_line += 1;
            LineId(state.next_line)
        });
        let entry = Entry { key, place: place.clone(), output: output.clone(), host: line };
        if let Some(old) = lines.places.insert(device, entry) {
            old.output.stop(Stop::Replaced);
            lines.judge_closed(&old, Stop::Replaced);
        }
        // Ready and the roster are queued under the same lock as notices and forwarding.
        lines.publish_places(Some(device));
        if lines.current(key).is_none() {
            park_if_empty(accounts, &mut state.parked, account);
            return Err(Refusal::NotDealtWith);
        }
        if let Some(line) = line {
            // The first word goes into the slot after Ready (D2, 4.10).
            lines.judge(Happened::Opened { line, device, place: place.place });
        }
        Ok(Registration { registry: self.clone(), key, place, output, host })
    }

    fn close(&self, key: LineKey, stop: Stop) {
        let mut state = self.state();
        let state = &mut *state;
        let accounts = &mut state.accounts;
        let Some(lines) = accounts.get_mut(&key.account) else { return };
        if lines.current(key).is_none() {
            return;
        }
        lines.remove(key.device, stop);
        lines.publish_places(None);
        park_if_empty(accounts, &mut state.parked, key.account);
    }

    /// A report on a line (D2, 4.2). False if the line did not ask for words: the frame is
    /// one it may not send, and the line is closed as for a frame the server cannot read.
    fn report(&self, key: LineKey, sound: Sound) -> bool {
        let mut state = self.state();
        let Some(lines) = state.accounts.get_mut(&key.account) else { return true };
        let Some(entry) = lines.current(key) else { return true };
        let Some(line) = entry.host else { return false };
        let cited_at = entry.output.written(sound.heard).map(|at| lines.clock.at(at));
        lines.judge(Happened::Reported { line, sound, cited_at });
        true
    }

    /// Time passing for a judged line's account: the judge is called when something is due.
    fn tick(&self, key: LineKey) {
        let mut state = self.state();
        let Some(lines) = state.accounts.get_mut(&key.account) else { return };
        let now = lines.clock.at(Instant::now());
        if lines.judge.as_ref().and_then(Kept::due).is_some_and(|due| due <= now) {
            lines.judge(Happened::Tick);
        }
    }

    fn deliver(&self, sender: &Registration, peer: ToPeer) {
        let ToPeer { to, nonce, .. } = peer;
        let text = encode(ServerFrame::Peer(peer.forward(&sender.place)));
        let mut state = self.state();
        let state = &mut *state;
        let accounts = &mut state.accounts;
        let Some(lines) = accounts.get_mut(&sender.key.account) else { return };
        let Some(source) = lines.current(sender.key) else { return };
        let source = source.output.clone();
        let target = lines.places.values().find(|entry| entry.key.place == to);
        let mut stalled = None;
        let delivery = match (target, text) {
            (None, _) => Delivery::NotThere,
            (Some(target), Some(text)) => {
                if target.output.push(OutputKind::Other, text) {
                    return;
                }
                stalled = Some(target.key.device);
                Delivery::NotDelivered
            }
            (Some(_), None) => Delivery::NotDelivered,
        };
        let queued = encode(ServerFrame::Reply(Reply { to, nonce, delivery }))
            .is_some_and(|reply| source.push(OutputKind::Other, reply));
        let stalled_peer = stalled.filter(|device| *device != sender.key.device);
        if let Some(device) = stalled_peer {
            lines.remove(device, Stop::Stalled);
        }
        if !queued {
            lines.remove(sender.key.device, Stop::Stalled);
        }
        if stalled_peer.is_some() || !queued {
            lines.publish_places(None);
        }
        park_if_empty(accounts, &mut state.parked, sender.key.account);
    }

    fn heartbeat(&self, key: LineKey) -> bool {
        let Some(text) = encode(ServerFrame::Heartbeat {}) else { return false };
        let state = self.state();
        state.accounts.get(&key.account).and_then(|lines| lines.current(key))
            .is_some_and(|entry| entry.output.push(OutputKind::Other, text))
    }

    fn count_input(&self, key: LineKey, now: Instant) -> bool {
        let mut state = self.state();
        if !state.accounts.get(&key.account).is_some_and(|lines| lines.current(key).is_some()) {
            return false;
        }
        if state.prune_rates_at.is_none_or(|at| now >= at) {
            state.rates.retain(|_, times| times.back().is_some_and(|last| now.duration_since(*last) < RATE_WINDOW));
            state.prune_rates_at = Some(now + RATE_WINDOW);
        }
        let identity = (key.account, key.device);
        if state.rates.len() == RATE_DEVICES_MAX && !state.rates.contains_key(&identity) {
            return false;
        }
        let times = state.rates.entry(identity).or_default();
        while times.front().is_some_and(|old| now.duration_since(*old) >= RATE_WINDOW) {
            times.pop_front();
        }
        if times.len() == MAX_MESSAGES_PER_SECOND {
            return false;
        }
        times.push_back(now);
        true
    }

    /// The keeper calls this at its first session fence, before its SQLite rows can lag
    /// the store kept apart. Register also runs in that writer's turn.
    pub(crate) fn fence(&self, effects: &Effects) -> SessionFence {
        let mut state = self.state();
        let state_ = &mut *state;
        let accounts = &mut state_.accounts;
        let parked = &mut state_.parked;
        let mut fence = SessionFence::default();
        for update in &effects.updates {
            let state = &update.apart_first.account;
            let Some(lines) = accounts.get_mut(&state.id) else { continue };
            let mut changed = false;
            let mut ended = Vec::new();
            lines.places.retain(|device, entry| {
                let permit = update.apart_first.devices.get(device).and_then(|row| row.permit.as_ref());
                let kept = update.data.devices.get(device).and_then(|row| row.session.as_ref());
                let reason = if entry.key.restore != state.restore {
                    End::DataPutBack
                } else if state.status != Status::On || state.password_reset_required
                    || !permit.is_some_and(|permit| permit.id == entry.key.session)
                    || !kept.is_some_and(|session| session.id == entry.key.session && session.kind == SessionKind::App)
                {
                    End::SessionEnded
                } else {
                    return true;
                };
                entry.output.discard();
                fence.endings.push((entry.output.clone(), reason));
                ended.extend(entry.host.map(|line| (line, entry.output.last_heard())));
                changed = true;
                false
            });
            for (line, heard) in ended {
                lines.judge_line_closed(line, Stop::Ended(End::SessionEnded), heard);
            }
            if changed {
                lines.publish_places(None);
            }
            park_if_empty(accounts, parked, state.id);
        }
        fence
    }

    pub(crate) fn restore(&self) {
        let mut state = self.state();
        let state = &mut *state;
        state.rates.clear();
        for (account, mut lines) in state.accounts.drain() {
            let places = std::mem::take(&mut lines.places);
            for entry in places.values() {
                entry.output.stop(Stop::Ended(End::DataPutBack));
                lines.judge_closed(entry, Stop::Ended(End::DataPutBack));
            }
            if let Some(judge) = lines.judge {
                state.parked.insert(account, judge);
            }
        }
    }
}

/// An account with no line left keeps its judge's record, parked, for the epoch.
fn park_if_empty(accounts: &mut HashMap<AccountId, AccountLines>, parked: &mut HashMap<AccountId, Kept>, account: AccountId) {
    if accounts.get(&account).is_some_and(|lines| lines.places.is_empty())
        && let Some(lines) = accounts.remove(&account)
        && let Some(judge) = lines.judge
    {
        parked.insert(account, judge);
    }
}

impl AccountLines {
    fn current(&self, key: LineKey) -> Option<&Entry> {
        self.places.get(&key.device).filter(|entry| entry.key == key)
    }

    fn remove(&mut self, device: DeviceId, reason: Stop) {
        if let Some(entry) = self.places.remove(&device) {
            entry.output.stop(reason);
            self.judge_closed(&entry, reason);
        }
    }

    fn keep_places(&mut self, opening: Option<DeviceId>, mut keep: impl FnMut(&Mailbox) -> bool) -> bool {
        let before = self.places.len();
        let mut stalled = Vec::new();
        self.places.retain(|device, entry| {
            if Some(*device) == opening || keep(&entry.output) {
                return true;
            }
            entry.output.stop(Stop::Stalled);
            stalled.extend(entry.host.map(|line| (line, entry.output.last_heard())));
            false
        });
        for (line, heard) in stalled {
            self.judge_line_closed(line, Stop::Stalled, heard);
        }
        self.places.len() == before
    }

    fn judge_closed(&mut self, entry: &Entry, reason: Stop) {
        if let Some(line) = entry.host {
            self.judge_line_closed(line, reason, entry.output.last_heard());
        }
    }

    fn judge_line_closed(&mut self, line: LineId, reason: Stop, heard: Option<Instant>) {
        let heard_at = heard.map_or(Time::MIN, |at| self.clock.at(at));
        self.judge(Happened::Closed { line, cause: reason.cause(), heard_at });
    }

    /// Call the judge for this account, then put each word it makes in its line's slot.
    fn judge(&mut self, happened: Happened) {
        let now = self.clock.at(Instant::now());
        let kept = self.judge.take().unwrap_or_else(|| Kept::new(self.clock.epoch));
        let (kept, told) = host::judge(kept, happened, now);
        self.judge = Some(kept);
        for (line, word) in told.words {
            let Some(entry) = self.places.values().find(|entry| entry.host == Some(line)) else { continue };
            if let Some(text) = encode(ServerFrame::Host(word.clone())) {
                entry.output.word(word.n, text);
            }
        }
    }

    fn publish_places(&mut self, opening: Option<DeviceId>) {
        while !self.places.is_empty() {
            let roster = PlaceList::new(self.places.values().map(|entry| entry.place.clone()).collect())
                .and_then(|places| ServerFrame::Places(Places { places: places.clone() }).encode().map(|body| (places, body)));
            let Ok((places, roster)) = roster else {
                // There is no valid roster to publish for this account.
                self.keep_places(None, |_| false);
                return;
            };
            if !self.keep_places(opening, |output| output.fits(roster.bytes().len())) {
                continue;
            }
            let roster = Bytes::copy_from_slice(roster.bytes());
            // A completed write can queue a deferred FetchAll after the room check.
            // Send Ready only after every surviving peer accepts the roster.
            if !self.enqueue_roster(opening, roster) {
                continue;
            }
            if let Some(device) = opening
                && let Some(entry) = self.places.get(&device)
            {
                let ready = encode(ServerFrame::Ready(Ready {
                    place: entry.key.place,
                    places,
                    revisions: self.revisions.clone(),
                }));
                if !ready.is_some_and(|text| entry.output.push(OutputKind::Other, text)) {
                    self.remove(device, Stop::Stalled);
                    continue;
                }
            }
            break;
        }
    }

    fn enqueue_roster(&mut self, opening: Option<DeviceId>, text: Bytes) -> bool {
        self.keep_places(opening, |output| output.push(OutputKind::Other, text.clone()))
    }
}
