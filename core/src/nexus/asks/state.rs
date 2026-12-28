//! Where a request has got to: what each of Aurral's own states means, and what follows from
//! it for the person.

use super::{Row, RowId};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;

/// A closed list. One a later server might add reads as "looking for it".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Written down here; Aurral has not been told yet.
    Asked,
    Coming,
    /// Aurral holds a file that somebody has to look at.
    Check,
    /// An album of which some songs came and no more are being looked for.
    Part,
    NotOut,
    Here,
    Failed,
    TakenBack,
    /// Aurral is looking for it.
    #[serde(other)]
    Waiting,
}

/// Why it is as it is, where there is something to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// It did not come, and the cause is not known: a song that isn't offered, a file that was
    /// wrong, one that Aurral could not put away. Not that nobody has it.
    NotFound,
    /// The download broke off or was refused, or Aurral's own downloader was away: not that
    /// nobody has it.
    /// With [`State::Asked`] it is asked for again by the server, by itself. An app that came
    /// before this word reads it as nothing to say.
    Interrupted,
    /// Aurral has nowhere to download from (`download_source_missing`): for its admin to put
    /// right. A download that broke off is [`Why::Interrupted`].
    SourceFailed,
    NeedsReview,
    /// Aurral does not let this person ask for it.
    NotAllowed,
    /// The names and the ids do not go together, or the album has no list of songs.
    Unclear,
    /// Aurral has not answered yet: it is asked again.
    Unreachable,
    /// Aurral was asked more than once and never took it up: the catalogue it looks things up in
    /// did not answer. Nobody is looking for it, so it does not say that anybody is.
    NotTaken,
    /// Aurral no longer knows of it.
    Gone,
    /// With [`State::TakenBack`]: Aurral took it back, and could not make sure that what was
    /// downloading it stopped. Nobody here can tell whether it did. An app that came before this
    /// word reads it as nothing to say.
    NotCleared,
}

/// A code of a later server's is nothing to say.
pub(super) fn why<'de, D: Deserializer<'de>>(input: D) -> Result<Option<Why>, D::Error> {
    let text = Option::<String>::deserialize(input)?;
    Ok(text.and_then(|text| serde_json::from_value(text.into()).ok()))
}

impl State {
    /// Not finished: it counts towards the most that may be open, and Aurral is asked how it
    /// is doing.
    pub fn open(self) -> bool {
        matches!(self, Self::Asked | Self::Waiting | Self::Coming | Self::Check | Self::NotOut)
    }

    /// Nothing came, or not all of it. **Not the end of it**: Aurral looks again about once a day,
    /// by itself, for most of them, until it is here or taken back (not for what is not watched or
    /// was cancelled there, so nobody is promised it). It does not count towards the most that may
    /// be open, and is kept without a limit of days ([`super::MISSING_PER_PERSON`]).
    pub fn missing(self) -> bool {
        matches!(self, Self::Failed | Self::Part)
    }

    /// Taking back one that failed, or came in part, is how a person stops any further search.
    /// What has come of it stays.
    pub fn may_take_back(self) -> bool {
        self.open() || self.missing()
    }

    pub fn may_try_again(self) -> bool {
        self.missing() || self == Self::TakenBack
    }

    /// The short words for it in a list.
    pub fn words(self) -> &'static str {
        match self {
            Self::Asked => "Asked for",
            Self::Waiting => "Looking for it",
            Self::Coming => "Downloading",
            Self::Check => "Needs a check",
            Self::Part => "Partly here",
            Self::NotOut => "Not released yet",
            Self::Here => "In your library",
            Self::Failed => "Couldn't get it",
            Self::TakenBack => "Cancelled",
        }
    }
}

/// The state of a song, by the `status` of its job in Aurral (3.5.2), and whether the library
/// answers for the song. None: a status this version does not know, to be noted in the
/// server's log and shown as [`State::Waiting`].
///
/// Only the library makes it "in your library": a job that is done, or has gone, is no proof.
pub fn song_state(status: &str, in_library: bool) -> Option<State> {
    Some(match status {
        _ if in_library => State::Here,
        // "saved" is noted down there and not looked for yet: no file has come.
        "pending" | "saved" => State::Waiting,
        // The file is there, and Aurral has still to put it in the library.
        "downloading" | "done" => State::Coming,
        "blocked" => State::Check,
        "failed" => State::Failed,
        "cancel_requested" | "cancelled" => State::TakenBack,
        _ => return None,
    })
}

/// The `counts` of an album's status in Aurral's answer: how many of its songs are where.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct AlbumJobs {
    pub total: u32,
    /// In the library.
    pub available: u32,
    pub saved: u32,
    pub pending: u32,
    pub downloading: u32,
    pub done: u32,
    pub cancel_requested: u32,
}

impl AlbumJobs {
    /// Whether a song of it may still come by itself. One that waits for a check does not.
    pub fn open(&self) -> bool {
        [self.saved, self.pending, self.downloading, self.done, self.cancel_requested].iter().any(|jobs| *jobs > 0)
    }
}

/// The state of an album, by its `status`, `counts` and `recovery.code` in Aurral's answer, and
/// why where that says it. None as in [`song_state`]. An album Aurral leaves out of its answer
/// has no state: it is what it was, with [`Why::Gone`] once Aurral says it is not there.
pub fn album_state(status: &str, jobs: &AlbumJobs, recovery: Option<&str>) -> Option<(State, Option<Why>)> {
    let open = jobs.open();
    // What came stays, whatever became of the rest.
    let part = jobs.available > 0 && !open;
    // "blocked" is two things: a song needs a check, or Aurral has nowhere to download from.
    let no_source = recovery == Some("download_source_missing");
    Some(match status {
        "complete" => (State::Here, None),
        "queued" => (State::Waiting, None),
        "missing" if open => (State::Waiting, None),
        "downloading" => (State::Coming, None),
        "partial" if open => (State::Coming, None),
        "blocked" if !no_source => (State::Check, Some(Why::NeedsReview)),
        "blocked" => (if part { State::Part } else { State::Failed }, Some(Why::SourceFailed)),
        "partial" => (State::Part, None),
        "unreleased" => (State::NotOut, None),
        "failed" | "missing" => (State::Failed, None),
        "cancelled" => (if part { State::Part } else { State::TakenBack }, None),
        _ => return None,
    })
}

/// Which requests have arrived since the last look, to say so once: those that are in the
/// library now and were not finished when last seen. A request first seen when it is already
/// here says nothing (another device of the person's, or an app opened after a long time,
/// has not been told of it being asked for), and neither does one that was taken back.
///
/// Give [`Arrivals::look`] the row of every answer to `ask` and `again` at once, and the rows of
/// `mine` asked with `all`: **a row leaves the list of `open` ones just as it arrives**. Read
/// `mine` down to [`Arrivals::oldest`], as many pages as that takes: what was asked for long
/// ago may be far down when it comes.
///
/// Kept with the account, so that what arrives while the app is closed is said at the next
/// start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Arrivals {
    waited_for: BTreeSet<RowId>,
}

impl Arrivals {
    /// Takes the rows of a `mine` that was read whole or in part, and gives those that have
    /// arrived. A row not among them is as it was.
    pub fn look<'a>(&mut self, rows: impl IntoIterator<Item = &'a Row>) -> Vec<&'a Row> {
        let mut arrived = Vec::new();
        for row in rows {
            if row.state.open() || row.state.missing() {
                self.waited_for.insert(row.row);
            } else if self.waited_for.remove(&row.row) && row.state == State::Here {
                arrived.push(row);
            }
        }
        arrived
    }

    /// The oldest request waited for: `mine` is read down to this row, and no further.
    pub fn oldest(&self) -> Option<RowId> {
        self.waited_for.first().copied()
    }

    /// Whether anything is waited for: if not, there is nothing to ask the server about.
    pub fn waiting(&self) -> bool {
        !self.waited_for.is_empty()
    }

    /// The server keeps a finished request for 30 days and then has no row for it: with every
    /// row down to [`Arrivals::oldest`] in hand, what is not among them is not waited for.
    pub fn only<'a>(&mut self, rows: impl IntoIterator<Item = &'a Row>) {
        let there: BTreeSet<RowId> = rows.into_iter().map(|row| row.row).collect();
        self.waited_for.retain(|row| there.contains(row));
    }
}
