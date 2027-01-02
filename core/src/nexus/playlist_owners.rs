//! The names of the people whose playlists somebody sees (`POST /nexus/api/playlist-owners`).
//! Aurral gives a playlist's owner by the name they sign in with. The Nexus server knows who that
//! is, and gives the name their account has.
//!
//! The server reads the list of playlists as the person who asks, so nobody is told of an owner
//! whose playlist they do not see already. An app never sends a login to look up. Nothing is kept
//! of any of it, and neither a login nor a name goes in a log.
//!
//! Here are the messages, whom the server names ([`named`]), when an app asks ([`should_ask`]) and
//! what it shows ([`beside`]). **Whose a playlist is goes by the login alone, never by the name.**

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::account::{NAME_MAX_BYTES, Name, RequestHead, SMALL_REQUEST_MAX_BYTES};
use super::wire::{self, BadMessage, Fields};

pub const PATH: &str = "/nexus/api/playlist-owners";
/// In `hello`, where the server has the names.
pub const CAPABILITY: &str = "playlist_owners";
pub const REQUEST_BYTES: usize = SMALL_REQUEST_MAX_BYTES;
pub const ANSWER_BYTES: usize = 64 * 1024;
/// Owners in one answer. The others are shown by their login.
pub const MAX_OWNERS: usize = 100;
// (A quote or a backslash takes two bytes.)
const _: () = assert!(MAX_OWNERS * (2 * 2 * NAME_MAX_BYTES + 32) + 32 <= ANSWER_BYTES);

/// How long an answer holds, if nobody new turns up.
pub const AGAIN_MS: u64 = 60 * 60 * 1000;
/// How long an app waits after a question that got no names.
pub const AFTER_FAILURE_MS: u64 = 5 * 60 * 1000;

#[derive(Serialize)]
pub struct Request {
    pub head: RequestHead,
}

/// Somebody else whose playlist the person sees.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    /// As Aurral gives it with the playlist.
    pub login: String,
    pub name: String,
}

impl fmt::Debug for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Owner(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", try_from = "Said")]
pub enum Answer {
    /// Those who have a name to show, maybe nobody.
    Owners(Vec<Owner>),
    None(Why),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// Aurral could not be asked. The app leaves the names it has.
    Later,
}

/// As it stands in the message. What a later server adds is passed over.
#[derive(Deserialize)]
struct Said {
    owners: Option<Vec<Owner>>,
    none: Option<Why>,
}

impl TryFrom<Said> for Answer {
    type Error = &'static str;

    fn try_from(said: Said) -> Result<Self, Self::Error> {
        match (said.owners, said.none) {
            (Some(owners), None) => Ok(Self::Owners(owners)),
            (None, Some(why)) => Ok(Self::None(why)),
            _ => Err("neither owners nor why there are none"),
        }
    }
}

impl Request {
    pub fn new(head: RequestHead) -> Self {
        Self { head }
    }
}

impl wire::Value for Request {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        Ok(Self { head: Fields::read(raw)?.get("head")? })
    }
}

impl wire::Message for Request {
    const MAX_BYTES: usize = REQUEST_BYTES;
}

impl wire::Value for Answer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::plain_json(raw.get())
    }

    fn check(&self) -> Result<(), BadMessage> {
        let Self::Owners(owners) = self else { return Ok(()) };
        if owners.len() > MAX_OWNERS { return Err(BadMessage::TooLarge); }
        let sound = owners.iter().enumerate().all(|(at, owner)| {
            Name::new(&owner.login).is_some() && Name::new(&owner.name).is_some()
                && !owners[..at].iter().any(|other| same(&other.login, &owner.login))
        });
        if sound { Ok(()) } else { Err(BadMessage::Form) }
    }
}

impl wire::Message for Answer {
    const MAX_BYTES: usize = ANSWER_BYTES;
}

/// Whether a playlist is the person's own, for an app: as `playlists::is_own` has it, which decides
/// what may be done with one. (That is not on this branch's base. Where the two meet, this is to
/// call it.)
fn own(owner: &str, mine: &str) -> bool {
    !owner.is_empty() && owner.to_lowercase() == mine.to_lowercase()
}

/// Whether two logins that Aurral or the server gave are one person's. (Aurral keeps them in small
/// letters.)
fn same(one: &str, other: &str) -> bool {
    one.eq_ignore_ascii_case(other)
}

/// The owners in a reading of the list of playlists who are somebody else: each once, in the order
/// of their logins. `mine`: whether a login is that of the person whose list it is.
fn others_by<'a>(owners: impl IntoIterator<Item = &'a str>, mine: impl Fn(&str) -> bool) -> Vec<&'a str> {
    let mut found = BTreeMap::new();
    for owner in owners {
        if !owner.is_empty() && !mine(owner) { found.entry(owner.to_ascii_lowercase()).or_insert(owner); }
    }
    found.into_values().collect()
}

/// The same, for an app: `owners` are those of every playlist in the reading, `mine` is the login
/// the app itself has at the music server. Nobody while the app does not know it: any of them may
/// be the person's own, and then nothing is asked ([`should_ask`]).
pub fn others<'a>(owners: impl IntoIterator<Item = &'a str>, mine: &str) -> Vec<&'a str> {
    if mine.is_empty() { return Vec::new(); }
    others_by(owners, |owner| own(owner, mine))
}

/// A music login the server has, and the name of the person whose it is.
pub struct Known<'a> {
    pub login: &'a str,
    /// The music server's address it was checked at.
    pub internal: &'a str,
    pub name: &'a str,
}

/// Whom the server names of the `owners` in the person's own list of playlists. `internal` is the
/// address the music server has now.
///
/// Nobody is named on a guess. An owner is left out if the login is nobody's here or two people's,
/// or was checked at another address, where the same name may be somebody else's; and if there is
/// no name that can be shown.
pub fn named<'a>(owners: impl IntoIterator<Item = &'a str>, mine: impl Fn(&str) -> bool, internal: &str, known: &[Known<'_>]) -> Vec<Owner> {
    others_by(owners, mine).into_iter().filter_map(|login| {
        let mut whose = known.iter().filter(|one| one.internal == internal && same(one.login, login));
        let (Some(one), None) = (whose.next(), whose.next()) else { return None };
        (Name::new(login).is_some() && Name::new(one.name).is_some())
            .then(|| Owner { login: login.to_owned(), name: one.name.to_owned() })
    }).take(MAX_OWNERS).collect()
}

/// What came of an app's last question. Each time is of one clock that never goes back.
///
/// **A question that never left the app is none**: core had no room for it, or the server was not
/// there to ask just then. What was before it stays, so that the next reading asks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Last<'a> {
    /// There was none since the app started or the person signed in.
    Never,
    /// It is still out.
    Asking,
    /// It got [`Answer::Owners`]. `others`: those of the reading it was asked for.
    Answered { others: &'a [&'a str], at_ms: u64 },
    /// It was sent and got no names: "later", a refusal, nothing in time, or what cannot be read.
    Failed { at_ms: u64 },
}

impl fmt::Debug for Last<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self { Self::Never => "Never", Self::Asking => "Asking", Self::Answered { .. } => "Answered(..)", Self::Failed { .. } => "Failed(..)" })
    }
}

/// Whether an app asks for the names now, with a reading of the list of playlists that the music
/// server answered. `others`: that reading's ([`others`]). Asked at no other time: not for a row,
/// nor when a page is opened. Names almost never change, and each question makes the server read
/// the whole list.
pub fn should_ask(others: &[&str], last: Last<'_>, now_ms: u64) -> bool {
    if others.is_empty() { return false; }
    match last {
        Last::Never => true,
        Last::Asking => false,
        Last::Answered { others: before, at_ms } => {
            now_ms.saturating_sub(at_ms) >= AGAIN_MS || others.iter().any(|new| !before.iter().any(|old| same(old, new)))
        }
        Last::Failed { at_ms } => now_ms.saturating_sub(at_ms) >= AFTER_FAILURE_MS,
    }
}

/// What can be said of whose a playlist is. **A row in a list draws a name and nothing else**: with
/// a login it is as if nobody were given. The page of a playlist that is not the person's own draws
/// either.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Beside<'a> {
    /// Nobody is given for it, or it is the person's own.
    Nothing,
    Name(&'a str),
    /// The owner as Aurral gives them: no name is known, or the app does not know whether it is the
    /// person's own.
    Login(&'a str),
}

impl fmt::Debug for Beside<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self { Self::Nothing => "Nothing", Self::Name(_) => "Name(..)", Self::Login(_) => "Login(..)" })
    }
}

/// Whose a playlist is, by its `owner`, for the person whose login is `mine`.
///
/// (The page of a playlist of one's own has a line with the login, and keeps it: it is not decided
/// here.)
pub fn beside<'a>(owner: &'a str, mine: &str, names: &'a [Owner]) -> Beside<'a> {
    if owner.is_empty() || own(owner, mine) { return Beside::Nothing; }
    if mine.is_empty() { return Beside::Login(owner); }
    names.iter().find(|one| same(&one.login, owner)).map_or(Beside::Login(owner), |one| Beside::Name(&one.name))
}

#[cfg(test)]
mod tests;
