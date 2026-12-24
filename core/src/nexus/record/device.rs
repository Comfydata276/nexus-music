//! The storage adapter commits the seed mark and edits together and persists all outbox
//! transitions with the shared number stream. Local profile adoption precedes bootstrap.
use super::*;
use crate::{
    nexus::write::{IssueError, Stream},
    notes::Notes,
    step::{Change as LegacyChange, Choices, onto},
    sync::Shared,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Belongs to the adopted account/device profile across sessions and restore numbers.
/// An app that stores one writes it anew when [`Outbox::carry`] takes the profile to
/// another device number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SeedMark {
    #[serde(serialize_with = "wire::write_backend")]
    pub backend: crate::nexus::proto::BackendId,
    pub account: account::AccountId,
    pub device: DeviceId,
}
impl From<Scope> for SeedMark {
    fn from(s: Scope) -> Self {
        Self {
            backend: s.backend,
            account: s.account,
            device: s.device,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SeedError {
    WrongScope,
    Invalid(BadMessage),
    TooMany,
    DuplicateKey,
}

impl SeedError {
    pub fn words(&self) -> &'static str {
        match self {
            Self::TooMany => "This PC has more choices than the shared record can keep.",
            Self::Invalid(BadMessage::TooLarge) => "One choice on this PC is too large for the shared record.",
            Self::DuplicateKey => "This PC has a duplicate choice the shared record can't keep.",
            Self::WrongScope | Self::Invalid(_) => "This PC has choices the shared record can't use.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Outbox {
    scope: Scope,
    pending: VecDeque<Edit>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Disposition {
    Confirmed,
    /// The edit is still first. Wait for a corrected clock before reserving again.
    WaitForClock,
    /// The matched refusal burned the old number. Keep this same FIFO head until resolved.
    ReserveAgain,
    /// Persist this local choice separately, display the reason and reconcile. Never
    /// auto-reissue a burned number or turn an old seed into a new user edit.
    Hold {
        edit: Edit,
        reason: Refused,
    },
}

/// Proven adoption of a released music login by a Nexus profile. Omit when ambiguous.
pub struct AdoptedLogin<'a> {
    pub owner: SeedMark,
    pub tag: &'a str,
}

/// The released apps keep a dated agreement and ordered, account-tagged local intentions.
pub struct LocalSeed<'a> {
    pub agreed_owner: Option<SeedMark>,
    pub added_owner: Option<SeedMark>,
    pub choices: &'a Choices,
    pub added: &'a Notes,
    /// Exact released address/user key of the adopted music login.
    pub legacy_account: Option<AdoptedLogin<'a>>,
    pub now: i64,
}

impl Outbox {
    pub fn new(scope: Scope) -> Self {
        Self::restore(scope, VecDeque::new())
    }
    pub fn restore(scope: Scope, pending: VecDeque<Edit>) -> Self {
        Self { scope, pending }
    }
    pub fn scope(&self) -> Scope {
        self.scope
    }
    /// Rebind only the FIFO intentions to a verified later restore of this profile, or to a
    /// new device number of the same account: this device lost the secret its number was found
    /// by, or the server lost the number. The number says nothing of whose the choices are:
    /// that is the account's to say. Each keeps its item and its date, and a later one
    /// made anywhere wins as always; one the server had under the old number is stored once
    /// more, the same. Open the shared Stream for new_scope and [`Replica::reset`] to it; old
    /// reservations no longer authorize a send.
    pub fn carry(&mut self, new_scope: Scope) -> Result<(), BadMessage> {
        let whose = |scope: Scope| (scope.backend, scope.account);
        if whose(self.scope) != whose(new_scope) || new_scope.restore < self.scope.restore {
            return Err(BadMessage::Form);
        }
        if new_scope != self.scope {
            for edit in &mut self.pending {
                edit.retry_of = None;
            }
            self.scope = new_scope;
        }
        Ok(())
    }
    pub fn pending(&self) -> &VecDeque<Edit> {
        &self.pending
    }
    pub fn push(&mut self, edit: Edit) {
        self.pending.push_back(edit);
    }

    /// The caller reads the mark by backend/account/device and writes the returned mark
    /// and outbox atomically. Off or no adopted local profile leaves bootstrap available.
    /// Errors change nothing; the caller retains the local profile and reports the issue.
    pub fn bootstrap(
        &mut self,
        mark: Option<SeedMark>,
        enabled: bool,
        local: Option<LocalSeed<'_>>,
    ) -> Result<Option<SeedMark>, SeedError> {
        let owner = SeedMark::from(self.scope);
        if let Some(mark) = mark {
            return if mark == owner {
                Ok(None)
            } else {
                Err(SeedError::WrongScope)
            };
        }
        let Some(local) = local.filter(|_| enabled) else {
            return Ok(None);
        };
        let mut seeds = std::collections::BTreeMap::new();
        let mut add = |at: i64, item: Item| {
            let edit = Edit::new(at, item).map_err(SeedError::Invalid)?;
            if seeds.insert(edit.item.key(), edit).is_some() {
                return Err(SeedError::DuplicateKey);
            }
            if seeds.len() > MAX_ITEMS {
                return Err(SeedError::TooMany);
            }
            Ok(())
        };
        let login = local
            .legacy_account
            .filter(|login| login.owner == owner && !login.tag.is_empty());
        let waiting: Vec<_> = local
            .choices
            .waiting
            .iter()
            .filter(|w| login.as_ref().is_some_and(|login| w.account == login.tag))
            .collect();
        if local.agreed_owner != Some(owner) && local.added_owner != Some(owner) && waiting.is_empty() {
            return Ok(None);
        }
        let base = if local.agreed_owner == Some(owner) {
            let a = &local.choices.agreed;
            Shared {
                pins: a.pins.clone(),
                pins_at: a.pins_at,
                theme: a.theme.clone(),
                theme_at: a.theme_at,
                lists: a.lists.clone(),
                ..Shared::default()
            }
        } else {
            Shared::default()
        };
        let choices = onto(&base, &waiting, local.now);

        // Keep an untouched pin's old date AND rank, even if an earlier pin was removed.
        // New/re-pinned items go after those ranks; consecutive ranks are unnecessary.
        let mut pins = BTreeMap::new();
        let mut next = 0u32;
        for key in &base.pins {
            if pins.insert(key.as_str(), (Some(next), base.pins_at)).is_some() {
                return Err(SeedError::DuplicateKey);
            }
            next = next.checked_add(1).ok_or(SeedError::TooMany)?;
        }
        let at = local.now.max(base.pins_at.saturating_add(1));
        for w in waiting {
            match &w.change {
                LegacyChange::Pin(key) if !pins.get(key.as_str()).is_some_and(|(rank, _)| rank.is_some()) => {
                    pins.insert(key, (Some(next), at));
                    next = next.checked_add(1).ok_or(SeedError::TooMany)?;
                }
                LegacyChange::Unpin(key) => {
                    pins.insert(key, (None, at));
                }
                _ => {}
            }
        }
        for (key, (rank, at)) in pins {
            if at > 0 {
                add(
                    at,
                    Item::Pin {
                        key: key.to_owned(),
                        rank,
                    },
                )?;
            }
        }
        if choices.theme_at > 0 {
            add(choices.theme_at, Item::Theme { name: choices.theme })?;
        }
        for (key, p) in choices.lists.iter().filter(|(_, p)| p.at > 0) {
            add(
                p.at,
                Item::List {
                    key: key.clone(),
                    shuffle: p.shuffle,
                    sort: p.sort.try_into().map_err(|_| SeedError::Invalid(BadMessage::Form))?,
                    descending: p.descending,
                    sort_chosen: p.sort_chosen,
                },
            )?;
        }
        if local.added_owner == Some(owner) {
            for (playlist, notes) in local.added {
                for (song, note) in notes.iter().filter(|(_, n)| n.at > 0) {
                    if note.times.len() > MAX_ITEM_BYTES / 2 {
                        return Err(SeedError::Invalid(BadMessage::TooLarge));
                    }
                    add(
                        note.at,
                        Item::Dates {
                            playlist: playlist.clone(),
                            song: song.clone(),
                            dates: note.times.clone(),
                        },
                    )?;
                }
            }
        }
        let already_pending: BTreeSet<_> = self.pending.iter().map(|e| e.item.key()).collect();
        self.pending.extend(
            seeds
                .into_iter()
                .filter_map(|(k, e)| (!already_pending.contains(&k)).then_some(e)),
        );
        Ok(Some(owner))
    }

    /// Persist the returned reservation before handing any bytes to a transport. Call
    /// only at an eligible send opportunity. Unanswered head recovers its exact number.
    pub fn prepare(&self, stream: &mut Stream) -> Result<Option<Numbered<Edit>>, IssueError> {
        if self.scope != stream.scope() {
            return Err(IssueError::Occupied);
        }
        self.pending.front().map(|e| stream.reserve(e.clone())).transpose()
    }

    /// Call after validating the account stamp and the live app generation. Never apply an
    /// answer for another number, item, account or restore. The caller persists the result
    /// (including Hold) with the confirmed replica, outbox and stream in one transaction.
    pub fn finish(
        &mut self,
        stream: &mut Stream,
        replica: &mut Replica,
        answer: WriteAnswer,
    ) -> Result<Disposition, BadMessage> {
        let head = self.pending.front_mut().ok_or(BadMessage::Form)?;
        let reserved = Numbered {
            scope: self.scope,
            number: answer.identity.number,
            payload: head.clone(),
        };
        let identity = reserved.identity()?;
        if answer.floor < identity.number.get()
            || replica.scope() != self.scope
            || answer.identity != identity
            || stream.unresolved() != Some(identity)
        {
            return Err(BadMessage::Form);
        }
        let disposition = match answer.outcome {
            Outcome::Winner(actual) => {
                let issued = head.version(self.scope, answer.identity.number);
                if answer.revision == 0 || !head.settled_by(self.scope, &issued, &actual)? {
                    return Err(BadMessage::Form);
                }
                replica.acknowledge(answer.revision, actual);
                Disposition::Confirmed
            }
            Outcome::Refused(Refused::Clock) => Disposition::WaitForClock,
            Outcome::Refused(Refused::TooOld | Refused::ConflictingReuse) => Disposition::ReserveAgain,
            Outcome::Refused(reason) => Disposition::Hold {
                edit: head.clone(),
                reason,
            },
        };
        stream.retire(identity);
        match disposition {
            Disposition::ReserveAgain => {
                stream.skip_past(answer.floor).map_err(|_| BadMessage::Form)?;
                head.retry_of.get_or_insert(identity.number);
            }
            Disposition::WaitForClock => {}
            _ => {
                self.pending.pop_front();
            }
        }
        Ok(disposition)
    }

    /// The visible record, with local intentions layered on the checked replica.
    pub fn visible_edits<'a>(&'a self, replica: &'a Replica) -> Vec<&'a Edit> {
        let mut pending = BTreeMap::<Key, &Edit>::new();
        for edit in &self.pending {
            let key = edit.item.key();
            if pending.get(&key).is_none_or(|prior| prior.changed_at <= edit.changed_at) {
                pending.insert(key, edit);
            }
        }
        let mut resolved: BTreeMap<_, _> = replica.items.iter().map(|(key, value)| (key.clone(), &value.edit)).collect();
        for (key, edit) in pending {
            if self.overlays(edit, replica.items.get(&key)) {
                resolved.insert(key, edit);
            }
        }
        resolved.into_values().collect()
    }

    /// Convert one app choice using the visible list fields and pin order at
    /// the press. The other fields of a list travel with the chosen field.
    pub fn choice(&self, replica: &Replica, change: LegacyChange, at: i64) -> Result<Option<Edit>, BadMessage> {
        let list = |key: &str| {
            let key = Key::List(key.to_owned());
            match self.visible(&key, replica.items.get(&key)) {
                Some(Item::List { shuffle, sort, descending, sort_chosen, .. }) => (*shuffle, *sort, *descending, *sort_chosen),
                _ => (false, 0, false, false),
            }
        };
        let item = match change {
            LegacyChange::Pin(key) => {
                let current = Key::Pin(key.clone());
                if matches!(self.visible(&current, replica.items.get(&current)), Some(Item::Pin { rank: Some(_), .. })) {
                    return Ok(None);
                }
                let rank = self.visible_edits(replica).into_iter().filter_map(|edit| match edit.item() {
                    Item::Pin { rank, .. } => *rank,
                    _ => None,
                }).max().map_or(Some(0), |rank| rank.checked_add(1)).ok_or(BadMessage::Form)?;
                Item::Pin { key, rank: Some(rank) }
            }
            LegacyChange::Unpin(key) => Item::Pin { key, rank: None },
            LegacyChange::Theme(name) => Item::Theme { name },
            LegacyChange::Shuffle { key, on } => {
                let (_, sort, descending, sort_chosen) = list(&key);
                Item::List { key, shuffle: on, sort, descending, sort_chosen }
            }
            LegacyChange::Sort { key, sort, descending } => {
                let (shuffle, _, _, _) = list(&key);
                Item::List { key, shuffle, sort: sort.try_into().map_err(|_| BadMessage::Form)?, descending, sort_chosen: true }
            }
            LegacyChange::Usual { key } => Item::List { key, shuffle: false, sort: 0, descending: false, sort_chosen: false },
        };
        let key = item.key();
        let prior = self.visible_edit(&key, replica.items.get(&key));
        if prior.is_some_and(|edit| edit.item == item) {
            return Ok(None);
        }
        // A later press on this PC wins its same-second tie by sequence.
        let at = prior.map_or(at, |p| at.max(p.changed_at));
        Edit::new(at, item).map(Some)
    }

    /// Overlay only actual pending edits. For a same-device/same-second tie the remaining
    /// local intents are later in issue order. A strictly newer confirmed winner remains
    /// visible; its arrival alone never acknowledges or removes an edit.
    pub fn visible<'a>(&'a self, key: &Key, confirmed: Option<&'a Version>) -> Option<&'a Item> {
        self.visible_edit(key, confirmed).map(|edit| &edit.item)
    }

    fn visible_edit<'a>(&'a self, key: &Key, confirmed: Option<&'a Version>) -> Option<&'a Edit> {
        let pending = self
            .pending
            .iter()
            .filter(|e| &e.item.key() == key)
            .max_by_key(|e| e.changed_at);
        if let Some(edit) = pending.filter(|edit| self.overlays(edit, confirmed)) {
            return Some(edit);
        }
        confirmed.map(|seen| &seen.edit)
    }

    fn overlays(&self, edit: &Edit, confirmed: Option<&Version>) -> bool {
        confirmed.is_none_or(|seen| {
            (edit.changed_at, self.scope.device, self.scope.restore)
                >= (seen.edit.changed_at, seen.device, seen.restore)
                && !edit.overtaken_retry(self.scope, seen)
        })
    }
}
