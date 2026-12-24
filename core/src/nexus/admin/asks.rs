//! What everybody asked for, on the admin's page: the rows people see of their own, each with
//! who asked, and the same things to do about them. And what Aurral takes music from.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::{AccountId, LIST_REPLY_MAX_BYTES, Name, RequestHead, ResultBody};
use crate::nexus::asks::{Refusal, Row, RowId, This, Which};
use crate::nexus::wire::{self, BadMessage, Fields, plain_json};

pub const PATH: &str = "/nexus/api/admin/asks";
pub const PAGE_ROWS: usize = 100;
/// The held files of all of a page's rows together: a row past them comes without some of its own.
pub const PAGE_HELD: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Call {
    /// Everybody's, newest first: those before the row `before`, or the newest.
    List { before: Option<RowId>, which: Which },
    TakeBack(RowId),
    Again(RowId),
    /// The held file is the right one: into the library with it.
    Keep(This),
    /// It is not: away with it, and look for another.
    Another(This),
    /// What Aurral takes music from.
    Sources {},
}

impl Call {
    pub fn read_only(&self) -> bool { matches!(self, Self::List { .. } | Self::Sources {}) }
}

impl wire::Value for Call {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let (call, value) = Fields::read(raw)?.select(&["list", "take_back", "again", "keep", "another", "sources"])?;
        match call {
            "take_back" => plain_json(value.get()).map(Self::TakeBack),
            "again" => plain_json(value.get()).map(Self::Again),
            "keep" => plain_json(value.get()).map(Self::Keep),
            "another" => plain_json(value.get()).map(Self::Another),
            "sources" => Fields::read(value).map(|_| Self::Sources {}),
            _ => {
                let fields = Fields::read(value)?;
                let of = |key| fields.0.get(key).map(|raw| raw.get()).ok_or(BadMessage::Form);
                Ok(Self::List { before: plain_json(of("before")?)?, which: plain_json(of("which")?)? })
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Asks {
    pub head: RequestHead,
    pub call: Call,
}

impl wire::Value for Asks {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self { head: fields.get("head")?, call: fields.get("call")? })
    }
}

impl wire::Message for Asks {
    const MAX_BYTES: usize = super::account::SMALL_REQUEST_MAX_BYTES;
}

/// A row, and whose it is. The person sees neither of the other's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Asked {
    pub account: AccountId,
    pub name: Name,
    pub row: Row,
}

impl wire::Value for Asked {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let row = plain_json(fields.0.get("row").ok_or(BadMessage::Form)?.get())?;
        Ok(Self { account: fields.get("account")?, name: fields.get("name")?, row })
    }
}

/// All that is read of Aurral's settings, which hold other services' passwords as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sources {
    /// It takes MP3 and AAC too. Otherwise FLAC only.
    pub lossy: bool,
    /// It may take a song from YouTube.
    pub youtube: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// `more`: ask again with the last row's number.
    List { rows: Vec<Asked>, more: bool },
    Row(Box<Asked>),
    Sources(Sources),
    /// The words people get for it too ([`Refusal::sentence`]).
    Not(Refusal),
}

impl wire::Value for Answer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let (answer, value) = Fields::read(raw)?.select(&["list", "row", "sources", "not"])?;
        match answer {
            "row" => Asked::read(value).map(Box::new).map(Self::Row),
            "sources" => plain_json(value.get()).map(Self::Sources),
            "not" => plain_json(value.get()).map(Self::Not),
            _ => {
                let fields = Fields::read(value)?;
                let rows: Vec<&RawValue> = plain_json(fields.0.get("rows").ok_or(BadMessage::Form)?.get())?;
                if rows.len() > PAGE_ROWS { return Err(BadMessage::TooLarge); }
                Ok(Self::List { rows: rows.into_iter().map(Asked::read).collect::<Result<_, _>>()?, more: fields.get("more")? })
            }
        }
    }
}

impl ResultBody for Answer {
    const MAX_BYTES: usize = LIST_REPLY_MAX_BYTES;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nexus::admin::{Reply, encode, read};
    use crate::nexus::asks::{Album, Doubt, HELD_MAX, Held, HeldId, Mbid, State, Text, What, Why};
    use crate::nexus::proto::SPEAKS;
    use std::num::NonZeroU64;

    fn number(row: u64) -> RowId { RowId(NonZeroU64::new(row).unwrap()) }

    fn asked(row: u64) -> Asked {
        let album = Album {
            album_id: Mbid::new("0a11ce00-0000-4000-8000-0000000000aa").unwrap(), artist_id: Mbid::new("0a11ce00-0000-4000-8000-0000000000bb").unwrap(),
            title: Text::new("Glasswork Harbour").unwrap(), artist: Text::new("Saffron Pylon").unwrap(),
        };
        Asked {
            account: AccountId::new(4).unwrap(), name: Name::new("Wren").unwrap(),
            row: Row {
                row: number(row), what: What::Album(album), picture: None, asked_ms: 1_800_000_000_000, arrived_ms: None, state: State::Part, why: Some(Why::NotFound),
                here: 3, of: 12, percent: None, held: Vec::new(), may_decide: false, may_take_back: false, may_try_again: true,
            },
        }
    }

    fn held(found_ms: u64) -> Held {
        Held { held: HeldId::new(&"j".repeat(128)).unwrap(), found_ms, title: Text::new(&"\u{1f3b5}".repeat(200)).unwrap(), doubts: vec![Doubt::Longer, Doubt::Title, Doubt::NoArtist] }
    }

    #[test]
    fn the_calls_and_answers_read_back_as_they_were_written() {
        for call in [Call::List { before: None, which: Which::Open }, Call::List { before: Some(number(7)), which: Which::All }, Call::TakeBack(number(7)), Call::Again(number(9)),
            Call::Keep(held(5).this(number(9))), Call::Another(held(6).this(number(8))), Call::Sources {}] {
            let sent = Asks { head: RequestHead { speaks: SPEAKS, restore: 3 }, call };
            assert_eq!(read::<Asks>(encode(&sent).unwrap().bytes()).unwrap(), sent);
        }
        for answer in [Answer::List { rows: vec![asked(9), asked(8)], more: true }, Answer::Row(Box::new(asked(3))), Answer::Not(Refusal::NotNow),
            Answer::Sources(Sources { lossy: true, youtube: false })] {
            let body = encode(&Reply::Done(answer)).unwrap();
            let again = super::super::read_reply::<Answer>(200, body.bytes()).unwrap();
            assert_eq!(encode(&again).unwrap().bytes(), body.bytes());
        }
    }

    #[test]
    fn a_full_page_fits_its_answer() {
        let rows = (1..=PAGE_ROWS as u64).rev().map(|row| {
            let mut asked = asked(row);
            let What::Album(album) = &mut asked.row.what else { unreachable!() };
            album.title = Text::new(&"\u{1f3b5}".repeat(200)).unwrap();
            album.artist = album.title.clone();
            // As the server fills it: the newest rows first, until the page has no room for more.
            asked.row.held = (0..HELD_MAX.min(PAGE_HELD.saturating_sub((PAGE_ROWS - row as usize) * HELD_MAX)) as u64).map(held).collect();
            asked
        }).collect();
        encode(&Reply::Done(Answer::List { rows, more: true })).unwrap();
    }

    #[test]
    fn a_call_that_names_two_things_or_none_is_not_one() {
        for call in [r#"{"take_back":3,"again":3}"#, "{}", r#"{"take_back":0}"#, r#"{"keep":7}"#, r#"{"keep":{"row":7,"held":"a/b","found_ms":1}}"#, r#"{"list":{"which":"open"}}"#] {
            let body = format!(r#"{{"head":{{"speaks":[2,2],"restore":3}},"call":{call}}}"#);
            assert!(read::<Asks>(body.as_bytes()).is_err(), "{call}");
        }
    }
}
