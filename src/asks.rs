//! Requests, asked of the Nexus server (`nexus_core::nexus::asks`): the calls, and where what
//! was asked for is in this PC's own copy of the library. What is known of a person's requests
//! is in [`known`], and what outlives the app in [`kept`]: neither knows of a window or a thread.

use std::time::{Duration, Instant};

use nexus_core::nexus::account::{self, NotAllowed, Receipt, Reply, RequestId};
use nexus_core::nexus::asks::{self, Album, Answer, Call, FoundAlbum, FoundArtist, FoundSong, Kinds, Mbid, Message, Refusal, Row, RowId, Song, What, Which, Words};
use nexus_core::nexus::requests::{TransportError, TransportReply};

use crate::app_nexus_calls::{self as calls, Context};
use crate::requests::Wanted;

pub(crate) mod kept;
pub(crate) mod known;
#[cfg(test)]
pub(crate) mod scene;

/// How long a read goes on being asked while the server says it is busy.
const READ_WAIT: Duration = Duration::from_secs(12);
const READ_PAUSE: Duration = Duration::from_secs(1);

/// Why a call has no answer to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trouble {
    /// Nobody waits for it any more: signed out, Offline, or a search that was left.
    Stopped,
    /// No answer came, or none that could be read: whether it was done is not known.
    NoAnswer,
    /// The server had no turn for it, and did nothing.
    Busy,
    Refused(Refusal),
}

impl Trouble {
    pub fn sentence(self) -> &'static str {
        match self {
            Self::Refused(reason) => reason.sentence(),
            Self::Busy => Refusal::Busy.sentence(),
            Self::Stopped | Self::NoAnswer => nexus_core::nexus::requests::APP_UNAVAILABLE,
        }
    }

    /// Whether the same press may be sent again as it was, with its request id: nothing says
    /// that it was turned down.
    pub fn may_have_been_taken(self) -> bool {
        !matches!(self, Self::Refused(_))
    }
}

/// What a search found beyond the library.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Found {
    /// False: the server could not look. Nothing found is then not "nothing there".
    pub looked: bool,
    pub songs: Vec<FoundSong>,
    pub albums: Vec<FoundAlbum>,
    pub artists: Vec<FoundArtist>,
}

type Post<'a> = dyn Fn(&[u8]) -> Result<TransportReply, TransportError> + 'a;

pub(crate) struct Client<'a> {
    context: Context,
    send: Box<Post<'a>>,
    wanted: Option<Wanted>,
    pause: fn(Duration),
}

fn post(context: Context, body: &[u8]) -> Result<TransportReply, TransportError> {
    #[cfg(test)]
    if let Some(answer) = scene::post(body) { return answer; }
    calls::post(context, asks::PATH, body)
}

impl Client<'static> {
    pub fn new(context: Context) -> Self {
        Self { context, send: Box::new(move |body| post(context, body)), wanted: None, pause: std::thread::sleep }
    }

    /// For one search: it stops once nobody wants the search, and until then waits for room.
    pub fn for_search(context: Context, wanted: Wanted) -> Self {
        let waits = wanted.clone();
        let send = move |body: &[u8]| {
            let waits = waits.clone();
            calls::WAITS.set(Some(Box::new(move || waits())));
            let answer = post(context, body);
            calls::WAITS.set(None);
            answer
        };
        Self { context, send: Box::new(send), wanted: Some(wanted), pause: std::thread::sleep }
    }
}

impl Client<'_> {
    pub fn status(&self) -> Result<(bool, bool), Trouble> {
        self.call(Call::Status, |answer| match answer {
            Answer::Status { on, reachable } => Some((on, reachable)),
            _ => None,
        })
    }

    pub fn find(&self, words: Words, kinds: Kinds) -> Result<Found, Trouble> {
        self.call(Call::Find { words, kinds }, |answer| match answer {
            Answer::Found { looked, songs, albums, artists } => Some(Found { looked, songs, albums, artists }),
            _ => None,
        })
    }

    pub fn artist(&self, artist_id: Mbid) -> Result<(FoundArtist, Vec<FoundAlbum>), Trouble> {
        self.call(Call::Artist { artist_id }, |answer| match answer {
            Answer::Artist { artist, albums } => Some((artist, albums)),
            _ => None,
        })
    }

    pub fn album(&self, album_id: Mbid) -> Result<(FoundAlbum, Vec<FoundSong>), Trouble> {
        self.call(Call::Album { album_id }, |answer| match answer {
            Answer::Album { album, songs } => Some((album, songs)),
            _ => None,
        })
    }

    pub fn ask(&self, request_id: RequestId, what: What) -> Result<Row, Trouble> {
        self.call(Call::Ask { request_id, what }, row)
    }

    /// How many of them were written down.
    pub fn ask_many(&self, request_id: RequestId, what: Vec<What>) -> Result<u32, Trouble> {
        let most = u32::try_from(what.len()).unwrap_or(u32::MAX);
        self.call(Call::AskMany { request_id, what }, |answer| match answer {
            Answer::Taken { count } => Some(count.min(most)),
            _ => None,
        })
    }

    pub fn mine(&self, before: Option<RowId>) -> Result<(Vec<Row>, bool), Trouble> {
        self.call(Call::Mine { before, which: Which::All }, |answer| match answer {
            Answer::Mine { rows, more } => Some((rows, more)),
            _ => None,
        })
    }

    pub fn take_back(&self, id: RowId) -> Result<Row, Trouble> {
        self.call(Call::TakeBack { row: id }, move |answer| row(answer).filter(|row| row.row == id))
    }

    pub fn again(&self, id: RowId) -> Result<Row, Trouble> {
        self.call(Call::Again { row: id }, move |answer| row(answer).filter(|row| row.row == id))
    }

    fn call<T>(&self, call: Call, take: impl FnOnce(Answer) -> Option<T>) -> Result<T, Trouble> {
        let read_only = call.read_only();
        let body = asks::write_call(&Message { head: self.context.head(), call }).map_err(|_| Trouble::Refused(Refusal::TooLarge))?;
        let began = Instant::now();
        let mut paused = Duration::ZERO;
        loop {
            match self.once(body.bytes()) {
                // Only what changes nothing is sent again by itself.
                Err(Trouble::Busy) if read_only && began.elapsed().max(paused) < READ_WAIT => {
                    (self.pause)(READ_PAUSE);
                    paused += READ_PAUSE;
                }
                Err(trouble) => return Err(trouble),
                Ok(Answer::Refused { reason }) => return Err(Trouble::Refused(reason)),
                Ok(answer) => return take(answer).ok_or(Trouble::NoAnswer),
            }
        }
    }

    fn once(&self, body: &[u8]) -> Result<Answer, Trouble> {
        if self.wanted.as_ref().is_some_and(|wanted| !wanted()) {
            return Err(Trouble::Stopped);
        }
        let answer = (self.send)(body).map_err(|error| match error {
            TransportError::Stopped => Trouble::Stopped,
            _ => Trouble::NoAnswer,
        })?;
        match asks::read_reply(answer.status, &answer.body).map_err(|_| Trouble::NoAnswer)? {
            Reply::Done { result, receipt } if self.ours(&receipt) => Ok(result),
            Reply::RefusedWithReceipt(refused) if self.ours(refused.receipt()) => Err(refusal(refused.reason())),
            Reply::Done { .. } | Reply::RefusedWithReceipt(_) => Err(Trouble::Stopped),
            Reply::Refused(reason) => Err(refusal(&reason)),
        }
    }

    /// An answer made for another account, or by a server put back to an earlier day, is none.
    fn ours(&self, receipt: &Receipt) -> bool {
        receipt.stamp.backend == self.context.backend && receipt.stamp.account == self.context.account && receipt.stamp.restore == self.context.restore
    }
}

fn row(answer: Answer) -> Option<Row> {
    match answer {
        Answer::Row { row } => Some(row),
        _ => None,
    }
}

fn refusal(reason: &account::Refusal) -> Trouble {
    match reason {
        account::Refusal::Busy { .. } | account::Refusal::TooManyTries(_) => Trouble::Busy,
        account::Refusal::NotAllowed(NotAllowed::Denied) => Trouble::Refused(Refusal::SwitchedOff),
        account::Refusal::NotSignedIn(_) | account::Refusal::NotAllowed(NotAllowed::AccountOff | NotAllowed::NoSuchDevice) => Trouble::Stopped,
        account::Refusal::NotAllowed(_) | account::Refusal::Malformed | account::Refusal::NotDealtWith => Trouble::Refused(Refusal::NotDealtWith),
    }
}

/// Where a song that was asked for is in this PC's copy of the library, by its id there. By its
/// recording; a song nobody has a MusicBrainz id for, by its names, if only one goes by them.
pub(crate) fn song_here(index: &crate::search::Index, song: &Song) -> Option<String> {
    let songs = &index.library.songs;
    if let Some(recording) = &song.recording_id {
        return index.song(&format!("song:recording:{}", recording.as_str())).map(|found| found.id.clone());
    }
    let same = |a: &str, b: &str| a.to_lowercase() == b.to_lowercase();
    let named = songs.iter().filter(|found| same(&found.title, song.title.as_str()) && same(&found.artist, song.artist.as_str())).collect();
    let mut one = crate::ids::one_of_each(named, |found: &&crate::subsonic::Song| &found.id);
    if one.len() == 1 { one.pop().map(|found| found.id.clone()) } else { None }
}

/// The same for an album: only its release group says which it is.
pub(crate) fn album_here(index: &crate::search::Index, album: &Album) -> Option<String> {
    let id = format!("album:release-group:{}", album.album_id.as_str());
    index.library.albums.iter().any(|found| found.id == id).then_some(id)
}

#[cfg(test)]
mod tests;
