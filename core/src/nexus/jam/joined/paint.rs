//! What is shown, made afresh from what there is.

use super::change::Need;
use super::shown::{By, Can, Controls, Door, Ended, Find, Found, Jam, Line, Name, Person, Position, Row, Shown, Song, Stage, Stands};
use super::{Joined, NEARLY, words};
use crate::nexus::jam::app::Repeat;
use crate::nexus::jam::guest::{Entry, State, View};
use crate::nexus::jam::ids::Link;
use crate::nexus::jam::limits::PICKS;
use crate::nexus::jam::text::Label;

/// The number that tells one Sam from another is apart, so that it is never cut off with the end
/// of a long name.
fn name(label: &Label) -> Name {
    let whole = label.as_str();
    let number = whole.strip_suffix(')').and_then(|rest| rest.rfind(" (").map(|at| (at, &rest[at + 2..])));
    match number {
        Some((at, digits)) if !digits.is_empty() && digits.bytes().all(|digit| digit.is_ascii_digit()) => Name { start: whole[..at].to_owned(), number: whole[at..].to_owned() },
        _ => Name { start: whole.to_owned(), number: String::new() },
    }
}

/// A control that is not there for what the last view says is `Hidden`, on a stalled line too.
fn there(there: bool, can: Can) -> Can {
    if there { can } else { Can::Hidden }
}

impl Joined {
    pub fn shown(&self) -> Shown {
        let link = || self.door.link.as_ref().map(Link::text);
        let wrong = &self.door.wrong;
        let said = |words: Option<&'static str>| words.map(str::to_owned);
        Shown {
            stage: self.stage,
            door: Door {
                link: self.door.link_text.clone(),
                name: self.door.name.clone(),
                link_wrong: said(wrong.link),
                name_wrong: said(wrong.name),
                wrong: said(wrong.other),
                browser: link().filter(|_| wrong.browser),
            },
            jam: self.jam.me.as_ref().filter(|_| self.stage == Stage::In).map(|me| self.shown_jam(&me.name, me.picks_max)),
            ended: self.ended.filter(|_| self.stage == Stage::Over).map(|why| Ended {
                why,
                words: words::ended(why).to_owned(),
                again: why.again(),
                browser: link().filter(|_| why == super::End::Unreadable),
            }),
            message: self.message.clone(),
        }
    }

    fn shown_jam(&self, me: &Label, most: u64) -> Jam {
        let view = self.jam.view.as_ref();
        let state = view.map(|view| view.state);
        let line = if !self.live() {
            Line::Reconnecting
        } else if state == Some(State::HostAway) {
            Line::HostAway
        } else {
            Line::Steady
        };
        let steering = view.is_some_and(|view| view.steer);
        let song = view.and_then(|view| self.shown_song(view));
        let rows = |entries: &[Entry]| entries.iter().map(|entry| self.shown_row(entry)).collect::<Vec<_>>();
        Jam {
            strip: match line {
                Line::Steady => words::strip(view.map_or(1, |view| view.here)),
                Line::Reconnecting => words::RECONNECTING.to_owned(),
                Line::HostAway => words::HOST_AWAY.to_owned(),
            },
            line,
            steering,
            rule: if view.is_none() { "" } else if steering { words::YOU_CHOOSE } else { words::NOT_ALLOWED }.to_owned(),
            me: name(me),
            people: view.map_or(Vec::new(), |view| {
                let guests = view.people.iter().map(|person| if self.is_me(Some(person.participant)) { Person::You(name(&person.name)) } else { Person::Guest(name(&person.name)) });
                std::iter::once(Person::Host).chain(guests).collect()
            }),
            instead: if song.is_some() { String::new() } else { state.map_or("", words::instead).to_owned() },
            controls: self.controls(view),
            song,
            queue: view.map_or(Vec::new(), |view| rows(&view.queue)),
            more: view.map_or(0, |view| view.more),
            later: view.map_or(Vec::new(), |view| rows(&view.later)),
            working: self.working().to_owned(),
            room: self.room(most),
            find: self.shown_find(),
            own: self.jam.find.own,
        }
    }

    fn controls(&self, view: Option<&View>) -> Controls {
        let song = view.and_then(|view| view.now.as_ref());
        let is = |state: State| view.is_some_and(|view| view.state == state);
        let empty = view.is_none_or(|view| view.queue.is_empty() && view.more == 0);
        let edits = self.edits();
        let on_a_song = if song.is_some() { self.can(Need::Queue) } else { Can::Grey };
        let begins = is(State::Radio) || song.is_some() || is(State::Waiting) && view.is_some_and(|view| !view.queue.is_empty());
        let room = self.kept().is_none();
        Controls {
            play_pause: if begins { self.can(Need::Steering) } else { Can::Grey },
            sounding: song.map_or(is(State::Radio) && !self.jam.silenced, |now| now.sounding || self.jam.loading.is_some()),
            skip: on_a_song,
            back: on_a_song,
            // There to be seen, where the host chooses.
            seek: there(!is(State::Radio) && song.is_none_or(|now| now.duration_ms > 0), on_a_song),
            shuffle: self.can(Need::Modes),
            shuffle_on: view.is_some_and(|view| view.shuffle),
            repeat: self.can(Need::Modes),
            repeat_is: view.map_or(Repeat::Off, |view| view.repeat),
            clear: there(edits && !empty, self.can(Need::Queue)),
            rows: there(edits, self.can(Need::Queue)),
            add: if room { self.can(Need::Host) } else { Can::Grey },
            next: there(edits, if room { self.can(Need::Queue) } else { Can::Grey }),
        }
    }

    fn by(&self, by: Option<u64>, label: Option<&Label>) -> Option<By> {
        let by = by?;
        Some(match label {
            _ if self.is_me(Some(by)) => By::You,
            Some(label) => By::Guest(name(label)),
            None => By::Gone,
        })
    }

    fn shown_song(&self, view: &View) -> Option<Song> {
        let now = view.now.as_ref()?;
        let live = self.live();
        // What is said to have been a moment ago has gone on since; and it stands where it was
        // when the line was last known to be there.
        let on = if live || !now.sounding { 0 } else { self.stopped.saturating_sub(self.jam.since) };
        let ago = if now.sounding { now.ago_ms } else { 0 };
        Some(Song {
            song: now.song,
            title: now.title.as_str().to_owned(),
            artist: now.artist.as_str().to_owned(),
            by: self.by(now.by, now.name.as_ref()),
            duration_ms: now.duration_ms,
            position: Position { ms: now.position_ms.saturating_add(ago).saturating_add(on), at: self.jam.since, runs: live && now.sounding },
            picture: self.jam.art.as_ref().filter(|(song, _)| *song == now.song).map(|(_, picture)| picture.clone()),
        })
    }

    fn shown_row(&self, entry: &Entry) -> Row {
        let going = self.takes_back(entry.entry);
        let can = if going { Can::Grey } else { self.can(Need::Host) };
        Row {
            entry: entry.entry,
            title: entry.title.as_str().to_owned(),
            artist: entry.artist.as_str().to_owned(),
            by: self.by(entry.by, entry.name.as_ref()),
            take_back: there(self.is_me(entry.by), can),
            going,
        }
    }

    fn room(&self, most: u64) -> String {
        self.kept().unwrap_or_else(|| {
            let (mine, all, adding) = self.waiting();
            let all = if self.jam.view.is_some() { all + adding } else { 0 };
            words::room(mine as u64, most, (all >= NEARLY).then_some((all, PICKS)))
        })
    }

    fn shown_find(&self) -> Find {
        let find = &self.jam.find;
        let results = find.found.iter().flatten().map(|song| Found {
            handle: song.handle,
            title: song.title.as_str().to_owned(),
            artist: song.artist.as_str().to_owned(),
            stands: self.jam.songs.get(&song.handle).copied().unwrap_or(Stands::Ready),
        });
        Find { text: find.text.clone(), set: find.set, note: find.note.to_owned(), again: find.again, results: results.collect() }
    }
}
