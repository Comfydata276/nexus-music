//! Random names for things in a Jam, each with one spelling: lower-case hex. The invitation
//! and the proof are secrets: the server keeps only their digests, and no value here shows
//! itself in `Debug`.

use super::form::sure;
use crate::nexus::account::NexusOrigin;
use crate::nexus::wire::{self, BadMessage, Value};
use serde::{Serialize, Serializer};
use serde_json::value::RawValue;
use sha2::{Digest as _, Sha256};
use std::fmt;

/// What a Jam's two addresses begin with.
pub const PATH: &str = "/jam/";
/// What follows the invitation in the socket's address.
pub const LIVE: &str = "/live";

fn from_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let text = text.as_bytes();
    if text.len() != 2 * N {
        return None;
    }
    let mut bytes = [0; N];
    for (byte, pair) in bytes.iter_mut().zip(text.chunks_exact(2)) {
        *byte = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(bytes)
}

fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes.iter().flat_map(|byte| [DIGITS[usize::from(byte >> 4)], DIGITS[usize::from(byte & 15)]]).map(char::from).collect()
}

macro_rules! hex {
    ($($(#[$doc:meta])* $name:ident($size:literal)),+ $(,)?) => { $(
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name([u8; $size]);

        impl $name {
            pub const SIZE: usize = $size;

            pub fn from_bytes(bytes: [u8; $size]) -> Self {
                Self(bytes)
            }

            pub fn as_bytes(&self) -> &[u8; $size] {
                &self.0
            }

            pub fn from_hex(text: &str) -> Option<Self> {
                from_hex(text).map(Self)
            }

            pub fn to_hex(self) -> String {
                to_hex(&self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(..)"))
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
    )+ };
}

hex!(
    /// One run of one Jam, inside the server and the apps. It admits nobody.
    RunId(16),
    /// What `prepare` gives and `start` uses up.
    DraftId(16),
    /// One place in the host's queue: a pick, or the song playing. Never a library id.
    SongId(16),
    /// One search result, which only the host can turn into a song.
    Handle(16),
    /// The whole of what a link admits by.
    Invitation(24),
    /// One Jam in the host's own history. It is no run's and no link's: it leads to neither.
    JamId(16),
    /// Says that a connection is the same member, or the same host, come back.
    Proof(32),
);

/// What the server keeps in place of a secret.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest([u8; 32]);

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Digest(..)")
    }
}

fn digest(what: &str, bytes: &[u8]) -> Digest {
    Digest(Sha256::new().chain_update(what).chain_update([0]).chain_update(bytes).finalize().into())
}

impl Invitation {
    pub fn digest(&self) -> Digest {
        digest("nexus jam invitation", &self.0)
    }
}

impl Proof {
    pub fn digest(&self) -> Digest {
        digest("nexus jam proof", &self.0)
    }
}

/// The address a friend opens.
#[derive(Clone, PartialEq, Eq)]
pub struct Link {
    origin: String,
    invitation: Invitation,
}

impl Link {
    /// `origin` is the server's own validated public origin.
    pub fn new(origin: &str, invitation: Invitation) -> Option<Self> {
        Self::parse(&format!("{origin}{PATH}{}", invitation.to_hex()))
    }

    /// A link as it was pasted or sent: exactly one, with nothing before or after it but
    /// space. Anything spelled otherwise is not one.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (origin, id) = text.rsplit_once(PATH)?;
        let invitation = Invitation::from_hex(id)?;
        let canonical = NexusOrigin::typed(origin).ok()?.origin().to_string();
        (canonical == origin && origin.starts_with("https://")).then(|| Self { origin: canonical, invitation })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn invitation(&self) -> Invitation {
        self.invitation
    }

    /// To show, copy or draw as a code. Never to log.
    pub fn text(&self) -> String {
        format!("{}{PATH}{}", self.origin, self.invitation.to_hex())
    }
}

impl fmt::Debug for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Link(..)")
    }
}

impl Serialize for Link {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text())
    }
}

impl Value for Link {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::read_text(raw, |text| Self::parse(text).filter(|link| link.text() == text))
    }
}

/// A request target that is one of a Jam's two, exactly as it came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Page(Invitation),
    Live(Invitation),
}

impl Target {
    /// No escape, dot, query, extra slash or other case can be one: the whole target is the
    /// prefix, 48 digits, and nothing or `/live`.
    pub fn read(target: &str) -> Option<Self> {
        let rest = target.strip_prefix(PATH)?;
        match rest.strip_suffix(LIVE) {
            Some(id) => Invitation::from_hex(id).map(Self::Live),
            None => Invitation::from_hex(rest).map(Self::Page),
        }
    }
}

/// The current song's picture: 64 by 64, red, green and blue, as base64 without padding (its
/// size needs none). The server checks it and passes it on as it came.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Pixels(String);

impl Pixels {
    pub const BYTES: usize = 64 * 64 * 3;
    const TEXT: usize = Self::BYTES / 3 * 4;

    pub fn new(rgb: &[u8; Self::BYTES]) -> Self {
        const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        Self(rgb.chunks_exact(3).flat_map(|three| {
            let bits = u32::from(three[0]) << 16 | u32::from(three[1]) << 8 | u32::from(three[2]);
            [18, 12, 6, 0].map(|shift| char::from(DIGITS[(bits >> shift) as usize & 63]))
        }).collect())
    }

    /// The colours again, as [`Pixels::new`] was given them.
    pub fn rgb(&self) -> Vec<u8> {
        let value = |digit: u8| u32::from(match digit {
            b'A'..=b'Z' => digit - b'A',
            b'a'..=b'z' => digit - b'a' + 26,
            b'0'..=b'9' => digit - b'0' + 52,
            b'+' => 62,
            _ => 63,
        });
        self.0.as_bytes().chunks_exact(4).flat_map(|four| {
            let bits = four.iter().fold(0, |bits, digit| bits << 6 | value(*digit));
            [(bits >> 16) as u8, (bits >> 8) as u8, bits as u8]
        }).collect()
    }

    fn right(text: &str) -> bool {
        text.len() == Self::TEXT && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
    }
}

impl fmt::Debug for Pixels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pixels(..)")
    }
}

impl Value for Pixels {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        sure(raw.get().len() <= Self::TEXT * 2)?;
        wire::read_text(raw, |text| Self::right(text).then(|| Self(text.to_owned())))
    }
}
