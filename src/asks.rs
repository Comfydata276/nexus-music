//! Requests, asked of the Nexus server (`nexus_core::nexus::asks`): the calls, this PC's copy of
//! the library as core asks it, and the file an account's requests are kept in. What is known of
//! them, and every rule about them, is core's.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nexus_core::nexus::account::{Receipt, RequestId};
use nexus_core::nexus::asks::{self, Answer, Beside, Call, Found, FoundAlbum, FoundArtist, FoundSong, Kept, Kinds, Mbid, Message, Own, Refusal, Row, RowId, Sound, Suggested, Suggestion, This, Trouble, What, Which, Words};
use nexus_core::nexus::transport::{TransportError, TransportReply};

use crate::app_nexus_calls::{self as calls, Context};
use crate::requests::Wanted;
use crate::search::Index;

#[cfg(test)]
pub(crate) mod scene;
pub(crate) mod sound;

/// How long a page or a search goes on being asked for while the server says it is busy. (The
/// list of requests is not: core says when to look at that again.)
const READ_WAIT: Duration = Duration::from_secs(12);
const READ_PAUSE: Duration = Duration::from_secs(1);

/// Whether this person cannot ask for anything: looked at again (`requests::switched_off`).
pub(crate) fn turned_away(trouble: Trouble) -> bool {
    matches!(trouble, Trouble::Refused { reason: Refusal::SwitchedOff | Refusal::NotSetUp })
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

    pub fn artist(&self, artist_id: Mbid) -> Result<(FoundArtist, Vec<FoundAlbum>, Beside), Trouble> {
        self.call(Call::Artist { artist_id }, |answer| match answer {
            Answer::Artist { artist, albums, beside } => Some((artist, albums, beside)),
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

    /// A held file: it is the right one, or it is not and another is looked for.
    pub fn decide(&self, this: This, keep: bool) -> Result<Row, Trouble> {
        let id = this.row;
        self.call(if keep { Call::Keep { this } } else { Call::Another { this } }, move |answer| row(answer).filter(|row| row.row == id))
    }

    pub fn suggest(&self) -> Result<Vec<Suggestion>, Trouble> {
        self.call(Call::Suggest, |answer| match answer {
            Answer::Suggested { artists } => Some(artists),
            _ => None,
        })
    }

    /// Where something can be heard: the call is `Call::Clip` or `Call::Listen`.
    pub fn hear(&self, call: Call) -> Result<Sound, Trouble> {
        self.call(call, |answer| match answer {
            Answer::Sound { sound } => Some(sound),
            _ => None,
        })
    }

    fn call<T>(&self, call: Call, take: impl FnOnce(Answer) -> Option<T>) -> Result<T, Trouble> {
        // Only what changes nothing is sent again by itself.
        let waits = call.read_only() && !matches!(call, Call::Mine { .. });
        let body = asks::write_call(&Message { head: self.context.head(), call }).map_err(|_| Trouble::Refused { reason: Refusal::TooLarge })?;
        let began = Instant::now();
        let mut paused = Duration::ZERO;
        loop {
            match self.once(body.bytes()) {
                Err(Trouble::Busy { wait_ms }) if waits => {
                    let pause = Duration::from_millis(wait_ms).max(READ_PAUSE);
                    if began.elapsed().max(paused) + pause > READ_WAIT {
                        return Err(Trouble::Busy { wait_ms });
                    }
                    (self.pause)(pause);
                    paused += pause;
                }
                answer => return take(answer?).ok_or(Trouble::NoAnswer),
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
        asks::outcome(answer.status, &answer.body, |receipt| self.ours(receipt))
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

/// This PC's copy of the library, as core asks it. None before it has come.
pub(crate) struct Here<'a> {
    index: Option<&'a Index>,
    /// Its songs by title and artist, made when a name is first asked for: a long imported list
    /// asks for hundreds.
    names: OnceCell<HashMap<(String, String), Vec<&'a str>>>,
}

impl<'a> Here<'a> {
    pub fn of(index: Option<&'a Index>) -> Self {
        Self { index, names: OnceCell::new() }
    }

    fn songs(&self) -> &'a [crate::subsonic::Song] {
        self.index.map(|index| index.library.songs.as_slice()).unwrap_or_default()
    }
}

impl Own for Here<'_> {
    fn song(&self, id: &str) -> Option<String> {
        self.index?.song(id).map(|song| song.id.clone())
    }

    fn named(&self, title: &str, artist: &str) -> Vec<String> {
        let names = self.names.get_or_init(|| {
            let mut names: HashMap<_, Vec<&str>> = HashMap::new();
            for song in self.songs() {
                names.entry((song.title.to_lowercase(), song.artist.to_lowercase())).or_default().push(&song.id);
            }
            names
        });
        names.get(&(title.to_lowercase(), artist.to_lowercase())).map(|ids| ids.iter().map(|id| (*id).to_owned()).collect()).unwrap_or_default()
    }

    fn album(&self, id: &str) -> bool {
        self.index.is_some_and(|index| index.library.albums.iter().any(|album| album.id == id))
    }

    fn album_songs(&self, id: &str) -> Option<u32> {
        let index = self.index?;
        let count = index.library.songs.iter().filter(|song| song.album_id == id).count();
        Some(u32::try_from(count).unwrap_or(u32::MAX))
    }
}

/// Where what this PC keeps of an account's requests is, in the folder of its account.
pub(crate) fn kept_file(folder: &Path, context: Context) -> PathBuf {
    folder.join(format!("asks-{}-{}-{}.json", context.backend.to_hex(), context.account.get(), context.restore))
}

/// What is kept there. One that can't be read is put aside under another name, and it begins
/// again with nothing. None: there is a file that could be neither read nor moved, and nothing
/// is to be written over it.
pub(crate) fn read_kept(file: &Path) -> Option<Kept> {
    let bytes = match std::fs::read(file) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return None,
    };
    match Kept::read(bytes.as_deref()) {
        Ok(kept) => Some(kept),
        Err(_) => crate::config::set_aside(file).map(|_| Kept::default()),
    }
}

/// Where the artists last suggested to an account are, beside its requests.
pub(crate) fn suggested_file(folder: &Path, context: Context) -> PathBuf {
    folder.join(format!("suggested-{}-{}.json", context.backend.to_hex(), context.account.get()))
}

/// Nothing is lost with one that can't be read: they are asked for again.
pub(crate) fn read_suggested(file: &Path) -> Suggested {
    std::fs::read(file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

#[cfg(test)]
mod tests;
