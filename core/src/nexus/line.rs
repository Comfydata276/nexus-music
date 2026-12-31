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
/// A device in one-host mode adds this header, with [`HOST_VALUE`], to the request that opens
/// its line (design D2, 4.10). A server that judges answers with a `host` word after Ready.
pub const HOST_HEADER: &str = "X-Nexus-Host";
pub const HOST_VALUE: &str = "1";
pub const MAX_LINES: usize = 256;
pub const MAX_PLACES: usize = 12;
pub const PLACE_BYTES: usize = 16;
pub const MAX_TEXT_BYTES: usize = 256 * 1024;
pub const MAX_DEPTH: usize = super::proto::HELLO_MAX_DEPTH;
/// The most of one frame a Jam message may be.
pub const JAM_MAX_BYTES: usize = super::jam::limits::FROM_HOST_MAX;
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
/// The longest step of the back-off while a Jam could be waiting for its host's line
/// (`jam::limits::GRACE_MS`): a server that is there again is found before the Jam is over.
pub const REOPEN_JAM_MS: u64 = 8_000;
/// How long before that wait ends its last try comes, where a step would pass over the end: time to
/// be checked, opened and attached.
pub const REOPEN_JAM_LAST_MS: u64 = 3_000;
/// A line that held Ready this long is followed, when it drops, by a reopen in a second, and
/// ends any damping (C27).
pub const REOPEN_STABLE_MS: u64 = 60_000;
/// Ready must hold this long (or a judging line have its first word) before a later drop
/// restarts the backoff (C25: a host that drops has ten seconds to come back). Lines in a row
/// that do so and die before `REOPEN_STABLE_MS` start it at 1, 2, 4 ... 60 seconds (C27).
pub const REOPEN_SETTLED_MS: u64 = 5_000;
/// The damping's count is forgotten after this long with no line dying young (C28).
pub const REOPEN_QUIET_MS: u64 = 10 * 60_000;
/// The ceiling of the back-off for a refusal that will not change by itself (a proxy's 401 or
/// 403): fifteen minutes (C28). A server that is down (no answer, 502, 503) stays at a minute.
pub const REOPEN_REFUSED_MAX_MS: u64 = 15 * 60_000;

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

/// An activation (D2, 4.1): one random number, made on the device each time a person's act
/// makes it start sounding or start different music. Never 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Act(u64);

impl Act {
    pub fn new(number: u64) -> Option<Self> {
        (number != 0).then_some(Self(number))
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

impl Value for Act {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        Self::new(u64::read(raw)?).ok_or(BadMessage::Form)
    }
}

/// A device's report to the judge (D2, 4.2 and 5.2). Every member is always written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Sound {
    /// This report's number on this line, from 1. It must rise.
    pub seq: u64,
    /// The device's activation, or none.
    pub act: Option<Act>,
    pub sounding: bool,
    /// The start's age, worked out when the frame is written to the socket; none if unknown.
    pub age_ms: Option<u64>,
    /// The phone is connected to Android Auto.
    pub car: bool,
    /// The start was the person choosing this device (the list, or the offer). It may ride
    /// on any report of that activation.
    pub deliberate: bool,
    /// A paused move, or a pick held paused: the device has loaded the music, paused, and
    /// holds it. Never with `sounding`. A deliberate start that stalls is not holding.
    pub holding: bool,
    /// The device is about to close its line on purpose.
    pub leaving: bool,
}

impl Value for Sound {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = exact(raw, 8)?;
        Ok(Self {
            seq: fields.get("seq")?,
            act: fields.get("act")?,
            sounding: fields.get("sounding")?,
            age_ms: fields.get("age_ms")?,
            car: fields.get("car")?,
            deliberate: fields.get("deliberate")?,
            holding: fields.get("holding")?,
            leaving: fields.get("leaving")?,
        })
    }

    fn check(&self) -> Result<(), BadMessage> {
        // With no activation there is nothing to sound or hold, no start to have an age, and
        // nothing chosen; and a device holding music is not sounding it.
        let ok = self.seq != 0
            && (self.act.is_some() || (!self.sounding && !self.holding && self.age_ms.is_none() && !self.deliberate))
            && !(self.holding && self.sounding);
        if ok { Ok(()) } else { Err(BadMessage::Form) }
    }
}

/// The server's word about the seat, to one line (D2, 4.2 and 5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Word {
    /// The account's word counter, from 1.
    pub n: u64,
    /// The host's device and activation; both absent when nobody is the host.
    pub device: Option<DeviceId>,
    pub act: Option<Act>,
    /// The host's line has closed and its ten seconds are running.
    pub away: bool,
    /// The host holds a fresh car lease. Never together with `away`.
    pub car: bool,
    /// The number of the last report from this line the server has dealt with, 0 for none.
    pub seen: u64,
}

impl Value for Word {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = exact(raw, 6)?;
        Ok(Self {
            n: fields.get("n")?,
            device: fields.get("device")?,
            act: fields.get("act")?,
            away: fields.get("away")?,
            car: fields.get("car")?,
            seen: fields.get("seen")?,
        })
    }

    fn check(&self) -> Result<(), BadMessage> {
        let ok = self.n != 0 && self.device.is_some() == self.act.is_some()
            && (self.device.is_some() || (!self.away && !self.car))
            && !(self.away && self.car);
        if ok { Ok(()) } else { Err(BadMessage::Form) }
    }
}

/// A Jam message (`docs/JAMS.md`), which the line carries and does not read: one object,
/// bounded, its keys and depth checked with the whole frame's. [`super::jam::app`] reads what
/// is in it, so that nothing wrong there costs the line its place.
#[derive(Clone, Serialize)]
#[serde(transparent)]
pub struct Envelope(Payload);

impl Envelope {
    pub fn new(message: &WireBody) -> Result<Self, BadMessage> {
        <Self as Value>::read(wire::read_raw(message.bytes(), JAM_MAX_BYTES)?)
    }

    pub fn bytes(&self) -> &[u8] {
        self.0.bytes()
    }

    /// Whether `frame`, which could not be read, is a Jam's all the same: one JSON object with
    /// one member, `jam`, whatever is in it. Only who it is for is looked at, and nothing of it
    /// is kept.
    pub fn meant(frame: &[u8]) -> bool {
        struct Only;
        impl<'de> serde::de::Visitor<'de> for Only {
            type Value = bool;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
                let mut words = 0;
                let mut jam = true;
                while let Some(word) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                    jam &= word == "jam";
                    words += 1;
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
                Ok(jam && words == 1)
            }
        }
        let mut reader = serde_json::Deserializer::from_slice(frame);
        serde::Deserializer::deserialize_map(&mut reader, Only).is_ok_and(|jam| jam && reader.end().is_ok())
    }
}

impl fmt::Debug for Envelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Envelope(..)")
    }
}

impl Value for Envelope {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        if raw.get().len() > JAM_MAX_BYTES {
            return Err(BadMessage::TooLarge);
        }
        <Payload as Value>::read(raw).map(Self)
    }
}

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
    /// Only on a line opened with [`HOST_HEADER`], and only after the first word on it.
    Sound(Sound),
    /// Only on a line opened with [`super::jam::JAM_HEADER`].
    Jam(Envelope),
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
    /// Only on a line opened with [`HOST_HEADER`].
    Host(Word),
    /// Only on a line opened with [`super::jam::JAM_HEADER`].
    Jam(Envelope),
}

fn peer_number(kind: PeerKind, number: Option<RequestId>) -> Result<(), BadMessage> {
    if matches!(kind, PeerKind::State) == number.is_none() { Ok(()) } else { Err(BadMessage::Form) }
}

impl Value for ClientFrame {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let (word, value) = exact(raw, 1)?.select(&["peer", "heartbeat", "sound", "jam"])?;
        match word {
            "peer" => ToPeer::read(value).map(Self::Peer),
            "sound" => Sound::read(value).map(Self::Sound),
            "jam" => Envelope::read(value).map(Self::Jam),
            _ => { exact(value, 0)?; Ok(Self::Heartbeat {}) }
        }
    }

    fn check(&self) -> Result<(), BadMessage> {
        match self {
            Self::Peer(peer) => peer_number(peer.kind, peer.number),
            Self::Heartbeat {} | Self::Jam(_) => Ok(()),
            Self::Sound(sound) => sound.check(),
        }
    }
}

impl Value for ServerFrame {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        const WORDS: &[&str] = &["ready", "notice", "places", "fetch_all", "peer", "reply", "end", "heartbeat", "host", "jam"];
        let (word, value) = exact(raw, 1)?.select(WORDS)?;
        match word {
            "ready" => Ready::read(value).map(Self::Ready),
            "notice" => Notice::read(value).map(Self::Notice),
            "places" => Places::read(value).map(Self::Places),
            "peer" => FromPeer::read(value).map(Self::Peer),
            "reply" => Reply::read(value).map(Self::Reply),
            "end" => End::read(value).map(Self::End),
            "host" => Word::read(value).map(Self::Host),
            "jam" => Envelope::read(value).map(Self::Jam),
            "fetch_all" => { exact(value, 0)?; Ok(Self::FetchAll {}) }
            _ => { exact(value, 0)?; Ok(Self::Heartbeat {}) }
        }
    }

    fn check(&self) -> Result<(), BadMessage> {
        match self {
            Self::Ready(ready) if ready.places.find(ready.place).is_none() => Err(BadMessage::Form),
            Self::Peer(peer) => peer_number(peer.kind, peer.number),
            Self::Host(word) => word.check(),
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

/// Typed sharing POSTs in the app session machine's closed dispatch list.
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
