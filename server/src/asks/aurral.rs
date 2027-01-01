//! What is asked of Aurral for requests (3.5.2), and its answers read into this server's own
//! words. All of it is asked as the person who wants it, so that Aurral has it in their name,
//! but for what takes the admin: how everybody's jobs are doing and which of them are held, a job
//! that Aurral has in another person's name, the file it is held for, no longer watching an album,
//! and what Aurral is set to take.
//!
//! **What shapes it:**
//! - Asking twice is harmless: Aurral gives the job there is, or says the song is there.
//! - A job may be somebody else's: two people who want one song share it.
//! - Asking for a song *with its album* fetches a second copy of one the library has on another
//!   album, and the catalogue does not know the library's untagged songs. So whether it is
//!   there on any album is asked first, by its names and ID ([`Aurral::owned`]).
//! - Nothing is taken for "in the library" but the library's own answer: a job that has gone
//!   from the list says nothing.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::http::Method;
use axum::http::header::LOCATION;
use nexus_core::nexus::asks::{self, Album, AlbumJobs, Beside, ClipAddress, Doubt, FOUND_MAX, FoundAlbum, FoundArtist, FoundSong, Held, HeldId, Mbid, Picture, Refusal, Song, State, Story, Suggestion, Text, Why, BECAUSE_MAX};
use nexus_core::nexus::admin::asks::Sources;
use nexus_core::nexus::music::OwnLogin;
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use zeroize::Zeroizing;

use super::held::Blocked;
use crate::music::{MusicClient, Opened};
use crate::music::aurral::{As, Login};

/// One search or page: the catalogue behind Aurral may be asked for it, at its own pace.
pub(super) const CATALOGUE_WITHIN: Duration = Duration::from_secs(20);
const ASK_WITHIN: Duration = Duration::from_secs(30);
const LOOK_WITHIN: Duration = Duration::from_secs(10);
/// For a held file to begin.
const SOUND_WITHIN: Duration = Duration::from_secs(5);
const PAGE_BYTES: usize = 4 * 1024 * 1024;
/// Jobs are about 1.5 KB each, and somebody may have asked for a list of thousands.
const JOBS_BYTES: usize = 32 * 1024 * 1024;
const SMALL_BYTES: usize = 256 * 1024;
const LOOKUP_AT_ONCE: usize = 100;

/// Why a question has no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trouble {
    /// No answer, or one from something between here and Aurral. Worth asking again.
    Unreachable,
    /// Too many calls; when to come back, if it said.
    TooMany(Option<Duration>),
    /// The name and password are not taken.
    Login,
    /// Taken, but this may not be done.
    NotAllowed,
    /// What this is about is in another person's name, or no longer runs.
    NotYours,
    /// Aurral could not tell which one is meant, or knows no songs of it.
    Unclear,
    /// The catalogue behind Aurral gave nothing for it: it is away, or there is no such album.
    NoCatalogue,
    /// There is no such thing.
    Missing,
    /// It had already ended.
    TooLate,
    /// Something went wrong inside Aurral.
    Failed,
    /// Not an answer this version gives.
    Strange,
    /// There is nothing to be had for this one: the very words for it.
    Said(Refusal),
}

/// A song the library has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Owned { pub recording: Option<Mbid> }

/// What came of asking for something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Told {
    /// In the library; for a song, with the recording's ID if that was said.
    Here(Option<Mbid>),
    /// Under way, with Aurral's numbers for it. A song Aurral already watched for may have no
    /// job yet.
    Under { jobs: Vec<String>, album: Option<String>, group: Option<String> },
}

/// How one thing is doing, as Aurral has it now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Doing {
    pub state: State,
    pub why: Option<Why>,
    pub here: u32,
    pub of: u32,
}

/// How a job that failed ended, as far as Aurral's words for it tell. Of what it says of each of
/// its sources, the last of these counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum End {
    NotFound,
    /// It had a file to download, and its last words are that it found no other. That one may
    /// have broken off, or have come and been refused.
    Guessed,
    /// The download broke off, or Aurral's downloader was away: Aurral says so.
    BrokeOff,
    /// A file came, and was not the song or not good enough: Aurral says so. Another attempt would
    /// fetch the same.
    Refused,
}

/// A job of Aurral's: how it is doing, and the album its song is of.
#[derive(Debug, Clone)]
pub(super) struct Fetch {
    pub doing: Doing,
    /// It names the file it is downloading, or was to.
    pub begun: bool,
    /// A file from the album's folder failed verification and Aurral let the song go to be
    /// looked for singly.
    pub wrong_album_file: bool,
    /// How it ended, if it failed.
    pub end: End,
    /// The same if it did name a file.
    pub end_if_begun: End,
    pub album: Option<Mbid>,
}

/// The same of an album, and what Aurral's word for it does not say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AlbumDoing {
    pub doing: Doing,
    /// Nothing of it is being fetched any more: the downloads have ended, and the library does
    /// not have all of their songs. Aurral calls that "downloading" for as long as it lasts.
    pub to_put_away: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Found {
    pub looked: bool,
    pub songs: Vec<FoundSong>,
    pub albums: Vec<FoundAlbum>,
    pub artists: Vec<FoundArtist>,
}

/// Who a question is asked as: the person whose request it is, or the admin.
#[derive(Clone, Copy)]
pub(super) enum Who<'a> {
    Own(&'a OwnLogin),
    Admin(&'a Login),
}

pub(super) struct Aurral<'a> {
    pub client: &'a MusicClient,
    pub address: &'a str,
}

impl Aurral<'_> {
    async fn ask(
        &self, who: Who<'_>, method: Method, path: &str, body: &[u8], ceiling: usize, within: Duration,
    ) -> Result<(u16, Vec<u8>), Trouble> {
        let (status, body, retry) = self.answer(who, method, path, body, ceiling, within).await?;
        match status {
            429 => return Err(Trouble::TooMany(retry.and_then(|s| s.trim().parse().ok()).map(|s: u64| Duration::from_secs(s.clamp(1, 900))))),
            401 => return Err(Trouble::Login),
            502 | 504 => return Err(Trouble::Unreachable),
            _ => {}
        }
        let body = body.ok_or(Trouble::Strange)?;
        // A proxy's own page is not Aurral's answer, whatever its number.
        if !matches!(body.iter().find(|byte| !byte.is_ascii_whitespace()), Some(b'{' | b'[')) {
            return Err(if status >= 400 { Trouble::Unreachable } else { Trouble::Strange });
        }
        match status {
            200..=299 => Ok((status, body)),
            400 | 422 => Err(Trouble::Unclear),
            403 => Err(if not_theirs(&body) { Trouble::NotYours } else { Trouble::NotAllowed }),
            404 => Err(Trouble::Missing),
            409 => Err(Trouble::TooLate),
            503 => Err(Trouble::NoCatalogue),
            _ => Err(Trouble::Failed),
        }
    }

    /// Its answer, whatever that is.
    async fn answer(
        &self, who: Who<'_>, method: Method, path: &str, body: &[u8], ceiling: usize, within: Duration,
    ) -> Result<(u16, Option<Vec<u8>>, Option<String>), Trouble> {
        self.client.catalogue(self.address, path, method, &*self.header(who)?, body, ceiling, within).await.ok_or(Trouble::Unreachable)
    }

    fn header(&self, who: Who<'_>) -> Result<Zeroizing<String>, Trouble> {
        Ok(match who {
            // A person's own is given only for the address it was checked with.
            Who::Own(login) => Zeroizing::new(login.authorization(self.address).ok_or(Trouble::Login)?.to_owned()),
            Who::Admin(login) => As::SignedIn(login).header(),
        })
    }

    /// The head of an answer, with its body still to come.
    async fn open(&self, who: Who<'_>, path: &str, range: Option<&str>, within: Duration) -> Result<Opened, Trouble> {
        let opened = self.client.open(self.address, path, Some(&self.header(who)?), range, within).await.ok_or(Trouble::Unreachable)?;
        match opened.status {
            401 => Err(Trouble::Login),
            429 => Err(Trouble::TooMany(None)),
            500..=599 => Err(Trouble::Unreachable),
            _ => Ok(opened),
        }
    }

    async fn get<T: DeserializeOwned>(&self, who: Who<'_>, path: &str, ceiling: usize, within: Duration) -> Result<T, Trouble> {
        let (_, body) = self.ask(who, Method::GET, path, &[], ceiling, within).await?;
        serde_json::from_slice(&body).map_err(|_| Trouble::Strange)
    }

    /// The song as the library has it, on any album, if it does: with the recording's ID, where
    /// its file has one.
    pub(super) async fn owned(&self, who: Who<'_>, song: &Song) -> Result<Option<Owned>, Trouble> {
        #[derive(Deserialize)]
        struct Answer { owned: Option<Known> }
        #[derive(Deserialize)]
        struct Known { #[serde(default, rename = "trackMbid")] recording: Option<String> }
        let mut query = Query::new("/api/library/downloads/track");
        query.add("artistName", song.artist.as_str()).add("trackName", song.title.as_str());
        if let Some(recording) = &song.recording_id { query.add("trackMbid", recording.as_str()); }
        let answer: Answer = self.get(who, &query.path(), SMALL_BYTES, LOOK_WITHIN).await?;
        Ok(answer.owned.map(|known| Owned { recording: known.recording.as_deref().and_then(Mbid::new) }))
    }

    /// Asks for one song, as the person. Whether we have it is asked before ([`Self::owned`]).
    pub(super) async fn song(&self, who: Who<'_>, song: &Song) -> Result<Told, Trouble> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Answer {
            #[serde(default)] already_owned: bool,
            #[serde(default)] reused: bool,
            #[serde(default)] job_id: Option<String>,
        }
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            artist_name: &'a str,
            track_name: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")] track_mbid: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")] artist_mbid: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")] album_name: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")] album_mbid: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")] duration_ms: Option<u32>,
            #[serde(skip_serializing_if = "Option::is_none")] track_number: Option<u16>,
            #[serde(skip_serializing_if = "Option::is_none")] disc_number: Option<u16>,
        }
        let body = serde_json::to_vec(&Body {
            artist_name: song.artist.as_str(), track_name: song.title.as_str(),
            track_mbid: song.recording_id.as_ref().map(Mbid::as_str), artist_mbid: song.artist_id.as_ref().map(Mbid::as_str),
            album_name: song.album.as_ref().map(Text::as_str), album_mbid: song.album_id.as_ref().map(Mbid::as_str),
            duration_ms: song.length_ms, track_number: song.track, disc_number: song.disc,
        }).map_err(|_| Trouble::Strange)?;
        let (_, reply) = self.ask(who, Method::POST, "/api/library/downloads/track", &body, SMALL_BYTES, ASK_WITHIN).await?;
        let answer: Answer = serde_json::from_slice(&reply).map_err(|_| Trouble::Strange)?;
        if answer.already_owned || answer.reused { return Ok(Told::Here(None)); }
        Ok(Told::Under { jobs: answer.job_id.into_iter().filter(|id| number(id)).collect(), album: None, group: None })
    }

    /// Asks for an album, as the person. One that is all there is `complete` at once. So is one
    /// Aurral has some songs of while its catalogue does not answer: it goes by those, and says
    /// nothing of the rest. That is no answer yet, and is asked again as any album is whose
    /// details could not be had.
    pub(super) async fn album(&self, who: Who<'_>, album: &Album) -> Result<Told, Trouble> {
        #[derive(Deserialize)]
        struct Answer { album: Made }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Made {
            id: Id,
            #[serde(default)] job_ids: Vec<String>,
            #[serde(default)] request_group_id: Option<String>,
            #[serde(default)] album_status: Option<AlbumStatus>,
        }
        let body = serde_json::to_vec(&serde_json::json!({
            "albumMbid": album.album_id, "albumName": album.title, "artistMbid": album.artist_id, "artistName": album.artist,
        })).map_err(|_| Trouble::Strange)?;
        let (_, reply) = self.ask(who, Method::POST, "/api/library/albums/request", &body, PAGE_BYTES, ASK_WITHIN).await?;
        let Answer { album: made } = serde_json::from_slice(&reply).map_err(|_| Trouble::Strange)?;
        if made.album_status.is_some_and(|status| status.status == "complete") {
            let listed = self.lookup(who, &[album.album_id.as_str()]).await?;
            let whole = listed.get(album.album_id.as_str()).is_none_or(Shelved::is_whole);
            return if whole { Ok(Told::Here(None)) } else { Err(Trouble::NoCatalogue) };
        }
        Ok(Told::Under {
            jobs: made.job_ids.into_iter().filter(|id| number(id)).collect(),
            album: Some(made.id.text().filter(|id| number(id)).ok_or(Trouble::Strange)?),
            group: made.request_group_id.filter(|id| number(id)),
        })
    }

    /// The jobs in `status` (one of Aurral's own words), as the admin: by number.
    pub(super) async fn jobs(&self, admin: Who<'_>, status: &str) -> Result<HashMap<String, Fetch>, Trouble> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Job {
            id: String,
            status: String,
            #[serde(default)] error: Option<String>,
            #[serde(default)] download_client_id: Option<IgnoredAny>,
            #[serde(default)] remote_filename: Option<IgnoredAny>,
            #[serde(default)] album_mbid: Option<String>,
        }
        let mut query = Query::new("/api/playlists/jobs");
        query.add("status", status);
        let jobs: Vec<Job> = self.get(admin, &query.path(), JOBS_BYTES, LOOK_WITHIN).await?;
        Ok(jobs.into_iter().map(|job| {
            let begun = job.download_client_id.is_some() || job.remote_filename.is_some();
            let wrong_album_file = !begun && job.error.as_deref().is_some_and(|error| error.starts_with(WRONG_ALBUM_FILE));
            let end = |begun| job.error.as_deref().map_or(End::NotFound, |error| ended(error, begun));
            let fetch = Fetch {
                doing: job_doing(&job.status, job.error.as_deref(), begun), begun, wrong_album_file,
                end: end(begun), end_if_begun: end(true), album: job.album_mbid.as_deref().and_then(Mbid::new),
            };
            (job.id, fetch)
        }).collect())
    }

    /// The downloads that wait for a check, the longest held first, and how each is doing.
    pub(super) async fn blocked_jobs(&self, admin: Who<'_>) -> Result<(Vec<Blocked>, HashMap<String, Doing>), Trouble> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Job {
            id: String,
            track_name: String,
            #[serde(default)] error: Option<String>,
            /// When it was found.
            #[serde(default)] completed_at: Option<u64>,
            #[serde(default)] album_mbid: Option<String>,
            #[serde(default)] playlist_type: Option<String>,
        }
        let jobs: Vec<Job> = self.get(admin, "/api/playlists/jobs?status=blocked", JOBS_BYTES, LOOK_WITHIN).await?;
        let doing = jobs.iter().map(|job| (job.id.clone(), job_doing("blocked", None, false))).collect();
        let mut blocked: Vec<Blocked> = jobs.into_iter().filter_map(|job| Some(Blocked {
            held: Held {
                held: HeldId::new(&job.id)?, found_ms: job.completed_at?, title: Text::new(&job.track_name)?,
                doubts: Doubt::read(job.error.as_deref().unwrap_or("")),
            },
            album: job.album_mbid.as_deref().filter(|_| job.playlist_type.as_deref() == Some("library")).and_then(Mbid::new),
        })).collect();
        blocked.sort_by(|a, b| (a.held.found_ms, a.held.held.as_str()).cmp(&(b.held.found_ms, b.held.held.as_str())));
        Ok((blocked, doing))
    }

    pub(super) async fn blocked(&self, admin: Who<'_>) -> Result<Vec<Blocked>, Trouble> {
        self.blocked_jobs(admin).await.map(|(blocked, _)| blocked)
    }

    /// Puts the file a job is held for into the library. `Missing`: it is not held.
    pub(super) async fn approve_job(&self, who: Who<'_>, job: &str) -> Result<(), Trouble> {
        self.ask(who, Method::POST, &format!("/api/playlists/jobs/{}/approve", part(job)), b"{}", SMALL_BYTES, ASK_WITHIN).await.map(|_| ())
    }

    /// The file a job is held for, as it comes.
    pub(super) async fn held_file(&self, admin: Who<'_>, job: &str, range: Option<&str>) -> Result<Opened, Trouble> {
        self.open(admin, &format!("/api/playlists/staging-stream/{}", part(job)), range, SOUND_WITHIN).await
    }

    /// What Aurral takes music from. Its answer holds other services' passwords too: these two
    /// things are read out of it, and the rest is let go.
    pub(super) async fn sources(&self, admin: Who<'_>) -> Result<Sources, Trouble> {
        #[derive(Deserialize)]
        struct Answer { #[serde(rename = "qualityProfile")] quality: Quality, integrations: Integrations }
        #[derive(Deserialize)]
        struct Quality { enabled: Vec<String> }
        #[derive(Deserialize)]
        struct Integrations { ytdlp: YouTube }
        #[derive(Deserialize)]
        struct YouTube { enabled: bool }
        let answer: Answer = self.get(admin, "/api/settings", PAGE_BYTES, CATALOGUE_WITHIN).await?;
        if answer.quality.enabled.is_empty() { return Err(Trouble::Strange); }
        Ok(Sources { lossy: answer.quality.enabled.iter().any(|kind| !kind.starts_with("flac")), youtube: answer.integrations.ytdlp.enabled })
    }

    /// Where 30 seconds of a song are to be had. Aurral sends us on to it, and we do not go.
    pub(super) async fn clip(&self, who: Who<'_>, song: &Song) -> Result<ClipAddress, Trouble> {
        let mut query = Query::new("/api/deezer/preview");
        query.add("artist", song.artist.as_str()).add("track", song.title.as_str());
        if let Some(ms) = song.length_ms.filter(|ms| *ms > 0) { query.add("durationMs", &ms.to_string()); }
        if let Some(album) = &song.album { query.add("album", album.as_str()); }
        let opened = self.open(who, &query.path(), None, CATALOGUE_WITHIN).await?;
        let address = opened.headers.get(LOCATION).filter(|_| opened.status == 302).and_then(|address| address.to_str().ok());
        address.and_then(ClipAddress::new).ok_or(Trouble::Said(Refusal::NoClip))
    }

    /// Artists the person might like. Aurral works them out by itself about once a day, from what
    /// the library has and the person plays, and leaves out the artists it has.
    pub(super) async fn suggested(&self, who: Who<'_>) -> Result<Vec<Suggestion>, Trouble> {
        #[derive(Deserialize)]
        struct Answer { #[serde(default)] recommendations: Vec<Row> }
        #[derive(Deserialize)]
        struct Row { #[serde(flatten)] artist: ArtistRow, #[serde(default, rename = "sourceArtists")] because: Vec<String> }
        let mut query = Query::new("/api/discover");
        query.add("limit", &FOUND_MAX.to_string());
        let answer: Answer = self.get(who, &query.path(), PAGE_BYTES, CATALOGUE_WITHIN).await?;
        Ok(answer.recommendations.into_iter().filter_map(|row| Some(Suggestion {
            because: row.because.iter().filter_map(|name| Text::new(name)).take(BECAUSE_MAX).collect(),
            artist: row.artist.artist()?,
        })).filter(once(|suggestion: &Suggestion| &suggestion.artist.artist_id)).take(FOUND_MAX).collect())
    }

    /// How these albums are doing, as the admin. One that is left out is not known: not done.
    pub(super) async fn albums(&self, admin: Who<'_>, ids: &[String]) -> Result<HashMap<String, AlbumDoing>, Trouble> {
        let mut found = HashMap::new();
        for some in ids.chunks(LOOKUP_AT_ONCE) {
            let mut query = Query::new("/api/library/downloads/status");
            query.add("albumIds", &some.join(","));
            let rows: HashMap<String, AlbumStatus> = self.get(admin, &query.path(), PAGE_BYTES, LOOK_WITHIN).await?;
            found.extend(rows.into_iter().map(|(id, row)| (id, album_doing(&row))));
        }
        Ok(found)
    }

    /// Takes a job back.
    pub(super) async fn cancel_job(&self, who: Who<'_>, job: &str) -> Result<(), Trouble> {
        self.ask(who, Method::POST, &format!("/api/playlists/jobs/{}/cancel", part(job)), b"{}", SMALL_BYTES, ASK_WITHIN).await.map(|_| ())
    }

    /// Stops what is being fetched of an album: as a person, only what is in their name. Whether
    /// there was anything.
    pub(super) async fn cancel_album(&self, who: Who<'_>, album: &str) -> Result<bool, Trouble> {
        #[derive(Deserialize)]
        struct Answer { #[serde(rename = "cancelledJobIds")] cancelled: Vec<String> }
        let (_, reply) = self.ask(who, Method::POST, &format!("/api/library/albums/{}/cancel", part(album)), b"{}", PAGE_BYTES, ASK_WITHIN).await?;
        serde_json::from_slice(&reply).map(|Answer { cancelled }| !cancelled.is_empty()).map_err(|_| Trouble::Strange)
    }

    /// Throws away the file a job is held for, so that it can be stopped. `Missing`: it is not held.
    pub(super) async fn deny_job(&self, who: Who<'_>, job: &str) -> Result<(), Trouble> {
        self.ask(who, Method::POST, &format!("/api/playlists/jobs/{}/deny", part(job)), b"{}", SMALL_BYTES, ASK_WITHIN).await.map(|_| ())
    }

    /// Has Aurral stop all of an album, and no longer look for what it lacks. What is there of it
    /// stays. Only the admin may.
    pub(super) async fn unwatch_album(&self, admin: Who<'_>, album: &str) -> Result<(), Trouble> {
        self.ask(admin, Method::PUT, &format!("/api/library/albums/{}", part(album)), br#"{"monitored":false}"#, PAGE_BYTES, ASK_WITHIN).await.map(|_| ())
    }

    /// Has Aurral look again for a job that ended without its song.
    pub(super) async fn retry_job(&self, who: Who<'_>, job: &str) -> Result<(), Trouble> {
        self.ask(who, Method::POST, &format!("/api/playlists/jobs/{}/retry", part(job)), b"{}", SMALL_BYTES, ASK_WITHIN).await.map(|_| ())
    }

    /// Songs, albums and artists by words.
    pub(super) async fn find(&self, who: Who<'_>, words: &str) -> Result<Found, Trouble> {
        #[derive(Deserialize)]
        struct Answer {
            status: String,
            #[serde(default)] tracks: Vec<TrackRow>,
            #[serde(default)] albums: Vec<AlbumRow>,
            #[serde(default)] artists: Vec<ArtistRow>,
        }
        let mut query = Query::new("/api/search/unified");
        query.add("q", words).add("limit", &FOUND_MAX.to_string());
        let answer: Answer = self.get(who, &query.path(), PAGE_BYTES, CATALOGUE_WITHIN).await?;
        let mut albums: Vec<FoundAlbum> = answer.albums.into_iter().filter_map(AlbumRow::album).filter(once(album_id)).take(FOUND_MAX).collect();
        // The search says "in the library" of an album of which one song is there.
        self.mark(who, &mut albums).await?;
        Ok(Found {
            looked: answer.status == "ok",
            songs: answer.tracks.into_iter().filter_map(TrackRow::song).take(FOUND_MAX).collect(),
            albums,
            artists: answer.artists.into_iter().filter_map(ArtistRow::artist).filter(once(artist_id)).take(FOUND_MAX).collect(),
        })
    }

    /// What an address of a music service is of: one song, album or artist.
    pub(super) async fn link(&self, who: Who<'_>, address: &str) -> Result<Found, Trouble> {
        #[derive(Deserialize)]
        struct Answer { artist: Named, #[serde(default)] album: Option<Titled>, #[serde(default)] track: Option<Titled> }
        #[derive(Deserialize)]
        struct Named { name: String, #[serde(default)] mbid: Option<String> }
        #[derive(Deserialize)]
        struct Titled { title: String, #[serde(default)] mbid: Option<String> }
        let nothing = || Trouble::Said(Refusal::LinkNotFound);
        let only = Found { looked: true, ..Found::default() };
        let mut query = Query::new("/api/search/link");
        query.add("url", address);
        #[derive(Deserialize)]
        struct Not { code: String }
        // A service's own trouble (even its 429 and 502) is not Aurral's.
        let answer: Answer = match self.answer(who, Method::GET, &query.path(), &[], SMALL_BYTES, CATALOGUE_WITHIN).await {
            Ok((200, Some(body), _)) => serde_json::from_slice(&body).map_err(|_| Trouble::Strange)?,
            Ok((401, ..)) => return Err(Trouble::Login),
            Ok((_, body, _)) => {
                let code = body.and_then(|body| serde_json::from_slice::<Not>(&body).ok()).map_or_else(String::new, |not| not.code);
                return Err(Trouble::Said(Refusal::of_link(&code)));
            }
            Err(Trouble::Unreachable) => return Err(Trouble::Said(Refusal::LinkNotReached)),
            Err(trouble) => return Err(trouble),
        };
        let id = |text: &Option<String>| text.as_deref().and_then(Mbid::new);
        let Some(artist) = Text::new(&answer.artist.name) else { return Err(nothing()); };
        let artist_id = id(&answer.artist.mbid);
        if let Some(track) = &answer.track {
            let Some(title) = Text::new(&track.title) else { return Err(nothing()); };
            let song = Song {
                title, artist, recording_id: id(&track.mbid), artist_id,
                album: answer.album.as_ref().and_then(|album| Text::new(&album.title)), album_id: answer.album.as_ref().and_then(|album| id(&album.mbid)),
                length_ms: None, track: None, disc: None,
            };
            let have = self.owned(who, &song).await?.is_some();
            return Ok(Found { songs: vec![FoundSong { song, have, year: None, picture: None }], ..only });
        }
        // An album or artist without its ID cannot be asked for: it is looked for once by name.
        let same = |a: &Text, b: &Text| a.as_str().to_lowercase() == b.as_str().to_lowercase();
        if let Some(album) = &answer.album {
            let Some(title) = Text::new(&album.title) else { return Err(nothing()); };
            if let (Some(album_id), Some(artist_id)) = (id(&album.mbid), artist_id) {
                let mut one = [FoundAlbum {
                    album: Album { album_id, artist_id, title, artist }, single: false, have: false, here: None, of: None, year: None, picture: None,
                }];
                self.mark(who, &mut one).await?;
                return Ok(Found { albums: one.into(), ..only });
            }
            let mut found = self.find(who, &format!("{} {}", artist.as_str(), title.as_str())).await?;
            found.albums.retain(|found| same(&found.album.title, &title) && same(&found.album.artist, &artist));
            found.albums.truncate(1);
            if found.looked && found.albums.is_empty() { return Err(nothing()); }
            return Ok(Found { looked: found.looked, albums: found.albums, ..only });
        }
        if let Some(artist_id) = artist_id {
            return Ok(Found { artists: vec![FoundArtist { artist_id, name: artist, about: None, picture: None }], ..only });
        }
        let mut found = self.find(who, artist.as_str()).await?;
        found.artists.retain(|found| same(&found.name, &artist));
        found.artists.truncate(1);
        if found.looked && found.artists.is_empty() { return Err(nothing()); }
        Ok(Found { looked: found.looked, artists: found.artists, ..only })
    }

    /// An artist, their albums, and what else is known of them.
    pub(super) async fn artist(&self, who: Who<'_>, id: &Mbid) -> Result<(FoundArtist, Vec<FoundAlbum>, Beside), Trouble> {
        #[derive(Deserialize)]
        struct Page {
            name: String,
            #[serde(default)] disambiguation: Option<String>,
            #[serde(default, rename = "release-groups")] groups: Vec<Group>,
            #[serde(default, rename = "topTracks")] popular: Vec<Popular>,
            #[serde(default)] similar: Vec<ArtistRow>,
            #[serde(default)] bio: Option<String>,
        }
        #[derive(Deserialize)]
        struct Popular {
            title: String,
            #[serde(default, rename = "trackMbid")] recording: Option<String>,
            #[serde(default)] duration_ms: Option<f64>,
            #[serde(default)] album: Option<String>,
            #[serde(default, rename = "albumMbid")] album_id: Option<String>,
            #[serde(default, rename = "artworkUrl")] picture: Option<String>,
        }
        let page: Page = self.get(who, &format!("/api/artists/{}", part(id.as_str())), PAGE_BYTES, CATALOGUE_WITHIN).await?;
        let name = Text::new(&page.name).ok_or(Trouble::Strange)?;
        // Its way of saying that nobody has this ID.
        if page.groups.is_empty() && page.name == "Unknown Artist" { return Err(Trouble::Missing); }
        let mut albums: Vec<FoundAlbum> = page.groups.into_iter().filter_map(|group| group.album(Some((id, &name)))).filter(once(album_id)).collect();
        let owned = self.mark(who, &mut albums).await?;
        let of = |text: &Option<String>| text.as_deref().and_then(Mbid::new);
        let popular = page.popular.into_iter().filter_map(|song| {
            let recording_id = of(&song.recording);
            Some(FoundSong {
                have: recording_id.as_ref().is_some_and(|id| owned.contains(id)), year: None, picture: picture(song.picture),
                song: Song {
                    title: Text::new(&song.title)?, artist: name.clone(), recording_id, artist_id: Some(id.clone()),
                    album: song.album.as_deref().and_then(Text::new), album_id: of(&song.album_id),
                    length_ms: length(song.duration_ms), track: None, disc: None,
                },
            })
        }).collect();
        let similar = page.similar.into_iter().filter_map(ArtistRow::artist).filter(once(artist_id)).collect();
        let beside = Beside { popular, similar, story: page.bio.as_deref().and_then(Story::new) };
        let about = page.disambiguation.as_deref().and_then(Text::new);
        Ok((FoundArtist { artist_id: id.clone(), name, about, picture: None }, albums, beside))
    }

    /// An album and its songs, each with whether the library has it.
    pub(super) async fn album_page(&self, who: Who<'_>, id: &Mbid) -> Result<(FoundAlbum, Vec<FoundSong>), Trouble> {
        #[derive(Deserialize)]
        struct Track {
            #[serde(default)] mbid: Option<String>,
            title: String,
            #[serde(default, rename = "trackNumber")] track: Option<u16>,
            #[serde(default, rename = "discNumber")] disc: Option<u16>,
            #[serde(default)] length: Option<f64>,
            #[serde(default)] credits: Vec<Credit>,
        }
        #[derive(Deserialize)]
        struct Credit { name: String, #[serde(default)] mbid: Option<String>, #[serde(default, rename = "joinPhrase")] join: Option<String> }
        let place = format!("/api/artists/release-group/{}", part(id.as_str()));
        let group: Group = self.get(who, &place, PAGE_BYTES, CATALOGUE_WITHIN).await?;
        let album = group.album(None).ok_or(Trouble::Strange)?;
        let tracks: Vec<Track> = self.get(who, &format!("{place}/tracks"), PAGE_BYTES, CATALOGUE_WITHIN).await?;
        let mut one = [album];
        let owned = self.mark(who, &mut one).await?;
        let [album] = one;
        let songs = tracks.into_iter().filter_map(|track| {
            let credited: String = track.credits.iter().map(|credit| format!("{}{}", credit.name, credit.join.as_deref().unwrap_or(""))).collect();
            let recording_id = track.mbid.as_deref().and_then(Mbid::new);
            Some(FoundSong {
                have: recording_id.as_ref().is_some_and(|id| owned.contains(id)),
                year: album.year,
                picture: album.picture.clone(),
                song: Song {
                    title: Text::new(&track.title)?,
                    artist: Text::new(&credited).unwrap_or_else(|| album.album.artist.clone()),
                    recording_id,
                    artist_id: match track.credits.first() {
                        Some(credit) => credit.mbid.as_deref().and_then(Mbid::new),
                        None => Some(album.album.artist_id.clone()),
                    },
                    album: Some(album.album.title.clone()), album_id: Some(album.album.album_id.clone()),
                    length_ms: length(track.length), track: track.track, disc: track.disc,
                },
            })
        }).collect();
        Ok((album, songs))
    }

    /// What the library has of these albums, by their IDs: no more than [`LOOKUP_AT_ONCE`].
    async fn lookup(&self, who: Who<'_>, ids: &[&str]) -> Result<HashMap<String, Shelved>, Trouble> {
        let body = serde_json::to_vec(&serde_json::json!({ "mbids": ids })).map_err(|_| Trouble::Strange)?;
        let (_, reply) = self.ask(who, Method::POST, "/api/library/albums/lookup/batch", &body, PAGE_BYTES, LOOK_WITHIN).await?;
        serde_json::from_slice(&reply).map_err(|_| Trouble::Strange)
    }

    /// Says of each album whether the library has it, and gives the recordings it has of them.
    async fn mark(&self, who: Who<'_>, albums: &mut [FoundAlbum]) -> Result<HashSet<Mbid>, Trouble> {
        let mut songs = HashSet::new();
        for some in albums.chunks_mut(LOOKUP_AT_ONCE) {
            let ids: Vec<&str> = some.iter().map(|album| album.album.album_id.as_str()).collect();
            let mut found = self.lookup(who, &ids).await?;
            for album in some {
                if let Some(row) = found.remove(album.album.album_id.as_str()) {
                    album.have = row.status.as_deref() == Some("available");
                    if !album.have && row.track_file_count > 0 {
                        album.here = Some(row.track_file_count);
                        // The songs it knows of are no total where there may be more.
                        album.of = row.is_whole().then_some(row.track_count);
                    }
                    songs.extend(row.owned_track_mbids.iter().filter_map(|id| Mbid::new(id)));
                }
            }
        }
        Ok(songs)
    }
}

/// An album as the library has it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shelved {
    #[serde(default)] status: Option<String>,
    #[serde(default)] owned_track_mbids: Vec<String>,
    #[serde(default)] track_count: u32,
    #[serde(default)] track_file_count: u32,
    /// Aurral knows all the songs of the album, and says so of every one. False: there may be
    /// more than it counts.
    #[serde(default)] track_list_complete: bool,
}

impl Shelved {
    fn is_whole(&self) -> bool { self.track_list_complete }
}

/// Keeps the first of each ID, for a list of Aurral's: it leaves in what its catalogue says twice,
/// which would be two cards for one thing, and two of the albums that are asked for with one press.
fn once<T>(id: fn(&T) -> &Mbid) -> impl FnMut(&T) -> bool {
    let mut seen = HashSet::new();
    move |one| seen.insert(id(one).clone())
}

fn album_id(found: &FoundAlbum) -> &Mbid { &found.album.album_id }

fn artist_id(found: &FoundArtist) -> &Mbid { &found.artist_id }

/// Which 403 it is: of the two that say whose a job is, one has these words, and the other says
/// no more than "Forbidden". Every refusal of what a person may do says which permission.
fn not_theirs(body: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Said { error: String, #[serde(default)] message: Option<String> }
    serde_json::from_slice::<Said>(body).is_ok_and(|said|
        said.error == "You can only cancel your own downloads" || said.error == "Forbidden" && said.message.is_none())
}

/// How Aurral 3.5.2 begins what it says of a song it has nowhere to download from
/// (`downloadSourceService.ts`). An album's status has a code for it, a job has only this. It is
/// compared, never shown; in other words it would be a song nobody had.
const NO_SOURCE: [&str; 2] = ["No download source is configured.", "Only requested albums go to "];

/// How Aurral 3.5.2 begins what it says where its downloader gave no answer (`lib/http.ts`). The
/// first is what it says as it comes. The others are Node's own words, where its environment sends
/// its calls by way of a proxy; an error without words is called by its kind.
const NO_ANSWER: [&str; 10] = [
    "fetch failed", "getaddrinfo ", "connect E", "read E", "write E", "socket hang up", "aborted",
    "Request closed without a response", "Connection closed prematurely", "HttpError",
];

/// How Aurral 3.5.2 begins what it says of a song whose file from an album's folder failed
/// verification and was let go to be looked for singly (`albumGrab.ts:514`).
const WRONG_ALBUM_FILE: &str = "Album file failed verification:";

/// How Aurral 3.5.2 begins what it says of a file that came and was refused, after the name of the
/// source and the kind of fault, if any: it was not the song, or not whole
/// (`postDownloadValidator.ts`; "Downloaded file missing" is another thing), or its quality is not
/// one that is wanted (`qualityProfile.ts`, which judges finished files alone).
const REFUSED_FILE: [&str; 4] = ["downloaded file ", "quality-below-floor", "quality-unknown", "quality-not-an-upgrade"];

/// How a download ended, by what Aurral 3.5.2 says of a job that failed: what went wrong with
/// each of its sources, as "Soulseek: slskd transfer failed; YouTube: No suitable results".
///
/// Where its downloader does not answer at all there is only the bare text of the call that failed:
/// "Request to receiver:5030 timed out", or one of `NO_ANSWER`.
///
/// Its last words may be of the search that followed, which found nobody else. That is told from
/// a song nobody has by the job's still naming a file, as it does until the next attempt. But a
/// file that came and was not the song leaves the name too, where Aurral then found no other: so
/// it is a guess. A song let go from its album's folder has lost the name: `Shared::saw_begun` of
/// `work.rs` knows.
fn ended(error: &str, begun: bool) -> End {
    if NO_SOURCE.iter().any(|start| error.starts_with(start)) { return End::NotFound; }
    error.split("; ").map(|one| {
        if one.split(": ").any(|said| REFUSED_FILE.iter().any(|start| said.starts_with(start))) { return End::Refused; }
        if one.starts_with(WRONG_ALBUM_FILE) { return End::NotFound; }
        let said = one.split_once(": ").map_or(one, |(_, said)| said);
        let is = |start: &str| one.starts_with(start) || said.starts_with(start);
        if is("slskd ") && !is("slskd not configured") || is("Downloaded file missing") || is("Request to ") || NO_ANSWER.iter().any(|start| is(start)) {
            End::BrokeOff
        } else if begun && is("No ") {
            End::Guessed
        } else {
            End::NotFound
        }
    }).max().unwrap_or(End::NotFound)
}

/// A job's word, as ours. One that is not known is still looked for, and said in the log.
/// `begun`: it names a file it was to download.
fn job_doing(status: &str, error: Option<&str>, begun: bool) -> Doing {
    let state = asks::song_state(status, false).unwrap_or_else(|| unknown("a download", status));
    let why = match state {
        State::Check => Some(Why::NeedsReview),
        State::Failed if error.is_some_and(|error| NO_SOURCE.iter().any(|start| error.starts_with(start))) => Some(Why::SourceFailed),
        State::Failed if error.is_some_and(|error| matches!(ended(error, begun), End::BrokeOff | End::Guessed)) => Some(Why::Interrupted),
        State::Failed => Some(Why::NotFound),
        _ => None,
    };
    Doing { state, why, here: 0, of: 1 }
}

#[derive(Debug, Deserialize)]
struct AlbumStatus {
    status: String,
    #[serde(default)]
    counts: AlbumJobs,
    #[serde(default)]
    recovery: Option<Recovery>,
}

/// Of what Aurral says can be done about it, only the code: its sentence is not for us.
#[derive(Debug, Deserialize)]
struct Recovery { #[serde(default)] code: Option<String> }

fn album_doing(album: &AlbumStatus) -> AlbumDoing {
    let code = album.recovery.as_ref().and_then(|recovery| recovery.code.as_deref());
    let (state, why) = asks::album_state(&album.status, &album.counts, code).unwrap_or_else(|| (unknown("an album", &album.status), None));
    let why = why.or(matches!(state, State::Failed | State::Part).then_some(Why::NotFound));
    let jobs = &album.counts;
    AlbumDoing {
        doing: Doing { state, why, here: jobs.available, of: jobs.total },
        to_put_away: state == State::Coming && jobs.done > 0 && !AlbumJobs { done: 0, ..*jobs }.open(),
    }
}

fn unknown_line(of: &str, status: &str) -> Option<String> {
    const MOST_REMEMBERED: usize = 64;
    static SEEN: OnceLock<Mutex<HashSet<(String, String)>>> = OnceLock::new();
    let word: String = status.chars().take(40).collect();
    let mut seen = SEEN.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let key = (of.to_owned(), word.clone());
    if seen.contains(&key) || seen.len() >= MOST_REMEMBERED {
        return None;
    }
    seen.insert(key);
    Some(format!("Aurral gave a word for {of} that this server does not know: {word:?}."))
}

fn unknown(of: &str, status: &str) -> State {
    if let Some(line) = unknown_line(of, status) {
        eprintln!("{line}");
    }
    State::Waiting
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrackRow {
    title: String,
    artist_name: String,
    #[serde(default)] album_title: Option<String>,
    #[serde(default)] album_mbid: Option<String>,
    #[serde(default)] track_mbid: Option<String>,
    #[serde(default)] artist_mbid: Option<String>,
    #[serde(default)] duration_ms: Option<f64>,
    #[serde(default)] cover_url: Option<String>,
    #[serde(default)] in_library: bool,
}

impl TrackRow {
    fn song(self) -> Option<FoundSong> {
        let id = |text: Option<String>| text.as_deref().and_then(Mbid::new);
        Some(FoundSong {
            song: Song {
                title: Text::new(&self.title)?, artist: Text::new(&self.artist_name)?,
                recording_id: id(self.track_mbid), artist_id: id(self.artist_mbid),
                album: self.album_title.as_deref().and_then(Text::new), album_id: id(self.album_mbid),
                length_ms: length(self.duration_ms), track: None, disc: None,
            },
            have: self.in_library, year: None, picture: picture(self.cover_url),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AlbumRow {
    id: String,
    title: String,
    artist_name: String,
    #[serde(default)] artist_mbid: Option<String>,
    #[serde(default)] primary_type: Option<String>,
    #[serde(default)] release_date: Option<String>,
    #[serde(default)] cover_url: Option<String>,
}

impl AlbumRow {
    /// `None` for one that could not be asked for: Aurral wants all four of its facts.
    fn album(self) -> Option<FoundAlbum> {
        Some(FoundAlbum {
            album: Album {
                album_id: Mbid::new(&self.id)?, artist_id: Mbid::new(self.artist_mbid.as_deref()?)?,
                title: Text::new(&self.title)?, artist: Text::new(&self.artist_name)?,
            },
            single: matches!(self.primary_type.as_deref(), Some("Single" | "EP")),
            have: false, here: None, of: None, year: year(self.release_date.as_deref()), picture: picture(self.cover_url),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtistRow {
    id: String,
    name: String,
    #[serde(default)] disambiguation: Option<String>,
    #[serde(default)] image: Option<String>,
}

impl ArtistRow {
    fn artist(self) -> Option<FoundArtist> {
        Some(FoundArtist {
            artist_id: Mbid::new(&self.id)?, name: Text::new(&self.name)?,
            about: self.disambiguation.as_deref().and_then(Text::new), picture: picture(self.image),
        })
    }
}

/// A release group as the catalogue's own pages have it.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Group {
    id: String,
    title: String,
    #[serde(default)] first_release_date: Option<String>,
    #[serde(default)] primary_type: Option<String>,
    #[serde(default, rename = "coverUrl")] cover_url: Option<String>,
    #[serde(default)] artist_credit: Vec<GroupCredit>,
}

#[derive(Deserialize)]
struct GroupCredit { #[serde(default)] name: Option<String>, #[serde(default)] artist: Option<GroupArtist> }

#[derive(Deserialize)]
struct GroupArtist { id: String, name: String }

impl Group {
    fn album(self, page: Option<(&Mbid, &Text)>) -> Option<FoundAlbum> {
        let first = self.artist_credit.into_iter().next();
        let named = first.as_ref().and_then(|credit| credit.name.clone());
        let (artist_id, artist) = match first.and_then(|credit| credit.artist) {
            Some(artist) => (artist.id, named.unwrap_or(artist.name)),
            None => page.map(|(id, name)| (id.as_str().to_owned(), name.as_str().to_owned()))?,
        };
        AlbumRow {
            id: self.id, title: self.title, artist_name: artist, artist_mbid: Some(artist_id), primary_type: self.primary_type,
            release_date: self.first_release_date, cover_url: self.cover_url,
        }.album()
    }
}

/// Aurral writes some of its numbers as text and some as numbers.
#[derive(Deserialize)]
#[serde(untagged)]
enum Id { Text(String), Number(u64) }

impl Id {
    fn text(self) -> Option<String> {
        match self { Self::Text(text) => Some(text), Self::Number(number) => Some(number.to_string()) }
    }
}

/// A number of Aurral's, for a job or an album: put in an address and in the table.
fn number(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}

/// A picture's address, if it is an outside one: Aurral's own need its sign-in.
fn picture(address: Option<String>) -> Option<Picture> {
    address.as_deref().and_then(Picture::new)
}

fn year(date: Option<&str>) -> Option<u16> {
    date?.get(..4)?.parse().ok().filter(|year| (1000..=2999).contains(year))
}

fn length(ms: Option<f64>) -> Option<u32> {
    ms.filter(|ms| *ms >= 1.0 && *ms <= 86_400_000.0).map(|ms| ms as u32)
}

/// One part of a path: whatever is in it, it stays one part.
fn part(text: &str) -> String {
    let mut out = String::new();
    spell(text, &mut out);
    out
}

fn spell(text: &str, out: &mut String) {
    use std::fmt::Write;
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_~".contains(&byte) { out.push(byte as char) } else { let _ = write!(out, "%{byte:02X}"); }
    }
}

struct Query(Zeroizing<String>, bool);

impl Query {
    fn new(path: &str) -> Query { Query(Zeroizing::new(path.into()), false) }

    fn add(&mut self, name: &str, value: &str) -> &mut Query {
        self.0.push(if self.1 { '&' } else { '?' });
        self.1 = true;
        self.0.push_str(name);
        self.0.push('=');
        spell(value, &mut self.0);
        self
    }

    fn path(&self) -> String { self.0.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_aurral_status_word_is_only_logged_once_per_word() {
        let first = unknown_line("a download", "invented_status_once_1");
        assert!(first.as_deref().is_some_and(|line| line.contains("invented_status_once_1")));
        assert_eq!(unknown_line("a download", "invented_status_once_1"), None, "same word is not logged again");
        assert!(unknown_line("an album", "invented_status_once_1").is_some(), "same word in a different place logs once");
        assert_eq!(unknown_line("an album", "invented_status_once_1"), None);
        assert!(unknown_line("a download", "invented_status_once_2").is_some(), "another unknown word still logs once");
        assert_eq!(unknown("a download", "invented_status_once_1"), State::Waiting);
    }
}

