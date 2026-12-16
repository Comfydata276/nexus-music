//! The state as the guests may know it: the song playing with its measured progress, their own
//! requests in order, the first stretch of the queue ahead by its handles, and how the player
//! goes on. Nothing else of the device or the library has a place in it, so nothing else can be
//! shown by mistake.

use super::requests::{Queue, Request};
use crate::link::host::{Authority, Rule};
use crate::nexus::jam::Time;
use crate::nexus::jam::app::{Entry, HostView, Mode, Now, Pick, Playing, Repeat};
use crate::nexus::jam::form::Upto;
use crate::nexus::jam::ids::SongId;
use crate::nexus::jam::text::Shown;

/// Where the player is in its song, as it measured it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Measure {
    pub position_ms: u64,
    /// Sound is coming out.
    pub sounding: bool,
    pub at: Time,
}

/// What the account's judge says of the place to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Seat {
    /// Nobody plays.
    #[default]
    Nobody,
    Mine,
    Other,
}

impl Seat {
    /// By the judge's own word: what this device has begun and the judge has not said is
    /// nobody's yet, and so is everything while there is no word.
    pub fn of(rule: &Rule) -> Self {
        match rule.authority() {
            Authority::Host { device, .. } if rule.me() == Some(device) => Self::Mine,
            Authority::Host { .. } => Self::Other,
            Authority::Nobody | Authority::Unknown => Self::Nobody,
        }
    }
}

/// A place in the song further than this from where the last told one would be by now is told
/// afresh: somebody moved it.
const MOVED_MS: u64 = 2_000;

impl Measure {
    fn position(&self, now: Time, duration: u64) -> u64 {
        let on = if self.sounding { now.saturating_sub(self.at) } else { 0 };
        self.position_ms.saturating_add(on).min(duration.max(self.position_ms))
    }

    /// Whether who was told `self` would draw what `newer` says.
    pub(super) fn foretells(&self, newer: &Measure, duration: u64) -> bool {
        self.sounding == newer.sounding && self.position(newer.at, duration).abs_diff(newer.position_ms) <= MOVED_MS
    }
}

/// What is shown, but for what only a message has: its number and its time.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Face {
    pub state: Playing,
    /// `age_ms` is left at nothing here.
    pub now: Option<Now>,
    pub picks: Vec<Pick>,
    pub ahead: Ahead,
}

/// The queue ahead as the guests are shown it, and whether they may steer it.
#[derive(Clone, PartialEq, Eq, Default)]
pub(super) struct Ahead {
    pub queue: Vec<Entry>,
    pub more: u64,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub steer: bool,
}

pub(super) fn state(queue: &Queue, seat: Seat, wants: bool, changing: bool) -> Playing {
    match (seat, &queue.now) {
        _ if changing => Playing::Changing,
        (Seat::Mine, Some(now)) if now.song.radio_url.is_empty() => Playing::Playing,
        (Seat::Mine, Some(_)) => Playing::Radio,
        // Begun here, and the judge has not said so yet, or not again.
        (Seat::Nobody, Some(_)) if wants => Playing::Changing,
        _ => Playing::Waiting,
    }
}

/// Which list a change is made to, or none while it is neither.
pub(super) fn mode(state: Playing) -> Option<Mode> {
    match state {
        Playing::Waiting => Some(Mode::Waiting),
        Playing::Playing | Playing::Radio => Some(Mode::Playing),
        Playing::Changing => None,
    }
}

impl Face {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new<'a>(
        state: Playing, queue: &Queue, song: Option<SongId>, by: Option<u64>, measure: &Measure, waiting: impl Iterator<Item = &'a Request>, credit: impl Fn(u64) -> bool,
        mut ahead: Ahead,
    ) -> Self {
        let now = queue.now.as_ref().filter(|_| state == Playing::Playing).zip(song).map(|(now, song)| Now {
            song,
            title: Shown::new(&now.song.title),
            artist: Shown::new(now.song.artist_label()),
            duration_ms: u64::from(now.song.duration) * 1_000,
            position_ms: measure.position_ms,
            age_ms: 0,
            sounding: measure.sounding,
            by: by.filter(|by| credit(*by)),
        });
        let picks = waiting.filter(|request| credit(request.by)).map(|request| Pick {
            pick: request.pick,
            by: request.by,
            title: Shown::new(&request.song.title),
            artist: Shown::new(request.song.artist_label()),
        }).collect();
        for entry in &mut ahead.queue {
            entry.by = entry.by.filter(|by| credit(*by));
        }
        Self { state, now, picks, ahead }
    }

    /// Whether the guests would be shown the same, progress aside.
    pub(super) fn same(&self, other: &Self) -> bool {
        let still = |face: &Self| face.now.clone().map(|now| Now { position_ms: 0, sounding: false, ..now });
        (self.state, &self.picks, &self.ahead, still(self)) == (other.state, &other.picks, &other.ahead, still(other))
    }

    pub(super) fn view(self, revision: u64, library: u64, search: bool, measure: &Measure, now: Time) -> HostView {
        let Ahead { queue, more, shuffle, repeat, steer } = self.ahead;
        let mut view = HostView {
            revision,
            clock: now,
            library,
            search,
            state: self.state,
            now: self.now,
            picks: Upto::new(self.picks).unwrap_or_else(Upto::none),
            queue: Upto::new(queue).unwrap_or_else(Upto::none),
            more,
            shuffle,
            repeat,
            steer,
        };
        if let Some(song) = &mut view.now {
            song.age_ms = now.saturating_sub(measure.at);
        }
        view.fitted()
    }
}
