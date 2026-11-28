//! Ephemeral steering places, scoped to one account and one session.

mod mailbox;
pub(crate) mod socket;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

use axum::body::Bytes;
use nexus_core::nexus::account::{AccountId, DeviceId, Refusal, SessionId};
use nexus_core::nexus::kept::{Effects, SessionKind, Status};
use nexus_core::nexus::line::{
    Delivery, End, Kind, MAX_LINES, MAX_MESSAGES_PER_SECOND, MAX_PLACES, Notice, Place, PlaceId, PlaceList, Places,
    Ready, Reply, Revisions, ServerFrame, ToPeer,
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
    state: Mutex<State>,
}

pub(crate) type RegistrySlot = Arc<OnceLock<Arc<Registry>>>;

#[derive(Default)]
struct State {
    accounts: HashMap<AccountId, AccountLines>,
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
}

struct Entry {
    key: LineKey,
    place: Place,
    output: Arc<Mailbox>,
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
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.registry.close(self.key);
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
            output.ended(Stop::Silent);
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
        Self { cap, state: Mutex::default() }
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

    pub(crate) fn register(
        self: &Arc<Self>,
        account: AccountId,
        session: SessionId,
        restore: u64,
        place: Place,
        revisions: Revisions,
    ) -> Result<Registration, Refusal> {
        let mut state = self.state();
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
        let lines = accounts.entry(account).or_insert_with(|| AccountLines {
            places: BTreeMap::new(),
            revisions: revisions.clone(),
        });
        lines.revisions.record = lines.revisions.record.max(revisions.record);
        lines.revisions.queue = lines.revisions.queue.max(revisions.queue);
        lines.revisions.recent = lines.revisions.recent.max(revisions.recent);
        let key = LineKey { account, device, session, restore, place: place.place };
        let output = Arc::new(Mailbox::default());
        let entry = Entry { key, place: place.clone(), output: output.clone() };
        if let Some(old) = lines.places.insert(device, entry) {
            old.output.stop(Stop::Silent);
        }
        // Ready and the roster are queued under the same lock as notices and forwarding.
        lines.publish_places(Some(device));
        if lines.current(key).is_none() {
            if lines.places.is_empty() {
                accounts.remove(&account);
            }
            return Err(Refusal::NotDealtWith);
        }
        Ok(Registration { registry: self.clone(), key, place, output })
    }

    fn close(&self, key: LineKey) {
        let mut state = self.state();
        let accounts = &mut state.accounts;
        let Some(lines) = accounts.get_mut(&key.account) else { return };
        if lines.current(key).is_none() {
            return;
        }
        lines.remove(key.device, Stop::Silent);
        lines.publish_places(None);
        if lines.places.is_empty() {
            accounts.remove(&key.account);
        }
    }

    fn deliver(&self, sender: &Registration, peer: ToPeer) {
        let ToPeer { to, nonce, .. } = peer;
        let text = encode(ServerFrame::Peer(peer.forward(&sender.place)));
        let mut state = self.state();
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
            lines.remove(device, Stop::Silent);
        }
        if !queued {
            lines.remove(sender.key.device, Stop::Silent);
        }
        if stalled_peer.is_some() || !queued {
            lines.publish_places(None);
        }
        if lines.places.is_empty() {
            accounts.remove(&sender.key.account);
        }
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
        let accounts = &mut state.accounts;
        let mut fence = SessionFence::default();
        for update in &effects.updates {
            let state = &update.apart_first.account;
            let Some(lines) = accounts.get_mut(&state.id) else { continue };
            let mut changed = false;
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
                changed = true;
                false
            });
            if changed {
                lines.publish_places(None);
            }
            if lines.places.is_empty() {
                accounts.remove(&state.id);
            }
        }
        fence
    }

    pub(crate) fn restore(&self) {
        let mut state = self.state();
        state.rates.clear();
        for (_, lines) in state.accounts.drain() {
            for entry in lines.places.values() {
                entry.output.stop(Stop::Ended(End::DataPutBack));
            }
        }
    }
}

impl AccountLines {
    fn current(&self, key: LineKey) -> Option<&Entry> {
        self.places.get(&key.device).filter(|entry| entry.key == key)
    }

    fn remove(&mut self, device: DeviceId, reason: Stop) {
        if let Some(entry) = self.places.remove(&device) {
            entry.output.stop(reason);
        }
    }

    fn keep_places(&mut self, opening: Option<DeviceId>, mut keep: impl FnMut(&Mailbox) -> bool) -> bool {
        let before = self.places.len();
        self.places.retain(|device, entry| {
            if Some(*device) == opening || keep(&entry.output) {
                return true;
            }
            entry.output.stop(Stop::Silent);
            false
        });
        self.places.len() == before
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
                    self.remove(device, Stop::Silent);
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
