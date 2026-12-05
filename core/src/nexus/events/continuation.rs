//! Recover the identity of the last heard play from a device's ordered journal.

use serde::{Deserialize, Serialize};

use super::{EventId, Kind, Placed, Stopped};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Continuation {
    through: u64,
    last: Option<Play>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Play {
    start: EventId,
    song: String,
    state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened: Option<u64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum State {
    Open,
    Interrupted,
    Ended,
}

/// A local queue restore authorizes one continuation lookup after real output.
/// Navigation, preparation and failures before sound leave that lookup available.
pub struct RestoredPlay<T>(Option<T>);

impl<T> RestoredPlay<T> {
    pub const fn empty() -> Self {
        Self(None)
    }

    pub fn restored(&mut self, play: T) {
        self.0 = Some(play);
    }

    pub fn took_output(&mut self) -> Option<T> {
        self.0.take()
    }

    pub fn stopped(&mut self, why: &Stopped) -> Option<T> {
        if matches!(why, Stopped::Stopped) {
            self.0.take()
        } else {
            None
        }
    }
}

impl Continuation {
    pub fn through(&self) -> u64 {
        self.through
    }

    /// Apply committed events in device order. Older events may still exist
    /// on disk after a retained snapshot was written.
    pub fn observe(&mut self, row: &Placed) {
        if row.sequence() <= self.through {
            return;
        }
        self.through = row.sequence();
        match row.record().kind() {
            Kind::Start { song_id, .. } => {
                self.last = Some(Play {
                    start: row.record().id(), song: song_id.clone(), state: State::Open,
                    opened: Some(row.sequence()),
                });
            }
            Kind::Stop { start, why, .. } => {
                if let Some(play) = self.last.as_mut().filter(|play| play.start == *start) {
                    if play.state != State::Ended {
                        play.state = if matches!(why, Stopped::Unknown) {
                            State::Interrupted
                        } else {
                            State::Ended
                        };
                    }
                }
            }
            Kind::Resume { start, .. } => {
                if let Some(play) = self.last.as_mut().filter(|play| play.start == *start && play.state != State::Ended) {
                    play.state = State::Open;
                    play.opened = Some(row.sequence());
                }
            }
            _ => {}
        }
    }

    pub(super) fn close(&mut self, start: EventId, ended: bool) -> bool {
        let Some(play) = self.last.as_mut().filter(|play| play.start == start && play.state != State::Ended)
            else { return false; };
        play.state = if ended { State::Ended } else { State::Interrupted };
        true
    }

    /// Match only the last play, regardless of the saved playback position.
    /// A process-death Stop ends that run and keeps the play eligible to resume.
    pub fn for_song(&self, song: &str) -> Option<EventId> {
        self.last.as_ref().filter(|play| play.song == song && play.state != State::Ended).map(|play| play.start)
    }

    pub fn latest(&self) -> Option<EventId> {
        self.last.as_ref().map(|play| play.start)
    }

    pub fn resumable(&self) -> Option<EventId> {
        self.last.as_ref().filter(|play| play.state != State::Ended).map(|play| play.start)
    }

    pub fn open(&self) -> Option<EventId> {
        self.last.as_ref().filter(|play| play.state == State::Open).map(|play| play.start)
    }

    pub(super) fn opened_at(&self) -> Option<u64> {
        self.last.as_ref().filter(|play| play.state == State::Open).and_then(|play| play.opened)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nexus::events::{Began, PlayedFrom, Record, Sound, end_open_start};

    fn id(number: u8) -> EventId {
        EventId::from_bytes([number; 16])
    }

    fn place(number: u8, kind: Kind) -> Placed {
        Record::new(id(number), u64::from(number), kind).unwrap().place(u64::from(number)).unwrap()
    }

    fn start(number: u8, song: &str) -> Placed {
        place(number, Kind::Start {
            genres: Vec::new(),
            song_id: song.to_owned(), title: song.to_owned(), artist: String::new(), album: String::new(),
            from: PlayedFrom::Queue, began: Began::PressedHere, sound: Sound::Streamed, position_ms: 0,
        })
    }

    #[test]
    fn the_restored_play_survives_unheard_actions_until_output_or_explicit_stop() {
        let mut restore = RestoredPlay::empty();
        assert!(restore.took_output().is_none());
        restore.restored(());
        for why in [Stopped::Next, Stopped::Previous, Stopped::AnotherChoice, Stopped::Error {
            fault: super::super::Fault { place: super::super::FaultPlace::Playback, shape: super::super::FaultShape::Decode },
        }] {
            assert!(restore.stopped(&why).is_none());
        }
        assert_eq!(restore.took_output(), Some(()));
        assert!(restore.took_output().is_none());
        restore.restored(());
        assert_eq!(restore.stopped(&Stopped::Stopped), Some(()));
        assert!(restore.took_output().is_none());
    }

    #[test]
    fn an_unknown_stop_can_resume_and_be_recovered_again() {
        let mut state = Continuation::default();
        state.observe(&start(1, "Side A"));
        let recovery = end_open_start(id(1), Some((id(1), 20_000)), id(2), 2).unwrap().place(2).unwrap();
        state.observe(&recovery);
        assert_eq!(state.open(), None);
        assert_eq!(state.for_song("Side A"), Some(id(1)));

        let mut restored: Continuation = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        restored.observe(&start(1, "Side A"));
        assert_eq!(restored.open(), None, "an older retained record cannot undo the recovery stop");
        restored.observe(&place(3, Kind::Resume { start: id(1), position_ms: 0 }));
        assert_eq!(restored.open(), Some(id(1)));
        assert_eq!(restored.for_song("Other track"), None);
    }

    #[test]
    fn another_start_and_an_explicit_stop_retire_the_earlier_play() {
        let mut state = Continuation::default();
        state.observe(&start(1, "Side A"));
        state.observe(&start(2, "Side B"));
        state.observe(&place(3, Kind::Stop {
            start: id(1), why: Stopped::Next, position_ms: Some(0), duration_ms: Some(60_000), heard_ms: Some(0),
        }));
        assert_eq!(state.for_song("Side A"), None);
        assert_eq!(state.for_song("Side B"), Some(id(2)));
        state.observe(&place(4, Kind::Stop {
            start: id(2), why: Stopped::Stopped, position_ms: Some(0), duration_ms: Some(60_000), heard_ms: Some(0),
        }));
        assert_eq!(state.resumable(), None);
    }
}
