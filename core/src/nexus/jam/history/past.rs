//! What a host asks the server of the Jams it has hosted, over the account's own signed-in
//! calls: a list, one of them, and that one be deleted. A guest has no part in any of it.

use super::{Did, Gone};
use crate::nexus::jam::app::Ending;
use crate::nexus::account::{ReplyResult, RequestHead, SMALL_REPLY_MAX_BYTES, SMALL_REQUEST_MAX_BYTES};
use crate::nexus::jam::form::Upto;
use crate::nexus::jam::ids::JamId;
use crate::nexus::jam::limits::{NAME_BYTES, SHOWN_BYTES};
use crate::nexus::jam::text::{Label, Shown};
use crate::nexus::wire::{self, BadMessage, Message};
use serde::Serialize;

pub const LIST_PATH: &str = "/nexus/api/jams/list";
pub const ONE_PATH: &str = "/nexus/api/jams/one";
pub const DELETE_PATH: &str = "/nexus/api/jams/delete";
pub const PATHS: [&str; 3] = [LIST_PATH, ONE_PATH, DELETE_PATH];

/// How many come in one answer.
pub const JAMS_PAGE: usize = 20;
pub const PEOPLE_PAGE: usize = 50;
pub const EVENTS_PAGE: usize = 50;

wire::object!(
    /// Where a page of the list ends: the one after it goes on from there.
    After { started_ms: u64, jam: JamId }
);
wire::object!(
    /// The newest first.
    List { head: RequestHead, after: Option<After> }
);
wire::object!(
    /// The people after this number, and what was done after that one, each from the first.
    One { head: RequestHead, jam: JamId, people: u64, events: u64 }
);
wire::object!(
    /// Deleted already is done too.
    Delete { head: RequestHead, jam: JamId }
);

impl Message for List {
    const MAX_BYTES: usize = SMALL_REQUEST_MAX_BYTES;
}
impl Message for One {
    const MAX_BYTES: usize = SMALL_REQUEST_MAX_BYTES;
}
impl Message for Delete {
    const MAX_BYTES: usize = SMALL_REQUEST_MAX_BYTES;
}

/// One Jam. `on`: it has not ended. `until_ms` is when it ended, or the last that is known of it
/// if it never said so (the server stopped). `whole`: nothing of it is missing. `ended`: what
/// ended it, as the server wrote it (J5b); none while it is on, if the server stopped first, from
/// a server before J5b, or a word this version does not know. A reader before J5b passes it over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Past {
    pub jam: JamId,
    pub started_ms: u64,
    pub until_ms: u64,
    pub on: bool,
    pub whole: bool,
    pub people: u64,
    pub songs: u64,
    pub ended: Option<Ending>,
}

impl wire::Value for Past {
    fn read(raw: &serde_json::value::RawValue) -> Result<Self, BadMessage> {
        let fields = wire::Fields::read(raw)?;
        Ok(Self {
            jam: fields.get("jam")?,
            started_ms: fields.get("started_ms")?,
            until_ms: fields.get("until_ms")?,
            on: fields.get("on")?,
            whole: fields.get("whole")?,
            people: fields.get("people")?,
            songs: fields.get("songs")?,
            ended: fields.0.get("ended").and_then(|raw| <Ending as wire::Value>::read(raw).ok()),
        })
    }
}
wire::object!(
    Pasts { jams: Upto<Past, JAMS_PAGE>, next: Option<After> }
    check(it) {
        if it.next.is_some() && it.jams.len() != JAMS_PAGE { Err(BadMessage::Form) } else { Ok(()) }
    }
);
wire::object!(
    /// One who was there. `gone` is none while they are, or if it is not known.
    Person { participant: u64, name: Label, joined_ms: u64, gone_ms: Option<u64>, gone: Option<Gone> }
);
wire::object!(
    /// One thing done. `actor` and `participant` as in [`super::Event`], and `name` the
    /// participant's, if they are among the people.
    Done {
        n: u64, at_ms: u64, what: Did, actor: Option<u64>, participant: Option<u64>, name: Option<Label>,
        title: Option<Shown>, artist: Option<Shown>, before: Option<u64>, after: Option<u64>,
    }
);
wire::object!(
    /// None of `past`: there is no such Jam. `more`: there are more people, or more was done.
    Told { past: Option<Past>, people: Upto<Person, PEOPLE_PAGE>, events: Upto<Done, EVENTS_PAGE>, more: bool }
);
wire::object!(Deleted {});

/// Text doubles at most as it is written: what would take more is never kept.
const DONE_BYTES: usize = 2 * (NAME_BYTES + 2 * SHOWN_BYTES) + 256;
const PERSON_BYTES: usize = 2 * NAME_BYTES + 160;

impl ReplyResult for Pasts {
    const MAX_DONE_BYTES: usize = JAMS_PAGE * 256 + SMALL_REPLY_MAX_BYTES;
}
impl ReplyResult for Told {
    const MAX_DONE_BYTES: usize = PEOPLE_PAGE * PERSON_BYTES + EVENTS_PAGE * DONE_BYTES + SMALL_REPLY_MAX_BYTES;
}
impl ReplyResult for Deleted {}
