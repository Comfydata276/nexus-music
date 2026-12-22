//! What the rest of the app does while this person is in a Jam: where each control and each
//! press on the person's own pages goes ([`Aims::aim`]), what the small places that show "what
//! is playing" show ([`Brief`]), and what the own player's sound means ([`Aims::own_music`]).
//!
//! It holds only for what a person pressed. What the app does by itself (the sleep timer, the
//! next song, another of the person's devices) is asked nothing here and touches only the own
//! player: whoever calls must have looked at that first.

use super::super::Time;
use super::super::app::Repeat;
use super::super::ids::SongId;
use super::shown::{Can, Jam, Line, Press, Row, Stage, When};
use super::words;

/// Something pressed outside the Jam's own page.
#[derive(Clone, Copy)]
pub enum Control<'a> {
    Toggle,
    /// Play, or Pause, by name: a media key may say which.
    Play(bool),
    Next,
    Previous,
    Seek { to_ms: u64 },
    /// The arrow keys, and the media card's.
    SeekBy { ms: i64 },
    Shuffle,
    Repeat,
    /// The volume, mute, the heart, Save queue, and the own queue's rows: a Jam has none of them.
    NotInAJam,
    /// A whole list, a station, or a radio of songs like one: there is no such thing to ask of a
    /// Jam.
    List,
    /// One song of the person's own pages, to be played.
    Song(Song<'a>),
    /// Songs for the queue, `next` or at its end.
    Add { songs: &'a [Song<'a>], next: bool },
}

#[derive(Clone, Copy)]
pub struct Song<'a> {
    pub title: &'a str,
    pub artist: &'a str,
}

/// What was asked for of the songs that are about to be played. Whoever has them played says it
/// by name: how the list then opens, or how many songs it has, tells nothing of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Asked {
    /// The one song it opens on, which the rest of its page only follows.
    Song,
    /// The whole list, whichever of its songs it opens on.
    List,
    /// Songs like one, which itself opens them.
    Radio,
}

impl Asked {
    /// `opens`: the song it opens on, if there is one, and whether that is a station.
    pub fn control(self, opens: Option<Song<'_>>, station: bool) -> Control<'_> {
        match (self, opens) {
            (_, None) => Control::NotInAJam,
            (Asked::Song, Some(song)) if !station => Control::Song(song),
            _ => Control::List,
        }
    }
}

/// Where it goes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Aim {
    /// To the Jam. (One that cannot be had just now too: the machine says why.)
    Jam(Press),
    Say(&'static str),
    /// Ask "Leave the Jam and play here?", and do it here, after leaving, if so answered.
    AskToLeave,
    Nothing,
}

/// What the app does about its own player.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OwnMusic {
    Pause,
    /// It sounds here again: the person has left, by whatever they pressed.
    Leave,
}

/// Why Join is not to be pressed, before the machine hears of it: no more than one Jam at a time
/// (`hosting`: one is on or being started here), and none offline.
pub fn kept_out(hosting: bool, offline: bool) -> Option<&'static str> {
    if hosting { Some(words::HOSTING) } else { offline.then_some(words::OFFLINE) }
}

/// The same for starting one here.
pub fn kept_from_hosting(stage: Stage) -> Option<&'static str> {
    matches!(stage, Stage::Joining | Stage::In).then_some(words::IN_ONE)
}

/// A row dragged from one place among `queue` to `by` places further on (or back): what to press,
/// or nothing, for one let go where it was.
pub fn dragged(queue: &[Row], from: usize, by: i64) -> Option<Press> {
    let entry = queue.get(from)?.entry;
    let to = from.saturating_add_signed(isize::try_from(by).ok()?).min(queue.len() - 1);
    // (Behind the row that is before that place once this one has gone from its own.)
    let after = if to > from { Some(to) } else { to.checked_sub(1) };
    (to != from).then(|| Press::Move { entry, after: after.map(|at| queue[at].entry) })
}

/// What the mini player, the tray, the taskbar, the window's title and the media card show.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Brief {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// Play, Next and Previous do something.
    pub steers: bool,
    /// 0: none to show.
    pub duration_ms: u64,
}

impl std::fmt::Debug for Brief {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Brief").field("playing", &self.playing).field("steers", &self.steers).finish_non_exhaustive()
    }
}

/// Presses of the arrow keys that come so soon after one another go on from where the last one
/// was to lead: the song has not moved yet.
const GOES_ON: Time = 2_500;

#[derive(Default)]
pub struct Aims {
    sought: Option<(SongId, u64, Time)>,
    /// In a Jam, and whether the own music was seen to stop since.
    own: Option<bool>,
}

impl Aims {
    /// Only while [`super::shown::Stage::In`]: in every other stage the own player is as it always was.
    pub fn aim(&mut self, control: Control<'_>, jam: &Jam, now: Time) -> Aim {
        let can = &jam.controls;
        match control {
            Control::Toggle => Aim::Jam(if can.sounding { Press::Pause } else { Press::Play }),
            // (The state it asks for is there: pressing it again would only use up a press.)
            Control::Play(on) if on == can.sounding && can.play_pause == Can::Yes => Aim::Nothing,
            Control::Play(on) => Aim::Jam(if on { Press::Play } else { Press::Pause }),
            Control::Next => Aim::Jam(Press::Skip),
            Control::Previous => Aim::Jam(Press::Back),
            Control::Seek { to_ms } => self.seek(jam, to_ms, now),
            Control::SeekBy { ms } => {
                let Some(song) = &jam.song else { return Aim::Nothing };
                let on = self.sought.filter(|(of, _, at)| *of == song.song && now.saturating_sub(*at) < GOES_ON).map(|(_, to, _)| to);
                let from = on.unwrap_or_else(|| song.position.now(now, song.duration_ms));
                self.seek(jam, from.saturating_add_signed(ms), now)
            }
            Control::Shuffle => Aim::Jam(Press::Shuffle(!can.shuffle_on)),
            Control::Repeat => Aim::Jam(Press::Repeat(match can.repeat_is {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            })),
            Control::NotInAJam => Aim::Nothing,
            Control::List => Aim::AskToLeave,
            Control::Song(song) => own(song, When::Now),
            Control::Add { songs: [song], next } => own(*song, if next { When::Next } else { When::Later }),
            Control::Add { songs: [], .. } => Aim::Nothing,
            Control::Add { .. } => Aim::Say(words::ONE_AT_A_TIME),
        }
    }

    /// Not past the last second, as the own player has it. Where the bar only shows the position it is
    /// pressed all the same, and the machine says why; where it is not there, a key does nothing.
    fn seek(&mut self, jam: &Jam, to_ms: u64, now: Time) -> Aim {
        let Some(song) = jam.song.as_ref().filter(|song| song.duration_ms > 0 && jam.controls.seek != Can::Hidden) else { return Aim::Nothing };
        let to_ms = to_ms.min(song.duration_ms.saturating_sub(1_000));
        self.sought = (jam.controls.seek == Can::Yes).then_some((song.song, to_ms, now));
        Aim::Jam(Press::Seek { song: song.song, to_ms })
    }

    /// Asked again and again, with whether a Jam is on and whether the own player sounds. It is
    /// paused as the Jam begins, which takes a moment: only what sounds after it was seen to
    /// stop is somebody's choice to play here.
    pub fn own_music(&mut self, inside: bool, sounds: bool) -> Option<OwnMusic> {
        let Some(stopped) = &mut self.own else {
            self.own = inside.then_some(false);
            return inside.then_some(OwnMusic::Pause);
        };
        if !inside {
            *self = Self::default();
            return None;
        }
        let leaves = sounds && *stopped;
        *stopped |= !sounds;
        leaves.then_some(OwnMusic::Leave)
    }
}

fn own(song: Song<'_>, when: When) -> Aim {
    Aim::Jam(Press::Own { title: song.title.to_owned(), artist: song.artist.to_owned(), when })
}

impl Jam {
    pub fn brief(&self) -> Brief {
        let (title, artist, duration_ms) = match &self.song {
            Some(song) => (song.title.clone(), song.artist.clone(), song.duration_ms),
            None => (self.instead.clone(), self.strip.clone(), 0),
        };
        Brief {
            title, artist, duration_ms,
            playing: self.controls.sounding && self.line == Line::Steady,
            steers: self.controls.play_pause == Can::Yes,
        }
    }
}
