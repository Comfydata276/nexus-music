//! Changes: what a press asks for, one at a time, when it is asked for again, and what is said
//! of its answer. And Play now, which is an add and then a jump.

use super::shown::{Can, Press, Stands, When};
use super::{AGAIN, Joined, LATE, PLAY_AGE, SLOW_START, Said, TOO_FAST, words};
use crate::nexus::jam::Time;
use crate::nexus::jam::app::{MoveTo, OnEntry, OnSong, RepeatTo, SeekTo, Switch};
use crate::nexus::jam::form::Nothing;
use crate::nexus::jam::guest::{Act, Add, Entry, FromGuest, Outcome, State, Steer, TakeBack, View};
use crate::nexus::jam::ids::{Handle, RunId, SongId};
use crate::nexus::jam::limits::{PICKS, SHOWN_BYTES, WHOLE_MAX};
use crate::nexus::jam::text::Shown as Text;
use std::collections::HashSet;

/// One change, from its press to its answer.
pub(super) struct Job {
    pub(super) what: What,
    /// The state it was pressed in: what the guest saw.
    pressed: Target,
    pub(super) asked: Time,
    /// None until it goes, and then the number it went by.
    pub(super) n: u64,
    pub(super) tries: usize,
    /// Until it is asked for again.
    pub(super) wait: Option<Time>,
    /// Asked for again, against the newest state.
    retry: bool,
    /// The app was put away before it went.
    pub(super) hidden: bool,
    /// The jump of a Play now that was out as the line was lost or the app put away: whatever
    /// became of it then, it is not asked for again.
    last: bool,
    /// The view there was as it went.
    seen: Option<u64>,
    /// When a start of the music went to a host that was silent.
    start_sent: Option<Time>,
    slow_start: bool,
}

pub(super) enum What {
    Add(Adding),
    Back { pick: SongId, title: String },
    Steer {
        act: Act,
        /// For a Play that names no song: what it was meant to start.
        start: Option<(State, Option<SongId>)>,
        /// The jump of a Play now, which nobody pressed as such.
        playing: Option<Jumped>,
    },
}

pub(super) struct Adding {
    handle: Handle,
    title: String,
    artist: String,
    next: bool,
    play: Play,
    /// What there was as it went: whatever of one's own is new after that is this song.
    before: HashSet<SongId>,
    /// For a song of one's own: which look found it, and what was looked for.
    pub(super) own: Option<(u64, String)>,
}

enum Play {
    No,
    /// Tapped at that moment.
    Now(Time),
    /// It was to be played, and the moment for it has passed.
    Late,
}

/// What a Play now jumps to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Jumped {
    /// What it added itself, which stays next if it cannot be played.
    Added,
    Waiting,
}

#[derive(Clone, Copy)]
struct Target {
    run: RunId,
    generation: u64,
    revision: u64,
}

/// What a press needs before it can do anything.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Need {
    /// To be in, and a host.
    Host,
    /// And that guests steer.
    Steering,
    /// And a queue: no station.
    Queue,
    /// And a player whose modes can be set.
    Modes,
}

impl Job {
    pub(super) fn is_clear(&self) -> bool {
        matches!(self.what, What::Steer { act: Act::Clear(_), .. })
    }

    /// The jump of a Play now.
    pub(super) fn is_playing(&self) -> bool {
        matches!(self.what, What::Steer { playing: Some(_), .. })
    }

    /// Wrong if it were done minutes after its press.
    pub(super) fn never_late(&self) -> bool {
        self.is_clear() || self.is_playing()
    }

    fn is_seek(&self) -> bool {
        matches!(self.what, What::Steer { act: Act::Seek(_), .. })
    }

    fn act(&self) -> Option<&Act> {
        if let What::Steer { act, .. } = &self.what { Some(act) } else { None }
    }

    fn progress(&self) -> &'static str {
        match &self.what {
            What::Add(Adding { play: Play::Now(_), .. }) => words::PLAYING,
            What::Add(_) | What::Back { .. } => "",
            What::Steer { act, .. } => match act {
                Act::Skip(_) => words::SKIPPING,
                Act::Back(_) => words::GOING_BACK,
                Act::Pause(_) => words::PAUSING,
                Act::Play(_) | Act::Jump(_) => words::PLAYING,
                Act::Move(_) => words::MOVING,
                Act::Remove(_) => words::REMOVING,
                Act::Clear(_) => words::CLEARING,
                Act::Seek(_) | Act::Shuffle(_) | Act::Repeat(_) => words::WORKING,
            },
        }
    }
}

impl View {
    /// Everything that waits and is shown.
    pub(super) fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.queue.iter().chain(self.later.iter())
    }

    fn has(&self, entry: SongId) -> bool {
        self.entries().any(|item| item.entry == entry)
    }

    fn song(&self) -> Option<SongId> {
        self.now.as_ref().map(|now| now.song)
    }
}

/// One line for what two libraries, or two people, may write differently.
pub(super) fn alike(one: &str, other: &str) -> bool {
    let (a, b) = (crate::text::words(one), crate::text::words(other));
    if a.is_empty() || b.is_empty() { one.trim() == other.trim() } else { a == b }
}

impl Joined {
    // ----- What can be done ------------------------------------------------------------------

    /// Why a press that needs this does nothing now.
    pub(super) fn stops(&self, need: Need) -> Option<&'static str> {
        let Some(view) = self.jam.view.as_ref().filter(|_| self.live()) else { return Some(words::RECONNECTING) };
        if view.state == State::HostAway {
            return Some(words::AWAY);
        }
        if need == Need::Host {
            return None;
        }
        // Steered is only what was shown on this very line.
        if self.jam.seen.is_none() {
            return Some(words::RECONNECTING);
        }
        if !view.steer {
            return Some(words::NOT_ALLOWED);
        }
        if need != Need::Steering && view.state == State::Radio {
            return Some(words::STATION);
        }
        (need == Need::Modes && view.state == State::Waiting).then(|| words::instead(State::Waiting))
    }

    pub(super) fn can(&self, need: Need) -> Can {
        if self.stops(need).is_none() { Can::Yes } else { Can::Grey }
    }

    /// The host lets the guests steer, and there is a queue: what is laid out follows the last
    /// view, on a stalled line too.
    pub(super) fn edits(&self) -> bool {
        self.jam.view.as_ref().is_some_and(|view| view.steer && view.state != State::Radio)
    }

    pub(super) fn is_me(&self, by: Option<u64>) -> bool {
        by.is_some() && by == self.jam.me.as_ref().map(|me| me.participant)
    }

    pub(super) fn has_own(&self, title: &str, artist: &str) -> bool {
        self.jam.view.iter().flat_map(View::entries).any(|item| self.is_me(item.by) && item.title.as_str() == title && item.artist.as_str() == artist)
    }

    /// One's own that wait, and everybody's: with those on their way that are not in the list
    /// yet. (One may be seen there before the answer comes.)
    pub(super) fn waiting(&self) -> (usize, usize, usize) {
        let requests = || self.jam.view.iter().flat_map(View::entries).filter(|item| item.by.is_some());
        let adding = self.jam.jobs.iter().filter(|job| matches!(&job.what, What::Add(add) if !self.has_own(&add.title, &add.artist))).count();
        (requests().filter(|item| self.is_me(item.by)).count(), requests().count(), adding)
    }

    /// What keeps a song from being added now, said before it is tried.
    pub(super) fn kept(&self) -> Option<String> {
        let most = self.jam.me.as_ref()?.picks_max;
        self.jam.view.as_ref()?;
        let (mine, all, adding) = self.waiting();
        if (mine + adding) as u64 >= most {
            return Some(words::most_waiting(most));
        }
        (all + adding >= PICKS).then(|| words::list_full(PICKS))
    }

    /// The entries that are this song, whoever added them: none; the one it is; or, by titles that
    /// were cut, some that cannot be told apart.
    fn that_waits(&self, title: &str, artist: &str) -> Option<Option<SongId>> {
        let view = self.jam.view.as_ref()?;
        // A view that would be too long has its titles cut, all to one length (`app::fit`), and
        // then a title is known by what is left of it. A short one is never cut.
        let mut bytes = SHOWN_BYTES;
        if view.entries().count() >= 20 {
            let longest = view.entries().map(|item| item.title.as_str().len().max(item.artist.as_str().len())).max().unwrap_or(0);
            while bytes > 8 && bytes * 2 / 3 >= longest {
                bytes = bytes * 2 / 3;
            }
        }
        let left = |text: &str| {
            let mut text = Text::new(text);
            text.cut(bytes);
            text
        };
        let whole = (title, artist);
        let (title, artist) = (left(title), left(artist));
        let mut same = view.entries().filter(|item| alike(item.title.as_str(), title.as_str()) && alike(item.artist.as_str(), artist.as_str()));
        let first = same.next()?.entry;
        let sure = alike(title.as_str(), whole.0) && alike(artist.as_str(), whole.1);
        Some(Some(first).filter(|_| sure || same.next().is_none()))
    }

    /// Plays the entry that is this song, if it waits. (Where it cannot be said which that is, it
    /// is said that it does.)
    pub(super) fn plays_waiting(&mut self, title: &str, artist: &str, tapped: Time) -> bool {
        match self.that_waits(title, artist) {
            None => return false,
            Some(None) => self.say(words::outcome(Outcome::AlreadyWaiting)),
            Some(Some(entry)) => self.play(entry, Jumped::Waiting, tapped),
        }
        true
    }

    fn play(&mut self, entry: SongId, playing: Jumped, tapped: Time) {
        self.steer_as(Act::Jump(OnEntry { entry }), Some((playing, tapped)));
    }

    pub(super) fn working(&self) -> &'static str {
        let jobs = || self.jam.jobs.iter();
        if let Some(words) = jobs().map(Job::progress).find(|words| !words.is_empty()) {
            return words;
        }
        if self.jam.find.look.is_some() {
            return words::SEARCHING;
        }
        if jobs().any(|job| matches!(&job.what, What::Add(add) if add.own.is_some())) { words::ADDING } else { "" }
    }

    pub(super) fn takes_back(&self, entry: SongId) -> bool {
        self.jam.jobs.iter().any(|job| matches!(job.what, What::Back { pick, .. } if pick == entry))
    }

    // ----- Presses ---------------------------------------------------------------------------

    pub(super) fn pressed(&mut self, press: Press) {
        match press {
            Press::Play | Press::Pause | Press::Skip | Press::Back => self.transport(press),
            Press::Seek { song, to_ms } => {
                if self.may(Need::Queue) && let Some(now) = self.now_playing() {
                    if now != song {
                        self.say(words::SONG_ENDED);
                    } else {
                        self.steer(Act::Seek(SeekTo { song, to_ms: to_ms.min(WHOLE_MAX) }));
                    }
                }
            }
            Press::Shuffle(on) => {
                if self.may(Need::Modes) {
                    self.steer(Act::Shuffle(Switch { on }));
                }
            }
            Press::Repeat(mode) => {
                if self.may(Need::Modes) {
                    self.steer(Act::Repeat(RepeatTo { mode }));
                }
            }
            Press::Jump(entry) => {
                if self.may(Need::Queue) && self.there(entry) {
                    self.steer(Act::Jump(OnEntry { entry }));
                }
            }
            Press::Remove(entry) => {
                if self.may(Need::Queue) && self.there(entry) {
                    self.steer(Act::Remove(OnEntry { entry }));
                }
            }
            Press::Move { entry, after } => self.move_to(entry, after),
            Press::TakeBack(entry) => self.take_back(entry),
            Press::Clear => {
                let empty = self.jam.view.as_ref().is_none_or(|view| view.queue.is_empty() && view.more == 0);
                if self.may(Need::Queue) && !empty {
                    self.steer(Act::Clear(Nothing {}));
                }
            }
            Press::Type(text) => self.typed(text, false),
            Press::Search => self.typed(self.jam.find.text.clone(), true),
            Press::SearchAgain => self.search_again(),
            Press::Choose(handle) => {
                let when = if self.edits() { When::Now } else { When::Later };
                self.add_found(handle, when);
            }
            Press::Add(handle, when) => self.add_found(handle, when),
            Press::Own { title, artist, when } => self.look_for(title, artist, when),
            Press::Join { .. } | Press::Leave | Press::Dismiss => {}
        }
    }

    /// Whether a press may do anything; and if not it is said why.
    pub(super) fn may(&mut self, need: Need) -> bool {
        let stops = self.stops(need);
        if let Some(words) = stops {
            self.say(words);
        }
        stops.is_none()
    }

    /// The song playing. With none it is said what stands in its place.
    fn now_playing(&mut self) -> Option<SongId> {
        let view = self.jam.view.as_ref()?;
        let song = view.song();
        if song.is_none() {
            self.say(words::instead(view.state));
        }
        song
    }

    fn there(&mut self, entry: SongId) -> bool {
        let there = self.jam.view.as_ref().is_some_and(|view| view.has(entry));
        if !there {
            self.say(words::outcome(Outcome::Gone));
        }
        there
    }

    fn transport(&mut self, press: Press) {
        let need = if matches!(press, Press::Play | Press::Pause) { Need::Steering } else { Need::Queue };
        if !self.may(need) {
            return;
        }
        let Some(view) = &self.jam.view else { return };
        // On a station nothing is named; and in the silence a Play begins the first that waits.
        let unnamed = view.state == State::Radio || view.state == State::Waiting && press == Press::Play && !view.queue.is_empty();
        let song = if unnamed { None } else { self.now_playing() };
        if song.is_none() && !unnamed {
            return;
        }
        let on = OnSong { song };
        self.steer(match press {
            Press::Play => Act::Play(on),
            Press::Pause => Act::Pause(on),
            Press::Back => Act::Back(on),
            _ => Act::Skip(on),
        });
    }

    fn move_to(&mut self, entry: SongId, after: Option<SongId>) {
        if !self.may(Need::Queue) || !self.there(entry) {
            return;
        }
        let Some(view) = &self.jam.view else { return };
        let before = view.queue.iter().position(|item| item.entry == entry).map(|at| at.checked_sub(1).map(|at| view.queue[at].entry));
        if after == Some(entry) || before == Some(after) {
            return;
        }
        // Between those further on there may be any number of the host's own.
        if let Some(after) = after && !view.queue.iter().any(|item| item.entry == after) {
            if !view.has(after) {
                self.say(words::CHANGED);
            }
            return;
        }
        self.steer(Act::Move(MoveTo { entry, after }));
    }

    fn take_back(&mut self, entry: SongId) {
        let Some(item) = self.jam.view.iter().flat_map(View::entries).find(|item| item.entry == entry && self.is_me(item.by)) else { return };
        let title = item.title.as_str().to_owned();
        if !self.takes_back(entry) && self.may(Need::Host) {
            self.enqueue(What::Back { pick: entry, title });
        }
    }

    fn steer(&mut self, act: Act) {
        self.steer_as(act, None);
    }

    /// `playing`: it is the jump of a Play now that was tapped then.
    fn steer_as(&mut self, act: Act, playing: Option<(Jumped, Time)>) {
        let (Some(pressed), Some(view)) = (self.target(), &self.jam.view) else { return };
        // The latest release supersedes a seek still waiting its turn, including a retry.
        if let Act::Seek(_) = act && let Some(job) = self.jam.jobs.iter_mut().find(|job| job.n == 0 && job.is_seek()) {
            (job.what, job.pressed, job.wait, job.tries, job.retry) = (What::Steer { act, start: None, playing: None }, pressed, None, 0, false);
            return self.work();
        }
        if self.jam.jobs.iter().any(|job| job.act() == Some(&act)) {
            return;
        }
        // Play names no song at a silent start or on a station. Remember which one the person
        // meant, including an empty waiting list.
        let start = matches!(act, Act::Play(OnSong { song: None })).then(|| (view.state, view.queue.first().map(|item| item.entry).filter(|_| view.state == State::Waiting)));
        let front = playing.is_some();
        let mut job = self.job(What::Steer { act, start, playing: playing.map(|(playing, _)| playing) }, pressed);
        if let Some((_, tapped)) = playing {
            job.asked = tapped;
        }
        // What a Play now has added is played before anything pressed since.
        if front && self.jam.jobs.front().is_none_or(|job| job.n == 0) {
            self.jam.sending.retain(|said| !matches!(said, Said::Job));
            self.jam.jobs.push_front(job);
        } else {
            self.jam.jobs.push_back(job);
        }
        self.work();
    }

    /// A result of a search the person made.
    fn add_found(&mut self, handle: Handle, when: When) {
        let Some(song) = self.jam.find.found.iter().flatten().find(|song| song.handle == handle) else { return };
        let (title, artist) = (song.title.as_str().to_owned(), song.artist.as_str().to_owned());
        let stands = self.jam.songs.get(&handle).copied();
        if stands == Some(Stands::Adding) || !self.may(if when == When::Later { Need::Host } else { Need::Queue }) {
            return;
        }
        if stands == Some(Stands::Added) {
            if when != When::Now {
                return;
            }
            if self.plays_waiting(&title, &artist, self.now) {
                return;
            }
        }
        self.add(handle, title, artist, when, Some(self.now), None);
    }

    /// `tapped`: none if the moment to play it has passed.
    pub(super) fn add(&mut self, handle: Handle, title: String, artist: String, when: When, tapped: Option<Time>, own: Option<(u64, String)>) {
        if let Some(full) = self.kept() {
            if !tapped.is_some_and(|at| when == When::Now && self.plays_waiting(&title, &artist, at)) {
                self.say(full);
            }
            return;
        }
        self.jam.songs.insert(handle, Stands::Adding);
        let play = match when {
            When::Now => tapped.map_or(Play::Late, Play::Now),
            _ => Play::No,
        };
        self.enqueue(What::Add(Adding { handle, title, artist, next: when != When::Later, play, before: HashSet::new(), own }));
    }

    // ----- One at a time ---------------------------------------------------------------------

    fn target(&self) -> Option<Target> {
        self.jam.view.as_ref().map(|view| Target { run: view.run, generation: view.generation, revision: view.revision })
    }

    fn job(&self, what: What, pressed: Target) -> Job {
        Job { what, pressed, asked: self.now, n: 0, tries: 0, wait: None, retry: false, hidden: false, last: false, seen: None, start_sent: None, slow_start: false }
    }

    fn enqueue(&mut self, what: What) {
        let Some(pressed) = self.target() else { return };
        let job = self.job(what, pressed);
        self.jam.jobs.push_back(job);
        self.work();
    }

    /// One at a time, in the order they were pressed.
    pub(super) fn work(&mut self) {
        let Some(job) = self.jam.jobs.front() else { return };
        if job.n != 0 || job.wait.is_some() || !self.live() || self.jam.sending.iter().any(|said| matches!(said, Said::Job)) {
            return;
        }
        if self.jam.seen.is_none() && (job.act().is_some() || matches!(&job.what, What::Add(add) if add.next)) {
            return;
        }
        self.send(Said::Job);
    }

    /// Only as it goes: the target of a retry may have changed while a search or a beat went first.
    pub(super) fn number(&mut self) -> Option<FromGuest> {
        let (target, now, jam) = (self.target()?, self.now, &mut self.jam);
        let view = jam.view.as_ref()?;
        let job = jam.jobs.front_mut()?;
        if job.retry {
            (job.pressed, job.retry) = (target, false);
        }
        (job.n, job.seen) = (jam.next_change, jam.seen);
        jam.next_change += 1;
        let (n, Target { run, generation, revision }) = (job.n, job.pressed);
        Some(match &mut job.what {
            What::Add(add) => {
                add.before = view.entries().map(|item| item.entry).chain(view.song()).collect();
                FromGuest::Add(Add { n, run, generation, handle: add.handle, next: add.next })
            }
            What::Back { pick, .. } => FromGuest::Withdraw(TakeBack { n, run, generation, pick: *pick }),
            What::Steer { act, .. } => {
                if let Act::Play(_) | Act::Jump(_) = act {
                    job.start_sent = Some(now).filter(|_| view.state == State::Waiting);
                }
                FromGuest::Steer(Steer { n, run, generation, revision, r#do: act.clone() })
            }
        })
    }

    /// The first press names exactly what the guest saw. Only an explicit refusal permits a new
    /// attempt against a newer revision. An unheard replay after a reconnect keeps the old target.
    fn blocked(&self, job: &Job) -> Option<&'static str> {
        let view = self.jam.view.as_ref()?;
        let act = match &job.what {
            What::Add(add) if add.next => None,
            What::Steer { act, .. } => Some(act),
            _ => return None,
        };
        if !view.steer {
            return Some(words::NOT_ALLOWED);
        }
        let radio = view.state == State::Radio;
        if let What::Steer { start: Some((state, first)), .. } = &job.what {
            if view.state != *state {
                return Some(if radio { words::STATION } else if view.now.is_some() { words::SONG_ENDED } else { words::CHANGED });
            }
            if view.state == State::Waiting && *first != view.queue.first().map(|item| item.entry) {
                return Some(words::CHANGED);
            }
        }
        if radio && !matches!(act, Some(Act::Play(_) | Act::Pause(_))) {
            return Some(words::STATION);
        }
        // Waiting requests can still be edited, but the host's stopped modes cannot.
        if view.state == State::Waiting && matches!(act, Some(Act::Shuffle(_) | Act::Repeat(_))) {
            return Some(words::CHANGED);
        }
        let act = act.filter(|_| job.retry)?;
        let on = match act {
            Act::Play(on) | Act::Pause(on) | Act::Skip(on) | Act::Back(on) => Some(on.song),
            Act::Seek(seek) => Some(Some(seek.song)),
            _ => None,
        };
        if on.is_some_and(|song| song != view.song()) {
            return Some(words::SONG_ENDED);
        }
        let there = match act {
            Act::Jump(on) | Act::Remove(on) => view.has(on.entry),
            Act::Move(to) => view.has(to.entry) && to.after.is_none_or(|after| view.has(after)),
            _ => true,
        };
        (!there).then_some(words::CHANGED)
    }

    /// What is said of the jump of a Play now that will not be made. Nothing, if its song plays.
    fn not_played(&self, act: &Act, playing: Jumped, words: &str) -> String {
        let (Act::Jump(OnEntry { entry }), Some(view)) = (act, &self.jam.view) else { return words.to_owned() };
        if view.song() == Some(*entry) {
            return String::new();
        }
        if playing == Jumped::Added && view.has(*entry) { words::UP_NEXT.to_owned() } else { words.to_owned() }
    }

    /// Those the newest view has made impossible. Anything sent must get its own answer, even if
    /// its target has just gone.
    pub(super) fn prune(&mut self) {
        let mut reason = None;
        for at in (0..self.jam.jobs.len()).rev() {
            let job = &self.jam.jobs[at];
            if job.n != 0 {
                continue;
            }
            let Some(why) = self.blocked(job) else { continue };
            reason = Some(match &job.what {
                What::Steer { act, playing: Some(playing), .. } => self.not_played(act, *playing, why),
                _ => why.to_owned(),
            });
            self.drop_job(at);
        }
        if let Some(words) = reason.filter(|words| !words.is_empty()) {
            self.say(words);
        }
    }

    fn drop_job(&mut self, at: usize) {
        if at == 0 {
            self.jam.sending.retain(|said| !matches!(said, Said::Job));
        }
        if let Some(Job { what: What::Add(add), .. }) = self.jam.jobs.remove(at) {
            self.jam.songs.remove(&add.handle);
        }
    }

    /// Those that would be wrong now are not made any more, and it is said.
    pub(super) fn retire(&mut self, late: impl Fn(&Job) -> bool) {
        for at in (0..self.jam.jobs.len()).rev() {
            if late(&self.jam.jobs[at]) {
                self.give_up(at);
            }
        }
    }

    pub(super) fn give_up(&mut self, at: usize) {
        let words = match &self.jam.jobs[at].what {
            What::Steer { act, playing: Some(playing), .. } => self.not_played(act, *playing, words::FAILED),
            _ => words::FAILED.to_owned(),
        };
        self.drop_job(at);
        if !words.is_empty() {
            self.say(words);
        }
    }

    /// The line was lost, or the app put away: what is being added now is not played after all,
    /// and what was asked to play is not asked again.
    pub(super) fn no_more_playing(&mut self) {
        for job in &mut self.jam.jobs {
            job.last = job.is_playing();
            if let What::Add(Adding { play: play @ Play::Now(_), .. }) = &mut job.what {
                *play = Play::Late;
            }
        }
    }

    // ----- Answers ---------------------------------------------------------------------------

    pub(super) fn changed(&mut self, n: u64, outcome: Outcome) {
        // An unknown change can settle even after another one has finished. At most as many
        // answers are kept outstanding as the server remembers, and none is acted on twice.
        if n == 0 {
            return;
        }
        let current = self.jam.jobs.front().is_some_and(|job| job.n == n);
        let mut refusal = None;
        if current && matches!(outcome, Outcome::Busy | Outcome::Changed | Outcome::TooFast) {
            match self.refused_for_now(outcome) {
                Some(words) => refusal = Some(words),
                None => return,
            }
        }
        if !current && outcome == Outcome::Unknown {
            return;
        }
        let job = if current { self.jam.jobs.pop_front() } else { self.jam.late.remove(&n) };
        let Some(mut job) = job else { return };
        if let What::Add(add) = &job.what {
            if refusal.is_none() && outcome == Outcome::Added {
                self.jam.songs.insert(add.handle, Stands::Added);
            } else {
                self.jam.songs.remove(&add.handle);
            }
        }
        if matches!(outcome, Outcome::Unavailable | Outcome::Unknown) {
            self.read(None, 0);
        }
        if outcome == Outcome::Unknown {
            // Whatever it turns out to be, it starts nothing then.
            if let What::Add(add) = &mut job.what {
                add.play = Play::No;
            }
            self.say(words::outcome(outcome));
            self.jam.late.insert(n, job);
            if self.jam.late.len() > LATE {
                self.jam.late.pop_first();
            }
            return self.work();
        }
        match (refusal, &job.what) {
            (None, What::Add(add)) => self.answered_add(add, outcome),
            (refusal, What::Steer { act, playing: Some(playing), .. }) if !matches!(outcome, Outcome::Done) => {
                let own = refusal.is_none() && matches!(outcome, Outcome::Gone | Outcome::Playing);
                let words = refusal.unwrap_or(words::steered(act, outcome));
                let words = if own { words.to_owned() } else { self.not_played(act, *playing, words) };
                if words.is_empty() { self.settled(Outcome::Done) } else { self.say(words) }
            }
            (Some(words), _) => self.say(words),
            (None, What::Back { title, .. }) if outcome == Outcome::Withdrawn => self.say(words::taken_back(title)),
            (None, What::Steer { act, .. }) => {
                if let (Act::Play(OnSong { song: None }) | Act::Pause(OnSong { song: None }), Outcome::Done) = (act, outcome) {
                    self.jam.silenced = matches!(act, Act::Pause(_));
                }
                if let (Act::Play(OnSong { song: Some(_) }) | Act::Pause(OnSong { song: Some(_) }), Outcome::Done) = (act, outcome) {
                    self.jam.hushed = matches!(act, Act::Pause(_));
                    self.jam.loading = self.jam.loading.filter(|_| !self.jam.hushed);
                }
                match outcome {
                    Outcome::Already if matches!(act, Act::Skip(_)) => self.say(words::SKIPPED),
                    Outcome::Cleared if self.jam.seen <= job.seen => self.jam.cleared = true,
                    Outcome::Unavailable => self.say(words::steered(act, outcome)),
                    _ => self.settled(outcome),
                }
            }
            (None, _) => self.settled(outcome),
        }
        self.work();
    }

    fn settled(&mut self, outcome: Outcome) {
        let words = words::outcome(outcome);
        if !words.is_empty() {
            return self.say(words);
        }
        // Reading back an earlier success must leave time to read a retired Clear's notice.
        if !self.message.as_ref().is_some_and(|message| [words::FAILED, words::CLEARS, words::UP_NEXT].contains(&message.words.as_str())) {
            self.say_nothing();
        }
    }

    /// Nothing was done, and it may be asked for again: when that is over, why.
    fn refused_for_now(&mut self, outcome: Outcome) -> Option<&'static str> {
        if self.jam.jobs[0].is_seek() && self.jam.jobs.iter().skip(1).any(Job::is_seek) {
            self.jam.jobs.pop_front();
            self.work();
            return None;
        }
        let now = self.now;
        let job = &mut self.jam.jobs[0];
        job.retry = true;
        // A player that cannot begin the music can spend four seconds on each try. One retry in
        // all after a slow busy. Counted from the send, not the previous answer: a quick refusal
        // after a long wait is still quick.
        if outcome == Outcome::Busy && job.start_sent.is_some_and(|sent| now - sent >= SLOW_START) {
            job.slow_start = true;
        }
        let (tries, slow, steers) = (job.tries, job.slow_start, job.act().is_some());
        if job.is_clear() {
            return Some(match outcome {
                Outcome::Changed => words::CHANGED,
                Outcome::TooFast => words::CLEARS,
                _ => words::FAILED,
            });
        }
        if job.last {
            return Some(if outcome == Outcome::Changed { words::CHANGED } else { words::FAILED });
        }
        if let Some(stop) = self.blocked(&self.jam.jobs[0]) {
            return Some(stop);
        }
        if slow && tries > 0 {
            return Some(words::FAILED);
        }
        let Some(wait) = AGAIN.get(tries) else { return Some(if steers { words::FAILED } else { words::TRIED }) };
        let wait = self.spread(if outcome == Outcome::TooFast { TOO_FAST } else { *wait });
        let job = &mut self.jam.jobs[0];
        (job.tries, job.n, job.wait) = (tries + 1, 0, Some(now + wait));
        None
    }

    fn answered_add(&mut self, add: &Adding, outcome: Outcome) {
        // Until when it may be played: the song playing is not cut off for a tap of long ago.
        let tapped = match add.play {
            Play::Now(at) if self.now - at <= PLAY_AGE => Some(at),
            _ => None,
        };
        match (outcome, tapped) {
            (Outcome::Added, _) if matches!(add.play, Play::No) => self.say(words::added(&add.title)),
            (Outcome::Added, tapped) => self.added_to_play(add, tapped),
            (Outcome::AlreadyWaiting | Outcome::FiveWaiting | Outcome::Full, Some(tapped)) => {
                if self.stops(Need::Queue).is_none() && self.plays_waiting(&add.title, &add.artist, tapped) {
                    return;
                }
                match self.jam.me.as_ref().filter(|_| outcome == Outcome::FiveWaiting).map(|me| me.picks_max) {
                    Some(most) => self.say(words::most_waiting(most)),
                    None => self.say(words::outcome(outcome)),
                }
            }
            (Outcome::SearchAgain, _) => {
                self.fetch_again(add.own.as_ref());
                self.say(words::outcome(outcome));
            }
            _ => self.settled(outcome),
        }
    }

    /// It is next now. The entry is the one of one's own that was not there as it went: the
    /// answer names none, and the title may have been cut.
    fn added_to_play(&mut self, add: &Adding, tapped: Option<Time>) {
        let Some(view) = &self.jam.view else { return };
        if view.now.as_ref().is_some_and(|now| self.is_me(now.by) && !add.before.contains(&now.song)) {
            return self.settled(Outcome::Done);
        }
        let new = || view.entries().filter(|item| self.is_me(item.by) && !add.before.contains(&item.entry));
        let entry = new().find(|item| item.title.as_str() == add.title).or_else(|| new().next()).map(|item| item.entry);
        match (entry, tapped.filter(|_| self.stops(Need::Queue).is_none())) {
            (None, _) => self.say(words::added(&add.title)),
            (_, None) => self.say(words::UP_NEXT),
            (Some(entry), Some(tapped)) => {
                self.settled(Outcome::Done);
                self.play(entry, Jumped::Added, tapped);
            }
        }
    }
}
