//! What one device may ask another to do: each command, as data.
//!
//! They are the things one PC could do to another before this, and no others
//! (`docs/linking-design.md`, 5.5). Commands state their desired result. The negotiated
//! volume step uses the numbered replay window.
//!
//! | `do` | `with` | |
//! |---|---|---|
//! | `play`, `pause`, `next`, `previous` | nothing | |
//! | `seek` | `to` | seconds into the song |
//! | `volume` | `to` | 0 to 1 |
//! | `volume_step` | `count` | negotiated target volume notches |
//! | `jump` | `at`, `id` | play the entry `at` places after the current song now |
//! | `move` | `from`, `to`, `queued`, `id` | move an entry; `queued` is the part it lands in |
//! | `remove` | `at`, `id` | take an entry out |
//! | `clear` | `queued` | empty "Next in queue", or else the rest |
//! | `shuffle` | `on` | |
//! | `repeat` | `mode` | 0 off, 1 the queue, 2 the song |
//! | `add` | `ids`, `next` | queue these songs, at the bottom of "Next in queue" or the top |
//! | `adopt` | `songs`, `index`, `queued`, `position`, `context` | take this queue and play it |
//!
//! A device speaking one-host mode (3, design D2 5.3) also reads, from a sender that says it
//! speaks 3 and from no other: `play_this` (a song or list tapped on a follower, with what
//! `adopt` carries; with `any_start: true` too where a list was asked for and not a song of it,
//! see [`Adopt::any_start`]), `start` (play what your player holds; nothing with it), and `adopt` with
//! `paused: true` (a move of paused music: load it and hold it). [`Command::read`] stays the
//! steering set; [`Command::read_speaking`] is the one-host one.
//!
//! An entry of the queue is named twice, by its place and by the song that was seen
//! there: the device being asked finds the entry the sender meant even if its queue has
//! moved on. A song is named by its id on the music server, which every device of the
//! account shares.
//!
//! [`Command::read`] checks that a command has every field it needs, each of its kind and
//! within its bounds, before anything is done for it. A field a version does not know is
//! ignored; a field it knows and finds wrong is not guessed at.

use crate::ways::{What, Who};
use serde_json::{Map, Value, json};

use super::host::SPEAKS_ONE_HOST;
use super::message::SPEAKS;
use super::text;

/// The longest id of a song that is carried.
pub const MOST_ID: usize = crate::ids::LONGEST;
/// The most songs one `add` queues.
pub const MOST_ADDED: usize = 50;
/// The furthest place in a queue a command can name.
pub const MOST_PLACE: u64 = 100_000;
/// The most a whole message may be, in bytes: one `adopt`, or one state with a queue in it.
pub const MOST_MESSAGE: usize = 210_000;
/// The most a `do` may be for a command that takes little with it, and for an `add`.
pub const MOST_SIMPLE: usize = MOST_ID + 256;
pub(super) const MOST_STEP_NOTCHES: i8 = 16;
pub const MOST_ADD: usize = MOST_ADDED * crate::ids::LONGEST_LISTED + 256;
/// The most characters of a context: what the queue is of ("Harbour Lights").
pub const MOST_CONTEXT: usize = 80;

/// Whether a song, album, artist or playlist can be named by this here.
pub use crate::ids::ok as id_ok;

/// A source list within the current account's library. Fixed pages need no ID.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceList {
    Album { id: String },
    Playlist { id: String },
    Downloads,
    Songs,
    /// The account's Liked songs (MARK-L).
    Liked,
    /// An artist's "All songs" (MARK-L).
    ArtistSongs { id: String },
}

impl SourceList {
    pub fn from_route_key(key: &str) -> Option<Self> {
        match key {
            "downloads" => Some(Self::Downloads),
            "songs" => Some(Self::Songs),
            "liked" => Some(Self::Liked),
            _ => match key.split_once(':')? {
                ("album", id) if id_ok(id) => Some(Self::Album { id: id.into() }),
                ("playlist", id) if id_ok(id) => Some(Self::Playlist { id: id.into() }),
                ("artist-songs", id) if id_ok(id) => Some(Self::ArtistSongs { id: id.into() }),
                _ => None,
            },
        }
    }

    pub fn route_key(&self) -> String {
        match self {
            Self::Album { id } => format!("album:{id}"),
            Self::Playlist { id } => format!("playlist:{id}"),
            Self::Downloads => "downloads".into(),
            Self::Songs => "songs".into(),
            Self::Liked => "liked".into(),
            Self::ArtistSongs { id } => format!("artist-songs:{id}"),
        }
    }

    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Album { id } | Self::Playlist { id } | Self::ArtistSongs { id } => id_ok(id),
            Self::Downloads | Self::Songs | Self::Liked => true,
        }
    }

    pub(super) fn read(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        match fields.get("kind")?.as_str()? {
            "album" => Some(Self::Album { id: id(fields, "id")? }),
            "playlist" => Some(Self::Playlist { id: id(fields, "id")? }),
            "downloads" if !fields.contains_key("id") => Some(Self::Downloads),
            "songs" if !fields.contains_key("id") => Some(Self::Songs),
            "liked" if !fields.contains_key("id") => Some(Self::Liked),
            "artist_songs" => Some(Self::ArtistSongs { id: id(fields, "id")? }),
            _ => None,
        }
    }
}

/// A queue to take and play: the songs in the order they would play, the one to start
/// with, how many straight after it were queued by hand, and where in it to start.
#[derive(Debug, Clone, PartialEq)]
pub struct Adopt {
    pub songs: Vec<String>,
    pub index: usize,
    pub queued: usize,
    pub position: f64,
    pub context: String,
    pub list: Option<SourceList>,
    /// The list was asked for (its Play button), not a song of it: where the one at `index`
    /// can't play at the device that takes it, another begins ([`Adopt::begun_where`]). Only
    /// `play_this` says so, and only when it is so; a move of music means the song that plays.
    pub any_start: bool,
}

/// The song that begins in the place of the one at `index`: where the list was asked for and that
/// one can't play here, the next that can, else the first that can. `None`: there is none, or it
/// begins as it says.
pub(crate) fn begins_instead(any_start: bool, songs: &[String], index: usize, can_play: impl Fn(&str) -> bool) -> Option<usize> {
    if !any_start {
        return None;
    }
    let begin = (index..songs.len()).chain(0..index).find(|at| songs.get(*at).is_some_and(|id| can_play(id)))?;
    (begin != index).then_some(begin)
}

impl Adopt {
    /// Makes a queue to hand over that fits one message. Songs whose ids cannot be
    /// carried are left out (`None` if the one to start with is such a song, or there are
    /// none). A queue too long for one message starts at the song to start with, and is
    /// cut from its far end. Also returns how many songs were left behind.
    pub fn fitted(songs: &[String], index: usize, queued: usize, position: f64, context: &str) -> Option<(Adopt, usize)> {
        Adopt::fitted_as(songs, index, queued, position, context, MOST_MESSAGE, false)
    }

    /// The same, for a list that was asked for (its Play button), not a song of it.
    pub fn fitted_list(songs: &[String], index: usize, context: &str) -> Option<(Adopt, usize)> {
        Adopt::fitted_as(songs, index, 0, 0.0, context, MOST_MESSAGE, true)
    }

    /// This queue, begun with another of its songs: where the list was asked for and the song at
    /// `index` can't play here, the next one that can, else the first that can. The list stays
    /// whole. `None`: it begins as it says, or, with none that can, not at all.
    pub fn begun_where(&self, can_play: impl Fn(&str) -> bool) -> Option<Adopt> {
        // (A place in the song, and what was queued by hand after it, were the other one's.)
        begins_instead(self.any_start, &self.songs, self.index, can_play)
            .map(|index| Adopt { index, queued: 0, position: 0.0, ..self.clone() })
    }

    /// The same, for a queue that has to fit in `most` bytes: a tell that carries one has
    /// the rest of the tell to carry too.
    pub fn fitted_within(songs: &[String], index: usize, queued: usize, position: f64, context: &str, most: usize) -> Option<(Adopt, usize)> {
        Adopt::fitted_as(songs, index, queued, position, context, most, false)
    }

    fn fitted_as(songs: &[String], index: usize, queued: usize, position: f64, context: &str, most: usize, any_start: bool) -> Option<(Adopt, usize)> {
        let start = songs.get(index).filter(|id| id_ok(id))?;
        let context = text::cut(context, MOST_CONTEXT);
        let position = if position.is_finite() && position > 0.0 { position } else { 0.0 };
        // What the message costs apart from its songs: **measured, as it will be written**,
        // with everything it carries beside them (how its sender speaks among them) and
        // the longest state it could be made against, which is not known here. Then each
        // song costs its id, two quotes and a comma.
        let mut fixed = json!({"t": "do", "do": "adopt", "speaks": SPEAKS, "at": [u64::MAX, u64::MAX], "with": {"songs": [], "index": index, "queued": queued, "position": position, "context": context}});
        if any_start {
            fixed["do"] = json!("play_this");
            fixed["with"]["any_start"] = json!(true);
        }
        let fixed = fixed.to_string().len();
        let cost = |id: &String| id.len() + 3;
        let whole: usize = songs.iter().filter(|id| id_ok(id)).map(cost).sum();
        let from = if fixed + whole <= most { 0 } else { index };
        let (mut kept, mut used, mut at) = (Vec::new(), fixed, 0);
        for (place, id) in songs.iter().enumerate().skip(from) {
            if !id_ok(id) {
                continue;
            }
            if used + cost(id) > most {
                break;
            }
            if place == index {
                at = kept.len();
            }
            used += cost(id);
            kept.push(id.clone());
        }
        debug_assert_eq!(kept.get(at), Some(start));
        let left = songs.len() - kept.len();
        // Those queued by hand are the ones straight after the song to start with: no more
        // of them than are still there.
        let queued = queued.min(kept.len() - at - 1);
        Some((Adopt { songs: kept, index: at, queued, position, context, list: None, any_start }, left))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Next,
    Previous,
    Seek { to: f64 },
    Volume { to: f64 },
    VolumeStep { count: i8 },
    Jump { at: u64, id: String },
    Move { from: u64, to: u64, queued: bool, id: String },
    Remove { at: u64, id: String },
    Clear { queued: bool },
    Shuffle { on: bool },
    Repeat { mode: u8 },
    Add { ids: Vec<String>, next: bool },
    Adopt(Adopt),
    /// Stop: the music that was playing here has been taken up by the device that asks,
    /// and is sounding there ("Play here", pressed on it). Carried out as a pause is; but
    /// **it is nobody's choice at this device**, as the pause that ends a move the other
    /// way is. The person chose that the music be over there, and the queue is that
    /// device's from when it took it: this one going quiet claims nothing, so that the
    /// device now playing is the one whose queue is the newest.
    Moved,
    /// One-host mode only: a song, album or list tapped on a follower, for the host to play.
    PlayThis(Adopt),
    /// One-host mode only: "play what your player holds", from the list with nobody the host.
    Start,
    /// One-host mode only: `adopt` with `paused`: load the host's music and hold it, paused.
    AdoptPaused(Adopt),
}

fn number(with: &Map<String, Value>, name: &str, most: f64) -> Option<f64> {
    with.get(name)?.as_f64().filter(|value| value.is_finite() && (0.0..=most).contains(value))
}

fn place(with: &Map<String, Value>, name: &str) -> Option<u64> {
    with.get(name)?.as_u64().filter(|value| *value <= MOST_PLACE)
}

fn flag(with: &Map<String, Value>, name: &str) -> Option<bool> {
    with.get(name)?.as_bool()
}

fn id(with: &Map<String, Value>, name: &str) -> Option<String> {
    with.get(name)?.as_str().filter(|id| id_ok(id)).map(str::to_string)
}

/// What `adopt` and `play_this` carry.
fn adopt(with: &Map<String, Value>) -> Option<Adopt> {
    // (No more songs than fit a message with the shortest ids there are.)
    let songs = ids(with, "songs", MOST_MESSAGE / 4)?;
    let index = with.get("index")?.as_u64().filter(|index| (*index as usize) < songs.len())? as usize;
    let queued = with.get("queued")?.as_u64().filter(|queued| (*queued as usize) < songs.len() - index)? as usize;
    Some(Adopt { songs, index, queued, position: number(with, "position", 86_400.0)?, context: text::cut(with.get("context")?.as_str()?, MOST_CONTEXT), list: None, any_start: false })
}

fn ids(with: &Map<String, Value>, name: &str, most: usize) -> Option<Vec<String>> {
    let list = with.get(name)?.as_array()?;
    if list.is_empty() || list.len() > most {
        return None;
    }
    list.iter().map(|id| id.as_str().filter(|id| id_ok(id)).map(str::to_string)).collect()
}

impl Command {
    /// What it is called in a message.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Play => "play",
            Command::Pause => "pause",
            Command::Next => "next",
            Command::Previous => "previous",
            Command::Seek { .. } => "seek",
            Command::Volume { .. } => "volume",
            Command::VolumeStep { .. } => "volume_step",
            Command::Jump { .. } => "jump",
            Command::Move { .. } => "move",
            Command::Remove { .. } => "remove",
            Command::Clear { .. } => "clear",
            Command::Shuffle { .. } => "shuffle",
            Command::Repeat { .. } => "repeat",
            Command::Add { .. } => "add",
            Command::Adopt(_) | Command::AdoptPaused(_) => "adopt",
            Command::Moved => "moved",
            Command::PlayThis(_) => "play_this",
            Command::Start => "start",
        }
    }

    /// Who chose it, at the device that carries it out (`crate::ways`): the person, at
    /// another of their devices; but for the stop that ends a move of music, which is
    /// nobody's.
    pub fn chosen_by(&self) -> Who {
        match self {
            Command::Moved => Who::Nobody,
            _ => Who::Elsewhere,
        }
    }

    /// What it touches at the device that carries it out: what a saved queue holds, or
    /// only how the player sounds. It is sorted exactly as the press it stands for is
    /// (`crate::ways`): a command is the person's own choice, made at another device, and
    /// the queue is theirs by it as it would be by the same press there.
    pub fn touches(&self) -> What {
        match self {
            Command::Volume { .. } | Command::VolumeStep { .. } | Command::Repeat { .. } => What::Manner,
            Command::Play | Command::Pause | Command::Next | Command::Previous | Command::Seek { .. } => What::Playing,
            Command::Jump { .. } | Command::Move { .. } | Command::Remove { .. } | Command::Clear { .. } | Command::Shuffle { .. } => What::Playing,
            Command::Add { .. } | Command::Adopt(_) | Command::Moved => What::Playing,
            Command::PlayThis(_) | Command::Start | Command::AdoptPaused(_) => What::Playing,
        }
    }

    /// What goes with it, if anything does.
    pub fn with(&self) -> Option<Value> {
        Some(match self {
            Command::Play | Command::Pause | Command::Next | Command::Previous | Command::Moved | Command::Start => return None,
            Command::Seek { to } | Command::Volume { to } => json!({"to": to}),
            Command::VolumeStep { count } => json!({"count": count}),
            Command::Jump { at, id } | Command::Remove { at, id } => json!({"at": at, "id": id}),
            Command::Move { from, to, queued, id } => json!({"from": from, "to": to, "queued": queued, "id": id}),
            Command::Clear { queued } => json!({"queued": queued}),
            Command::Shuffle { on } => json!({"on": on}),
            Command::Repeat { mode } => json!({"mode": mode}),
            Command::Add { ids, next } => json!({"ids": ids, "next": next}),
            Command::PlayThis(adopt) if adopt.any_start => json!({"songs": adopt.songs, "index": adopt.index, "queued": adopt.queued, "position": adopt.position, "context": adopt.context, "any_start": true}),
            Command::Adopt(adopt) | Command::PlayThis(adopt) => json!({"songs": adopt.songs, "index": adopt.index, "queued": adopt.queued, "position": adopt.position, "context": adopt.context}),
            Command::AdoptPaused(adopt) => json!({"songs": adopt.songs, "index": adopt.index, "queued": adopt.queued, "position": adopt.position, "context": adopt.context, "paused": true}),
        })
    }

    /// The most a whole `do` carrying a command of this name may be, in bytes.
    pub fn most(name: &str) -> usize {
        match name {
            "adopt" | "play_this" => MOST_MESSAGE,
            "add" => MOST_ADD,
            _ => MOST_SIMPLE,
        }
    }

    /// Reads a command from its name and what came with it. `None` for a name this version
    /// does not carry out, a field that is missing, of the wrong kind or out of bounds, or
    /// something sent with a command that takes nothing.
    pub fn read(name: &str, with: Option<&Value>) -> Option<Command> {
        let nothing = Map::new();
        let with = match with {
            None => &nothing,
            Some(Value::Object(with)) => with,
            Some(_) => return None,
        };
        Some(match name {
            // A command that takes nothing with it, and says it does, was made for something else.
            "play" | "pause" | "next" | "previous" | "moved" if !with.is_empty() => return None,
            "moved" => Command::Moved,
            "play" => Command::Play,
            "pause" => Command::Pause,
            "next" => Command::Next,
            "previous" => Command::Previous,
            // (A day is longer than any song.)
            "seek" => Command::Seek { to: number(with, "to", 86_400.0)? },
            "volume" => Command::Volume { to: number(with, "to", 1.0)? },
            "jump" => Command::Jump { at: place(with, "at")?, id: id(with, "id")? },
            "move" => Command::Move { from: place(with, "from")?, to: place(with, "to")?, queued: flag(with, "queued")?, id: id(with, "id")? },
            "remove" => Command::Remove { at: place(with, "at")?, id: id(with, "id")? },
            "clear" => Command::Clear { queued: flag(with, "queued")? },
            "shuffle" => Command::Shuffle { on: flag(with, "on")? },
            "repeat" => Command::Repeat { mode: with.get("mode")?.as_u64().filter(|mode| *mode <= 2)? as u8 },
            "add" => Command::Add { ids: ids(with, "ids", MOST_ADDED)?, next: flag(with, "next")? },
            "adopt" => Command::Adopt(adopt(with)?),
            _ => return None,
        })
    }

    pub(in crate::link) fn read_volume_step(with: Option<&Value>) -> Option<Self> {
        let with = with?.as_object()?;
        Some(Self::VolumeStep {
            count: with.get("count")?.as_i64().and_then(|count| i8::try_from(count).ok())
                .filter(|count| *count != 0 && (-MOST_STEP_NOTCHES..=MOST_STEP_NOTCHES).contains(count))?,
        })
    }

    /// Reads a command as a device in the mode that speaks `speaks` reads it: the steering set
    /// ([`Command::read`]) unless the sender and the reader both speak one-host mode (3).
    pub fn read_speaking(name: &str, with: Option<&Value>, speaks: u64) -> Option<Command> {
        if speaks != SPEAKS_ONE_HOST {
            return Command::read(name, with);
        }
        let nothing = Map::new();
        let fields = match with {
            None => &nothing,
            Some(Value::Object(with)) => with,
            Some(_) => return None,
        };
        Some(match name {
            "start" if fields.is_empty() => Command::Start,
            "start" => return None,
            "play_this" => {
                let any_start = match fields.get("any_start") {
                    None => false,
                    Some(said) => said.as_bool()?,
                };
                Command::PlayThis(Adopt { any_start, ..adopt(fields)? })
            }
            "adopt" => match fields.get("paused") {
                None => Command::Adopt(adopt(fields)?),
                Some(Value::Bool(true)) => Command::AdoptPaused(adopt(fields)?),
                Some(Value::Bool(false)) => Command::Adopt(adopt(fields)?),
                Some(_) => return None,
            },
            _ => Command::read(name, with)?,
        })
    }

    /// As one value, the way it travels in a `do`: `{"do": name, "with": {…}}`.
    pub fn value(&self) -> Value {
        match self.with() {
            Some(with) => json!({"do": self.name(), "with": with}),
            None => json!({"do": self.name()}),
        }
    }

    /// Reads [`Command::value`] back as app data. Wire readers check which mode can take it.
    pub fn from_value(value: &Value) -> Option<Command> {
        match value.get("do")?.as_str()? {
            "volume_step" => Command::read_volume_step(value.get("with")),
            name => Command::read(name, value.get("with")),
        }
    }

    /// Reads [`Command::value`] back as one-host mode's app reads what it is handed: the
    /// steering set and `play_this`, `start` and a paused `adopt`.
    pub fn from_value_one_host(value: &Value) -> Option<Command> {
        Command::read_speaking(value.get("do")?.as_str()?, value.get("with"), SPEAKS_ONE_HOST)
    }

    pub(crate) fn is_volume_step(&self) -> bool {
        matches!(self, Command::VolumeStep { .. })
    }

    pub(crate) fn is_volume(&self) -> bool {
        matches!(self, Command::Volume { .. } | Command::VolumeStep { .. })
    }

    /// Whether only the latest of several waiting to be sent is worth sending: a slider
    /// dragged across its range asks for many, and means the last.
    pub fn latest_only(&self) -> bool {
        matches!(self, Command::Volume { .. })
    }
}

/// A command crosses to an app's own side (the phone's player) spelt as it is in a
/// message, and is read back through the one function that checks it.
impl serde::Serialize for Command {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value().serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for Command {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Command, D::Error> {
        let value = <Value as serde::Deserialize>::deserialize(deserializer)?;
        Command::from_value(&value).ok_or_else(|| serde::de::Error::custom("not a command"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MARK-L: Liked songs and an artist's "All songs" are lists a host can name, by the page's
    /// key and on the wire, and read back.
    #[test]
    fn markl_liked_and_an_artists_songs_are_named() {
        for (key, wire) in [("liked", r#"{"kind":"liked"}"#), ("artist-songs:marrow", r#"{"id":"marrow","kind":"artist_songs"}"#)] {
            let list = SourceList::from_route_key(key).unwrap_or_else(|| panic!("{key} is named"));
            assert_eq!(list.route_key(), key);
            assert!(list.valid());
            assert_eq!(serde_json::to_value(&list).unwrap(), serde_json::from_str::<Value>(wire).unwrap());
            assert_eq!(SourceList::read(&serde_json::from_str(wire).unwrap()), Some(list));
        }
        assert_eq!(SourceList::from_route_key("artist-songs:"), None, "an artist needs its id");
        assert_eq!(SourceList::read(&serde_json::json!({"kind": "liked", "id": "x"})), None, "Liked songs has no id");
        assert_eq!(SourceList::read(&serde_json::json!({"kind": "artist_songs"})), None);
    }

    fn every() -> Vec<Command> {
        vec![
            Command::Play,
            Command::Pause,
            Command::Moved,
            Command::Next,
            Command::Previous,
            Command::Seek { to: 61.5 },
            Command::Volume { to: 0.4 },
            Command::Jump { at: 3, id: "s-3".into() },
            Command::Move { from: 4, to: 0, queued: true, id: "s-4".into() },
            Command::Remove { at: 2, id: "s-2".into() },
            Command::Clear { queued: false },
            Command::Shuffle { on: true },
            Command::Repeat { mode: 2 },
            Command::Add { ids: vec!["a".into(), "b".into()], next: true },
            Command::Adopt(Adopt { songs: vec!["a".into(), "b".into(), "c".into()], index: 1, queued: 1, position: 12.25, context: "Harbour Lights".into(), list: None, any_start: false }),
        ]
    }

    #[test]
    fn every_command_is_written_and_read_back() {
        let all = every();
        assert_eq!(all.len(), 15);
        for command in all {
            let with = command.with();
            assert_eq!(Command::read(command.name(), with.as_ref()), Some(command.clone()), "{}", command.name());
            // And through the text it travels as.
            let text = with.map(|with| with.to_string());
            let back: Option<Value> = text.as_deref().map(|text| serde_json::from_str(text).unwrap());
            assert_eq!(Command::read(command.name(), back.as_ref()), Some(command));
        }
        // And as one value, for an app's own side: spelt the same, checked the same.
        for command in every() {
            let text = serde_json::to_string(&command).unwrap();
            assert_eq!(serde_json::from_str::<Command>(&text).ok(), Some(command), "{text}");
        }
        assert_eq!(serde_json::to_string(&Command::Seek { to: 5.0 }).unwrap(), r#"{"do":"seek","with":{"to":5.0}}"#);
        assert!(serde_json::from_str::<Command>(r#"{"do":"seek","with":{"to":-1}}"#).is_err());
        // What takes nothing may come with an empty `with`, and a field not known is ignored.
        assert_eq!(Command::read("pause", Some(&json!({}))), Some(Command::Pause));
        assert_eq!(Command::read("seek", Some(&json!({"to": 5, "later": [1]}))), Some(Command::Seek { to: 5.0 }));
    }

    #[test]
    fn a_command_missing_a_field_or_with_one_of_the_wrong_kind_is_not_carried_out() {
        for (name, with) in [
            ("toggle", json!({})),
            ("stop", json!({})),
            ("pause", json!({"to": 1})),
            ("next", json!([])),
            ("seek", json!({})),
            ("seek", json!({"to": "5"})),
            ("seek", json!({"to": -1})),
            ("seek", json!({"to": 1e9})),
            ("volume", json!({"to": 1.5})),
            ("volume", json!({"to": true})),
            ("jump", json!({"at": 1})),
            ("jump", json!({"at": -1, "id": "a"})),
            ("jump", json!({"at": 1.5, "id": "a"})),
            ("jump", json!({"at": 100_001, "id": "a"})),
            ("jump", json!({"at": 1, "id": ""})),
            ("jump", json!({"at": 1, "id": "a b"})),
            ("jump", json!({"at": 1, "id": "a\"b"})),
            ("jump", json!({"at": 1, "id": "é"})),
            ("jump", json!({"at": 1, "id": "x".repeat(MOST_ID + 1)})),
            ("move", json!({"from": 1, "to": 2, "id": "a"})),
            ("move", json!({"from": 1, "to": 2, "queued": 1, "id": "a"})),
            ("remove", json!({"id": "a"})),
            ("clear", json!({})),
            ("clear", json!({"queued": "yes"})),
            ("shuffle", json!({"on": 1})),
            ("repeat", json!({"mode": 3})),
            ("repeat", json!({"mode": -1})),
            ("add", json!({"ids": [], "next": false})),
            ("add", json!({"ids": ["a"]})),
            ("add", json!({"ids": "a", "next": false})),
            ("add", json!({"ids": ["a", 7], "next": false})),
            ("add", json!({"ids": vec!["a"; 51], "next": false})),
            ("adopt", json!({"songs": [], "index": 0, "queued": 0, "position": 0, "context": ""})),
            ("adopt", json!({"songs": ["a"], "index": 1, "queued": 0, "position": 0, "context": ""})),
            ("adopt", json!({"songs": ["a", "b"], "index": 1, "queued": 1, "position": 0, "context": ""})),
            ("adopt", json!({"songs": ["a"], "index": 0, "queued": 0, "position": -3, "context": ""})),
            ("adopt", json!({"songs": ["a"], "index": 0, "queued": 0, "position": 0})),
            ("adopt", json!({"songs": ["a"], "index": 0, "queued": 0, "position": 0, "context": 7})),
        ] {
            assert_eq!(Command::read(name, Some(&with)), None, "{name} {with}");
        }
        assert_eq!(Command::read("seek", None), None);
        // The fiftieth song is the last that is taken.
        assert!(Command::read("add", Some(&json!({"ids": vec!["a"; 50], "next": false}))).is_some());
    }

    #[test]
    fn aurrals_ids_are_named_in_every_command_that_names_a_song() {
        use crate::ids::samples;
        let songs: Vec<String> = samples::ALL.iter().map(|id| id.to_string()).chain([samples::longest(1)]).collect();
        for id in &songs {
            for command in [Command::Jump { at: 3, id: id.clone() }, Command::Remove { at: 3, id: id.clone() }, Command::Move { from: 1, to: 2, queued: true, id: id.clone() }] {
                assert_eq!(Command::read(command.name(), command.with().as_ref()), Some(command));
            }
        }
        let add = Command::Add { ids: songs.clone(), next: true };
        assert_eq!(Command::read("add", add.with().as_ref()), Some(add));
        // A hand-over names each as it was given, the same recording on two albums included.
        let (adopt, left) = Adopt::fitted(&songs, 0, 0, 0.0, "").unwrap();
        assert_eq!((&adopt.songs, left), (&songs, 0));
        assert_eq!(Command::read("adopt", Command::Adopt(adopt.clone()).with().as_ref()), Some(Command::Adopt(adopt)));
        // One too long to name is left out, and the rest go.
        let over = format!("{}x", samples::longest(1));
        let (adopt, left) = Adopt::fitted(&[samples::SONG.into(), over, samples::SONG_BY_NAME.into()], 0, 0, 0.0, "").unwrap();
        assert_eq!((adopt.songs, left), (vec![samples::SONG.to_string(), samples::SONG_BY_NAME.into()], 1));
    }

    #[test]
    fn each_command_fits_what_its_kind_is_allowed() {
        let wrapped = |command: &Command| json!({"t": "do", "do": command.name(), "at": [u64::MAX, u64::MAX], "with": command.with()}).to_string().len();
        let longest = "x".repeat(MOST_ID);
        for command in [Command::Seek { to: 86_399.999_999 }, Command::Move { from: MOST_PLACE, to: MOST_PLACE, queued: false, id: longest.clone() }, Command::Jump { at: MOST_PLACE, id: longest.clone() }] {
            assert!(wrapped(&command) <= Command::most(command.name()), "{}", command.name());
        }
        let add = Command::Add { ids: vec![longest.clone(); MOST_ADDED], next: false };
        assert!(wrapped(&add) <= Command::most("add"), "{}", wrapped(&add));
    }

    #[test]
    fn a_queue_is_fitted_to_one_message_from_the_song_to_start_with() {
        let songs = |count: usize, length: usize| -> Vec<String> { (0..count).map(|n| format!("{n:0length$}")).collect() };
        // One that fits is handed over whole.
        let short = songs(100, 22);
        let (adopt, left) = Adopt::fitted(&short, 40, 3, 12.0, "Morning mix").unwrap();
        assert_eq!((adopt.songs.len(), adopt.index, adopt.queued, left), (100, 40, 3, 0));
        // Five thousand songs with the longest ids there can be: it starts at the song that
        // was chosen, and is cut from its far end.
        let long = songs(5_000, MOST_ID);
        let (adopt, left) = Adopt::fitted(&long, 1_000, 2, 0.0, "Everything").unwrap();
        assert_eq!((adopt.index, adopt.songs.first(), adopt.queued), (0, long.get(1_000), 2));
        assert!((190..205).contains(&adopt.songs.len()), "{}", adopt.songs.len());
        assert_eq!(left, 5_000 - adopt.songs.len());
        let message = json!({"t": "do", "do": "adopt", "at": [u64::MAX, u64::MAX], "with": Command::Adopt(adopt.clone()).with()}).to_string();
        assert!(message.len() <= MOST_MESSAGE, "{}", message.len());
        assert_eq!(Command::read("adopt", Command::Adopt(adopt.clone()).with().as_ref()), Some(Command::Adopt(adopt)));
        // A song that cannot be named is left out, and the count of those queued by hand
        // never reaches past the end.
        let mixed = vec!["a".to_string(), "not an id".to_string(), "b".to_string(), "c".to_string()];
        let (adopt, left) = Adopt::fitted(&mixed, 2, 9, f64::NAN, "").unwrap();
        assert_eq!((adopt.songs, adopt.index, adopt.queued, adopt.position, left), (vec!["a".to_string(), "b".into(), "c".into()], 1, 1, 0.0, 1));
        // Nothing to start with: nothing to hand over.
        assert_eq!(Adopt::fitted(&mixed, 1, 0, 0.0, ""), None);
        assert_eq!(Adopt::fitted(&[], 0, 0, 0.0, ""), None);
    }

    fn named(songs: &[&str]) -> Vec<String> {
        songs.iter().map(|id| (*id).to_owned()).collect()
    }

    /// PLAY-ANY-START: Play on a list says that the list was asked for; a song of it doesn't, and
    /// its message is as it always was. One that says "no" is read as one that says nothing.
    #[test]
    fn a_pressed_list_is_written_as_one_and_read_back() {
        let songs = named(&["hill", "bay", "lake"]);
        let (list, left) = Adopt::fitted_list(&songs, 1, "Evening").unwrap();
        assert_eq!((&list.songs, list.index, list.queued, list.position, left), (&songs, 1, 0, 0.0, 0));
        let list = Command::PlayThis(list);
        let with = list.with().unwrap();
        assert_eq!(with, json!({"songs": songs, "index": 1, "queued": 0, "position": 0.0, "context": "Evening", "any_start": true}));
        assert_eq!(Command::read_speaking("play_this", Some(&with), SPEAKS_ONE_HOST), Some(list.clone()));
        assert_eq!(Command::from_value_one_host(&list.value()), Some(list));

        let song = Command::PlayThis(Adopt::fitted(&songs, 1, 0, 0.0, "Evening").unwrap().0);
        let mut with = song.with().unwrap();
        assert_eq!(with, json!({"songs": songs, "index": 1, "queued": 0, "position": 0.0, "context": "Evening"}));
        assert_eq!(Command::read_speaking("play_this", Some(&with), SPEAKS_ONE_HOST), Some(song.clone()));
        with["any_start"] = json!(false);
        assert_eq!(Command::read_speaking("play_this", Some(&with), SPEAKS_ONE_HOST), Some(song));
    }

    /// Anything but yes or no was made for something else, as for `paused`.
    #[test]
    fn a_wrong_any_start_breaks_the_message() {
        for wrong in [json!("true"), json!(1), json!(0), json!(null), json!([true]), json!({})] {
            let with = json!({"songs": ["hill", "bay"], "index": 0, "queued": 0, "position": 0, "context": "", "any_start": wrong});
            assert_eq!(Command::read_speaking("play_this", Some(&with), SPEAKS_ONE_HOST), None, "{wrong}");
        }
    }

    /// A move of music means the song that plays. It never says that any will do, and one that
    /// came with it says something this version doesn't know there, which is passed over.
    #[test]
    fn a_move_never_carries_any_start() {
        let adopt = Adopt { any_start: true, ..Adopt::fitted(&named(&["hill", "bay"]), 0, 1, 12.0, "Evening").unwrap().0 };
        for command in [Command::Adopt(adopt.clone()), Command::AdoptPaused(adopt)] {
            let mut with = command.with().unwrap();
            assert_eq!(with.get("any_start"), None, "{with}");
            for said in [json!(true), json!("yes")] {
                with["any_start"] = said;
                for read in [Command::read_speaking("adopt", Some(&with), SPEAKS_ONE_HOST), Command::read("adopt", Some(&with))] {
                    let Some(Command::Adopt(moved) | Command::AdoptPaused(moved)) = &read else { panic!("{with}: {read:?}") };
                    assert!(!moved.any_start, "{with}");
                }
            }
        }
    }

    /// What it says is counted: a list as long as a message takes still fits, and a song more
    /// would not have. (Ids of these lengths leave every remainder up to a whole id.)
    #[test]
    fn the_longest_pressed_list_still_fits() {
        for length in 60..=80 {
            let songs: Vec<String> = (0..3_600).map(|n| format!("{n:0length$}")).collect();
            let (list, left) = Adopt::fitted_list(&songs, 0, "Evening").unwrap();
            assert!(left > 0 && list.any_start, "{length}");
            let written = json!({"t": "do", "do": "play_this", "speaks": SPEAKS_ONE_HOST, "at": [u64::MAX, u64::MAX], "with": Command::PlayThis(list).with()}).to_string().len();
            assert!(written <= MOST_MESSAGE, "ids of {length}: {written} bytes");
            assert!(written + length + 4 > MOST_MESSAGE, "ids of {length}: only {written} bytes");
        }
    }

    /// Where a list that was asked for begins: with the song it names, else the next that can
    /// play, else the first that can. The list stays whole. `None`: as it says.
    #[test]
    fn a_pressed_list_begins_with_the_next_song_that_can_play_else_the_first() {
        let songs = named(&["a", "b", "c", "d"]);
        let cases: [(usize, &[&str], Option<usize>); 7] = [
            (0, &["a", "b"], None),
            (0, &["c", "d"], Some(2)),
            (1, &["a", "d"], Some(3)),
            (2, &["a", "b"], Some(0)),
            (3, &["b"], Some(1)),
            (1, &["a", "b", "c"], None),
            (1, &[], None),
        ];
        for (index, here, begins) in cases {
            let (list, _) = Adopt::fitted_list(&songs, index, "Evening").unwrap();
            let can_play = |id: &str| here.contains(&id);
            let begun = list.begun_where(can_play);
            assert_eq!(begun, begins.map(|at| Adopt { index: at, ..list.clone() }), "at {index}, {here:?} here");
            // A song of it that was tapped begins, or nothing does.
            assert_eq!(Adopt::fitted(&songs, index, 0, 0.0, "Evening").unwrap().0.begun_where(can_play), None);
        }
        // What was meant for the song it named (a place in it, what was queued after it) is not
        // another's.
        let list = Adopt { any_start: true, ..Adopt::fitted(&songs, 0, 2, 41.0, "").unwrap().0 };
        let begun = list.begun_where(|id| id == "d").expect("begins with d");
        assert_eq!((begun.index, begun.queued, begun.position), (3, 0, 0.0));
    }
}
