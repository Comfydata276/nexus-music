//! What the host's own panel shows of the Jam, made afresh from the rules: the same on every
//! app, which paints it as it stands. Names and titles were typed by strangers: nothing here
//! shows itself in `Debug`, and nothing of it is written down.

use super::Host;
use crate::nexus::jam::Time;
use crate::nexus::jam::app::Playing;
use crate::nexus::jam::ids::SongId;
use crate::nexus::jam::limits::MINUTE;

/// Two of these are the same if there is nothing to paint again.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Panel {
    pub on: bool,
    pub starting: bool,
    pub away: bool,
    pub waiting: bool,
    pub changing: bool,
    pub link: Option<String>,
    /// Number, name, and whether they are there now.
    pub people: Vec<(u64, String, bool)>,
    pub picks: Vec<Pick>,
    /// Who asked for the song that plays.
    pub asked_for: Option<String>,
    /// Whole minutes left of the twelve hours, and of the quiet if it is quiet.
    pub lasts_min: u64,
    pub quiet_min: Option<u64>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Pick {
    pub pick: SongId,
    pub title: String,
    pub artist: String,
    pub by: String,
}

impl Host {
    pub fn panel(&self, now: Time) -> Panel {
        let people = self.people();
        // Two of one name are told apart by the order they came in.
        let named = |number: u64, name: &str| {
            let twin = people.iter().any(|person| person.participant != number && person.name.as_str() == name);
            if twin { format!("{name} ({number})") } else { name.to_owned() }
        };
        let who = |number: u64, name: Option<&str>| name.map_or_else(|| format!("Guest {number}"), |name| named(number, name));
        let (lasts, quiet) = self.left(now).unwrap_or_default();
        Panel {
            on: self.is_on(),
            starting: self.is_starting(),
            away: self.is_away(),
            waiting: self.state() == Playing::Waiting,
            changing: self.state() == Playing::Changing,
            link: self.link().map(|link| link.text()),
            people: people.iter().map(|person| (person.participant, named(person.participant, person.name.as_str()), person.here)).collect(),
            picks: self.requests().into_iter().map(|row| Pick {
                pick: row.pick,
                title: row.title.as_str().to_owned(),
                artist: row.artist.as_str().to_owned(),
                by: who(row.participant, row.name.as_ref().map(|name| name.as_str())),
            }).collect(),
            asked_for: self.asked_for().map(|(number, name)| who(number, name.map(|name| name.as_str()))),
            lasts_min: lasts.div_ceil(MINUTE),
            quiet_min: quiet.map(|left| left.div_ceil(MINUTE)),
        }
    }
}

/// A name, and the number in brackets at its end, which is what tells two of one name apart: the
/// end of a long name may be cut off, and its number may not.
pub fn apart(name: &str) -> (&str, &str) {
    let number = |mark: &str| mark.strip_suffix(')').is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()));
    match name.rfind(" (") {
        Some(at) if at > 0 && number(&name[at + 2..]) => (&name[..at], &name[at + 1..]),
        _ => (name, ""),
    }
}
