//! One durable writer per backend/account/device/restore, shared by record and queue.
//! The caller persists a reservation and its immutable input before sending. On the server,
//! read the floor and receipt under the same transaction as the mutation and terminal answer.
//! A request without an answer remains unresolved. An abandoned queue capture burns its number.
use super::{
    account::{AccountId, DeviceId},
    proto::BackendId,
    wire::{self, BadMessage, Fields, Value},
};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::num::NonZeroU64;

pub const RECEIPT_SECONDS: u64 = 30 * 24 * 60 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Scope {
    #[serde(serialize_with = "wire::write_backend")]
    pub backend: BackendId,
    pub account: AccountId,
    pub device: DeviceId,
    pub restore: u64,
}

impl Value for Scope {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = Fields::read(raw)?;
        Ok(Self {
            backend: f.get("backend")?,
            account: f.get("account")?,
            device: f.get("device")?,
            restore: f.get("restore")?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Record,
    Queue,
}

/// Canonical bytes are domain-specific, validated and independent of the HTTP envelope.
/// C14 supplies the queue capture. Each operation must have a single canonical spelling.
pub trait Semantic {
    const OPERATION: Operation;
    fn canonical(&self) -> Result<Vec<u8>, BadMessage>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Numbered<P> {
    pub scope: Scope,
    pub number: NonZeroU64,
    pub payload: P,
}

impl<P: Value> Value for Numbered<P> {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = Fields::read(raw)?;
        Ok(Self {
            scope: f.get("scope")?,
            number: NonZeroU64::new(f.get("number")?).ok_or(BadMessage::Form)?,
            payload: f.get("payload")?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub scope: Scope,
    pub number: NonZeroU64,
    pub operation: Operation,
    pub digest: [u8; 32],
}

impl Value for Identity {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = Fields::read(raw)?;
        Ok(Self {
            scope: f.get("scope")?,
            number: NonZeroU64::new(f.get("number")?).ok_or(BadMessage::Form)?,
            operation: wire::plain_json(f.0.get("operation").ok_or(BadMessage::Form)?.get())?,
            digest: wire::plain_json(f.0.get("digest").ok_or(BadMessage::Form)?.get())?,
        })
    }
}

impl<P: Semantic> Numbered<P> {
    pub fn identity(&self) -> Result<Identity, BadMessage> {
        let bytes = self.payload.canonical()?;
        Ok(Identity {
            scope: self.scope,
            number: self.number,
            operation: P::OPERATION,
            digest: Sha256::digest(&bytes).into(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredReceipt<T> {
    pub identity: Identity,
    pub committed_at: u64,
    pub outcome: T,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision<'a, T> {
    New,
    Previous(&'a T),
    ConflictingReuse,
    TooOld,
}

/// S15 reads the floor for the *authenticated* scope, plus any receipt for precisely this
/// scope and number. Scope disagreement fails closed. Gaps are burned, never filled later.
pub fn decide<'a, T>(
    identity: &Identity,
    scope: Scope,
    floor: u64,
    saved: Option<&'a StoredReceipt<T>>,
    now: u64,
) -> Decision<'a, T> {
    if identity.scope != scope {
        return Decision::ConflictingReuse;
    }
    if let Some(saved) = saved {
        if now.saturating_sub(saved.committed_at) >= RECEIPT_SECONDS {
            return Decision::TooOld;
        }
        if saved.identity != *identity {
            return Decision::ConflictingReuse;
        }
        return Decision::Previous(&saved.outcome);
    }
    if identity.number.get() <= floor {
        Decision::TooOld
    } else {
        Decision::New
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Stream {
    scope: Scope,
    high: u64,
    unresolved: Option<Identity>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum IssueError {
    Occupied,
    Exhausted,
    BadPayload(BadMessage),
}

impl Value for Stream {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = Fields::read(raw)?;
        Self::restore(f.get("scope")?, f.get("high")?, f.get("unresolved")?).ok_or(BadMessage::Form)
    }
}
impl wire::Message for Stream {
    const MAX_BYTES: usize = 1024;
}

impl Stream {
    pub fn new(scope: Scope) -> Self {
        Self {
            scope,
            high: 0,
            unresolved: None,
        }
    }
    pub fn scope(&self) -> Scope {
        self.scope
    }
    pub fn high(&self) -> u64 {
        self.high
    }
    pub fn unresolved(&self) -> Option<Identity> {
        self.unresolved
    }

    /// Restore exactly the committed reservation, including when the response was lost.
    pub fn restore(scope: Scope, high: u64, unresolved: Option<Identity>) -> Option<Self> {
        if unresolved.is_some_and(|id| id.scope != scope || id.number.get() != high) {
            return None;
        }
        Some(Self {
            scope,
            high,
            unresolved,
        })
    }

    /// A matching outstanding payload recovers its original number after a crash.
    /// A different operation must wait or explicitly retire the outstanding capture.
    pub fn reserve<P: Semantic>(&mut self, payload: P) -> Result<Numbered<P>, IssueError> {
        let number = if let Some(id) = self.unresolved {
            id.number
        } else {
            self.high
                .checked_add(1)
                .and_then(NonZeroU64::new)
                .ok_or(IssueError::Exhausted)?
        };
        let write = Numbered {
            scope: self.scope,
            number,
            payload,
        };
        let id = write.identity().map_err(IssueError::BadPayload)?;
        if self.unresolved.is_some_and(|waiting| waiting != id) {
            return Err(IssueError::Occupied);
        }
        self.high = number.get();
        self.unresolved = Some(id);
        Ok(write)
    }

    /// After retiring a matched reservation, burn numbers through the authenticated
    /// server floor. A replayed or smaller floor can never rewind this device.
    pub fn skip_past(&mut self, floor: u64) -> Result<(), IssueError> {
        if floor > self.high && self.unresolved.is_some() {
            return Err(IssueError::Occupied);
        }
        self.high = self.high.max(floor);
        Ok(())
    }

    /// Finish only the matching reservation in the same local transaction as the domain
    /// disposition. For an explicit clock refusal retain the edit, then reserve anew.
    pub fn retire(&mut self, identity: Identity) -> bool {
        if self.unresolved != Some(identity) {
            return false;
        }
        self.unresolved = None;
        true
    }
}
