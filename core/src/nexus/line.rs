//! The account's live-line wire contract. Transport supplies complete text messages,
//! one head value per header, and the verified HTTPS origin. Core owns no socket.

use super::{
    account::{DeviceId, DeviceKind, Name, Receipt, RequestHead, RequestId},
    kept::{Position, StampKey},
    proto::{BackendId, Speaks},
    wire::{self, BadMessage, Fields, Message, Value, WireBody},
};
use serde::{Serialize, Serializer};
use serde_json::value::RawValue;
use std::{collections::BTreeSet, fmt};

pub use super::proto::{HAS_LIVE, LIVE};
pub const METHOD: &str = "GET";
pub const AUTHORIZATION_HEADER: &str = "Authorization";
pub const SPEAKS_HEADER: &str = "X-Nexus-Speaks";
pub const RESTORE_HEADER: &str = "X-Nexus-Restore";
pub const MAX_LINES: usize = 256;
pub const MAX_PLACES: usize = 12;
pub const PLACE_BYTES: usize = 16;
pub const MAX_TEXT_BYTES: usize = 256 * 1024;
pub const MAX_DEPTH: usize = super::proto::HELLO_MAX_DEPTH;
pub const MAX_MESSAGES_PER_SECOND: usize = 20;
pub const MAX_WAITING_MESSAGES: usize = 16;
pub const MAX_WAITING_BYTES: usize = 512 * 1024;
pub const HEARTBEAT_MS: u64 = 30_000;
pub const SILENCE_MS: u64 = 75_000;
pub const REVALIDATE_MS: u64 = 60_000;
pub const RECONCILE_MS: u64 = 5 * 60_000;
pub const PHONE_GRACE_MS: u64 = 10 * 60_000;
pub(crate) const HEARTBEAT_TEXT_BYTES: usize = br#"{"heartbeat":{}}"#.len();
/// Expiry of a staged text send. There is no replay of expired work.
pub const SEND_WITHIN_MS: u64 = 15_000;
pub const OPEN_WITHIN_MS: u64 = super::client::CALL_WITHIN_MS;
pub const REOPEN_FIRST_MS: u64 = 1_000;
pub const REOPEN_MAX_MS: u64 = 60_000;
/// Ready must hold this long before a later drop restarts the backoff.
pub const REOPEN_STABLE_MS: u64 = 60_000;

pub fn head_headers(head: &RequestHead) -> [(&'static str, String); 2] {
    [
        (SPEAKS_HEADER, format!("{},{}", head.speaks.low(), head.speaks.high())),
        (RESTORE_HEADER, head.restore.to_string()),
    ]
}

/// The caller must reject duplicate headers, an altered method/target, a body,
/// or any unsupported upgrade option at the HTTP gate.
pub fn read_head(speaks: &str, restore: &str) -> Option<RequestHead> {
    fn decimal<T: std::str::FromStr + ToString>(text: &str) -> Option<T> {
        let number: T = text.parse().ok()?;
        (number.to_string() == text).then_some(number)
    }
    let (low, high) = speaks.split_once(',')?;
    Some(RequestHead {
        speaks: Speaks::new(decimal(low)?, decimal(high)?)?,
        restore: decimal(restore)?,
    })
}

/// A place is an ephemeral 16-byte server allocation. A nonce is a per-message
/// public correlation value of the same size. Neither conveys authority.
macro_rules! hex_id {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name([u8; PLACE_BYTES]);

        impl $name {
            pub fn from_bytes(bytes: [u8; PLACE_BYTES]) -> Self {
                Self(bytes)
            }
            pub fn from_hex(text: &str) -> Option<Self> {
                BackendId::from_hex(text).map(|id| Self(*id.as_bytes()))
            }
            pub fn to_hex(self) -> String {
                BackendId::from_bytes(self.0).to_hex()
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.to_hex())
            }
        }

        impl Value for $name {
            fn read(raw: &RawValue) -> Result<Self, BadMessage> {
                wire::read_text(raw, Self::from_hex)
            }
        }
    };
}

hex_id!(PlaceId);
hex_id!(Nonce);

fn exact(raw: &RawValue, members: usize) -> Result<Fields<'_>, BadMessage> {
    let fields = Fields::read(raw)?;
    if fields.0.len() != members {
        return Err(BadMessage::Form);
    }
    Ok(fields)
}

macro_rules! object {
    ($name:ident { $($(#[$attr:meta])* $field:ident: $kind:ty),* $(,)? }) => {
        #[derive(Debug, Clone, Serialize)]
        pub struct $name { $($(#[$attr])* pub $field: $kind),* }

        impl Value for $name {
            fn read(raw: &RawValue) -> Result<Self, BadMessage> {
                let fields = exact(raw, [$(stringify!($field)),*].len())?;
                Ok(Self { $($field: fields.get(stringify!($field))?),* })
            }
        }
    };
}

macro_rules! words {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
        pub enum $name { $(#[serde(rename = $text)] $variant),+ }

        impl Value for $name {
            fn read(raw: &RawValue) -> Result<Self, BadMessage> {
                wire::read_text(raw, |text| Some(match text {
                    $($text => Self::$variant,)+
                    _ => return None,
                }))
            }
        }
    };
}

words!(Kind { Record => "record", Queue => "queue", Recent => "recent" });
impl Kind {
    pub const ALL: [Self; 3] = [Self::Record, Self::Queue, Self::Recent];
}

object!(Revisions { record: u64, queue: u64, recent: u64 });
impl Revisions {
    pub fn get(&self, kind: Kind) -> u64 {
        match kind {
            Kind::Record => self.record,
            Kind::Queue => self.queue,
            Kind::Recent => self.recent,
        }
    }
}

object!(Place {
    place: PlaceId,
    device: DeviceId,
    name: Name,
    kind: DeviceKind,
    #[serde(serialize_with = "wire::write_speaks")]
    speaks: Speaks,
});

/// A complete list, including the recipient. Duplicate places or devices are invalid.
#[derive(Debug, Clone, Serialize)]
#[serde(transparent)]
pub struct PlaceList(Vec<Place>);

impl PlaceList {
    pub fn new(places: Vec<Place>) -> Result<Self, BadMessage> {
        if places.is_empty() || places.len() > MAX_PLACES {
            return Err(BadMessage::Form);
        }
        let mut ids = BTreeSet::new();
        let mut devices = BTreeSet::new();
        if !places.iter().all(|p| ids.insert(p.place) && devices.insert(p.device)) {
            return Err(BadMessage::Form);
        }
        Ok(Self(places))
    }

    pub fn as_slice(&self) -> &[Place] {
        &self.0
    }

    pub fn find(&self, place: PlaceId) -> Option<&Place> {
        self.0.iter().find(|p| p.place == place)
    }
}

impl Value for PlaceList {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let entries: Vec<&RawValue> = wire::plain_json(raw.get())?;
        if entries.len() > MAX_PLACES {
            return Err(BadMessage::Form);
        }
        Self::new(entries.into_iter().map(Place::read).collect::<Result<_, _>>()?)
    }
}

object!(Ready { place: PlaceId, places: PlaceList, revisions: Revisions });
object!(Places { places: PlaceList });
object!(Notice { kind: Kind, revision: u64 });

words!(PeerKind { Ask => "ask", Answer => "answer", State => "state" });
words!(Delivery { NotThere => "not_there", NotDelivered => "not_delivered" });
words!(End { SessionEnded => "session_ended", DataPutBack => "data_put_back" });

/// A command, answer or state object interpreted by the steering layer. The whole
/// enclosing frame is checked for duplicate keys, depth and size in both directions.
#[derive(Clone, Serialize)]
#[serde(transparent)]
pub struct Payload(Box<RawValue>);

impl Payload {
    pub fn read(bytes: &[u8]) -> Result<Self, BadMessage> {
        <Self as Value>::read(wire::read_raw(bytes, MAX_TEXT_BYTES)?)
    }

    pub fn bytes(&self) -> &[u8] {
        self.0.get().as_bytes()
    }
}

impl fmt::Debug for Payload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Payload(..)")
    }
}

impl Value for Payload {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        if !raw.get().starts_with('{') {
            return Err(BadMessage::Form);
        }
        Ok(Self(raw.to_owned()))
    }
}

object!(ToPeer { to: PlaceId, nonce: Nonce, kind: PeerKind, number: Option<RequestId>, payload: Payload });
object!(FromPeer { from: PlaceId, device: DeviceId, nonce: Nonce, kind: PeerKind, number: Option<RequestId>, payload: Payload });
object!(Reply { to: PlaceId, nonce: Nonce, delivery: Delivery });

impl ToPeer {
    /// Call after admission and target lookup, with the source from the server registry.
    pub fn forward(self, source: &Place) -> FromPeer {
        FromPeer { from: source.place, device: source.device, nonce: self.nonce, kind: self.kind, number: self.number, payload: self.payload }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientFrame {
    Peer(ToPeer),
    Heartbeat {},
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerFrame {
    Ready(Ready),
    Notice(Notice),
    Places(Places),
    FetchAll {},
    Peer(FromPeer),
    Reply(Reply),
    End(End),
    Heartbeat {},
}

fn peer_number(kind: PeerKind, number: Option<RequestId>) -> Result<(), BadMessage> {
    if matches!(kind, PeerKind::State) == number.is_none() { Ok(()) } else { Err(BadMessage::Form) }
}

impl Value for ClientFrame {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let (word, value) = exact(raw, 1)?.select(&["peer", "heartbeat"])?;
        match word {
            "peer" => ToPeer::read(value).map(Self::Peer),
            _ => { exact(value, 0)?; Ok(Self::Heartbeat {}) }
        }
    }

    fn check(&self) -> Result<(), BadMessage> {
        match self {
            Self::Peer(peer) => peer_number(peer.kind, peer.number),
            Self::Heartbeat {} => Ok(()),
        }
    }
}

impl Value for ServerFrame {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        const WORDS: &[&str] = &["ready", "notice", "places", "fetch_all", "peer", "reply", "end", "heartbeat"];
        let (word, value) = exact(raw, 1)?.select(WORDS)?;
        match word {
            "ready" => Ready::read(value).map(Self::Ready),
            "notice" => Notice::read(value).map(Self::Notice),
            "places" => Places::read(value).map(Self::Places),
            "peer" => FromPeer::read(value).map(Self::Peer),
            "reply" => Reply::read(value).map(Self::Reply),
            "end" => End::read(value).map(Self::End),
            "fetch_all" => { exact(value, 0)?; Ok(Self::FetchAll {}) }
            _ => { exact(value, 0)?; Ok(Self::Heartbeat {}) }
        }
    }

    fn check(&self) -> Result<(), BadMessage> {
        match self {
            Self::Ready(ready) if ready.places.find(ready.place).is_none() => Err(BadMessage::Form),
            Self::Peer(peer) => peer_number(peer.kind, peer.number),
            _ => Ok(()),
        }
    }
}

macro_rules! frame_io {
    ($frame:ident) => {
        impl Message for $frame {
            const MAX_BYTES: usize = MAX_TEXT_BYTES;
        }
        impl $frame {
            pub fn read(bytes: &[u8]) -> Result<Self, BadMessage> {
                wire::read(bytes)
            }
            pub fn encode(&self) -> Result<WireBody, BadMessage> {
                let body = wire::encode(self)?;
                // An embedded RawValue has its own depth; check it in the outer frame.
                wire::read_raw(body.bytes(), MAX_TEXT_BYTES)?;
                Ok(body)
            }
        }
    };
}

frame_io!(ClientFrame);
frame_io!(ServerFrame);

/// Server-side authentication of an HTTP receipt's stamp. The client uses its
/// authenticated transport and binds the typed receipt to its app scope.
pub fn authentic_receipt(key: &StampKey, receipt: &Receipt) -> bool {
    let stamp = &receipt.stamp;
    key.stamp(&Position {
        backend: stamp.backend,
        restore: stamp.restore,
        account: stamp.account,
        life: stamp.life,
        change: stamp.change,
    }) == stamp.tag
}

/// Reserved typed POST slots. C13/C14 supply their request and reply readers
/// before these paths can enter the app session machine's closed dispatch list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharingPost {
    Read(Kind),
    RecordWrite,
    QueueSave,
}

impl SharingPost {
    pub const fn path(self) -> &'static str {
        match self {
            Self::Read(Kind::Record) => "/nexus/api/record-read",
            Self::Read(Kind::Queue) => "/nexus/api/queue-read",
            Self::Read(Kind::Recent) => "/nexus/api/recent-starts",
            Self::RecordWrite => "/nexus/api/record-write",
            Self::QueueSave => "/nexus/api/queue-save",
        }
    }

    pub const fn reply_limit(self) -> usize {
        wire::BODY_MAX_BYTES
    }
}
