//! Comparing the people on one server over one named period: who may be compared, which of
//! their plays count, the seven cards, the answer each of them gets, and every word of it.
//!
//! Pure: no clock, no files, no threads. Nothing here depends on the order in which people
//! or plays are handed in. Shown names, titles and artists were typed by people, so they are
//! never in a `Debug` text, a panic or an error.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use serde_json::value::RawValue;

use super::lookback::{
    self, HEARD_THRESHOLD_MS, LocalDate, OFFSET_MIN_BOUND, Query, most_common_offset, norm_name,
    read_text_field,
};
use super::plays::Play;
use super::recap::Recording;
use super::{TEXT_CHARS, december};
use crate::nexus::account::{
    self, AccountId, Name, Reply, ReplyResult, RequestHead, SMALL_REQUEST_MAX_BYTES,
};
use crate::ids::artist_is_only_a_name;
use crate::nexus::wire::{self, BadMessage, Fields, Value, WireBody};

/// Where an app asks for its person's comparisons.
pub const PATH: &str = "/nexus/api/events/compared";
/// What a server says of itself while it answers there.
pub const CAPABILITY: &str = "comparisons_1";
/// The most an answer may take, with everything around it.
pub const REPLY_BYTES: usize = 64 * 1024;
/// Somebody with fewer counted plays than this is not compared.
pub const PLAYS_NEEDED: u64 = 50;
/// The top listener of an artist has at least this many plays of them.
const TOP_LISTENER_PLAYS: u64 = 5;
/// How many of a person's own page's artists card 4 looks at.
const TOP_ARTISTS: usize = 5;
/// How many of the songs only the viewer played are named.
pub const ONLY_YOU_NAMED: usize = 5;
/// One whole play on card 7. A play is split equally among the artists it credits, 32 at
/// most, and this is the least number that all of 1 to 32 divide. So every share is whole.
const WHOLE_PLAY: u128 = 144_403_552_893_600;

macro_rules! says_only_its_name {
    ($($kind:ident $(<$life:lifetime>)?),* $(,)?) => {$(
        impl fmt::Debug for $kind $(<$life>)? {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($kind), "(..)"))
            }
        }
    )*};
}

says_only_its_name!(
    Person<'_>, Counted, Answer, Cards, TopListener, SharedArtist, ServerSong, OnlyYou, OwnSong,
    Closest,
);

// ---- What is asked ----------------------------------------------------------------------------

/// The periods people can be compared over. They have names, not dates: with dates a caller
/// could compare day by day, and learn when somebody listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Period {
    /// 1 to 31 December 2026, each play by its own local date.
    #[serde(rename = "december_2026")]
    December2026,
}

impl Value for Period {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        wire::read_text(raw, |name| (name == "december_2026").then_some(Self::December2026))
    }
}

impl Period {
    /// What the person's own page asks for, with this offset for plays that have none.
    fn query(self, offset_min: i16) -> Query {
        match self {
            Self::December2026 => december::query(offset_min),
        }
    }

    /// Every moment a play of the period can have started, whatever its zone, in UTC: the first
    /// one, and the first after them. Which plays between them are of the period is for
    /// [`compared`] to say.
    pub fn utc_bounds(self) -> (u64, u64) {
        self.query(0).utc_bounds()
    }

    /// Whether a play started inside the period: by its own local time or, where it has
    /// none, at `offset_min`.
    fn holds(self, play: &Play, offset_min: i16) -> bool {
        let query = self.query(offset_min);
        play.local_with_fallback(offset_min).and_then(|local| LocalDate::new(local.date)).is_some_and(|date| {
            query.from_date.is_none_or(|from| from <= date)
                && query.through_date.is_none_or(|through| date <= through)
        })
    }
}

/// Whether the period is over everywhere, whatever a device's offset. Until it is, the server
/// reads nobody's plays and answers [`Answer::None`].
pub fn may_be_answered(period: Period, now_ms: u64) -> bool {
    let (_, over_everywhere_ms) = period.query(0).utc_bounds();
    now_ms >= over_everywhere_ms
}

wire::object! {
    Request { head: RequestHead, period: Period }
}

impl wire::Message for Request {
    const MAX_BYTES: usize = SMALL_REQUEST_MAX_BYTES;
}

/// Encode a request for the authenticated app session.
pub fn write_request(head: RequestHead, period: Period) -> Result<WireBody, BadMessage> {
    account::encode(&Request { head, period })
}

/// Decode a stamped answer from the server.
pub fn read_reply(status: u16, body: &[u8]) -> Result<Reply<Answer>, BadMessage> {
    account::read_reply(status, body)
}

// ---- Who is compared --------------------------------------------------------------------------

/// What an account says about being compared, before anybody's plays are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standing {
    /// The account is switched on.
    pub switched_on: bool,
    pub held: bool,
    pub recording: Recording,
    /// "Include me in comparisons" is on.
    pub in_comparisons: bool,
}

/// The one rule for who may be compared. Ask it before reading the person's plays: nothing of
/// somebody who left is ever read. Whether they have enough plays comes after, in [`compared`].
pub fn may_be_compared(standing: Standing) -> bool {
    standing.switched_on
        && !standing.held
        && matches!(standing.recording, Recording::Accepted | Recording::On)
        && standing.in_comparisons
}

/// Somebody who may be compared, with their plays.
#[derive(Clone, Copy)]
pub struct Person<'a> {
    account: AccountId,
    shown: &'a Name,
    usual_offset_min: Option<i16>,
    plays: &'a [Play],
}

impl<'a> Person<'a> {
    /// `None` for somebody who may not be compared, so that nobody can be handed in by mistake.
    ///
    /// `usual_offset_min` is the offset their own page uses for plays without one, found over
    /// their whole history; `None` when no play of theirs has ever recorded one. Never put the
    /// asking device's offset there: the answer must not depend on who asks.
    pub fn new(
        standing: Standing,
        account: AccountId,
        shown: &'a Name,
        usual_offset_min: Option<i16>,
        plays: &'a [Play],
    ) -> Option<Self> {
        let usual_offset_min =
            usual_offset_min.filter(|offset| (-OFFSET_MIN_BOUND..=OFFSET_MIN_BOUND).contains(offset));
        may_be_compared(standing).then_some(Self { account, shown, usual_offset_min, plays })
    }
}

/// How long a play that counts was heard: 30 seconds or more, and known.
fn counted_ms(play: &Play) -> Option<u64> {
    play.heard_ms.filter(|&heard| heard >= HEARD_THRESHOLD_MS).map(u64::from)
}

/// The offset for somebody who has none of their own: the one recorded on most of everybody's
/// counted plays in the period, the lower of two equals, and UTC if nobody recorded any. It is
/// found before anybody is left out for having too few plays.
fn common_offset(people: &[Person<'_>], period: Period) -> i16 {
    let mut plays_at: BTreeMap<i16, usize> = BTreeMap::new();
    for play in people.iter().flat_map(|person| person.plays) {
        let Some(local) = play.started_local else { continue };
        if counted_ms(play).is_some() && period.holds(play, local.offset_min) {
            *plays_at.entry(local.offset_min).or_default() += 1;
        }
    }
    most_common_offset(&plays_at).unwrap_or(0)
}

// ---- One person's plays, brought down to counts -------------------------------------------------

/// Names in order: ignoring capitals, then letter for letter.
fn name_order(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

/// How many counted plays carry each spelling of one name.
#[derive(Default)]
struct Spellings(BTreeMap<String, u64>);

impl Spellings {
    fn add(&mut self, text: &str, plays: u64) {
        let text = text.trim();
        if !text.is_empty() {
            *self.0.entry(text.to_owned()).or_default() += plays;
        }
    }

    fn add_all(&mut self, others: &Self) {
        for (text, plays) in &others.0 {
            self.add(text, *plays);
        }
    }

    /// The spelling on the most plays; of equals, the first in name order.
    fn most(&self) -> &str {
        self.0
            .iter()
            .min_by(|(a, a_plays), (b, b_plays)| b_plays.cmp(a_plays).then_with(|| name_order(a, b)))
            .map_or("", |(text, _)| text)
    }
}

/// One artist, whoever played them: by id or, for older plays whose name belongs to no one id,
/// by the name without capitals and outer spaces.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ArtistKey {
    Id(String),
    Name(String),
}

#[derive(Default)]
struct ArtistCount {
    plays: u64,
    /// For card 7, in [`WHOLE_PLAY`]s.
    shares: u128,
    spellings: Spellings,
}

#[derive(Default)]
struct SongCount {
    plays: u64,
    heard_ms: u64,
    titles: Spellings,
    artists: Spellings,
    /// Of every start in the period, however short: what a copy of the song is known by.
    recordings: BTreeSet<String>,
    written: BTreeSet<(String, String)>,
}

struct Counts {
    account: AccountId,
    shown: Name,
    plays: u64,
    heard_ms: u64,
    /// The first artists of the person's own page, in its order and its spelling: the id it
    /// has there, if any, and the name.
    page: Vec<(String, String)>,
    artists_by_id: BTreeMap<String, ArtistCount>,
    artists_by_name: BTreeMap<String, ArtistCount>,
    /// By library id, every song started in the period.
    songs: BTreeMap<String, SongCount>,
}

/// `None` for somebody with too few plays.
fn count(person: &Person<'_>, period: Period, common_offset_min: i16) -> Option<Counts> {
    let offset_min = person.usual_offset_min.unwrap_or(common_offset_min);
    let mut counts = Counts {
        account: person.account,
        shown: person.shown.clone(),
        plays: 0,
        heard_ms: 0,
        page: Vec::new(),
        artists_by_id: BTreeMap::new(),
        artists_by_name: BTreeMap::new(),
        songs: BTreeMap::new(),
    };
    for play in person.plays.iter().filter(|play| period.holds(play, offset_min)) {
        let song = counts.songs.entry(crate::ids::recording(&play.song_id).into_owned()).or_default();
        if let Some(recording) = play.recording_mbid.as_ref().filter(|id| !id.trim().is_empty()) {
            song.recordings.insert(recording.clone());
        }
        let (title, artist) = (norm_name(&play.title), norm_name(&play.artist));
        if !title.is_empty() && !artist.is_empty() {
            song.written.insert((title, artist.clone()));
        }

        let Some(heard_ms) = counted_ms(play) else { continue };
        counts.plays += 1;
        counts.heard_ms += heard_ms;
        song.plays += 1;
        song.heard_ms += heard_ms;
        song.titles.add(&play.title, 1);
        song.artists.add(&play.artist, 1);

        // An artist credited twice on one play has one credit.
        let mut credits: BTreeMap<&str, &str> = BTreeMap::new();
        for credit in &play.artists {
            credits.entry(&credit.id).or_insert(&credit.name);
        }
        let known: Vec<String> =
            credits.iter().filter(|(id, _)| !artist_is_only_a_name(id)).map(|(_, name)| norm_name(name)).collect();
        credits.retain(|id, name| !artist_is_only_a_name(id) || !known.contains(&norm_name(name)));
        let share = WHOLE_PLAY / (credits.len().max(1) as u128);
        let credit_play = |artist: &mut ArtistCount, spelling: &str| {
            artist.plays += 1;
            artist.shares += share;
            artist.spellings.add(spelling, 1);
        };
        if credits.is_empty() && !artist.is_empty() {
            credit_play(counts.artists_by_name.entry(artist).or_default(), &play.artist);
        }
        for (id, name) in credits {
            credit_play(counts.artists_by_id.entry(id.to_owned()).or_default(), name);
        }
    }
    if counts.plays < PLAYS_NEEDED {
        return None;
    }
    // Card 4 has to agree with the page above it, so the page's own count is asked.
    counts.page = lookback::tally(person.plays, period.query(offset_min), None, 0, Some(offset_min))
        .artists
        .into_iter()
        .take(TOP_ARTISTS)
        .map(|row| (row.key, row.name))
        .collect();
    Some(counts)
}

// ---- Everybody together -----------------------------------------------------------------------

/// Everybody who is compared, brought down to counts. One of these answers all of them.
pub struct Counted {
    /// Older accounts first.
    people: Vec<Compared>,
    artists: Vec<Artist>,
    server_song: Option<ServerSong>,
}

struct Compared {
    account: AccountId,
    shown: Name,
    plays: u64,
    heard_ms: u64,
    top: Vec<TopArtist>,
    only_you: Option<OnlyYou>,
}

/// One of the first artists of a person's own page.
struct TopArtist {
    place: usize,
    key: ArtistKey,
    name: String,
}

struct Artist {
    id: Option<String>,
    /// The spelling on the most compared plays.
    shown: String,
    /// By place in [`Counted::people`]: whole plays, and shares of plays.
    by: BTreeMap<usize, (u64, u128)>,
}

/// Works out who is compared and everything the answers need. The plays are not needed after.
/// Hand in each person once.
pub fn compared(people: &[Person<'_>], period: Period) -> Counted {
    let common_offset_min = common_offset(people, period);
    let mut everyone: Vec<Counts> =
        people.iter().filter_map(|person| count(person, period, common_offset_min)).collect();
    everyone.sort_by_key(|person| person.account);
    if everyone.len() < 2 {
        return Counted { people: Vec::new(), artists: Vec::new(), server_song: None };
    }

    let owners = name_owners(&everyone);
    let artists = join_artists(&everyone, &owners);
    let server_song = server_song(&everyone);
    let mut only_you = only_you(&everyone).into_iter();
    let people = everyone
        .into_iter()
        .map(|person| Compared {
            account: person.account,
            shown: person.shown,
            plays: person.plays,
            heard_ms: person.heard_ms,
            top: person
                .page
                .into_iter()
                .enumerate()
                .filter(|(_, (_, name))| !name.trim().is_empty())
                .map(|(place, (id, name))| {
                    let key = if id.is_empty() {
                        artist_key(&norm_name(&name), &owners)
                    } else {
                        credit_key(&id, &name, &owners)
                    };
                    TopArtist { place: place + 1, key, name }
                })
                .collect(),
            only_you: only_you.next().flatten(),
        })
        .collect();
    Counted { people, artists, server_song }
}

/// For every artist name in everybody's plays, the one id it belongs to; `None` when it
/// belongs to several, and then an older play that has only the name is nobody's in particular.
/// An id that is only the name owns it where no other does, as on the page.
fn name_owners(everyone: &[Counts]) -> BTreeMap<String, Option<String>> {
    let owners_among = |only_names: bool| {
        let mut owners: BTreeMap<String, Option<String>> = BTreeMap::new();
        let artists = everyone.iter().flat_map(|person| &person.artists_by_id);
        for (id, artist) in artists.filter(|(id, _)| artist_is_only_a_name(id) == only_names) {
            for spelling in artist.spellings.0.keys() {
                owners
                    .entry(norm_name(spelling))
                    .and_modify(|owner| {
                        if owner.as_ref() != Some(id) {
                            *owner = None;
                        }
                    })
                    .or_insert_with(|| Some(id.clone()));
            }
        }
        owners
    };
    let mut owners = owners_among(true);
    owners.extend(owners_among(false));
    owners
}

/// The artist a credit is: one whose id is only a name is whoever owns the name, if one does.
fn credit_key(id: &str, name: &str, owners: &BTreeMap<String, Option<String>>) -> ArtistKey {
    if artist_is_only_a_name(id) && let ArtistKey::Id(owner) = artist_key(&norm_name(name), owners) {
        return ArtistKey::Id(owner);
    }
    ArtistKey::Id(id.to_owned())
}

fn artist_key(name: &str, owners: &BTreeMap<String, Option<String>>) -> ArtistKey {
    match owners.get(name) {
        Some(Some(id)) => ArtistKey::Id(id.clone()),
        _ => ArtistKey::Name(name.to_owned()),
    }
}

fn join_artists(everyone: &[Counts], owners: &BTreeMap<String, Option<String>>) -> Vec<Artist> {
    #[derive(Default)]
    struct Joined {
        spellings: Spellings,
        by: BTreeMap<usize, (u64, u128)>,
    }
    let mut joined: BTreeMap<ArtistKey, Joined> = BTreeMap::new();
    for (person, counts) in everyone.iter().enumerate() {
        let by_id = counts
            .artists_by_id
            .iter()
            .map(|(id, artist)| (credit_key(id, artist.spellings.most(), owners), artist));
        let by_name = counts.artists_by_name.iter().map(|(name, artist)| (artist_key(name, owners), artist));
        for (key, artist) in by_id.chain(by_name) {
            let joined = joined.entry(key).or_default();
            joined.spellings.add_all(&artist.spellings);
            let (plays, shares) = joined.by.entry(person).or_default();
            *plays += artist.plays;
            *shares += artist.shares;
        }
    }
    joined
        .into_iter()
        .map(|(key, joined)| Artist {
            id: match key {
                ArtistKey::Id(id) => Some(id),
                ArtistKey::Name(_) => None,
            },
            shown: joined.spellings.most().to_owned(),
            by: joined.by,
        })
        .collect()
}

/// Card 5. Copies are separate songs here: only the library id counts.
fn server_song(everyone: &[Counts]) -> Option<ServerSong> {
    #[derive(Default)]
    struct Together<'a> {
        id: &'a str,
        plays: u64,
        people: usize,
        heard_ms: u64,
        titles: Spellings,
        artists: Spellings,
    }
    let mut songs: BTreeMap<&str, Together<'_>> = BTreeMap::new();
    for (id, song) in everyone.iter().flat_map(|person| &person.songs).filter(|(_, song)| song.plays > 0) {
        let together = songs.entry(id).or_default();
        together.id = id;
        together.plays += song.plays;
        together.people += 1;
        together.heard_ms += song.heard_ms;
        together.titles.add_all(&song.titles);
        together.artists.add_all(&song.artists);
    }
    songs
        .into_values()
        .filter(|song| song.people >= 2)
        .min_by(|a, b| {
            (b.plays, b.people, b.heard_ms)
                .cmp(&(a.plays, a.people, a.heard_ms))
                .then_with(|| name_order(a.titles.most(), b.titles.most()))
                .then_with(|| name_order(a.artists.most(), b.artists.most()))
                .then_with(|| a.id.cmp(b.id))
        })
        .map(|song| ServerSong {
            song_id: song.id.to_owned(),
            title: song.titles.most().to_owned(),
            artist: song.artists.most().to_owned(),
        })
}

/// Which library ids are the same song on card 6: those that share a recording id, or a title
/// and artist, and so on along a chain.
struct Copies<'a> {
    number: BTreeMap<&'a str, usize>,
    /// Each song's way to the one that stands for all its copies.
    toward: Vec<usize>,
}

impl<'a> Copies<'a> {
    fn among(everyone: &'a [Counts]) -> Self {
        let mut copies = Self { number: BTreeMap::new(), toward: Vec::new() };
        let mut by_recording: BTreeMap<&str, usize> = BTreeMap::new();
        let mut by_written: BTreeMap<&(String, String), usize> = BTreeMap::new();
        for (id, song) in everyone.iter().flat_map(|person| &person.songs) {
            let next = copies.toward.len();
            let number = *copies.number.entry(id).or_insert(next);
            if number == next {
                copies.toward.push(number);
            }
            for recording in &song.recordings {
                let same = *by_recording.entry(recording).or_insert(number);
                copies.join(number, same);
            }
            for written in &song.written {
                let same = *by_written.entry(written).or_insert(number);
                copies.join(number, same);
            }
        }
        copies
    }

    fn stands_for(&mut self, mut song: usize) -> usize {
        while self.toward[song] != song {
            self.toward[song] = self.toward[self.toward[song]];
            song = self.toward[song];
        }
        song
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.stands_for(a), self.stands_for(b));
        self.toward[a] = b;
    }
}

/// Card 6 for each person, in the same order: the counted songs that nobody else compared so
/// much as started in the period, in any copy.
fn only_you(everyone: &[Counts]) -> Vec<Option<OnlyYou>> {
    let mut copies = Copies::among(everyone);
    let mut song_of = |id: &str| {
        let number = copies.number[id];
        copies.stands_for(number)
    };
    let mut started_by: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for (person, counts) in everyone.iter().enumerate() {
        for id in counts.songs.keys() {
            started_by.entry(song_of(id)).or_default().insert(person);
        }
    }

    let mut answers = Vec::with_capacity(everyone.len());
    for counts in everyone {
        // The plays of all copies together, and the copy played most: of equals, the lower id.
        let mut own: BTreeMap<usize, (u64, &str, &SongCount)> = BTreeMap::new();
        for (id, song) in counts.songs.iter().filter(|(_, song)| song.plays > 0) {
            let id = id.as_str();
            let number = song_of(id);
            if started_by[&number].len() > 1 {
                continue;
            }
            own.entry(number)
                .and_modify(|(plays, most_id, most)| {
                    *plays += song.plays;
                    if song.plays > most.plays {
                        (*most_id, *most) = (id, song);
                    }
                })
                .or_insert((song.plays, id, song));
        }
        let songs = own.len() as u64;
        let mut top: Vec<OwnSong> = own
            .into_values()
            .map(|(plays, id, song)| OwnSong {
                song_id: id.to_owned(),
                title: song.titles.most().to_owned(),
                artist: song.artists.most().to_owned(),
                plays,
            })
            .collect();
        // The order of the page's own list.
        top.sort_by(|a, b| {
            b.plays.cmp(&a.plays).then_with(|| {
                (&a.title, &a.artist, &a.song_id).cmp(&(&b.title, &b.artist, &b.song_id))
            })
        });
        top.truncate(ONLY_YOU_NAMED);
        answers.push((songs > 0).then_some(OnlyYou { songs, top }));
    }
    answers
}

/// A part of a whole in percent, half a percent upwards, and never "0%" or "100%".
fn percent(part: u128, whole: u128) -> u8 {
    ((200 * part + whole) / (2 * whole)).clamp(1, 99) as u8
}

impl Counted {
    /// The cards for one person, or [`Answer::None`] for somebody who is not compared. No
    /// answer says why, and with fewer than two people nobody is compared.
    pub fn answer(&self, viewer: AccountId) -> Answer {
        let Some(me) = self.people.iter().position(|person| person.account == viewer) else {
            return Answer::None;
        };
        let together: u128 = self.people.iter().map(|person| u128::from(person.heard_ms)).sum();
        Answer::Ready(Box::new(Cards {
            people: self.people.len() as u64,
            share_percent: percent(self.people[me].heard_ms.into(), together),
            top_listener: self.top_listener(me),
            shared_artist: self.shared_artist(me),
            server_song: self.server_song.clone(),
            only_you: self.people[me].only_you.clone(),
            closest: self.closest(me),
        }))
    }

    /// Everybody but the viewer, by place in `people`.
    fn others(&self, me: usize) -> impl Iterator<Item = (usize, &Compared)> {
        self.people.iter().enumerate().filter(move |(person, _)| *person != me)
    }

    /// Card 3: down the viewer's artists to the first they have strictly the most plays of,
    /// five at least, and that somebody else played too. Whole plays, as on the page.
    fn top_listener(&self, me: usize) -> Option<TopListener> {
        self.artists
            .iter()
            .filter_map(|artist| {
                let mine = artist.by.get(&me)?.0;
                let next = artist.by.iter().filter(|(person, _)| **person != me).map(|(_, (plays, _))| *plays).max()?;
                (mine >= TOP_LISTENER_PLAYS && mine > next && !artist.shown.is_empty()).then_some((mine, artist))
            })
            .min_by(|(a_plays, a), (b_plays, b)| {
                b_plays.cmp(a_plays).then_with(|| (&a.shown, &a.id).cmp(&(&b.shown, &b.id)))
            })
            .map(|(_, artist)| TopListener { artist: artist.shown.clone(), artist_id: artist.id.clone() })
    }

    /// Card 4: the artist in the first five of both people's own pages with the lowest sum of
    /// the two places. Then the viewer's own higher place, then the person's name.
    fn shared_artist(&self, me: usize) -> Option<SharedArtist> {
        let mine = &self.people[me].top;
        self.others(me)
            .flat_map(|(_, person)| person.top.iter().map(move |theirs| (person, theirs)))
            .flat_map(|(person, theirs)| {
                mine.iter().filter(move |own| own.key == theirs.key).map(move |own| (person, theirs, own))
            })
            .min_by(|(a_person, a_theirs, a_own), (b_person, b_theirs, b_own)| {
                (a_own.place + a_theirs.place, a_own.place)
                    .cmp(&(b_own.place + b_theirs.place, b_own.place))
                    .then_with(|| person_order(a_person, b_person))
            })
            .map(|(person, _, own)| SharedArtist {
                person: person.shown.clone(),
                artist: own.name.clone(),
                artist_id: match &own.key {
                    ArtistKey::Id(id) => Some(id.clone()),
                    ArtistKey::Name(_) => None,
                },
            })
    }

    /// Card 7: for each artist the smaller of the two people's shares of their own plays, added
    /// up; the person with the most, judged on the exact figure. Left out if under 1%.
    ///
    /// Everything is a whole number. A person's share of an artist is `shares` over their plays
    /// times [`WHOLE_PLAY`], so two people's smaller shares add up over the product of both
    /// people's plays and [`WHOLE_PLAY`]. The largest product is three people's plays times
    /// [`WHOLE_PLAY`], which fits for a hundred million plays each.
    fn closest(&self, me: usize) -> Option<Closest> {
        let my_plays = u128::from(self.people[me].plays);
        let mut alike = vec![0u128; self.people.len()];
        for artist in &self.artists {
            let Some((_, mine)) = artist.by.get(&me) else { continue };
            for (person, (_, theirs)) in &artist.by {
                let their_plays = u128::from(self.people[*person].plays);
                alike[*person] += (mine * their_plays).min(theirs * my_plays);
            }
        }
        let (person, alike) = self.others(me).map(|(number, person)| (person, alike[number])).min_by(
            |(a, a_alike), (b, b_alike)| {
                // Each figure is over its own person's plays: multiply across.
                (b_alike * u128::from(a.plays))
                    .cmp(&(a_alike * u128::from(b.plays)))
                    .then_with(|| person_order(a, b))
            },
        )?;
        let whole = my_plays * u128::from(person.plays) * WHOLE_PLAY;
        (alike * 100 >= whole).then(|| Closest { person: person.shown.clone(), percent: percent(alike, whole) })
    }
}

/// People in order: by name, then the older account.
fn person_order(a: &Compared, b: &Compared) -> Ordering {
    name_order(a.shown.as_str(), b.shown.as_str()).then_with(|| a.account.cmp(&b.account))
}

// ---- The answer -------------------------------------------------------------------------------

/// What one person is told. Facts, not sentences: the words are made on the device.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Answer {
    Ready(Box<Cards>),
    /// Nothing to show, and no reason given.
    None,
}

/// The seven cards. One that is `None` is left out.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Cards {
    pub people: u64,
    pub share_percent: u8,
    pub top_listener: Option<TopListener>,
    pub shared_artist: Option<SharedArtist>,
    pub server_song: Option<ServerSong>,
    pub only_you: Option<OnlyYou>,
    pub closest: Option<Closest>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct TopListener {
    pub artist: String,
    pub artist_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct SharedArtist {
    pub person: Name,
    pub artist: String,
    pub artist_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ServerSong {
    pub song_id: String,
    pub title: String,
    pub artist: String,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct OnlyYou {
    /// How many there are.
    pub songs: u64,
    /// The ones played most, five at most.
    pub top: Vec<OwnSong>,
}

/// `plays` only puts the songs in order. It is not shown.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct OwnSong {
    pub song_id: String,
    pub title: String,
    pub artist: String,
    pub plays: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Closest {
    pub person: Name,
    pub percent: u8,
}

impl ReplyResult for Answer {
    const MAX_DONE_BYTES: usize = REPLY_BYTES;
}

impl wire::Message for Answer {
    const MAX_BYTES: usize = REPLY_BYTES;
}

fn read_song_id(fields: &Fields<'_>) -> Result<String, BadMessage> {
    crate::ids::read(fields.0.get("song_id").ok_or(BadMessage::Form)?)
}

/// The field is always there, and null for an artist who has none.
fn read_artist_id(fields: &Fields<'_>) -> Result<Option<String>, BadMessage> {
    let raw = fields.0.get("artist_id").ok_or(BadMessage::Form)?;
    if raw.get() == "null" { Ok(None) } else { crate::ids::read(raw).map(Some) }
}

/// The artist a card is about: without a name there is no sentence.
fn read_artist(fields: &Fields<'_>) -> Result<String, BadMessage> {
    let artist = read_text_field(fields, "artist", TEXT_CHARS)?;
    if artist.trim().is_empty() { Err(BadMessage::Form) } else { Ok(artist) }
}

fn read_percent(fields: &Fields<'_>, key: &str) -> Result<u8, BadMessage> {
    u8::try_from(fields.get::<u64>(key)?).ok().filter(|percent| (1..=99).contains(percent)).ok_or(BadMessage::Form)
}

impl Value for Answer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let ready = wire::read_text(fields.0.get("state").ok_or(BadMessage::Form)?, |state| match state {
            "ready" => Some(true),
            "none" => Some(false),
            _ => None,
        })?;
        if !ready {
            return Ok(Self::None);
        }
        let cards = Cards {
            people: fields.get("people")?,
            share_percent: read_percent(&fields, "share_percent")?,
            top_listener: fields.get("top_listener")?,
            shared_artist: fields.get("shared_artist")?,
            server_song: fields.get("server_song")?,
            only_you: fields.get("only_you")?,
            closest: fields.get("closest")?,
        };
        if cards.people < 2 {
            return Err(BadMessage::Form);
        }
        Ok(Self::Ready(Box::new(cards)))
    }
}

impl Value for TopListener {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self { artist: read_artist(&fields)?, artist_id: read_artist_id(&fields)? })
    }
}

impl Value for SharedArtist {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self {
            person: fields.get("person")?,
            artist: read_artist(&fields)?,
            artist_id: read_artist_id(&fields)?,
        })
    }
}

impl Value for ServerSong {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self {
            song_id: read_song_id(&fields)?,
            title: read_text_field(&fields, "title", TEXT_CHARS)?,
            artist: read_text_field(&fields, "artist", TEXT_CHARS)?,
        })
    }
}

impl Value for OwnSong {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let song = Self {
            song_id: read_song_id(&fields)?,
            title: read_text_field(&fields, "title", TEXT_CHARS)?,
            artist: read_text_field(&fields, "artist", TEXT_CHARS)?,
            plays: fields.get("plays")?,
        };
        if song.plays == 0 { Err(BadMessage::Form) } else { Ok(song) }
    }
}

impl Value for OnlyYou {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let songs: u64 = fields.get("songs")?;
        let rows: Vec<&RawValue> = wire::plain_json(fields.0.get("top").ok_or(BadMessage::Form)?.get())?;
        // All of them, or the five played most.
        if songs == 0 || rows.len() as u64 != songs.min(ONLY_YOU_NAMED as u64) {
            return Err(BadMessage::Form);
        }
        let top = rows.into_iter().map(OwnSong::read).collect::<Result<Vec<_>, _>>()?;
        if top.windows(2).any(|songs| songs[0].plays < songs[1].plays) {
            return Err(BadMessage::Form);
        }
        Ok(Self { songs, top })
    }
}

impl Value for Closest {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        Ok(Self { person: fields.get("person")?, percent: read_percent(&fields, "percent")? })
    }
}

/// Every word of the comparisons. Both apps show these and none of their own.
pub mod words {
    use super::Cards;
    use crate::nexus::events::december::UNKNOWN_SONG;
    use crate::nexus::events::stats::grouped;
    use std::fmt;

    pub const HEADING: &str = "On this server";

    /// Directly under the cards, in this order.
    pub const UNDER_THE_CARDS: [&str; 4] = [
        "Everyone compared here can see the others' names on lines like these. To leave, switch off \"Include me in comparisons\" in Settings, About.",
        "Among the people compared here: recap recording on, and at least 50 songs heard in December.",
        "Match: how much of your listening went to the same artists. A song by two artists counts half for each.",
        "For the song of December, separate copies in the library count as different songs.",
    ];

    /// Under "Include me in comparisons", only while the server offers comparisons.
    pub const SWITCH_IS_ON: &str = "Other people here can see your name with an artist you share and how closely you match, and you count in the totals. Switch this off to leave; you then won't see comparisons either.";
    pub const SWITCH_IS_OFF: &str = "You aren't compared with anyone here, and you don't see comparisons. Switch this on to join.";

    /// Only for a call that failed: not for a refusal of the request, a 404 or a 405.
    pub const FAILED: &str = "Couldn't get the comparisons. Choose Refresh to try again.";

    /// One card: its sentence and, for the songs only the viewer played, those named below it.
    #[derive(Clone, PartialEq, Eq)]
    pub struct Line {
        pub text: String,
        pub songs: Vec<SongRow>,
    }

    /// As the December page writes a song: title, then artist, which may be empty.
    #[derive(Clone, PartialEq, Eq)]
    pub struct SongRow {
        pub title: String,
        pub artist: String,
    }

    impl fmt::Debug for Line {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("Line(..)")
        }
    }

    impl fmt::Debug for SongRow {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("SongRow(..)")
        }
    }

    fn title(title: &str) -> &str {
        if title.trim().is_empty() { UNKNOWN_SONG } else { title }
    }

    /// The cards that are there, in order.
    pub fn lines(cards: &Cards) -> Vec<Line> {
        let mut lines = Vec::new();
        let mut line = |text: String, songs: Vec<SongRow>| lines.push(Line { text, songs });

        line(format!("{} people on this server are compared here", grouped(cards.people)), Vec::new());
        line(format!("You did {}% of the listening in December", cards.share_percent), Vec::new());
        if let Some(top) = &cards.top_listener {
            line(format!("You're the top listener of {} here", top.artist), Vec::new());
        }
        if let Some(shared) = &cards.shared_artist {
            line(format!("You and {} both have {} in your top 5", shared.person.as_str(), shared.artist), Vec::new());
        }
        if let Some(song) = &cards.server_song {
            let by = if song.artist.trim().is_empty() { String::new() } else { format!(" by {}", song.artist) };
            line(format!("This server's song of December: {}{by}", title(&song.title)), Vec::new());
        }
        if let Some(only) = &cards.only_you {
            let songs = if only.songs == 1 { "song" } else { "songs" };
            let rows = only
                .top
                .iter()
                .map(|song| SongRow { title: title(&song.title).to_owned(), artist: song.artist.clone() })
                .collect();
            line(format!("{} {songs} only you played", grouped(only.songs)), rows);
        }
        if let Some(closest) = &cards.closest {
            line(format!("You and {} match {}% on artists", closest.person.as_str(), closest.percent), Vec::new());
        }
        lines
    }
}

#[cfg(test)]
mod tests;
