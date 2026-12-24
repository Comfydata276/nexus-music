//! Per-account device settings (§15.8). The store holds one version per key, including
//! explicit removals. A snapshot contains only confirmed settings; pending local intentions
//! live separately, survive snapshot replacement, and are sent in issue order.
use super::{
    account::{self, DeviceId, RequestHead},
    wire::{self, BadMessage, Fields, Value},
    write::{Numbered, Operation, Scope, Semantic},
};
use crate::{notes::KEEP_REMOVED, time::CLOCK_SLACK};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::num::NonZeroU64;

mod device;
mod pages;
mod recent;
pub use device::*;
pub use pages::*;
pub use recent::*;

/// A song's dates in a playlist name both, so an item can hold two ids.
pub const MAX_ITEM_BYTES: usize = 2 * crate::ids::LONGEST + 2 * 1024;
pub const MAX_ITEMS: usize = 20_000;
pub const PAGE_ROWS: usize = 500;
/// What the rows of one page come to at most. A page ends at the row before.
pub const PAGE_BYTES: usize = wire::BODY_MAX_BYTES - 16 * 1024;
pub const WRITE_BYTES: usize = MAX_ITEM_BYTES + 3 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    Pin(String),
    Theme,
    List(String),
    Dates(String, String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Item {
    Pin {
        key: String,
        // Missing is malformed. Only explicit null removes a pin.
        #[serde(deserialize_with = "Option::deserialize")]
        rank: Option<u32>,
    },
    Theme {
        name: String,
    },
    List {
        key: String,
        shuffle: bool,
        sort: u32,
        descending: bool,
        sort_chosen: bool,
    },
    Dates {
        playlist: String,
        song: String,
        dates: Vec<i64>,
    },
}

impl Item {
    pub fn key(&self) -> Key {
        match self {
            Self::Pin { key, .. } => Key::Pin(key.clone()),
            Self::Theme { .. } => Key::Theme,
            Self::List { key, .. } => Key::List(key.clone()),
            Self::Dates { playlist, song, .. } => Key::Dates(playlist.clone(), song.clone()),
        }
    }
    pub fn gone(&self) -> bool {
        matches!(self, Self::Pin { rank: None, .. }) || matches!(self, Self::Dates { dates, .. } if dates.is_empty())
    }
    fn removable(&self) -> bool {
        matches!(self, Self::Pin { .. } | Self::Dates { .. })
    }
    fn validate(&self) -> Result<(), BadMessage> {
        let name = |s: &str| {
            if s.len() > MAX_ITEM_BYTES {
                Err(BadMessage::TooLarge)
            } else if s.trim().is_empty() || s.chars().any(char::is_control) {
                Err(BadMessage::Form)
            } else {
                Ok(())
            }
        };
        match self {
            Self::Pin { key, .. } | Self::List { key, .. } => name(key),
            Self::Theme { name: theme } => name(theme),
            Self::Dates { playlist, song, dates } => {
                name(playlist)?;
                name(song)?;
                if dates.len() > MAX_ITEM_BYTES / 2 {
                    return Err(BadMessage::TooLarge);
                }
                // Occurrence order is semantic. Clocks can move backwards between additions.
                if dates.iter().any(|n| *n < 0) {
                    return Err(BadMessage::Form);
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Edit {
    changed_at: i64,
    item: Item,
    // Compare a numbered recovery with the same device's original place in this
    // second. This precondition belongs to the request identity, never to a stored row.
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_of: Option<NonZeroU64>,
}

impl Edit {
    pub fn new(changed_at: i64, item: Item) -> Result<Self, BadMessage> {
        if changed_at <= 0 {
            return Err(BadMessage::Form);
        }
        item.validate()?;
        let edit = Self {
            changed_at,
            item,
            retry_of: None,
        };
        if edit.canonical()?.len() > MAX_ITEM_BYTES {
            return Err(BadMessage::TooLarge);
        }
        Ok(edit)
    }
    fn version(&self, scope: Scope, number: NonZeroU64) -> Version {
        Version {
            edit: Self {
                retry_of: None,
                ..self.clone()
            },
            device: scope.device,
            restore: scope.restore,
            number,
        }
    }

    /// A lost original may already have been overtaken by this device's own edit in
    /// the same second. A new transport number must not turn that older intent into a win.
    fn overtaken_retry(&self, scope: Scope, actual: &Version) -> bool {
        self.retry_of.is_some_and(|original| {
            actual.number > original || (actual.number == original && actual.edit.item == self.item)
        }) && (self.changed_at, scope.device, scope.restore) == (actual.edit.changed_at, actual.device, actual.restore)
    }

    fn settled_by(&self, scope: Scope, issued: &Version, actual: &Version) -> Result<bool, BadMessage> {
        let newer = winner(issued, actual)? == actual;
        Ok(newer || self.overtaken_retry(scope, actual))
    }

    pub fn changed_at(&self) -> i64 {
        self.changed_at
    }
    pub fn item(&self) -> &Item {
        &self.item
    }
}

impl Semantic for Edit {
    const OPERATION: Operation = Operation::Record;
    fn canonical(&self) -> Result<Vec<u8>, BadMessage> {
        serde_json::to_vec(self).map_err(|_| BadMessage::Form)
    }
}

// A local adapter may persist each immutable edit as its own bounded row.
impl wire::Message for Edit {
    // The optional precondition adds at most ,"retry_of": plus 20 digits.
    const MAX_BYTES: usize = MAX_ITEM_BYTES + 32;
}

impl Value for Edit {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            changed_at: i64,
            item: Item,
            retry_of: Option<NonZeroU64>,
        }
        let input: Input = wire::plain_json(raw.get())?;
        Ok(Self {
            retry_of: input.retry_of,
            ..Self::new(input.changed_at, input.item)?
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Version {
    pub edit: Edit,
    pub device: DeviceId,
    pub restore: u64,
    pub number: NonZeroU64,
}

impl Version {
    fn order(&self) -> (i64, DeviceId, u64, NonZeroU64) {
        (self.edit.changed_at, self.device, self.restore, self.number)
    }
}

impl Value for Version {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = Fields::read(raw)?;
        let edit: Edit = f.get("edit")?;
        if edit.retry_of.is_some() {
            return Err(BadMessage::Form);
        }
        Ok(Self {
            edit,
            device: f.get("device")?,
            restore: f.get("restore")?,
            number: NonZeroU64::new(f.get("number")?).ok_or(BadMessage::Form)?,
        })
    }
}

/// Only comparable versions of the *same* item are meaningful. Equal orders can arise
/// only from the identical numbered write; fail closed on corrupted/inconsistent history.
pub fn winner<'a>(a: &'a Version, b: &'a Version) -> Result<&'a Version, BadMessage> {
    if a.edit.item.key() != b.edit.item.key() || (a.order() == b.order() && a != b) {
        return Err(BadMessage::Form);
    }
    Ok(if a.order() >= b.order() { a } else { b })
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct WriteRequest {
    pub head: RequestHead,
    pub write: Numbered<Edit>,
    pub sent_at: i64,
}

impl Value for WriteRequest {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = Fields::read(raw)?;
        Ok(Self {
            head: f.get("head")?,
            write: f.get("write")?,
            sent_at: wire::plain_json(f.0.get("sent_at").ok_or(BadMessage::Form)?.get())?,
        })
    }
    fn check(&self) -> Result<(), BadMessage> {
        if self.head.restore != self.write.scope.restore
            || self.write.payload.retry_of.is_some_and(|n| n >= self.write.number)
        {
            Err(BadMessage::Form)
        } else {
            Ok(())
        }
    }
}
impl wire::Message for WriteRequest {
    const MAX_BYTES: usize = WRITE_BYTES;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refused {
    Clock,
    FutureEdit,
    AccountFull,
    BeforeHorizon,
    ConflictingReuse,
    TooOld,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Winner(Version),
    Refused(Refused),
}

impl Value for Outcome {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        match Fields::read(raw)?.select(&["winner", "refused"])? {
            ("winner", raw) => Ok(Self::Winner(Version::read(raw)?)),
            (_, raw) => Ok(Self::Refused(wire::plain_json(raw.get())?)),
        }
    }
}

/// The transaction stores this result. The network puts it in the usual stamped Reply.
/// Compare number, authenticated scope and the winning key before retiring an edit.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct WriteAnswer {
    pub identity: super::write::Identity,
    /// Committed high-water of this authenticated device stream at decision time.
    pub floor: u64,
    /// The account's record watermark when this outcome was first committed.
    pub revision: u64,
    pub outcome: Outcome,
}

impl Value for WriteAnswer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = Fields::read(raw)?;
        Ok(Self {
            identity: f.get("identity")?,
            floor: f.get("floor")?,
            revision: f.get("revision")?,
            outcome: f.get("outcome")?,
        })
    }
}
impl wire::Message for WriteAnswer {
    const MAX_BYTES: usize = MAX_ITEM_BYTES + 1024;
}

impl account::ReplyResult for WriteAnswer {
    fn agrees(&self, receipt: &account::Receipt) -> bool {
        let s = self.identity.scope;
        self.floor >= self.identity.number.get()
            && self.identity.operation == Operation::Record
            && s.backend == receipt.stamp.backend
            && s.account == receipt.stamp.account
            && s.restore == receipt.stamp.restore
            && (self.revision > 0 || matches!(self.outcome, Outcome::Refused(_)))
    }
}

/// Durable account-wide deletion bounds advanced in the same transaction as purging a
/// tombstone. Keep the maximum even after the last row disappears or the clock goes back.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Horizon {
    pub revision: u64,
    pub changed_at: i64,
}

impl Horizon {
    /// Allocate a fresh account revision for the purge (one may cover a whole batch).
    /// Even a device which already saw the tombstone must drop the removed row.
    pub fn purged(&mut self, row: &Row, purge_revision: u64) -> Result<(), BadMessage> {
        if !row.version.edit.item.gone() || purge_revision <= row.revision.get() {
            return Err(BadMessage::Form);
        }
        self.revision = self.revision.max(purge_revision);
        self.changed_at = self.changed_at.max(row.version.edit.changed_at);
        Ok(())
    }
}

pub fn expires(version: &Version, recorded_at: i64, now: i64) -> bool {
    version.edit.item.gone() && now.saturating_sub(recorded_at) >= KEEP_REMOVED
}

#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub outcome: Outcome,
    pub store_winner: bool,
}

/// Only on write::Decision::New. Allocate a record revision iff store_winner is true;
/// store *every* terminal answer with its floor, including refusals and losing edits.
pub fn change(
    request: &WriteRequest,
    now: i64,
    current: Option<&Version>,
    count: usize,
    horizon: Horizon,
) -> Result<Change, BadMessage> {
    request.check()?;
    let edit = &request.write.payload;
    let refused = |why| {
        Ok(Change {
            outcome: Outcome::Refused(why),
            store_winner: false,
        })
    };
    if now.abs_diff(request.sent_at) > CLOCK_SLACK as u64 {
        return refused(Refused::Clock);
    }
    if edit.changed_at > now.saturating_add(CLOCK_SLACK) {
        return refused(Refused::FutureEdit);
    }
    let next = edit.version(request.write.scope, request.write.number);
    if let Some(current) = current {
        if edit.settled_by(request.write.scope, &next, current)? {
            return Ok(Change {
                outcome: Outcome::Winner(current.clone()),
                store_winner: false,
            });
        }
    } else {
        if edit.item.removable() && edit.changed_at <= horizon.changed_at {
            return refused(Refused::BeforeHorizon);
        }
        if count >= MAX_ITEMS {
            return refused(Refused::AccountFull);
        }
    }
    Ok(Change {
        outcome: Outcome::Winner(next),
        store_winner: true,
    })
}

/// Display order is independent of delivery order, including simultaneous reorders
/// which leave two pins at the same rank. Input is the visible winner for each key.
pub fn pin_order<'a>(items: impl IntoIterator<Item = &'a Item>) -> Vec<&'a str> {
    let mut pins: Vec<_> = items
        .into_iter()
        .filter_map(|item| match item {
            Item::Pin { key, rank: Some(rank) } => Some((*rank, key.as_str())),
            _ => None,
        })
        .collect();
    pins.sort_unstable();
    pins.into_iter().map(|(_, key)| key).collect()
}

#[cfg(test)]
mod tests;
