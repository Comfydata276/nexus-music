//! For tests of the pages and of the window: a Nexus server that takes requests, answered for
//! here, and this PC's copy of the library. Both belong to the whole app, so a test holds the
//! window's loop (`test_loop`) for as long as it has them.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use nexus_core::nexus::account::{AccountId, Receipt, Reply, SessionId, Stamp, StampTag};
use nexus_core::nexus::asks::{self, Album, Row, RowId, Song, State, Text, What};
pub(crate) use nexus_core::nexus::asks::{Answer, Call, FoundAlbum, FoundArtist, Mbid};
use nexus_core::nexus::proto::BackendId;
use nexus_core::nexus::transport::{TransportError, TransportReply};

use crate::app_nexus_calls::Context;
use crate::pages::{CardData, Kind};
use crate::requests::Connection;
use crate::search::{Index, Library};

type Answers = Arc<dyn Fn(Call) -> Answer + Send + Sync>;

static SERVER: Mutex<Option<Answers>> = Mutex::new(None);

/// The number of the connection to it.
pub(crate) const ON: u64 = 7;

static NUMBER: AtomicU64 = AtomicU64::new(ON);

/// The connection ended (`end`), and whether they are signed in still.
static ENDED: Mutex<Option<bool>> = Mutex::new(None);

/// Nothing can be asked for any more, and a call that is out is let go of: Offline mode went on
/// or the server went away (`signed_in`), or they signed out.
pub(crate) fn end(signed_in: bool) {
    *ENDED.lock().unwrap() = Some(signed_in);
}

/// The connection is back under a new number (`number`), for the same test server.
pub(crate) fn resume(number: u64) {
    NUMBER.store(number, Ordering::SeqCst);
    *ENDED.lock().unwrap() = None;
}

static MORE: Mutex<bool> = Mutex::new(false);

/// Whether the server says in its hello that it has suggestions and something to hear.
pub(crate) fn has_more() {
    *MORE.lock().unwrap() = true;
}

pub(crate) fn more() -> Option<bool> {
    SERVER.lock().unwrap().is_some().then(|| *MORE.lock().unwrap())
}

static SOUND: Mutex<Option<String>> = Mutex::new(None);

/// Where the server gives out the files it holds (`sound_server`).
pub(crate) fn sounds_at(address: String) {
    *SOUND.lock().unwrap() = Some(address);
}

pub(crate) fn sound_address() -> Option<String> {
    SOUND.lock().unwrap().clone()
}

/// A place on this PC that answers every request with this sound, and says how long it is.
pub(crate) fn sound_server(sound: &'static [u8]) -> String {
    let address = crate::subsonic::fake::server(move |_, from, stream| {
        use std::io::Write;
        let rest = &sound[from.map_or(0, |from| usize::try_from(from).unwrap().min(sound.len()))..];
        let status = if from.is_some() { "206 Partial Content" } else { "200 OK" };
        let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", rest.len()).and_then(|_| stream.write_all(rest));
    });
    format!("{address}{}", asks::SOUND_PATH)
}

/// None: no test's server is there.
pub(crate) fn owns(of: Context) -> Option<bool> {
    SERVER.lock().unwrap().is_some().then(|| ENDED.lock().unwrap().unwrap_or(true) && context().same_session(of))
}

/// The server is there until this is dropped.
pub(crate) struct Scene;

impl Drop for Scene {
    fn drop(&mut self) {
        *SERVER.lock().unwrap() = None;
        *ENDED.lock().unwrap() = None;
        NUMBER.store(ON, Ordering::SeqCst);
        *MORE.lock().unwrap() = false;
        *SOUND.lock().unwrap() = None;
        crate::search::set_current(None);
    }
}

pub(crate) fn server(answers: impl Fn(Call) -> Answer + Send + Sync + 'static) -> Scene {
    *SERVER.lock().unwrap() = Some(Arc::new(answers));
    Scene
}

pub(crate) fn connection() -> Option<Connection> {
    (SERVER.lock().unwrap().is_some() && ENDED.lock().unwrap().is_none()).then(|| Connection { context: context(), number: NUMBER.load(Ordering::SeqCst) })
}

pub(super) fn post(body: &[u8]) -> Option<Result<TransportReply, TransportError>> {
    let answers = SERVER.lock().unwrap().clone()?;
    let who = context();
    let stamp = Stamp { backend: who.backend, restore: who.restore, account: who.account, life: who.life, change: 1, tag: StampTag::from_bytes([7; 32]) };
    let result = answers(asks::read_call(body).unwrap().call);
    if ENDED.lock().unwrap().is_some() { return Some(Err(TransportError::Stopped)); }
    let reply: asks::Reply = Reply::Done { result, receipt: Receipt { stamp, music_login_count: 1 } };
    Some(Ok(TransportReply { status: reply.status(), body: asks::write_reply(&reply).unwrap().bytes().to_vec() }))
}

/// Who is signed in at it.
pub(crate) fn who() -> Context {
    context()
}

fn context() -> Context {
    Context {
        generation: 3, backend: BackendId::from_bytes([3; 16]), account: AccountId::new(4).unwrap(), session: SessionId::new(8).unwrap(),
        restore: 2, life: 3, offline: false, verified: true, checking: false,
    }
}

/// This PC's copy of the library has these albums (id, title, artist), and nothing else.
pub(crate) fn library(albums: &[(&str, &str, &str)]) {
    let albums = albums.iter().map(|(id, title, artist)| CardData {
        kind: Kind::Album, id: (*id).into(), title: (*title).into(), subtitle: (*artist).into(), cover: format!("al-{id}"),
    }).collect();
    crate::search::set_current(Some(Index::new(Library { albums, ..Default::default() })));
}

/// It has these songs (what was asked for, by [`song`]), and nothing else.
pub(crate) fn library_songs(songs: &[Song]) {
    let songs = songs.iter().map(|song| crate::subsonic::Song {
        id: format!("song:recording:{}", song.recording_id.as_ref().unwrap().as_str()),
        title: song.title.as_str().into(), artist: song.artist.as_str().into(), album: "Cartography of Rain".into(), album_id: "own".into(), size: 1,
        ..Default::default()
    }).collect();
    crate::search::set_current(Some(Index::new(Library { songs, ..Default::default() })));
}

// ---- what was asked for ---------------------------------------------------------------------------

pub(crate) fn text(text: &str) -> Text {
    Text::new(text).unwrap()
}

pub(crate) fn mbid(n: u64) -> Mbid {
    Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}")).unwrap()
}

pub(crate) fn song(n: u64, title: &str) -> Song {
    Song {
        recording_id: Some(mbid(n)), artist_id: Some(mbid(1)), album: Some(text("Cartography of Rain")), album_id: Some(mbid(100)),
        ..Song::named(text(title), text("Brindle Hollow"))
    }
}

pub(crate) fn album(n: u64, title: &str) -> FoundAlbum {
    FoundAlbum {
        album: Album { album_id: mbid(n), artist_id: mbid(1), title: text(title), artist: text("Brindle Hollow") },
        single: false, have: false, here: None, of: None, year: Some(1998), picture: None,
    }
}

pub(crate) fn artist(n: u64, name: &str) -> FoundArtist {
    FoundArtist { artist_id: mbid(n), name: text(name), about: None, picture: None }
}

/// (All of a test's are asked for at the same moment: their order is that of their numbers,
/// however long making them takes.)
pub(crate) fn row(n: u64, what: What, state: State) -> Row {
    static NOW: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap());
    Row {
        row: RowId(n.try_into().unwrap()), what, picture: None, asked_ms: *NOW, state,
        why: None, arrived_ms: None, here: 0, of: 1, percent: None, held: Vec::new(), may_decide: false, may_take_back: state != State::Here, may_try_again: state == State::Failed,
    }
}
