//! Steering payloads carried by the Nexus line. The envelope carries place,
//! device, nonce and request number. Player identity and ordering stay here.

use super::*;
use crate::nexus::line::Payload;

const LIVE_OVERHEAD: usize = 64;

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

impl LiveAsk {
    pub fn payload(&self) -> Option<Payload> {
        self.payload_speaking(SPEAKS)
    }

    /// As said by a device in the mode that speaks `speaks` (one-host mode says 3).
    pub fn payload_speaking(&self, speaks: u64) -> Option<Payload> {
        let value = match self {
            Self::Look(want) => json!({"t": "look", "want": want.text(), "speaks": speaks}),
            Self::Do { command, against } => {
                let mut ask = Value::Object(fields(Ask::Do { command: command.clone(), at: against.at }.text().as_bytes())?);
                ask["queue_number"] = json!(against.queue_number);
                ask["speaks"] = json!(speaks);
                ask
            }
        };
        let payload = Payload::read(value.to_string().as_bytes()).ok()?;
        Self::read(&payload)?;
        Some(payload)
    }

    pub fn read(payload: &Payload) -> Option<(Self, u64)> {
        let bytes = payload.bytes();
        if bytes.len() > MOST_MESSAGE + LIVE_OVERHEAD {
            return None;
        }
        let fields = fields(bytes)?;
        let speaks = speaks(&fields)?;
        let ask = match fields.get("t")?.as_str()? {
            "look" if bytes.len() <= MOST_LOOK => {
                let want = fields.get("want")?.as_str()?;
                Self::Look([Want::Brief, Want::Full, Want::Queue].into_iter().find(|known| known.text() == want)?)
            }
            "do" => {
                let name = fields.get("do")?.as_str()?;
                if bytes.len() > Command::most(name) + LIVE_OVERHEAD {
                    return None;
                }
                Self::Do {
                    command: Command::read_speaking(name, fields.get("with"), speaks)?,
                    against: Against {
                        at: at(fields.get("at")?)?,
                        queue_number: fields.get("queue_number")?.as_u64()?,
                    },
                }
            }
            _ => return None,
        };
        Some((ask, speaks))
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
            "title": text::cut(&self.title, MOST_TEXT),
            "artist": text::cut(&self.artist, MOST_TEXT),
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
        value
    }

    pub fn payload(&self) -> Option<Payload> {
        let payload = Payload::read(self.value().to_string().as_bytes()).ok()?;
        Self::read(&payload)?;
        Some(payload)
    }

    pub fn read(payload: &Payload) -> Option<Self> {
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
        Self::from_fields(&fields)
    }

    fn from_fields(fields: &Map<String, Value>) -> Option<Self> {
        Some(Self {
            speaks: speaks(fields)?,
            against: Against {
                at: at(fields.get("at")?)?,
                queue_number: fields.get("queue_number")?.as_u64()?,
            },
            busy: fields.get("busy")?.as_bool()?,
            playing: fields.get("playing")?.as_bool()?,
            title: text::cut(fields.get("title")?.as_str()?, MOST_TEXT),
            artist: text::cut(fields.get("artist")?.as_str()?, MOST_TEXT),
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
            can_start: match fields.get("can_start") {
                Some(can_start) => Some(can_start.as_bool()?),
                None => None,
            },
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
            let state = LiveState::from_fields(value.as_object()?)?;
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
