//! Steering payloads carried by the Nexus line. The envelope carries place,
//! device, nonce and request number. Player identity and ordering stay here.

use super::*;
use crate::nexus::line::Payload;
use crate::link::command::SourceList;

const LIVE_OVERHEAD: usize = 64;
/// The room a press's `until` takes, at its longest.
const UNTIL_OVERHEAD: usize = 32;
pub(crate) const APPLIED_VOLUME: u64 = 1;
pub(crate) const APPLIED_SONG: u64 = 1 << 1;
pub(crate) const APPLIED_SOUND: u64 = 1 << 2;
pub(crate) const APPLIED_STEPS: u64 = 1 << 4;
pub(crate) const APPLIED_LIST: u64 = 1 << 5;
pub(crate) const APPLIED_MUTE: u64 = 1 << 6;

pub const MAX_HINT_IDS: usize = 4;
pub const MOST_LIKE_HINT: usize = MAX_HINT_IDS * crate::ids::LONGEST_LISTED + 64;

/// A hint that songs' likes changed on the music server (C70), sent as `PeerKind::State` (`number: None`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum LikeHint { Songs(Vec<String>), All }

impl LikeHint {
    pub fn merge(self, other: Self) -> Self {
        let (Self::Songs(mut a), Self::Songs(b)) = (self, other) else { return Self::All };
        for id in b { if !a.contains(&id) { a.push(id); } }
        if a.len() > MAX_HINT_IDS { Self::All } else { Self::Songs(a) }
    }

    pub fn payload(&self) -> Option<Payload> {
        let all = || Payload::read(json!({"t": "like", "v": 1, "all": true}).to_string().as_bytes()).ok();
        let payload = match self {
            Self::Songs(ids) if !ids.is_empty() && ids.len() <= MAX_HINT_IDS && ids.iter().all(|id| id_ok(id)) => {
                Payload::read(json!({"t": "like", "v": 1, "ids": ids}).to_string().as_bytes()).ok()
                    .filter(|p| Self::read(p).is_some())
                    .or_else(all)?
            }
            Self::Songs(ids) if !ids.is_empty() => all()?,
            Self::All => all()?,
            _ => return None,
        };
        Self::read(&payload).map(|_| payload)
    }

    pub fn read(payload: &Payload) -> Option<Self> {
        let bytes = payload.bytes();
        let fields = (bytes.len() <= MOST_LIKE_HINT).then(|| fields(bytes))??;
        if fields.get("t")?.as_str()? != "like" || fields.get("v")?.as_u64()? != 1 { return None; }
        match (fields.get("ids"), fields.get("all")) {
            (Some(Value::Array(raw)), None) if !raw.is_empty() && raw.len() <= MAX_HINT_IDS => {
                let mut ids = Vec::with_capacity(raw.len());
                for item in raw {
                    let id = item.as_str().filter(|id| id_ok(id))?;
                    if !ids.iter().any(|seen| seen == id) { ids.push(id.to_string()); }
                }
                Some(Self::Songs(ids))
            }
            (None, Some(Value::Bool(true))) => Some(Self::All),
            _ => None,
        }
    }
}

/// A hint that playlists changed on the music server (C72), sent as `PeerKind::State` (`number: None`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum PlaylistHint { Ids(Vec<String>), All }

impl PlaylistHint {
    pub fn merge(self, other: Self) -> Self {
        let (Self::Ids(mut a), Self::Ids(b)) = (self, other) else { return Self::All };
        for id in b { if !a.contains(&id) { a.push(id); } }
        if a.len() > MAX_HINT_IDS { Self::All } else { Self::Ids(a) }
    }
    pub fn payload(&self) -> Option<Payload> {
        let all = || Payload::read(json!({"t": "playlist", "v": 1, "all": true}).to_string().as_bytes()).ok();
        let payload = match self {
            Self::Ids(ids) if !ids.is_empty() && ids.len() <= MAX_HINT_IDS && ids.iter().all(|id| id_ok(id)) => {
                Payload::read(json!({"t": "playlist", "v": 1, "ids": ids}).to_string().as_bytes()).ok()
                    .filter(|p| Self::read(p).is_some()).or_else(all)?
            }
            Self::Ids(ids) if !ids.is_empty() => all()?,
            Self::All => all()?,
            _ => return None,
        };
        Self::read(&payload).map(|_| payload)
    }
    pub fn read(payload: &Payload) -> Option<Self> {
        let fields = (payload.bytes().len() <= MOST_LIKE_HINT).then(|| fields(payload.bytes()))??;
        if fields.get("t")?.as_str()? != "playlist" || fields.get("v")?.as_u64()? != 1 { return None; }
        match (fields.get("ids"), fields.get("all")) {
            (Some(Value::Array(raw)), None) if !raw.is_empty() && raw.len() <= MAX_HINT_IDS => {
                let mut ids = Vec::with_capacity(raw.len());
                for item in raw {
                    let id = item.as_str().filter(|id| id_ok(id))?;
                    if !ids.iter().any(|seen| seen == id) { ids.push(id.to_string()); }
                }
                Some(Self::Ids(ids))
            }
            (None, Some(Value::Bool(true))) => Some(Self::All),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Against {
    pub at: At,
    /// The player's actual queue number, including the empty queue's number.
    pub queue_number: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LiveAsk {
    Look(Want),
    Do { command: Command, against: Against },
}

/// An ask as it was read, with what is said beside it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AskRead {
    pub ask: LiveAsk,
    pub speaks: u64,
    /// The applied facts a full look offers to keep.
    pub offer: u64,
    /// One-host mode: until when a press is good, on the clock of the device it is for.
    pub until: Option<u64>,
}

impl LiveAsk {
    pub fn payload(&self) -> Option<Payload> {
        self.payload_speaking(SPEAKS)
    }

    /// As said by a device in the mode that speaks `speaks` (one-host mode says 3).
    pub fn payload_speaking(&self, speaks: u64) -> Option<Payload> {
        self.payload_with_offer(speaks, 0)
    }

    pub(crate) fn payload_with_offer(&self, speaks: u64, offer: u64) -> Option<Payload> {
        self.payload_for_peer(speaks, offer, false)
    }

    pub(crate) fn payload_for_peer(&self, speaks: u64, offer: u64, with_list: bool) -> Option<Payload> {
        self.payload_until(speaks, offer, with_list, None)
    }

    /// With `until` when a press is good, on the clock of the device it is for (one-host mode).
    pub(crate) fn payload_until(&self, speaks: u64, offer: u64, with_list: bool, until: Option<u64>) -> Option<Payload> {
        let mut value = match self {
            Self::Look(want) => json!({"t": "look", "want": want.text(), "speaks": speaks}),
            Self::Do { command, against } => {
                let mut ask = Value::Object(fields(Ask::Do { command: command.clone(), at: against.at }.text().as_bytes())?);
                ask["queue_number"] = json!(against.queue_number);
                ask["speaks"] = json!(speaks);
                if let Some(until) = until {
                    ask["until"] = json!(until);
                }
                let start = match (speaks, command) {
                    (SPEAKS, Command::Adopt(adopt)) | (super::super::host::SPEAKS_ONE_HOST, Command::PlayThis(adopt)) => Some(adopt),
                    _ => None,
                };
                if with_list && let Some(list) = start.and_then(|adopt| adopt.list.as_ref()).filter(|list| list.valid()) {
                    ask["with"]["list"] = json!(list);
                }
                ask
            }
        };
        if offer != 0 && matches!(self, Self::Look(Want::Full)) {
            value["applied_v1"] = json!(offer);
        }
        let payload = Payload::read(value.to_string().as_bytes()).ok()?;
        Self::read(&payload)?;
        Some(payload)
    }

    pub fn read(payload: &Payload) -> Option<(Self, u64)> {
        Self::read_all(payload).map(|read| (read.ask, read.speaks))
    }

    pub(crate) fn read_all(payload: &Payload) -> Option<AskRead> {
        let bytes = payload.bytes();
        if bytes.len() > MOST_MESSAGE + LIVE_OVERHEAD + UNTIL_OVERHEAD {
            return None;
        }
        let fields = fields(bytes)?;
        let until = fields.get("until").and_then(Value::as_u64);
        let overhead = LIVE_OVERHEAD + if until.is_some() { UNTIL_OVERHEAD } else { 0 };
        let speaks = speaks(&fields)?;
        let ask = match fields.get("t")?.as_str()? {
            "look" if bytes.len() <= MOST_LOOK => {
                let want = fields.get("want")?.as_str()?;
                Self::Look([Want::Brief, Want::Full, Want::Queue].into_iter().find(|known| known.text() == want)?)
            }
            "do" => {
                let name = fields.get("do")?.as_str()?;
                if bytes.len() > Command::most(name) + overhead {
                    return None;
                }
                let with = fields.get("with");
                let mut command = if name == "volume_step" && speaks == SPEAKS {
                    Command::read_volume_step(with)?
                } else {
                    Command::read_speaking(name, with, speaks)?
                };
                if let (SPEAKS, Command::Adopt(adopt)) | (super::super::host::SPEAKS_ONE_HOST, Command::PlayThis(adopt)) = (speaks, &mut command) {
                    adopt.list = with.and_then(|with| with.get("list")).and_then(SourceList::read);
                }
                Self::Do {
                    command,
                    against: Against {
                        at: at(fields.get("at")?)?,
                        queue_number: fields.get("queue_number")?.as_u64()?,
                    },
                }
            }
            _ => return None,
        };
        let offer = match &ask {
            Self::Look(Want::Full) => fields.get("applied_v1").and_then(Value::as_u64)
                .unwrap_or(0),
            _ => 0,
        };
        Some(AskRead { ask, speaks, offer, until })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub enum AppliedState {
    Confirmed { mask: u64, sample: u64 },
    Volume { sample: u64, volume: f64 },
    Invalid,
}

impl AppliedState {
    fn read(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        let sample = fields.get("sample")?.as_u64().filter(|sample| *sample != 0)?;
        if let Some(mask) = fields.get("mask") {
            return Some(Self::Confirmed { mask: mask.as_u64()?, sample });
        }
        let volume = fields.get("volume")?.as_f64().filter(|volume| (0.0..=1.0).contains(volume))?;
        Some(Self::Volume { sample, volume })
    }
}

/// What the target's audio is doing for its current start or resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundStatus {
    Paused,
    Starting,
    Buffering,
    Playing,
    Stalled,
}

impl SoundStatus {
    pub fn play_wanted(self, legacy: bool) -> bool {
        match self {
            Self::Starting | Self::Buffering | Self::Playing => true,
            Self::Paused => false,
            Self::Stalled => legacy,
        }
    }

    pub fn about(self, title: &str) -> String {
        match self.words() {
            Some(words) if !title.is_empty() => format!("{words} · {title}"),
            Some(words) => words.into(),
            None if title.is_empty() => "Nothing playing".into(),
            None if self == Self::Playing => format!("Playing {title}"),
            None => format!("Paused on {title}"),
        }
    }

    pub fn words(self) -> Option<&'static str> {
        match self {
            Self::Starting => Some("Starting…"),
            Self::Buffering => Some("Buffering…"),
            Self::Stalled => Some("Playback stalled"),
            Self::Paused | Self::Playing => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundSample {
    pub status: SoundStatus,
    pub position_ms: Option<u32>,
}

/// Independent of the legacy volume serial and its reader.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct PlayerApplied {
    pub state_sample: u64,
    #[serde(skip)]
    pub mask: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub song: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sound: Option<Option<SoundStatus>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list: Option<Option<SourceList>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted: Option<Option<bool>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sound_notice: bool,
}

impl PlayerApplied {
    fn read(value: &Value) -> Option<Self> {
        let fields = value.as_object()?;
        let state_sample = fields.get("state_sample")?.as_u64().filter(|n| *n != 0)?;
        let song = match fields.get("song") {
            Some(Value::Null) => Some(None),
            Some(Value::String(id)) => Some(id_ok(id).then(|| id.clone())),
            _ => None,
        };
        let sound = match fields.get("sound") {
            Some(Value::Null) => Some(None),
            Some(value) => serde_json::from_value::<SoundStatus>(value.clone()).ok().map(Some),
            None => None,
        };
        Some(Self {
            state_sample, song, sound,
            list: match fields.get("list") {
                Some(Value::Null) => Some(None),
                Some(value) => SourceList::read(value).map(Some),
                None => None,
            },
            muted: match fields.get("muted") {
                Some(Value::Null) => Some(None),
                Some(value) => value.as_bool().map(Some),
                None => None,
            },
            mask: fields.get("mask").and_then(Value::as_u64),
            position_ms: fields.get("position_ms").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()),
            sound_notice: fields.get("sound_notice").and_then(Value::as_bool) == Some(true),
        })
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LiveState {
    pub speaks: u64,
    pub against: Against,
    pub busy: bool,
    /// Confirmed by the sending player. A Play request leaves this field alone.
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub steering: String,
    pub can_set_volume: bool,
    pub full: Option<Full>,
    pub queue: Option<Handed>,
    /// One-host mode: Android would let a remote Play start it now (D2 4.8). Written only
    /// when said, so a steering device's state is as it was.
    pub can_start: Option<bool>,
    /// One-host mode: the player's intent to play, sounding yet or not, so that a take from a
    /// host that is buffering is not taken as a paused move.
    pub intends: Option<bool>,
    /// One-host mode: what the sender's own clock showed as it wrote this, in ms. It counts on
    /// while the device sleeps, and is good for this line only: a press for the device says
    /// until when it is good by it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<AppliedState>,
    #[serde(skip)]
    pub(crate) player_applied: Option<PlayerApplied>,
}

impl LiveState {
    fn value(&self) -> Value {
        let mut value = json!({
            "speaks": self.speaks,
            "at": [self.against.at.generation, self.against.at.minute],
            "queue_number": self.against.queue_number,
            "can_set_volume": self.can_set_volume,
            "busy": self.busy,
            "playing": self.playing,
            "title": text::cut_dots(&self.title, MOST_TEXT),
            "artist": text::cut_dots(&self.artist, MOST_TEXT),
            "steering": text::cut(&self.steering, MOST_TEXT),
        });
        if let Some(full) = &self.full {
            value["full"] = full.value();
        }
        if let Some(queue) = &self.queue {
            value["queue"] = queue.value();
        }
        if let Some(can_start) = self.can_start {
            value["can_start"] = json!(can_start);
        }
        if let Some(intends) = self.intends {
            value["intends"] = json!(intends);
        }
        if let Some(clock) = self.clock {
            value["clock"] = json!(clock);
        }
        if let Some(applied) = self.applied {
            value["applied"] = json!(applied);
        }
        if let Some(player) = &self.player_applied {
            let mut extension = value.get("applied").and_then(Value::as_object).cloned().unwrap_or_default();
            if let Some(mask) = player.mask {
                extension.insert("mask".into(), json!(mask));
            }
            if let Value::Object(facts) = json!(player) {
                extension.extend(facts);
            }
            value["applied"] = Value::Object(extension);
        }
        value
    }

    pub fn payload(&self) -> Option<Payload> {
        let payload = Payload::read(self.value().to_string().as_bytes()).ok()?;
        Self::read(&payload)?;
        Some(payload)
    }

    pub fn read(payload: &Payload) -> Option<Self> {
        Self::read_state(payload, false)
    }

    pub(in crate::link) fn read_notice(payload: &Payload) -> Option<Self> {
        Self::read_state(payload, true)
    }

    fn read_state(payload: &Payload, notice: bool) -> Option<Self> {
        let bytes = payload.bytes();
        if bytes.len() > MOST_MESSAGE {
            return None;
        }
        let fields = fields(bytes)?;
        let most = match (fields.contains_key("queue"), fields.contains_key("full")) {
            (true, false) => MOST_MESSAGE,
            (false, true) => MOST_FULL,
            (false, false) => MOST_BRIEF,
            (true, true) => return None,
        };
        if bytes.len() > most {
            return None;
        }
        Self::from_fields(&fields, notice)
    }

    pub(crate) fn is_sound_notice(&self) -> bool {
        self.player_applied.as_ref().is_some_and(|sample| sample.sound_notice)
    }

    fn from_fields(fields: &Map<String, Value>, notice: bool) -> Option<Self> {
        let applied = fields.get("applied");
        let player_applied = applied.and_then(PlayerApplied::read);
        if notice && player_applied.is_none() && applied.and_then(|extra| extra.get("sound_notice")).and_then(Value::as_bool) == Some(true) {
            return None;
        }
        Some(Self {
            speaks: speaks(fields)?,
            against: Against {
                at: at(fields.get("at")?)?,
                queue_number: fields.get("queue_number")?.as_u64()?,
            },
            busy: fields.get("busy")?.as_bool()?,
            playing: fields.get("playing")?.as_bool()?,
            title: text::cut_dots(fields.get("title")?.as_str()?, MOST_TEXT),
            artist: text::cut_dots(fields.get("artist")?.as_str()?, MOST_TEXT),
            steering: text::cut(fields.get("steering")?.as_str()?, MOST_TEXT),
            can_set_volume: fields.get("can_set_volume")?.as_bool()?,
            full: match fields.get("full") {
                Some(full) => Some(Full::read(full)?),
                None => None,
            },
            queue: match fields.get("queue") {
                Some(queue) => Some(Handed::read(queue)?),
                None => None,
            },
            // One-host mode's member: never a reason to refuse a state (a steering reader ignored
            // every member it did not know); a value that is not a flag is as good as absent.
            can_start: fields.get("can_start").and_then(Value::as_bool),
            intends: fields.get("intends").and_then(Value::as_bool),
            clock: fields.get("clock").and_then(Value::as_u64),
            applied: fields.get("applied").map(|value| AppliedState::read(value).unwrap_or(AppliedState::Invalid)),
            player_applied,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveAnswer {
    Changed,
    /// One-host mode's word for "carried out" (D2 4.5); `changed` stays the refusal.
    Done,
    AlreadySo,
    Added(usize),
    Refused(Why),
}

impl LiveAnswer {
    pub fn payload(self) -> Option<Payload> {
        self.encode(None)
    }

    pub(in crate::link) fn encode(self, state: Option<&LiveState>) -> Option<Payload> {
        let mut body = match self {
            Self::Changed => json!({"changed": true}),
            Self::Done => json!({"done": true}),
            Self::AlreadySo => json!({"already_so": true}),
            Self::Added(count) if (1..=super::super::command::MOST_ADDED).contains(&count) => json!({"added": count}),
            Self::Added(_) => return None,
            Self::Refused(why) => json!({"refused": why.text()}),
        };
        if let Some(state) = state {
            body["state"] = state.value();
        }
        Payload::read(body.to_string().as_bytes()).ok()
    }

    pub fn read(payload: &Payload) -> Option<Self> {
        Self::read_with_state(payload).map(|(answer, _)| answer)
    }

    pub(in crate::link) fn read_with_state(payload: &Payload) -> Option<(Self, Option<LiveState>)> {
        if payload.bytes().len() > MOST_BRIEF {
            return None;
        }
        let mut fields = fields(payload.bytes())?;
        let state = if let Some(value) = fields.remove("state") {
            let state = LiveState::from_fields(value.as_object()?, false)?;
            if state.full.is_some() || state.queue.is_some() {
                return None;
            }
            Some(state)
        } else {
            None
        };
        if fields.len() != 1 {
            return None;
        }
        let answer = match fields.iter().next()? {
            (key, Value::Bool(true)) if key == "changed" => Some(Self::Changed),
            (key, Value::Bool(true)) if key == "done" => Some(Self::Done),
            (key, Value::Bool(true)) if key == "already_so" => Some(Self::AlreadySo),
            (key, count) if key == "added" => Some(Self::Added(
                usize::try_from(count.as_u64()?).ok()
                    .filter(|count| (1..=super::super::command::MOST_ADDED).contains(count))?,
            )),
            // `not_host` is one-host mode's; the steering reader of `Why` does not know it.
            (key, Value::String(why)) if key == "refused" && why == "not_host" => Some(Self::Refused(Why::NotHost)),
            (key, Value::String(why)) if key == "refused" && why == "empty" => Some(Self::Refused(Why::Empty)),
            (key, Value::String(why)) if key == "refused" => Some(Self::Refused(Why::read(why)?)),
            _ => None,
        }?;
        Some((answer, state))
    }
}

impl serde::Serialize for At {
    fn serialize<S: serde::Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&[self.generation, self.minute], out)
    }
}

impl serde::Serialize for Why {
    fn serialize<S: serde::Serializer>(&self, out: S) -> Result<S::Ok, S::Error> {
        out.serialize_str(self.text())
    }
}

/// Review MUST 1: what steer mode writes and reads is as it was before one-host mode.
#[cfg(test)]
mod steer_is_unchanged {
    use super::*;

    fn against() -> Against {
        Against { at: At { generation: 3, minute: 7 }, queue_number: 9 }
    }

    #[test]
    fn a_steering_ask_is_written_byte_for_byte_as_before() {
        for command in [Command::Play, Command::Seek { to: 12.5 }, Command::Adopt(super::super::super::command::Adopt::fitted(&["a".into(), "b".into()], 1, 0, 3.0, "c").unwrap().0)] {
            // The encoding before one-host mode: the relay's `do`, with the queue number.
            let mut before = Value::Object(fields(Ask::Do { command: command.clone(), at: against().at }.text().as_bytes()).unwrap());
            before["queue_number"] = json!(against().queue_number);
            let ask = LiveAsk::Do { command, against: against() };
            assert_eq!(ask.payload().unwrap().bytes(), before.to_string().as_bytes());
        }
        let look = LiveAsk::Look(Want::Full);
        assert_eq!(look.payload().unwrap().bytes(), json!({"t": "look", "want": "full", "speaks": SPEAKS}).to_string().as_bytes());
    }

    #[test]
    fn a_state_with_members_it_does_not_know_is_read() {
        let state = json!({"speaks": 2, "at": [3, 7], "queue_number": 9, "can_set_volume": true, "busy": false,
            "playing": true, "title": "t", "artist": "a", "steering": "", "can_start": null, "elsewhere": [1, 2]});
        let read = LiveState::read(&Payload::read(state.to_string().as_bytes()).unwrap()).unwrap();
        assert_eq!((read.speaks, read.playing, read.can_start), (2, true, None));
        let flagged = json!({"speaks": 2, "at": [3, 7], "queue_number": 9, "can_set_volume": true, "busy": false,
            "playing": true, "title": "t", "artist": "a", "steering": "", "can_start": "yes"});
        assert!(LiveState::read(&Payload::read(flagged.to_string().as_bytes()).unwrap()).is_some_and(|state| state.can_start.is_none()));
    }

    #[test]
    fn one_host_words_are_not_steering_words() {
        // The application's command reader is the steering set; one-host mode's is its own.
        assert_eq!(Command::from_value(&json!({"do": "start"})), None);
        assert_eq!(Command::from_value_one_host(&json!({"do": "start"})), Some(Command::Start));
        let adopt = super::super::super::command::Adopt::fitted(&["a".into()], 0, 0, 0.0, "").unwrap().0;
        let paused = Command::AdoptPaused(adopt.clone()).value();
        assert_eq!(Command::from_value(&paused), Some(Command::Adopt(adopt.clone())), "as before: `paused` is not known");
        assert_eq!(Command::from_value_one_host(&paused), Some(Command::AdoptPaused(adopt)));
        // `not_host` is read only as a live answer's refusal; the relay's reader does not know it.
        assert_eq!(Why::read("not_host"), None);
        let refused = Payload::read(br#"{"refused":"not_host"}"#).unwrap();
        assert_eq!(LiveAnswer::read(&refused), Some(LiveAnswer::Refused(Why::NotHost)));
    }

    #[test]
    fn like_hint_round_trips_strictly_and_is_ignored_as_live_state() {
        let one = LikeHint::Songs(vec!["s1".into(), "s2".into()]);
        let payload = one.payload().unwrap();
        assert_eq!(LikeHint::read(&payload), Some(one.clone()));
        assert_eq!(LiveState::read(&payload), None, "old builds must ignore as LiveState");
        assert_eq!(LiveState::read_notice(&payload), None, "old builds must ignore as LiveState notice");

        let all = LikeHint::All;
        let all_payload = all.payload().unwrap();
        assert_eq!(LikeHint::read(&all_payload), Some(LikeHint::All));
        assert_eq!(LiveState::read_notice(&all_payload), None);

        // Merging joins unique ids up to MAX_HINT_IDS and collapses above 4 to All.
        let joined = one.merge(LikeHint::Songs(vec!["s2".into(), "s3".into(), "s4".into()]));
        assert_eq!(joined, LikeHint::Songs(vec!["s1".into(), "s2".into(), "s3".into(), "s4".into()]));
        assert_eq!(joined.merge(LikeHint::Songs(vec!["s5".into()])), LikeHint::All);

        // Strict rejections: empty, >4, both ids and all, wrong version, duplicate keys, oversized.
        for bad in [
            br#"{"t":"like","v":1,"ids":[]}"#.as_slice(),
            br#"{"t":"like","v":1,"ids":["a","b","c","d","e"]}"#,
            br#"{"t":"like","v":1,"ids":[""]}"#,
            br#"{"t":"like","v":1,"ids":["a"],"all":true}"#,
            br#"{"t":"like","v":1,"all":false}"#,
            br#"{"t":"like","v":2,"all":true}"#,
            br#"{"t":"like","v":1,"all":true,"all":true}"#,
        ] {
            if let Ok(payload) = Payload::read(bad) {
                assert_eq!(LikeHint::read(&payload), None, "must reject {}", String::from_utf8_lossy(bad));
            }
        }
        // F5: an id that breaks id_ok (or exceeds MOST_LIKE_HINT) falls back to `all` instead of dropping the batch.
        assert_eq!(LikeHint::read(&LikeHint::Songs(vec!["x".repeat(MOST_LIKE_HINT)]).payload().unwrap()), Some(LikeHint::All));
        assert_eq!(LikeHint::read(&LikeHint::Songs(vec!["a".into(), "bad id".into(), "c".into()]).payload().unwrap()), Some(LikeHint::All));
        assert!(LikeHint::Songs(Vec::new()).payload().is_none());
    }

    #[test]
    fn playlist_hint_round_trips_merges_and_collapses_over_four_or_bad_id_to_all() {
        let one = PlaylistHint::Ids(vec!["p1".into(), "p2".into()]);
        let payload = one.payload().unwrap();
        assert_eq!(PlaylistHint::read(&payload), Some(one.clone()));
        assert_eq!(LikeHint::read(&payload), None, "must never parse as LikeHint");
        assert_eq!(LiveState::read(&payload), None, "old builds must ignore as LiveState");
        assert_eq!(LiveState::read_notice(&payload), None, "old builds must ignore as LiveState notice");

        let all_payload = PlaylistHint::All.payload().unwrap();
        assert_eq!(PlaylistHint::read(&all_payload), Some(PlaylistHint::All));
        assert_eq!(LiveState::read_notice(&all_payload), None);

        let joined = one.merge(PlaylistHint::Ids(vec!["p2".into(), "p3".into(), "p4".into()]));
        assert_eq!(joined, PlaylistHint::Ids(vec!["p1".into(), "p2".into(), "p3".into(), "p4".into()]));
        assert_eq!(joined.merge(PlaylistHint::Ids(vec!["p5".into()])), PlaylistHint::All);

        for bad in [
            br#"{"t":"playlist","v":1,"ids":[]}"#.as_slice(),
            br#"{"t":"playlist","v":1,"ids":["a","b","c","d","e"]}"#,
            br#"{"t":"playlist","v":1,"ids":[""]}"#,
            br#"{"t":"playlist","v":1,"ids":["a"],"all":true}"#,
            br#"{"t":"playlist","v":1,"all":false}"#,
            br#"{"t":"playlist","v":2,"all":true}"#,
            br#"{"t":"playlist","v":1,"all":true,"all":true}"#,
        ] {
            if let Ok(payload) = Payload::read(bad) {
                assert_eq!(PlaylistHint::read(&payload), None, "must reject {}", String::from_utf8_lossy(bad));
            }
        }
        assert_eq!(PlaylistHint::read(&PlaylistHint::Ids(vec!["x".repeat(MOST_LIKE_HINT)]).payload().unwrap()), Some(PlaylistHint::All));
        assert_eq!(PlaylistHint::read(&PlaylistHint::Ids(vec!["p1".into(), "bad id".into()]).payload().unwrap()), Some(PlaylistHint::All));
        assert!(PlaylistHint::Ids(Vec::new()).payload().is_none());
    }
}
