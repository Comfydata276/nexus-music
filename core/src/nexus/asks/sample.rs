//! Hearing something that is not in the library: 30 seconds of a song, before it is asked for,
//! or a held file, before it is kept.
//!
//! It is played beside the person's own music and never as part of it: not in the queue, not a
//! play, not in the stats, not kept, and not shown in a Jam or to a linked device. Nothing here
//! has an id of the library, so there is nothing to record it by. The app's own player only
//! pauses, and goes on afterwards if it was playing.

use super::{Call, RowId, Song, This, Trouble};
use serde::{Deserialize, Serialize};

/// Where the Nexus server sends a held file: `GET`, with the ticket in [`SOUND_HEADER`], and in
/// ranges. No sign-in goes with it, and the ticket is in no address, so it is in no log.
pub const SOUND_PATH: &str = "/nexus/api/asks/sound";
pub const SOUND_HEADER: &str = "x-nexus-sound";
/// How long a ticket is good for. It is of one file, for whoever was given it.
pub const TICKET_MS: u64 = 15 * 60 * 1000;

const ADDRESS_BYTES: usize = 2048;

/// Where to play it from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sound {
    /// 30 seconds, from Deezer or Apple: fetched like any address on the web, HTTPS only, with
    /// nothing of a sign-in and nothing about the person.
    Clip(ClipAddress),
    /// The whole of a held file, at [`SOUND_PATH`] on the Nexus server.
    Held(Ticket),
}

macro_rules! text {
    ($($name:ident),*) => {$(
        impl TryFrom<String> for $name {
            type Error = &'static str;

            fn try_from(text: String) -> Result<Self, Self::Error> {
                Self::new(&text).ok_or("not in its form")
            }
        }

        impl From<$name> for String {
            fn from(text: $name) -> Self {
                text.0
            }
        }
    )*};
}
text!(ClipAddress, Ticket);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ClipAddress(String);

impl ClipAddress {
    /// None unless it is of a place on the public web: never one by its number, on a port of its
    /// own or at home.
    pub fn new(address: &str) -> Option<Self> {
        let fits = address.len() <= ADDRESS_BYTES && address.starts_with("https://") && address.bytes().all(|byte| byte.is_ascii_graphic());
        let url = url::Url::parse(address).ok().filter(|url| fits && url.username().is_empty() && url.password().is_none() && url.port().is_none())?;
        let (_, last) = url.domain()?.trim_end_matches('.').rsplit_once('.')?;
        let home = ["local", "localhost", "internal", "localdomain", "lan", "home", "arpa"].contains(&last);
        (!home).then(|| Self(address.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 32 random bytes of the server's, as 64 small hex digits.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Ticket(String);

impl Ticket {
    pub fn new(text: &str) -> Option<Self> {
        let fits = text.len() == 64 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        fits.then(|| Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

// Whoever has it can hear the file.
impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ticket(..)")
    }
}

/// What is to be heard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sampled {
    Clip(Song),
    Held(This),
}

impl Sampled {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Clip(a), Self::Clip(b)) => super::What::Song(a.clone()).same(&super::What::Song(b.clone())),
            _ => self == other,
        }
    }

    /// What the button for it is called.
    pub fn button(&self) -> &'static str {
        match self {
            Self::Clip(_) => "Play 30 seconds",
            Self::Held(_) => "Listen",
        }
    }

    fn call(&self) -> Call {
        match self {
            Self::Clip(song) => Call::Clip { song: song.clone() },
            Self::Held(this) => Call::Listen { this: this.clone() },
        }
    }
}

/// Where the app is. Not offered in any of these.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting {
    pub offline: bool,
    pub in_car: bool,
    /// Another device is steered from this one.
    pub steering: bool,
    pub in_jam: bool,
}

impl Setting {
    /// Whether the buttons are there.
    pub fn offers(self) -> bool {
        self == Self::default()
    }
}

/// How the button beside it stands: under [`SampleMark::Playing`] the row says "Preview" and
/// the button "Stop".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleMark {
    #[default]
    Quiet,
    Asking,
    Playing,
}

/// What the app does now, in this order. Each [`SampleDo::Play`] is followed by one
/// [`SampleDo::Stop`], whatever ended it, and that before the person's own music goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleDo {
    /// Send this, and give the answer to [`Sampler::answered`] with this number.
    Ask(u64, Call),
    /// Let go of the player that [`SampleDo::Play`] started, and of its sound device. (It may have
    /// come to its end already.)
    Stop,
    PauseOwn,
    /// Play it once from its start, in a player of its own. A sound device that the app's own
    /// player holds for itself alone is given back first, also where that was paused before and
    /// there is no [`SampleDo::PauseOwn`].
    Play(u64, Sound),
    ResumeOwn,
    /// A sentence that passes.
    Say(&'static str),
}

#[derive(Debug)]
struct Now {
    what: Sampled,
    turn: u64,
    playing: bool,
}

/// One for the whole app: one thing is heard at a time.
#[derive(Debug, Default)]
pub struct Sampler {
    turn: u64,
    now: Option<Now>,
    /// The person's own music was playing, and waits.
    own_waits: bool,
}

impl Sampler {
    pub fn mark(&self, what: &Sampled) -> SampleMark {
        match self.now.as_ref().filter(|now| now.what.same(what)) {
            None => SampleMark::Quiet,
            Some(now) if now.playing => SampleMark::Playing,
            Some(_) => SampleMark::Asking,
        }
    }

    /// Its button was pressed: it starts, or, if it is on already, stops.
    pub fn press(&mut self, what: Sampled, setting: Setting) -> Vec<SampleDo> {
        if self.mark(&what) != SampleMark::Quiet {
            return self.stop();
        }
        if !setting.offers() {
            return Vec::new();
        }
        let mut does = self.quiet();
        self.turn += 1;
        does.push(SampleDo::Ask(self.turn, what.call()));
        self.now = Some(Now { what, turn: self.turn, playing: false });
        does
    }

    /// `own_plays`: whether the person's own music plays at this moment. It is paused only now
    /// that there is something to hear.
    pub fn answered(&mut self, turn: u64, answer: Result<Sound, Trouble>, own_plays: bool) -> Vec<SampleDo> {
        let Some(now) = self.now.as_mut().filter(|now| now.turn == turn && !now.playing) else { return Vec::new() };
        match (answer, &now.what) {
            (Ok(sound @ Sound::Clip(_)), Sampled::Clip(_)) | (Ok(sound @ Sound::Held(_)), Sampled::Held(_)) => {
                now.playing = true;
                self.own_waits |= own_plays;
                let pause = own_plays.then_some(SampleDo::PauseOwn);
                pause.into_iter().chain([SampleDo::Play(turn, sound)]).collect()
            }
            (Ok(_), _) => self.over(Some(NOT_PLAYED)),
            (Err(Trouble::Stopped), _) => self.over(None),
            (Err(Trouble::Refused { reason }), _) => self.over(Some(reason.sentence())),
            (Err(_), _) => self.over(Some(NOT_PLAYED)),
        }
    }

    /// It was played to its end.
    pub fn ended(&mut self, turn: u64) -> Vec<SampleDo> {
        if self.plays(turn) { self.over(None) } else { Vec::new() }
    }

    /// The player could not play it, or not to its end.
    pub fn broke(&mut self, turn: u64) -> Vec<SampleDo> {
        if self.plays(turn) { self.over(Some(NOT_PLAYED)) } else { Vec::new() }
    }

    /// The person stopped it: their own music goes on. (Signed out: [`Sampler::silence`].)
    pub fn stop(&mut self) -> Vec<SampleDo> {
        self.over(None)
    }

    /// The page has changed: another was opened, or its rows are others now. `buttons`: all that
    /// has a button on it, in view or scrolled away. What is heard and has none there any more
    /// cannot be stopped by hand: it stops as if it had been.
    ///
    /// Not while the page is being read and is empty for a moment, nor for a menu or a player
    /// over it, nor when the app goes to the back.
    pub fn on_page<'a>(&mut self, buttons: impl IntoIterator<Item = &'a Sampled>) -> Vec<SampleDo> {
        let Some(now) = &self.now else { return Vec::new() };
        if buttons.into_iter().any(|there| there.same(&now.what)) { Vec::new() } else { self.stop() }
    }

    /// "Keep it" or "Find another" was pressed for this: it is not heard any longer.
    pub fn leave(&mut self, what: &Sampled) -> Vec<SampleDo> {
        if self.mark(what) == SampleMark::Quiet { Vec::new() } else { self.stop() }
    }

    /// "Take off" was pressed for this row: no file of it is heard any longer.
    pub fn leave_row(&mut self, row: RowId) -> Vec<SampleDo> {
        let of_row = self.now.as_ref().is_some_and(|now| matches!(&now.what, Sampled::Held(this) if this.row == row));
        if of_row { self.stop() } else { Vec::new() }
    }

    /// The person signed out; or their own music was started, by them or by another device; or
    /// everything is to be silent (headphones pulled out, a call; or Pause, a sleep timer or a
    /// linked device, while their own music waits). Their own music is left as
    /// it is, and is not started afterwards.
    pub fn silence(&mut self) -> Vec<SampleDo> {
        self.own_waits = false;
        self.stop()
    }

    /// Where the app is has changed. In a Jam or while another device is steered, the music
    /// that waits is not this device's to start.
    pub fn moved(&mut self, setting: Setting) -> Vec<SampleDo> {
        if setting.offers() {
            Vec::new()
        } else if setting.in_jam || setting.steering {
            self.silence()
        } else {
            self.stop()
        }
    }

    fn plays(&self, turn: u64) -> bool {
        self.now.as_ref().is_some_and(|now| now.turn == turn && now.playing)
    }

    fn quiet(&mut self) -> Vec<SampleDo> {
        self.now.take().filter(|now| now.playing).map(|_| SampleDo::Stop).into_iter().collect()
    }

    fn over(&mut self, words: Option<&'static str>) -> Vec<SampleDo> {
        let mut does = self.quiet();
        does.extend(std::mem::take(&mut self.own_waits).then_some(SampleDo::ResumeOwn));
        does.extend(words.map(SampleDo::Say));
        does
    }
}

const NOT_PLAYED: &str = "Couldn't play that just now. Try again in a moment.";

#[cfg(test)]
mod tests;
