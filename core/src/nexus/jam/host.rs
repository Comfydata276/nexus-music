//! The hosting app's side of a Jam: every rule the device that plays decides by, from Start to
//! the end (`docs/JAMS.md`). The app hands in what happens to its line, its player and its
//! library, with the time; it does what each [`Do`] says, and sends what [`Host::next`] gives,
//! when it gives it. No thread, clock, player or socket here, and nothing on disk.
//!
//! The player is the app's and goes on whatever happens here. A change is made once or not at
//! all: [`Host::told`] checks it against everything the server said it was for and gives the app
//! one edit with a number of its own, and [`Host::edited`] says what came of it.

pub mod ends;
pub mod finds;
mod notes;
pub mod pace;
pub mod requests;
pub mod shown;

use super::app::{self, Apply, Change, Entry, FromHost, HostView, Mode, Note, Noted, Person, Repeat, ToHost, Why, WhyNot};
use super::history::NOTICE;
use super::ids::{DraftId, Handle, Link, Pixels, Proof, RunId, SongId};
use super::limits::{CHANGE_WITHIN_MS, EXPIRE_MS, FOUND_MAX, GRACE_MS, NAMES_KEPT, PLACES, PULSE_MS, QUEUE_SHOWN, QUIET_MS};
use super::text::{Label, Query, Shown, Track};
use super::{Time, Upto};
use crate::model::Song;
use ends::{Event, ends};
use finds::Finds;
use notes::{Notes, On};
use pace::{Kind, Pace};
pub use requests::{Ahead, Carry, Current, Mark, Queue};
use requests::{Request, Requests};
use shown::{Face, mode, state};
pub use shown::{Measure, Seat};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// How long the server is given to answer what the host asks of it. Nothing is asked twice:
/// past this the host reads how things stand.
pub const ANSWER_WITHIN_MS: Time = CHANGE_WITHIN_MS;

/// How long before the server gives up on a guest's press that is to begin the music the host
/// gives up on it itself: its own answer then reaches the guest, and not the server's `unknown`
/// (at most half the time the press has left).
const BEGIN_EARLY_MS: Time = 1_000;

/// The states whose queue a guest's Clear may still name. Older ones are `changed`.
const NEWEST_KEPT: usize = 256;

/// What the app does now, in order.
#[derive(Clone)]
pub enum Do {
    /// Put these behind the last of the songs queued by hand, or with `next` before everything
    /// ahead, as they are: marked, and queued by hand. All of them or none; then say
    /// [`Host::edited`]. [`Host::edits`] says whether it still may, at that moment.
    Queue { edit: u64, songs: Vec<Song>, next: bool },
    /// A guest steers: do this to the player or the queue, on the same terms.
    Steer { edit: u64, steering: Steering },
    /// Take the entry with this mark out of the queue, on the same terms. It may be the one the
    /// queue is on, if that could not be begun: the queue is then on the next, as silent.
    Take { edit: u64, mark: Mark },
    /// The host cleared a request while it was being begun, and it plays: it was too late.
    Begun,
    /// This waiting song is chosen: play it as any choice of the host's own. With an edit's
    /// number it is a guest's press, and is made only if [`Host::checks`] says it still may be.
    Play(Box<Song>, Option<u64>),
    /// The entry with this mark is chosen: play it from the queue. With an edit's number, as
    /// [`Do::Play`]. `before`: a Play, which puts it before the song the player stands on, as
    /// for one in no queue, so that song keeps its place; otherwise a Jump, which goes to it.
    Jump(Mark, Option<u64>, bool),
    /// Search the library, away from the window, and say [`Host::found`].
    Search { query: u64, text: Query },
    /// Make the small picture of the song playing, and say [`Host::pixels`].
    Cover { song: SongId, art: String },
    /// The Jam is over. What plays goes on.
    Over(app::Ending),
    /// Start came to nothing.
    NotStarted(NotStarted),
    /// What the host asked for may or may not have been done: it is read again, and shown.
    Unconfirmed,
    /// Something of this Jam's history could not be kept. Said once, and the Jam goes on.
    Incomplete,
}

/// What a guest has the player or the queue do. An entry is the app's own number for it
/// ([`Ahead::entry`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Steering {
    Play,
    Pause,
    /// To the next song, as the host's own Next.
    Skip,
    /// As the host's own Back.
    Back,
    Seek { to_ms: u64 },
    /// Play this entry of the queue now.
    Jump { entry: u64 },
    Remove { entry: u64 },
    /// To go after `after`, or before everything ahead. After one queued by hand, or first, it
    /// is queued by hand; after one that is not, it is not.
    Move { entry: u64, after: Option<u64> },
    /// Take out every entry ahead numbered at most `upto` ([`Queue::newest`] when the guest's
    /// view was sent), the songs not listed in [`Queue::ahead`] included, and these too: what
    /// came after is kept.
    Clear { upto: u64, also: Vec<u64> },
    Shuffle(bool),
    Repeat(Repeat),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotStarted {
    Refused(Why),
    /// No answer, or the line went. A Jam that was made all the same has been ended, or ends by
    /// itself in little more than a minute.
    NoAnswer,
    /// What would end a Jam happened first, or the host thought better of it.
    Over(app::Ending),
}

/// What Start needs, as the app sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ready {
    /// The server's hello says `jams`.
    pub offered: bool,
    pub signed_in: bool,
    /// The line is open, judged, and was opened for Jams.
    pub line: bool,
    pub offline: bool,
    pub car: bool,
    /// There is a library to search.
    pub library: bool,
    pub seat: Seat,
}

/// Why Start is not to be had, the first thing to put right first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    /// Nothing of Jams is shown at all.
    NotOffered,
    SignedOut,
    Offline,
    Car,
    NoLine,
    NoLibrary,
    /// The music is to be brought here first.
    OtherDevice,
}

impl Ready {
    pub fn blocked(&self) -> Option<Blocked> {
        [
            (!self.offered, Blocked::NotOffered),
            (!self.signed_in, Blocked::SignedOut),
            (self.offline, Blocked::Offline),
            (self.car, Blocked::Car),
            (!self.line, Blocked::NoLine),
            (!self.library, Blocked::NoLibrary),
            (self.seat == Seat::Other, Blocked::OtherDevice),
        ].into_iter().find(|(is, _)| *is).map(|(_, why)| why)
    }
}

/// What the app holds of the one Jam it hosts.
struct Run {
    id: RunId,
    proof: Proof,
    grant: u64,
    generation: u64,
    /// None when it was said on a line that is gone: it cannot be read again, only replaced.
    link: Option<Link>,
    lasts_until: Time,
    people: Upto<Person, PLACES>,
    people_at: u64,
    /// Everybody there has been, by number, the last few hundred.
    names: BTreeMap<u64, Label>,
    /// The last change dealt with. None at or below it is ever looked at again.
    done: u64,
    /// The last state sent.
    revision: u64,
    /// A change meant for a state before this one was meant for another queue.
    from: u64,
    /// The newest entry of the queue as each of the last states was sent, by revision.
    newest: VecDeque<(u64, u64)>,
    told: Option<(Face, Measure, u64, bool)>,
    /// The state is to be sent though nothing in it has changed.
    again: bool,
    /// The server asked for it (`show`): one sent in an answer to a change is not that.
    asked: bool,
    pulse_at: Time,
    cover: Option<(SongId, Pixels)>,
    cover_for: Option<SongId>,
    /// Whom a state may credit, if that is not everybody. The server takes none that credits a
    /// guest it never had; whoever it then names may be.
    credit: Option<BTreeSet<u64>>,
    line: Line,
    /// Removed here, from the press on: nothing more of theirs is done. They are let in again
    /// only if the server says that they are there still.
    shut: BTreeSet<u64>,
    /// The link is being replaced, which is so for everybody.
    replacing: bool,
    /// The quiet began then, as far as this device can tell. The server's own count decides.
    quiet_since: Option<Time>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Up,
    /// A line is open and the server has not yet said the Jam is on it. Until then.
    Back(Time),
    Down(Time),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Prepare,
    Start,
    /// Before a Start, or after one that was not answered: is there a Jam?
    Check { again: bool },
    /// Ending the one there was.
    Clear { again: bool },
    /// Whether the Jam an End is owed to is there still, and then that End.
    Settle,
    Settled,
    Attach,
    Read,
    Remove(u64),
    Replace,
}

struct Asked {
    ask: u64,
    what: What,
    until: Time,
}

/// Something to say, made into a message when it goes, so that it is never out of date.
enum Say {
    Prepare(u64),
    Start(u64, DraftId),
    Read(u64),
    Attach(u64),
    Remove(u64, u64),
    Replace(u64),
    End(u64, RunId, Option<Box<app::Record>>, Option<u64>),
    Applied(u64, Option<SongId>),
    Refused(u64, WhyNot),
    Matches { by: u64, query: u64, library: u64, found: Option<Upto<app::Song, FOUND_MAX>>, until: Time },
}

/// The one edit the app is making.
#[derive(Clone)]
enum Editing {
    /// What waited while nothing played, so many, goes into the queue that now does.
    Place(usize),
    /// `next`: before everything ahead, which is steering.
    Add { op: u64, mark: Mark, until: Time, next: bool },
    Withdraw { op: u64, mark: Mark, until: Time },
    Clear { mark: Mark },
    Steer { op: u64, until: Time, actor: u64, then: Then, basis: Basis },
    /// A guest's Play or Jump while nothing played: the app is beginning this request, and the
    /// guest is answered once the player has it, `what` said of it in the history.
    Begin { op: u64, until: Time, actor: u64, mark: Mark, what: Noted, basis: Basis },
}

/// What a guest's steer was decided on, at the line. The window asks it again, by the same rule
/// ([`Host::holds`]), at the moment it would make the steer: the player may have moved on.
#[derive(Clone, Copy)]
struct Basis {
    participant: u64,
    grant: u64,
    generation: u64,
    mode: Mode,
    /// It is steering, which the host may switch off. (A plain add or take back is not.)
    steers: bool,
    /// The song it names as the one playing, or as not playing.
    names: Option<Named>,
}

/// A song a steer names: it must be the one playing (or must not be), or the steer is refused so.
#[derive(Clone, Copy)]
struct Named {
    song: SongId,
    playing: bool,
    why: WhyNot,
}

impl Basis {
    fn of(it: &Apply) -> Self {
        Self { participant: it.participant, grant: it.grant, generation: it.generation, mode: it.mode, steers: it.change.steers(), names: None }
    }

    fn naming(self, names: Option<Named>) -> Self {
        Self { names, ..self }
    }
}

/// What a guest's steering leaves to say once it is made.
#[derive(Clone)]
enum Then {
    Nothing,
    /// A note of the song the queue is on then.
    Note(Noted),
    /// A song of the host's taken out: said by its own title, as it was before it went.
    Gone { pick: SongId, title: String, artist: String, id: String },
    /// The request of this mark, taken out, is forgotten.
    Forget(Mark),
    /// The entry the guest named, by its handle, from its place before to its place after, as
    /// the guests are shown the list. `mark`: the request it is, if it is one.
    Moved { entry: SongId, mark: Mark, before: u64, after: u64 },
    /// So many went from what waited while nothing played.
    Cleared(u64),
    /// As [`Then::Cleared`], with these held ones to forget once the app has taken the `placed`
    /// ones out of its stopped queue.
    ClearedWaiting { held: Vec<Mark>, placed: Vec<Mark>, count: u64 },
    /// A request the player has begun, at a guest's press.
    Began { what: Noted, mark: Mark },
    /// A clear of the queue, which held so many before it: what went is counted after.
    ClearedFrom(u64),
}

struct Looking {
    query: u64,
    participant: u64,
    text: Query,
    until: Time,
}

pub struct Host {
    random: Box<dyn FnMut(&mut [u8]) -> bool + Send>,
    run: Option<Run>,
    starting: bool,
    /// A Jam that is over here, and whose server has not said that it knows. It is asked about on
    /// the next line, for as long as it can still wait there for its host.
    owed: Option<(RunId, Time)>,
    last_ask: u64,
    asked: Vec<Asked>,
    /// Answers the server waits for, changes before searches.
    answers: VecDeque<Say>,
    wishes: VecDeque<Say>,
    pace: Pace,
    connected: bool,
    queue: Queue,
    seat: Seat,
    wants: bool,
    changing: bool,
    measure: Measure,
    /// There has been sound here since Start. What was paused before that is the host's own.
    heard: bool,
    /// The song the queue is on, by its turn, as the guests know it. None: it has no number yet.
    song: Option<(u64, SongId)>,
    requests: Requests,
    /// By its number: what the app comes to after that edit was settled otherwise is not made.
    editing: Option<(u64, Editing)>,
    last_edit: u64,
    /// Requests the host has cleared, and the player has not come to.
    clearing: Vec<SongId>,
    /// The app could not put the waiting list in the queue. It is not asked again and again.
    unplaced: bool,
    finds: Finds,
    looking: Vec<Looking>,
    /// The app's own number for its library's index, and the one the guests' handles are for.
    index: Option<u64>,
    library: u64,
    /// The Jam that is on, or is being started, keeps a history. Settled at Start.
    recorded: bool,
    notes: Notes,
    /// The host has been told that the history is not whole.
    incomplete: bool,
    /// The host lets the guests steer.
    steer: bool,
    /// The handles of the entries of the queue ahead, by the app's numbers.
    handles: HashMap<u64, SongId>,
    /// A guest's steering of what waits while nothing plays, done; said once it is settled.
    held_steer: Option<(u64, Then)>,
}

/// A request as the host sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub pick: SongId,
    pub participant: u64,
    pub name: Option<Label>,
    pub title: Shown,
    pub artist: Shown,
}

impl Host {
    /// `random` fills the bytes it is given, or says that it could not.
    pub fn new(random: impl FnMut(&mut [u8]) -> bool + Send + 'static) -> Self {
        Self {
            random: Box::new(random),
            run: None,
            starting: false,
            owed: None,
            last_ask: 0,
            asked: Vec::new(),
            answers: VecDeque::new(),
            wishes: VecDeque::new(),
            pace: Pace::default(),
            connected: false,
            queue: Queue::default(),
            seat: Seat::Nobody,
            wants: false,
            changing: false,
            measure: Measure::default(),
            heard: false,
            song: None,
            requests: Requests::default(),
            editing: None,
            last_edit: 0,
            clearing: Vec::new(),
            unplaced: false,
            finds: Finds::default(),
            looking: Vec::new(),
            index: None,
            library: 1,
            recorded: false,
            notes: Notes::default(),
            incomplete: false,
            steer: true,
            handles: HashMap::new(),
            held_steer: None,
        }
    }

    fn draw<const N: usize>(&mut self) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        // All zeros is what a source that did nothing leaves.
        ((self.random)(&mut bytes) && bytes != [0; N]).then_some(bytes)
    }

    // ----- What the host sees --------------------------------------------------------------

    pub fn is_on(&self) -> bool {
        self.run.is_some()
    }

    pub fn is_starting(&self) -> bool {
        self.starting
    }

    /// The word that the last one is over has not gone yet.
    pub fn is_ending(&self) -> bool {
        self.wishes.iter().any(|say| matches!(say, Say::End(..)))
    }

    /// A history is kept of the Jam that is on.
    pub fn is_recorded(&self) -> bool {
        self.recorded && self.run.is_some()
    }

    /// None: it was lost with the line it was said on, and can only be replaced.
    pub fn link(&self) -> Option<&Link> {
        self.run.as_ref()?.link.as_ref()
    }

    /// The server cannot be asked anything just now.
    pub fn is_away(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.line != Line::Up)
    }

    pub fn state(&self) -> app::Playing {
        match state(&self.queue, self.seat, self.wants, self.changing) {
            // Nothing can be said of it yet.
            app::Playing::Playing if self.number().is_none() => app::Playing::Changing,
            app::Playing::Playing | app::Playing::Radio if !self.heard => if self.wants { app::Playing::Changing } else { app::Playing::Waiting },
            state => state,
        }
    }

    /// The song the queue is on, as the guests know it.
    fn number(&self) -> Option<SongId> {
        let (turn, song) = self.song?;
        self.queue.now.as_ref().is_some_and(|now| now.turn == turn).then_some(song)
    }

    pub fn people(&self) -> &[Person] {
        self.run.as_ref().map_or(&[], |run| &run.people)
    }

    pub fn requests(&self) -> Vec<Row> {
        let Some(run) = &self.run else { return Vec::new() };
        self.waiting().map(|request| Row {
            pick: request.pick,
            participant: request.by,
            name: run.names.get(&request.by).cloned(),
            title: Shown::new(&request.song.title),
            artist: Shown::new(request.song.artist_label()),
        }).collect()
    }

    /// Who asked for the song the queue is on, if a guest of this Jam did.
    pub fn asked_for(&self) -> Option<(u64, Option<&Label>)> {
        let (run, mark) = (self.run.as_ref()?, self.queue.now.as_ref()?.song.request);
        self.requests.of(mark).map(|request| (request.by, run.names.get(&request.by)))
    }

    /// How long the Jam has left: of its twelve hours, and of the quiet it may keep (with no
    /// line nobody says who plays, and it is not told).
    pub fn left(&self, now: Time) -> Option<(Time, Option<Time>)> {
        let run = self.run.as_ref()?;
        let quiet = run.quiet_since.filter(|_| run.line == Line::Up).map(|since| since.saturating_add(QUIET_MS).saturating_sub(now));
        Some((run.lasts_until.saturating_sub(now), quiet))
    }

    /// Whether the host lets the guests steer.
    pub fn steers(&self) -> bool {
        self.steer
    }

    // ----- What the host does --------------------------------------------------------------

    /// The host's setting "Guests can steer", as it is now and whenever it changes. Off, what is
    /// on its way is refused at the player; adding and taking back stay.
    pub fn let_steer(&mut self, on: bool, now: Time) -> Vec<Do> {
        self.steer = on;
        // What the app has not begun is not made: it asks [`Host::edits`] first, which says no now.
        // A song to play next is steering too.
        if !on {
            match self.editing {
                Some((_, Editing::Steer { op, .. } | Editing::Begin { op, .. })) => {
                    self.editing = None;
                    self.answer(Say::Refused(op, WhyNot::NotAllowed));
                }
                Some((_, Editing::Add { op, mark, next: true, .. })) => {
                    self.editing = None;
                    self.requests.drop(mark);
                    self.answer(Say::Refused(op, WhyNot::NotAllowed));
                }
                _ => {}
            }
        }
        self.settle(now)
    }

    /// The host agreed to what a Jam shows, and pressed Start. The app has asked
    /// [`Ready::blocked`]. `recorded`: by the host's setting as it is at this press a history of
    /// it is kept, and the words before Start said so ([`NOTICE`]).
    pub fn start(&mut self, recorded: bool, now: Time) {
        if self.run.is_none() && !self.starting && self.connected {
            (self.starting, self.recorded) = (true, recorded);
            // An old one in the way is found and ended by the Start itself.
            self.owed = None;
            self.heard = self.is_heard();
            self.ask(What::Prepare, now);
        }
    }

    /// From here on nothing of this guest's is done, whatever the server has sent on already.
    pub fn remove(&mut self, participant: u64, now: Time) {
        if self.is_up() && let Some(run) = &mut self.run {
            run.shut.insert(participant);
            self.call_off(Some(participant));
            let ask = self.asks(What::Remove(participant), now);
            self.wishes.push_back(Say::Remove(ask, participant));
        }
    }

    /// A new link in place of the one there is, which sends everybody away, here at once.
    pub fn replace_link(&mut self, now: Time) {
        if self.is_up() && !self.is_asked(What::Replace) && let Some(run) = &mut self.run {
            run.replacing = true;
            self.call_off(None);
            self.ask(What::Replace, now);
        }
    }

    /// A change of this guest's, or of anybody's, that the player has not come to is not made.
    fn call_off(&mut self, whose: Option<u64>) {
        if let Some((_, Editing::Steer { op, actor, .. } | Editing::Begin { op, actor, .. })) = self.editing
            && whose.is_none_or(|who| who == actor)
        {
            self.editing = None;
            self.notes.steering(None, false, false);
            self.answer(Say::Refused(op, WhyNot::Changed));
            return;
        }
        let Some((_, Editing::Add { op, mark, .. } | Editing::Withdraw { op, mark, .. })) = self.editing else { return };
        if whose.is_some_and(|who| self.requests.of(mark).is_none_or(|request| request.by != who)) {
            return;
        }
        if matches!(self.editing.take(), Some((_, Editing::Add { .. }))) {
            self.requests.drop(mark);
        }
        self.answer(Say::Refused(op, WhyNot::Changed));
    }

    /// The host takes a request off the list. While another change is being made, or the player is
    /// beginning that very song, the press is kept, and done if it still can be.
    pub fn clear(&mut self, pick: SongId, now: Time) -> Vec<Do> {
        if !self.clearing.contains(&pick) && self.waiting().any(|request| request.pick == pick) {
            self.clearing.push(pick);
        }
        self.settle(now)
    }

    /// The next of what the host has cleared that can be done now.
    fn clear_next(&mut self, todo: &mut Vec<Do>) {
        for pick in std::mem::take(&mut self.clearing) {
            let mark = self.waiting().find(|request| request.pick == pick).map(|request| request.mark);
            match mark {
                None if self.number() == Some(pick) => todo.push(Do::Begun),
                None => {}
                Some(mark) if self.requests.is_held(mark) && self.editing.is_none() => self.requests.drop(mark),
                Some(mark) if self.editing.is_none() && !self.is_begun(mark) => {
                    let edit = self.edit(Editing::Clear { mark });
                    todo.push(Do::Take { edit, mark });
                }
                Some(_) => self.clearing.push(pick),
            }
        }
    }

    fn edit(&mut self, editing: Editing) -> u64 {
        self.last_edit += 1;
        self.editing = Some((self.last_edit, editing));
        self.last_edit
    }

    /// "Play first request", for the one that was shown when it was pressed. None: it is gone,
    /// and no other is played in its place.
    pub fn play(&mut self, pick: SongId) -> Option<Do> {
        let Some(request) = self.waiting().find(|request| request.pick == pick) else {
            // (Pressed once more, and the first press has done it.)
            return (!self.is_silent() && self.number() == Some(pick)).then_some(Do::Begun);
        };
        Some(if self.requests.is_held(request.mark) { Do::Play(Box::new(request.song.clone()), None) } else { Do::Jump(request.mark, None, true) })
    }

    /// Something that may be the end of it.
    pub fn happened(&mut self, event: Event, now: Time) -> Vec<Do> {
        // (With nothing begun there may still be the word that the last one is over, to go.)
        let Some(end) = ends(event).filter(|_| self.starting || self.run.is_some()) else { return Vec::new() };
        let starting = self.not_started(NotStarted::Over(end.why));
        let begun = self.asked.iter().any(|asked| asked.what == What::Start);
        // That a guest took a song back is in its answer alone.
        let unsaid = self.answers.iter().any(|say| matches!(say, Say::Applied(..)));
        self.answers.clear();
        self.wishes.clear();
        self.asked.clear();
        if begun && end.tell {
            // A Jam may have been made by now: it is looked for, and ended.
            self.ask(What::Check { again: false }, now);
        }
        let Some(run) = self.run.take() else { return starting };
        if end.tell {
            self.owed = Some((run.id, now.saturating_add(EXPIRE_MS)));
        }
        if end.tell && run.line == Line::Up {
            let ask = self.asks(What::Clear { again: false }, now);
            let record = self.notes.last(run.id).filter(|_| self.recorded).map(Box::new);
            let last = self.recorded.then(|| self.notes.count(unsaid));
            self.wishes.push_back(Say::End(ask, run.id, record, last));
        } else if self.connected {
            // Back on a line, and whether the Jam is on it was not said yet.
            self.settle_owed(now);
        }
        self.requests.forget();
        self.finds.clear();
        self.looking.clear();
        self.clearing.clear();
        self.editing = None;
        self.handles.clear();
        self.held_steer = None;
        self.notes.steering(None, false, false);
        vec![Do::Over(end.why)]
    }

    // ----- The player ----------------------------------------------------------------------

    /// The queue as it is now, whether the player is meant to be playing, and whether what
    /// plays is being changed for something that is not there yet.
    pub fn player(&mut self, queue: Queue, wants: bool, changing: bool, now: Time) -> Vec<Do> {
        self.take(queue, now);
        (self.wants, self.changing) = (wants, changing);
        self.requests.see(&self.queue, false);
        self.went_along();
        self.settle(now)
    }

    /// What was to be put in the queue has come there with a new one, as it waited when that was
    /// made: it is done, and the player, when it comes to it, is not to do it again.
    fn went_along(&mut self) {
        match self.editing {
            Some((_, Editing::Place(count))) if self.requests.held().len() < count => self.editing = None,
            Some((_, Editing::Add { op, mark, .. })) if !self.requests.is_held(mark) => {
                self.editing = None;
                let pick = self.requests.of(mark).map(|request| request.pick);
                self.answer(pick.map_or(Say::Refused(op, WhyNot::Unavailable), |pick| Say::Applied(op, Some(pick))));
            }
            _ => {}
        }
    }

    fn take(&mut self, queue: Queue, now: Time) {
        let turn = |queue: &Queue| queue.now.as_ref().map(|now| now.turn);
        if turn(&queue) != turn(&self.queue) {
            // What was measured was the song before.
            self.measure = Measure { at: now, ..Measure::default() };
        }
        self.queue = queue;
    }

    pub fn measured(&mut self, measure: Measure, now: Time) -> Vec<Do> {
        self.measure = measure;
        self.settle(now)
    }

    pub fn seated(&mut self, seat: Seat, now: Time) -> Vec<Do> {
        self.seat = seat;
        if seat == Seat::Other { self.happened(Event::OtherDevice, now) } else { self.settle(now) }
    }

    /// What must go with a queue that is about to take the place of this one, beginning with
    /// `first`. Nothing is changed by asking: a choice that comes to nothing leaves the requests
    /// where they were.
    pub fn carry(&self, first: &Song) -> Carry {
        if self.run.is_none() { Carry::default() } else { self.requests.carry(&self.queue, self.is_silent(), first) }
    }

    /// The new queue is in place, with what [`Host::carry`] gave.
    pub fn carried(&mut self, queue: Queue, wants: bool, now: Time) -> Vec<Do> {
        if let Some(run) = &mut self.run {
            // Said even if nothing of it shows: what is asked for after it is meant for this one.
            (run.from, run.again) = (run.revision.saturating_add(1), true);
        }
        self.unplaced = false;
        self.player(queue, wants, false, now)
    }

    /// Whether this edit is still to be made: asked by the app at the player, at the moment it
    /// would make it. A guest's has its time, and none is made that was settled otherwise
    /// meanwhile. If not, say [`WhyNot::Expired`].
    pub fn edits(&self, edit: u64, now: Time) -> bool {
        self.checks(edit, now).is_ok()
    }

    /// Whether the app may make this edit now, asked at the moment it would: and if not, what the
    /// line would have said. A guest's steer is asked again by the very rule the line used, of
    /// the player as it is now ([`Host::holds`]). An edit already answered, or none, is
    /// `expired`, and nothing more is said of it ([`Host::edited`] finds no such edit).
    pub fn checks(&self, edit: u64, now: Time) -> Result<(), WhyNot> {
        match &self.editing {
            Some((number, _)) if *number != edit => Err(WhyNot::Expired),
            None => Err(WhyNot::Expired),
            Some((_, Editing::Add { until, .. } | Editing::Withdraw { until, .. })) => if now < *until { Ok(()) } else { Err(WhyNot::Expired) },
            Some((_, Editing::Place(_) | Editing::Clear { .. })) => Ok(()),
            Some((_, Editing::Steer { until, basis, .. })) => self.holds(basis, *until, now),
            // A guest's press that is to begin a request: that request waits still, and nothing
            // has begun meanwhile.
            Some((_, Editing::Begin { until, basis, mark, .. })) => {
                self.holds(basis, *until, now)?;
                if self.waiting().any(|request| request.mark == *mark) { Ok(()) } else { Err(WhyNot::Gone) }
            }
        }
    }

    /// The rule a guest's steer is asked by: at the line as it comes, and again at the player as
    /// it is made. In time; steering still let; the same Jam, line and mode; the guest still let
    /// in; and the song it names still the one playing (or not).
    fn holds(&self, basis: &Basis, until: Time, now: Time) -> Result<(), WhyNot> {
        let run = self.run.as_ref().ok_or(WhyNot::Changed)?;
        if now >= until {
            return Err(WhyNot::Expired);
        }
        // Asked of the setting as it is now, whatever the server knew when it sent it.
        if basis.steers && !self.steer {
            return Err(WhyNot::NotAllowed);
        }
        let same = run.line == Line::Up && basis.grant == run.grant && basis.generation == run.generation
            && mode(self.state()) == Some(basis.mode) && self.lets_in(basis.participant);
        if !same {
            return Err(WhyNot::Changed);
        }
        match basis.names {
            Some(named) if (self.number().filter(|_| basis.mode == Mode::Playing) == Some(named.song)) != named.playing => Err(named.why),
            _ => Ok(()),
        }
    }

    /// What became of this edit, and the queue after it.
    pub fn edited(&mut self, edit: u64, did: Result<(), WhyNot>, queue: Queue, now: Time) -> Vec<Do> {
        self.take(queue, now);
        self.requests.see(&self.queue, false);
        let editing = self.editing.take_if(|(number, _)| *number == edit).map(|(_, editing)| editing);
        match (editing, did) {
            (None, _) => {}
            (Some(Editing::Place(_)), did) => self.unplaced = did.is_err(),
            (Some(Editing::Add { op, mark, .. }), did) => {
                // Where it went is asked of the queue, not believed of the app.
                let placed = !self.requests.is_held(mark) && self.waiting().any(|request| request.mark == mark);
                match (did, self.requests.of(mark).map(|request| request.pick)) {
                    (Ok(()), Some(pick)) if placed => self.answer(Say::Applied(op, Some(pick))),
                    (did, _) => {
                        self.requests.drop(mark);
                        self.answer(Say::Refused(op, did.err().unwrap_or(WhyNot::Unavailable)));
                    }
                }
            }
            (Some(Editing::Withdraw { op, mark, .. }), did) => match (did, self.requests.of(mark).map(|request| request.pick)) {
                (Ok(()), Some(pick)) if !self.waiting().any(|request| request.mark == mark) => {
                    self.requests.drop(mark);
                    self.withdrawn(op, pick);
                }
                _ => self.answer(Say::Refused(op, WhyNot::Gone)),
            },
            (Some(Editing::Clear { mark }), did) => if did.is_ok() {
                self.unbegun(mark);
                self.requests.drop(mark);
            },
            (Some(Editing::Steer { op, actor, then, .. }), did) => {
                if let Err(why) = did {
                    self.answer(Say::Refused(op, why));
                    return self.settle(now);
                }
                let then = match then {
                    // A request the stopped queue stood on, never begun, was not skipped: it went
                    // as the host's own Take back or Clear of it would have it go.
                    Then::Forget(mark) => {
                        self.unbegun(mark);
                        self.requests.drop(mark);
                        Then::Forget(mark)
                    }
                    // What waited in no queue goes now, with what the app took out of its own.
                    Then::ClearedWaiting { held, placed, count } => {
                        for mark in placed {
                            self.unbegun(mark);
                        }
                        for mark in held {
                            self.requests.drop(mark);
                        }
                        Then::Cleared(count)
                    }
                    then => then,
                };
                // What changed in this edit is the guest's, in the history too, and only that: what
                // the host did while it was on its way was seen as the host's. Then nobody's again.
                let (clearing, leaving) = (matches!(then, Then::ClearedFrom(_) | Then::Cleared(_)), matches!(then, Then::Note(Noted::Jumped | Noted::WentBack)));
                self.notes.steering(Some(actor), clearing, leaving);
                // A move is said as the guest made it, not as the lists compare; and a request
                // moved out from among those queued by hand is moved, not taken out.
                if matches!(then, Then::Moved { .. }) {
                    self.notes.moves_out();
                }
                let todo = self.settle(now);
                self.notes.steering(None, false, false);
                self.steered(actor, then);
                self.answer(Say::Applied(op, None));
                return todo;
            }
            // The window found it could not be begun as it was asked: refused so. (Begun, the
            // app says nothing of it: the player's own news answers it.)
            (Some(Editing::Begin { op, .. }), Err(why)) => self.answer(Say::Refused(op, why)),
            (Some(begin @ Editing::Begin { .. }), Ok(())) => self.editing = Some((edit, begin)),
        }
        self.settle(now)
    }

    /// This request went from the queue that stood on it before it was heard: not a skip.
    fn unbegun(&mut self, mark: Mark) {
        if let Some(pick) = self.requests.of(mark).map(|request| request.pick) {
            self.notes.never_began(pick);
        }
    }

    /// Say for the history what a guest's steering did that comparing does not see.
    fn steered(&mut self, actor: u64, then: Then) {
        // Nothing of a station is kept: not its name, nor its address.
        let station = self.queue.now.as_ref().is_some_and(|now| !now.song.radio_url.is_empty());
        if !self.is_recorded() || station && matches!(then, Then::Note(_)) {
            return;
        }
        // Nothing of a song the guests have not been shown leaves here: while only what waits is
        // shown, a paused song or station of the host's is its own.
        let shown = !station && !self.requests_only() && self.number().is_some();
        let turn = self.queue.now.as_ref().map_or(0, |now| now.turn);
        let note = |what, pick: SongId, title: &str, artist: &str, song: Option<Track>, before, after| Note {
            what, pick, song, title: Shown::new(title), artist: Shown::new(artist), by: None, actor: Some(actor), before, after,
        };
        // (Its handle too: one the guests were never told would tie it to what comes later.)
        let playing = || {
            let now = self.queue.now.as_ref().filter(|_| shown);
            (self.number().filter(|_| shown).unwrap_or(SongId::from_bytes([0; 16])), now.map_or(String::new(), |now| now.song.title.clone()),
             now.map_or(String::new(), |now| now.song.artist_label().to_owned()), now.and_then(|now| Track::new(&now.song.id)))
        };
        let made = match then {
            Then::Nothing | Then::Forget(_) => None,
            Then::Note(what) => {
                let (pick, title, artist, song) = playing();
                let after = match what {
                    Noted::Shuffle => Some(u64::from(self.queue.shuffle)),
                    Noted::Repeat => Some(self.queue.repeat.number()),
                    _ => None,
                };
                Some(note(what, pick, &title, &artist, song, None, after))
            }
            Then::Gone { pick, title, artist, id } => Some(note(Noted::Removed, pick, &title, &artist, Track::new(&id), None, None)),
            // (Put back where it was: nothing moved.)
            Then::Moved { before, after, .. } if before == after => None,
            // A request by its own song, and whose it is while it still waits; the host's own as
            // it was shown.
            Then::Moved { entry, mark, before, after } => match self.requests.of(mark).filter(|_| mark != 0) {
                Some(request) => Some(Note {
                    by: self.waiting().any(|waits| waits.mark == mark).then_some(request.by),
                    ..note(Noted::Moved, request.pick, &request.song.title, request.song.artist_label(), Track::new(&request.song.id), Some(before), Some(after))
                }),
                None => self.queue.ahead.iter().find(|ahead| self.handles.get(&ahead.entry) == Some(&entry))
                    .map(|ahead| note(Noted::Moved, entry, &ahead.title, &ahead.artist, Track::new(&ahead.id), Some(before), Some(after))),
            },
            // A clear that took nothing is not said.
            Then::Cleared(0) | Then::ClearedWaiting { count: 0, .. } => None,
            Then::Cleared(count) | Then::ClearedWaiting { count, .. } => {
                let (pick, title, artist, song) = playing();
                Some(note(Noted::Cleared, pick, &title, &artist, song, Some(count), None))
            }
            Then::ClearedFrom(before) => {
                let count = before.saturating_sub(self.queue.ahead.len() as u64 + self.queue.more);
                let (pick, title, artist, song) = playing();
                (count > 0).then(|| note(Noted::Cleared, pick, &title, &artist, song, Some(count), None))
            }
            // A request, which the guests are shown wherever it is.
            Then::Began { what, mark } => self.requests.of(mark).map(|request| {
                note(what, request.pick, &request.song.title, request.song.artist_label(), Track::new(&request.song.id), None, None)
            }),
        };
        if let Some(made) = made {
            self.notes.steered(made, turn);
        }
    }

    /// The small picture of `song`, if it is still the one playing.
    pub fn pixels(&mut self, song: SongId, pixels: Pixels) {
        if self.number() == Some(song) && let Some(run) = &mut self.run {
            run.cover = Some((song, pixels));
        }
    }

    // ----- The library ---------------------------------------------------------------------

    /// The library's index as it is now, by a number of the app's own that is another whenever
    /// it changes. None: it cannot be searched.
    pub fn indexed(&mut self, index: Option<u64>) {
        if index != self.index && index.is_some() {
            self.library += 1;
        }
        self.index = index;
    }

    /// What a search found, best first, in the index of that number. None: it could not be
    /// searched.
    pub fn found(&mut self, query: u64, index: u64, songs: Option<Vec<Song>>, now: Time) {
        let Some(at) = self.looking.iter().position(|looking| looking.query == query) else { return };
        let looking = self.looking.remove(at);
        let library = self.library;
        let random = &mut self.random;
        let handle = || {
            let mut bytes = [0; Handle::SIZE];
            random(&mut bytes).then(|| Handle::from_bytes(bytes))
        };
        let found = songs.filter(|_| self.index == Some(index))
            .and_then(|songs| self.finds.answer((looking.participant, query, library), &looking.text, songs, now, handle));
        self.answer(Say::Matches { by: looking.participant, query, library, found, until: looking.until });
    }

    // ----- The line ------------------------------------------------------------------------

    /// A line opened for Jams is ready, and judged.
    pub fn connected(&mut self, now: Time) -> Vec<Do> {
        self.disconnected(now);
        self.connected = true;
        match self.run.as_ref().map(|run| run.line) {
            Some(Line::Down(until)) if now >= until => self.happened(Event::LineGone, now),
            Some(Line::Down(until)) => {
                self.run.as_mut().expect("there is one").line = Line::Back(until);
                self.ask(What::Attach, now);
                Vec::new()
            }
            Some(Line::Up | Line::Back(_)) => Vec::new(),
            None => {
                self.settle_owed(now);
                Vec::new()
            }
        }
    }

    /// Ask whether the Jam an End is owed to is there still. Past its time it is not.
    fn settle_owed(&mut self, now: Time) {
        self.owed = self.owed.filter(|(_, until)| now < *until);
        if self.owed.is_some() {
            self.ask(What::Settle, now);
        }
    }

    /// The line is gone. The Jam waits [`GRACE_MS`] for another.
    pub fn disconnected(&mut self, now: Time) -> Vec<Do> {
        self.connected = false;
        self.answers.clear();
        self.wishes.clear();
        self.asked.clear();
        self.looking.clear();
        if let Some(run) = &mut self.run {
            run.line = match run.line {
                Line::Up => Line::Down(now.saturating_add(GRACE_MS)),
                Line::Back(until) | Line::Down(until) => Line::Down(until),
            };
        }
        if std::mem::take(&mut self.starting) { vec![Do::NotStarted(NotStarted::NoAnswer)] } else { Vec::new() }
    }

    /// A message of the line's own went, or is about to.
    pub fn line_sent(&mut self, now: Time) {
        self.pace.sent(Kind::Line, now);
    }

    /// The next Jam message to go now, after all the line has of its own. Asked again until
    /// there is none.
    pub fn next(&mut self, now: Time) -> Option<FromHost> {
        if !self.connected {
            return None;
        }
        // What nobody waits for any more is not worth its place on the line.
        self.answers.retain(|say| !matches!(say, Say::Matches { until, .. } if now >= *until));
        let kind = self.kind();
        if self.pace.opens(kind, now) > now {
            return None;
        }
        let said = match self.answers.pop_front().or_else(|| self.wishes.pop_front()) {
            Some(say) => self.say(say, now),
            None => self.word(now),
        }?;
        self.pace.sent(kind, now);
        Some(said)
    }

    /// What the next message is, if there is one.
    fn kind(&self) -> Kind {
        match self.wishes.front() {
            _ if !self.answers.is_empty() => Kind::Answer,
            Some(Say::End(..)) => Kind::Last,
            _ => Kind::Own,
        }
    }

    /// When there is next anything to do, by [`Host::tick`] or [`Host::next`].
    pub fn due(&self, now: Time) -> Option<Time> {
        let line = self.run.as_ref().and_then(|run| match run.line {
            Line::Up => None,
            Line::Back(until) | Line::Down(until) => Some(until),
        });
        let word = !self.answers.is_empty() || !self.wishes.is_empty() || self.is_up() && (self.is_stale() || self.has_cover() || !self.notes.is_empty());
        let word = word.then(|| self.pace.opens(self.kind(), now));
        let pulse = self.run.as_ref().filter(|_| self.is_up()).map(|run| run.pulse_at.max(self.pace.opens(Kind::Own, now)));
        let said = [word, pulse].into_iter().flatten().min().filter(|_| self.connected);
        let begin = match self.editing {
            Some((_, Editing::Begin { until, .. })) => Some(until),
            _ => None,
        };
        self.asked.iter().map(|asked| asked.until).chain(line).chain(said).chain(begin).min()
    }

    /// Time has passed.
    pub fn tick(&mut self, now: Time) -> Vec<Do> {
        if self.run.as_ref().is_some_and(|run| matches!(run.line, Line::Back(until) | Line::Down(until) if now >= until)) {
            return self.happened(Event::LineGone, now);
        }
        self.begin_late(now);
        let late: Vec<Asked> = self.asked.extract_if(.., |asked| now >= asked.until).collect();
        late.into_iter().flat_map(|asked| self.unanswered(asked.what, now)).collect()
    }

    fn unanswered(&mut self, what: What, now: Time) -> Vec<Do> {
        match what {
            What::Prepare | What::Check { .. } | What::Clear { .. } => self.not_started(NotStarted::NoAnswer),
            // It may have been made, and then nobody has its link: it is looked for, and ended.
            What::Start => {
                self.ask(What::Check { again: false }, now);
                Vec::new()
            }
            // Only reading is done as often as it takes: it changes nothing.
            What::Attach | What::Read => {
                self.ask(What::Read, now);
                Vec::new()
            }
            What::Remove(_) | What::Replace => {
                self.ask(What::Read, now);
                vec![Do::Unconfirmed]
            }
            What::Settle | What::Settled => {
                self.settle_owed(now);
                Vec::new()
            }
        }
    }

    fn not_started(&mut self, why: NotStarted) -> Vec<Do> {
        if std::mem::take(&mut self.starting) { vec![Do::NotStarted(why)] } else { Vec::new() }
    }

    /// The server said something.
    pub fn told(&mut self, said: ToHost, now: Time) -> Vec<Do> {
        match said {
            ToHost::Prepared(it) => if self.answered(it.ask, |what| what == What::Prepare).is_some() && self.starting {
                let ask = self.asks(What::Start, now);
                self.wishes.push_back(Say::Start(ask, it.draft));
            },
            ToHost::Started(it) => return self.started(it, now),
            ToHost::Mine(it) => return match self.answered(it.ask, |what| matches!(what, What::Check { .. } | What::Read | What::Settle)) {
                Some(What::Check { again }) => match it.jam {
                    Some(jam) => {
                        let ask = self.asks(What::Clear { again }, now);
                        self.wishes.push_back(Say::End(ask, jam.run, None, None));
                        Vec::new()
                    }
                    None => self.cleared(again, now),
                },
                Some(What::Settle) => {
                    match (it.jam, self.owed) {
                        (Some(jam), Some((run, _))) if jam.run == run => {
                            let ask = self.asks(What::Settled, now);
                            self.wishes.push_back(Say::End(ask, run, None, None));
                        }
                        _ => self.owed = None,
                    }
                    Vec::new()
                }
                Some(_) => match it.jam.filter(|jam| self.is_run(jam.run)) {
                    Some(jam) => self.mine(jam, now),
                    None => self.happened(Event::LineGone, now),
                },
                None => Vec::new(),
            },
            ToHost::Attached(it) => if self.answered(it.ask, |what| what == What::Attach).is_some() && self.is_run(it.jam.run) {
                return self.mine(it.jam, now);
            },
            ToHost::Done(it) => match self.answered(it.ask, |what| matches!(what, What::Clear { .. } | What::Settled | What::Remove(_))) {
                Some(What::Clear { again }) => {
                    self.owed = self.owed.filter(|(run, _)| *run != it.run);
                    return self.cleared(again, now);
                }
                Some(What::Settled) => self.owed = None,
                _ => {}
            },
            ToHost::Replaced(it) => if self.answered(it.ask, |what| what == What::Replace).is_some() && let Some(run) = self.run.as_mut().filter(|run| run.id == it.run) {
                (run.generation, run.link, run.replacing) = (it.generation, Some(it.link), false);
                self.finds.clear();
                self.looking.clear();
            },
            ToHost::No(it) => return self.refused(it, now),
            ToHost::Show(it) => if let Some(run) = self.run.as_mut().filter(|run| run.id == it.run) {
                run.grant = run.grant.max(it.grant);
                run.asked = true;
            },
            ToHost::People(it) => if self.run.as_ref().is_some_and(|run| run.id == it.run && it.n > run.people_at) {
                self.run.as_mut().expect("there is one").people_at = it.n;
                self.meet(it.people);
            },
            ToHost::Apply(it) => return self.apply(it, now),
            ToHost::Search(it) => return self.search(it, now),
            ToHost::Over(it) => if self.is_run(it.run) {
                return self.happened(Event::Told(it.why), now);
            },
            ToHost::Incomplete(it) => if self.is_run(it.run) && !std::mem::replace(&mut self.incomplete, true) {
                return vec![Do::Incomplete];
            },
        }
        Vec::new()
    }

    fn started(&mut self, it: app::Started, now: Time) -> Vec<Do> {
        if self.answered(it.ask, |what| what == What::Start).is_none() || !std::mem::take(&mut self.starting) {
            // An answer so late that it was given up: nobody is to join by this.
            let ask = self.asks(What::Clear { again: false }, now);
            self.wishes.push_back(Say::End(ask, it.run, None, None));
            return Vec::new();
        }
        self.requests.forget();
        self.finds.clear();
        (self.notes, self.incomplete) = (Notes::default(), false);
        self.unplaced = false;
        self.run = Some(Run {
            id: it.run,
            proof: it.proof,
            grant: it.grant,
            generation: it.generation,
            link: Some(it.link),
            lasts_until: now.saturating_add(it.lasts_ms),
            people: Upto::none(),
            people_at: 0,
            names: BTreeMap::new(),
            done: 0,
            // The one that went with Start.
            revision: 1,
            from: 0,
            // Start's state showed nothing of the host's (no handles are given out until the Jam
            // is made): a Clear on it takes none of it.
            newest: VecDeque::from([(1, 0)]),
            told: None,
            again: true,
            asked: false,
            pulse_at: now.saturating_add(PULSE_MS),
            cover: None,
            cover_for: None,
            credit: None,
            line: Line::Up,
            shut: BTreeSet::new(),
            replacing: false,
            quiet_since: it.quiet_ms.map(|left| now.saturating_add(left).saturating_sub(QUIET_MS)),
        });
        self.settle(now)
    }

    /// Nothing is in the way of a Start any more, or the failed one has left nothing behind.
    fn cleared(&mut self, again: bool, now: Time) -> Vec<Do> {
        if again && self.starting {
            self.ask(What::Prepare, now);
            return Vec::new();
        }
        self.not_started(NotStarted::NoAnswer)
    }

    /// How the server has the Jam, which is on this line.
    fn mine(&mut self, jam: app::Mine, now: Time) -> Vec<Do> {
        let Some(run) = &mut self.run else { return Vec::new() };
        if run.generation != jam.generation {
            // Replaced, and the answer lost with its link.
            (run.generation, run.link) = (jam.generation, None);
            self.finds.clear();
        }
        run.grant = run.grant.max(jam.grant);
        run.revision = run.revision.max(jam.revision);
        run.lasts_until = now.saturating_add(jam.lasts_ms);
        run.line = Line::Up;
        // Whoever it has there still is there, unless it has yet to answer to that.
        run.shut.retain(|who| self.asked.iter().any(|asked| asked.what == What::Remove(*who)));
        run.replacing = self.asked.iter().any(|asked| asked.what == What::Replace);
        self.meet(jam.people);
        self.settle(now)
    }

    fn meet(&mut self, people: Upto<Person, PLACES>) {
        let Some(run) = &mut self.run else { return };
        run.people = people.clone();
        for person in people.iter() {
            self.name(person.participant, person.name.clone());
        }
        let Some(run) = &self.run else { return };
        self.finds.only(|participant| run.people.iter().any(|person| person.participant == participant));
    }

    fn refused(&mut self, no: app::No, now: Time) -> Vec<Do> {
        let Some(ask) = no.ask else {
            if no.why == Why::NoOne {
                self.credit_fewer();
            }
            // Said of something about a Jam that is not there.
            return if no.why == Why::NoJam && self.is_up() { self.happened(Event::LineGone, now) } else { Vec::new() };
        };
        match self.answered(ask, |_| true) {
            Some(What::Prepare | What::Start) if no.why == Why::Already => {
                let again = true;
                self.ask(What::Check { again }, now);
                Vec::new()
            }
            Some(What::Prepare | What::Start) => self.not_started(NotStarted::Refused(no.why)),
            Some(What::Check { .. } | What::Clear { .. }) => self.not_started(NotStarted::NoAnswer),
            // Nothing was attached. Once more, crediting only whom the server has told of, and
            // then nobody, all inside the wait.
            Some(What::Attach) if no.why == Why::NoOne && self.credit_fewer() => {
                self.ask(What::Attach, now);
                Vec::new()
            }
            Some(What::Attach) => self.happened(Event::LineGone, now),
            Some(What::Replace | What::Remove(_)) => {
                self.ask(What::Read, now);
                Vec::new()
            }
            Some(What::Settle | What::Settled) => {
                self.owed = None;
                Vec::new()
            }
            Some(What::Read) | None => Vec::new(),
        }
    }

    /// After one refusal only those the server has told of are credited, and after another
    /// nobody, until it names somebody. False: nobody was.
    fn credit_fewer(&mut self) -> bool {
        let Some(run) = &mut self.run else { return false };
        let fewer = if run.credit.is_none() { run.names.keys().copied().collect() } else { BTreeSet::new() };
        let before = run.credit.replace(fewer);
        let changed = before.is_none_or(|before| !before.is_empty());
        run.again |= changed;
        changed
    }

    /// The server names this guest.
    fn name(&mut self, participant: u64, name: Label) {
        let Some(run) = &mut self.run else { return };
        run.names.insert(participant, name);
        if let Some(credit) = &mut run.credit {
            credit.insert(participant);
        }
        // Past so many, only those who are there or wait for a song.
        while run.names.len() > NAMES_KEPT {
            let wanted = |who: &u64| run.people.iter().any(|person| person.participant == *who) || *who == participant
                || self.requests.waiting(&self.queue, true).any(|request| request.by == *who);
            let Some(who) = run.names.keys().copied().find(|who| !wanted(who)) else { break };
            run.names.remove(&who);
            run.credit.as_mut().map(|credit| credit.remove(&who));
        }
    }

    // ----- A guest's change ----------------------------------------------------------------

    fn apply(&mut self, it: Apply, now: Time) -> Vec<Do> {
        let Some(run) = self.run.as_mut().filter(|run| run.id == it.run) else { return Vec::new() };
        // Once, whatever the line did: one seen before is not looked at, and not answered.
        if it.op <= run.done {
            return Vec::new();
        }
        run.done = it.op;
        self.name(it.participant, it.name.clone());
        match self.try_apply(&it, now) {
            Ok(Some(edit)) => vec![edit],
            Ok(None) => {
                let todo = self.settle(now);
                // What a guest did while nothing played, said in the history as theirs.
                if let Some((actor, then)) = self.held_steer.take() {
                    self.notes.steering(None, false, false);
                    self.steered(actor, then);
                }
                todo
            }
            Err(why) => {
                self.answer(Say::Refused(it.op, why));
                Vec::new()
            }
        }
    }

    /// Every condition the server gave, asked of this moment; and then the change itself, or
    /// the one edit that makes it.
    fn try_apply(&mut self, it: &Apply, now: Time) -> Result<Option<Do>, WhyNot> {
        if now < it.clock {
            return Err(WhyNot::Expired);
        }
        // The same rule the player's side asks again as it makes a steer.
        self.holds(&Basis::of(it), it.ends(), now)?;
        let run = self.run.as_ref().ok_or(WhyNot::Changed)?;
        // A steer names the state the guest pressed on: never one newer than was sent, and none
        // from before the queue was replaced. (An add or a take back names the server's.)
        let steering = !matches!(it.change, Change::Add(_) | Change::Withdraw(_));
        let still = it.revision >= run.from && (!steering || it.revision <= run.revision) && self.editing.is_none();
        if !still {
            return Err(WhyNot::Changed);
        }
        match &it.change {
            Change::Add(add) => {
                // To play next is to steer the queue, and a station has none.
                if add.next && self.state() == app::Playing::Radio {
                    return Err(WhyNot::Radio);
                }
                let current = self.index.is_some() && add.library == self.library;
                let song = self.finds.song(it.participant, add, now).filter(|_| current).ok_or(WhyNot::SearchAgain)?;
                self.requests.may_add(&self.queue, it.mode == Mode::Playing, it.participant, &song)?;
                let pick = SongId::from_bytes(self.draw().ok_or(WhyNot::Unavailable)?);
                let mark = self.requests.add(&self.queue, pick, it.participant, song, add.next);
                if it.mode == Mode::Waiting {
                    self.answer(Say::Applied(it.op, Some(pick)));
                    return Ok(None);
                }
                let songs = self.requests.of(mark).map(|request| vec![request.song.clone()]).unwrap_or_default();
                Ok(Some(Do::Queue { edit: self.edit(Editing::Add { op: it.op, mark, until: it.ends(), next: add.next }), songs, next: add.next }))
            }
            // Whose it is is asked of the number the server gives, never of a name.
            Change::Withdraw(withdraw) => {
                let theirs = |request: &&Request| request.pick == withdraw.pick && request.by == it.participant;
                let current = self.queue.now.as_ref().and_then(|now| self.requests.of(now.song.request));
                if current.filter(theirs).is_some_and(|request| self.is_begun(request.mark)) {
                    return Err(WhyNot::Playing);
                }
                let mark = self.waiting().find(theirs).ok_or(WhyNot::Gone)?.mark;
                if self.requests.is_held(mark) {
                    self.requests.drop(mark);
                    self.withdrawn(it.op, withdraw.pick);
                    return Ok(None);
                }
                Ok(Some(Do::Take { edit: self.edit(Editing::Withdraw { op: it.op, mark, until: it.ends() }), mark }))
            }
            steer => self.steer_at(it, steer.clone(), now),
        }
    }

    /// A guest's steering, asked of the player as it is now: what it names must be there still.
    fn steer_at(&mut self, it: &Apply, change: Change, now: Time) -> Result<Option<Do>, WhyNot> {
        let radio = self.state() == app::Playing::Radio;
        let silent = it.mode == Mode::Waiting;
        let done = |host: &mut Self| {
            host.answer(Say::Applied(it.op, None));
            Ok(None)
        };
        // The song it names, asked by the rule that the player's side asks again ([`Host::holds`]).
        let names = match &change {
            Change::Play(on) | Change::Pause(on) => on.song.map(|song| Named { song, playing: true, why: WhyNot::Changed }),
            Change::Skip(on) | Change::Back(on) => on.song.map(|song| Named { song, playing: true, why: WhyNot::Already }),
            Change::Seek(seek) => Some(Named { song: seek.song, playing: true, why: WhyNot::Changed }),
            Change::Remove(gone) => Some(Named { song: gone.entry, playing: false, why: WhyNot::Playing }),
            _ => None,
        };
        let basis = Basis::of(it).naming(names);
        let named = |host: &Self| host.holds(&basis, it.ends(), now);
        let steering = match &change {
            Change::Play(on) | Change::Pause(on) => {
                match on.song {
                    None if !(radio || silent) => return Err(WhyNot::Changed),
                    None => {}
                    Some(_) => named(self)?,
                }
                let play = matches!(change, Change::Play(_));
                // While nothing plays, Play begins what waits, from the first; nothing of the
                // host's own. Pause has nothing to do.
                if silent {
                    return if play { self.begin_waiting(it, None, Noted::Resumed) } else { done(self) };
                }
                // Already so: nothing to do, and nothing to say of it.
                if play == self.wants {
                    return done(self);
                }
                if play { Steering::Play } else { Steering::Pause }
            }
            _ if radio => return Err(WhyNot::Radio),
            // While nothing plays the host's stopped queue is its own: its order and its repeat too.
            Change::Shuffle(_) | Change::Repeat(_) if silent => return Err(WhyNot::Changed),
            Change::Shuffle(on) if on.on == self.queue.shuffle => return done(self),
            Change::Repeat(to) if to.mode == self.queue.repeat => return done(self),
            Change::Shuffle(on) => Steering::Shuffle(on.on),
            Change::Repeat(to) => Steering::Repeat(to.mode),
            // While nothing plays the guests see only what waits: that alone is theirs to change.
            _ if silent => return self.steer_held(it, &change),
            Change::Skip(on) | Change::Back(on) => {
                if on.song.is_none() {
                    return Err(WhyNot::Already);
                }
                named(self)?;
                if matches!(change, Change::Skip(_)) { Steering::Skip } else { Steering::Back }
            }
            Change::Seek(seek) => {
                named(self)?;
                // A song whose length is not known has no place in it to go to: the player would
                // begin it again. Refused, as a page offers no bar for it.
                let duration = self.queue.now.as_ref().map_or(0, |now| u64::from(now.song.duration) * 1_000);
                if duration == 0 {
                    return Err(WhyNot::Changed);
                }
                Steering::Seek { to_ms: seek.to_ms.min(duration) }
            }
            Change::Remove(_) if named(self).is_err() => return Err(WhyNot::Playing),
            Change::Jump(on) => Steering::Jump { entry: self.entry_of(on.entry).ok_or(WhyNot::Gone)?.0 },
            Change::Remove(gone) => Steering::Remove { entry: self.entry_of(gone.entry).ok_or(WhyNot::Gone)?.0 },
            Change::Move(to) => {
                let entry = self.entry_of(to.entry).ok_or(WhyNot::Gone)?.0;
                let after = to.after.map(|after| self.entry_of(after).map(|(entry, _)| entry).ok_or(WhyNot::Gone)).transpose()?;
                Steering::Move { entry, after }
            }
            Change::Clear(_) => {
                let run = self.run.as_ref().ok_or(WhyNot::Changed)?;
                // What was in the queue when that state went, by the app's numbers, which only
                // rise; and the requests the guests had been shown by then, wherever they are now.
                let upto = run.newest.iter().rev().find(|(revision, _)| *revision <= it.revision).map(|(_, newest)| *newest).ok_or(WhyNot::Changed)?;
                let also = self.queue.ahead.iter().filter(|ahead| self.requests.of(ahead.mark).is_some_and(|request| request.first <= it.revision)).map(|ahead| ahead.entry).collect();
                Steering::Clear { upto, also }
            }
            Change::Add(_) | Change::Withdraw(_) => return Err(WhyNot::Changed),
        };
        let then = self.then(&change, &steering);
        let edit = self.edit(Editing::Steer { op: it.op, until: it.ends(), actor: it.participant, then, basis });
        Ok(Some(Do::Steer { edit, steering }))
    }

    /// While nothing plays, what waits is begun as the host's own "Play first request" would:
    /// this request, or the first. With none waiting there is nothing to begin. The guest is
    /// answered once the player has it, and until then another's press is `changed`.
    fn begin_waiting(&mut self, it: &Apply, pick: Option<SongId>, what: Noted) -> Result<Option<Do>, WhyNot> {
        let Some(pick) = pick.or_else(|| self.waiting().next().map(|request| request.pick)) else {
            self.answer(Say::Applied(it.op, None));
            return Ok(None);
        };
        let mark = self.waiting().find(|request| request.pick == pick).ok_or(WhyNot::Gone)?.mark;
        let todo = self.play(pick).ok_or(WhyNot::Gone)?;
        let until = it.ends().saturating_sub(BEGIN_EARLY_MS.min(it.within_ms / 2));
        let edit = self.edit(Editing::Begin { op: it.op, until, actor: it.participant, mark, what, basis: Basis::of(it) });
        // The window makes it only if it still may, as it is then ([`Host::checks`]).
        Ok(Some(match todo {
            Do::Play(song, _) => Do::Play(song, Some(edit)),
            // A guest's Jump goes to it, as the host's own jump in its queue; a Play does not
            // pass over the song the player stands on.
            Do::Jump(mark, _, _) => Do::Jump(mark, Some(edit), what != Noted::Jumped),
            todo => todo,
        }))
    }

    /// The request a guest's press began is the player's now: its answer, and its note.
    fn begun(&mut self) -> Option<(u64, u64, Mark, Noted)> {
        let Some((_, Editing::Begin { op, actor, mark, what, .. })) = self.editing else { return None };
        let has = self.queue.now.as_ref().is_some_and(|now| now.song.request == mark) && self.state() != app::Playing::Waiting;
        has.then(|| {
            self.editing = None;
            (op, actor, mark, what)
        })
    }

    /// A guest's press that was to begin a request, and has not in its time.
    fn begin_late(&mut self, now: Time) {
        if let Some((_, Editing::Begin { op, until, .. })) = self.editing
            && now >= until
        {
            self.editing = None;
            self.answer(Say::Refused(op, WhyNot::Expired));
        }
    }

    /// The marks of the requests that count as waiting: one rule for what is shown as a guest's,
    /// what is handed out past the stretch, and what a guest's removal forgets.
    fn waiting_marks(&self) -> HashSet<Mark> {
        self.waiting().map(|request| request.mark).collect()
    }

    /// What is left to say of it once it is made.
    fn then(&self, change: &Change, steering: &Steering) -> Then {
        let waits = self.waiting_marks();
        let request = |entry: u64| self.queue.ahead.iter().find(|ahead| ahead.entry == entry).map(|ahead| ahead.mark).filter(|mark| waits.contains(mark));
        let place = |entry: u64| self.queue.ahead.iter().position(|ahead| ahead.entry == entry).map_or(0, |at| at as u64 + 1);
        match (change, steering) {
            (Change::Play(_), _) => Then::Note(Noted::Resumed),
            (Change::Pause(_), _) => Then::Note(Noted::Paused),
            (Change::Seek(_), _) => Then::Note(Noted::Seeked),
            (Change::Back(_), _) => Then::Note(Noted::WentBack),
            (Change::Jump(_), _) => Then::Note(Noted::Jumped),
            (Change::Shuffle(_), _) => Then::Note(Noted::Shuffle),
            (Change::Repeat(_), _) => Then::Note(Noted::Repeat),
            // A guest's skip is seen as the song is left.
            (Change::Skip(_), _) => Then::Nothing,
            // A request's going and its moving are seen in the list of them.
            (Change::Remove(gone), Steering::Remove { entry }) => match request(*entry) {
                Some(mark) => Then::Forget(mark),
                None => self.queue.ahead.iter().find(|ahead| ahead.entry == *entry).map_or(Then::Nothing, |ahead| Then::Gone {
                    pick: gone.entry, title: ahead.title.clone(), artist: ahead.artist.clone(), id: ahead.id.clone(),
                }),
            },
            // Said as the guest moved it: the entry named, from its place to where it went. (Not
            // guessed from the lists: two requests that change places, or one moved above the
            // host's own, would be said wrongly or not at all.)
            (Change::Move(to), Steering::Move { entry, after }) => {
                let before = place(*entry);
                let mut after = after.map_or(1, |after| place(after) + 1);
                if after > before {
                    after -= 1;
                }
                let mark = self.queue.ahead.iter().find(|ahead| ahead.entry == *entry).map_or(0, |ahead| ahead.mark);
                Then::Moved { entry: to.entry, mark, before, after }
            }
            (Change::Clear(_), Steering::Clear { .. }) => Then::ClearedFrom(self.queue.ahead.len() as u64 + self.queue.more),
            _ => Then::Nothing,
        }
    }

    /// Steering while nothing plays: the requests that wait, and nothing of the host's own. Done
    /// here and now; what the history says of it is said once [`Host::apply`] has settled. A
    /// request that the host's stopped queue holds is the host's to begin or take out.
    fn steer_held(&mut self, it: &Apply, change: &Change) -> Result<Option<Do>, WhyNot> {
        let waiting = |host: &Self, pick: SongId| host.waiting().find(|request| request.pick == pick).map(|request| request.mark);
        let held = |host: &Self, pick: SongId| match waiting(host, pick) {
            None => Err(WhyNot::Gone),
            Some(mark) if host.requests.is_held(mark) => Ok(mark),
            Some(_) => Err(WhyNot::Changed),
        };
        let then = match change {
            // A request is the Jam's, wherever it waits: begun as Play would begin it.
            Change::Jump(on) => {
                waiting(self, on.entry).ok_or(WhyNot::Gone)?;
                return self.begin_waiting(it, Some(on.entry), Noted::Jumped);
            }
            Change::Remove(gone) => {
                let mark = waiting(self, gone.entry).ok_or(WhyNot::Gone)?;
                if !self.requests.is_held(mark) {
                    // In the host's stopped queue: taken out of it, and nothing else there touched.
                    let edit = self.edit(Editing::Steer { op: it.op, until: it.ends(), actor: it.participant, then: Then::Forget(mark), basis: Basis::of(it) });
                    return Ok(Some(Do::Take { edit, mark }));
                }
                self.requests.drop(mark);
                Then::Nothing
            }
            Change::Move(to) => {
                let mark = held(self, to.entry)?;
                let after = to.after.map(|after| held(self, after)).transpose()?;
                let place = |host: &Self| host.waiting().position(|request| request.mark == mark).map_or(0, |at| at as u64 + 1);
                let before = place(self);
                if !self.requests.move_held(mark, after) {
                    return Err(WhyNot::Gone);
                }
                Then::Moved { entry: to.entry, mark, before, after: place(self) }
            }
            Change::Clear(_) => {
                // What was first shown after the state the guest pressed on is kept.
                let seen = |request: &Request| request.first <= it.revision;
                let held: Vec<Mark> = self.requests.held_marks().into_iter().filter(|mark| self.requests.of(*mark).is_some_and(seen)).collect();
                let placed: Vec<Mark> = self.waiting().filter(|request| !self.requests.is_held(request.mark) && seen(request)).map(|request| request.mark).collect();
                // Those the host's stopped queue holds are taken out of it by the app, by their
                // numbers there, and nothing else of it with them.
                let entries: Vec<u64> = self.queue.now.iter().map(|now| (now.song.request, now.song.entry))
                    .chain(self.queue.ahead.iter().map(|ahead| (ahead.mark, ahead.entry)))
                    .filter(|(mark, entry)| *entry != 0 && placed.contains(mark)).map(|(_, entry)| entry).collect();
                if !entries.is_empty() {
                    let count = (held.len() + entries.len()) as u64;
                    let edit = self.edit(Editing::Steer { op: it.op, until: it.ends(), actor: it.participant, then: Then::ClearedWaiting { held, placed, count }, basis: Basis::of(it) });
                    return Ok(Some(Do::Steer { edit, steering: Steering::Clear { upto: 0, also: entries } }));
                }
                for mark in &held {
                    self.requests.drop(*mark);
                }
                Then::Cleared(held.len() as u64)
            }
            Change::Skip(_) | Change::Back(_) => return Err(WhyNot::Already),
            _ => return Err(WhyNot::Changed),
        };
        // (The requests' going is seen as the list is compared, the guest's; a move is said as made.)
        self.notes.steering(Some(it.participant), matches!(change, Change::Clear(_)), false);
        if matches!(then, Then::Moved { .. }) {
            self.notes.moves_out();
        }
        self.held_steer = Some((it.participant, then));
        self.answer(Say::Applied(it.op, None));
        Ok(None)
    }

    /// The app's number for the entry ahead that guests know by this handle, and its mark.
    fn entry_of(&self, handle: SongId) -> Option<(u64, Mark)> {
        self.queue.ahead.iter().find(|ahead| ahead.entry != 0 && self.handles.get(&ahead.entry) == Some(&handle)).map(|ahead| (ahead.entry, ahead.mark))
    }

    fn search(&mut self, it: app::Search, now: Time) -> Vec<Do> {
        if !self.run.as_ref().is_some_and(|run| run.id == it.run && run.generation == it.generation) || !self.lets_in(it.participant) {
            return Vec::new();
        }
        // A newer one takes the place of the last, even of what that found and is not yet said.
        self.looking.retain(|looking| looking.participant != it.participant && now < looking.until);
        self.answers.retain(|say| !matches!(say, Say::Matches { by, .. } if *by == it.participant));
        let until = now.saturating_add(it.within_ms);
        if self.index.is_none() {
            self.answer(Say::Matches { by: it.participant, query: it.query, library: self.library, found: None, until });
            return Vec::new();
        }
        if self.looking.len() >= PLACES {
            self.looking.remove(0);
        }
        self.looking.push(Looking { query: it.query, participant: it.participant, text: it.text.clone(), until });
        vec![Do::Search { query: it.query, text: it.text }]
    }

    /// What grows with what it is told, and the most of it there may be.
    #[cfg(test)]
    pub(super) fn kept(&self) -> [(&'static str, usize, usize); 5] {
        [
            ("requests", self.requests.kept(), NAMES_KEPT), ("names", self.run.as_ref().map_or(0, |run| run.names.len()), NAMES_KEPT),
            ("searches", self.looking.len(), PLACES), ("finds", self.finds.kept(), PLACES),
            ("views", self.run.as_ref().map_or(0, |run| run.newest.len()), NEWEST_KEPT),
        ]
    }

    #[cfg(test)]
    pub(super) fn shown_picks(&self) -> Vec<SongId> {
        self.face().map(|face| face.picks.iter().map(|pick| pick.pick).collect()).unwrap_or_default()
    }

    // ----- Within --------------------------------------------------------------------------

    fn is_run(&self, run: RunId) -> bool {
        self.run.as_ref().is_some_and(|mine| mine.id == run)
    }

    fn is_up(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.line == Line::Up)
    }

    fn is_heard(&self) -> bool {
        self.measure.sounding && self.seat == Seat::Mine
    }

    /// The host has not sent this guest away.
    fn lets_in(&self, participant: u64) -> bool {
        self.run.as_ref().is_some_and(|run| !run.replacing && !run.shut.contains(&participant))
    }

    fn is_asked(&self, what: What) -> bool {
        self.asked.iter().any(|asked| asked.what == what)
    }

    fn is_silent(&self) -> bool {
        mode(self.state()) != Some(Mode::Playing)
    }

    /// It plays, or is being brought to play. One the player merely stands on, as it could not
    /// be begun, is as any that waits.
    fn is_begun(&self, mark: Mark) -> bool {
        self.state() != app::Playing::Waiting && self.queue.now.as_ref().is_some_and(|now| now.song.request == mark)
    }

    fn waiting(&self) -> impl Iterator<Item = &Request> {
        self.requests.waiting(&self.queue, self.is_silent())
    }

    fn asks(&mut self, what: What, now: Time) -> u64 {
        self.last_ask += 1;
        self.asked.push(Asked { ask: self.last_ask, what, until: now.saturating_add(ANSWER_WITHIN_MS) });
        self.last_ask
    }

    fn ask(&mut self, what: What, now: Time) {
        let ask = self.asks(what, now);
        self.wishes.push_back(match what {
            What::Prepare => Say::Prepare(ask),
            What::Attach => Say::Attach(ask),
            What::Replace => Say::Replace(ask),
            _ => Say::Read(ask),
        });
    }

    /// What this answers, if that was asked and `is` what such a word may answer.
    fn answered(&mut self, ask: u64, is: impl Fn(What) -> bool) -> Option<What> {
        let at = self.asked.iter().position(|asked| asked.ask == ask && is(asked.what))?;
        Some(self.asked.remove(at).what)
    }

    /// A guest has taken this back, which the server learns from this answer alone.
    fn withdrawn(&mut self, op: u64, pick: SongId) {
        self.notes.taken_back(pick);
        if !self.is_up() {
            self.notes.lose();
        }
        self.answer(Say::Applied(op, Some(pick)));
    }

    /// What became of a change goes before what a search found. While the Jam is on no line
    /// there is nobody to tell: the state that goes first on the next one says it all.
    fn answer(&mut self, say: Say) {
        if !self.is_up() {
            return;
        }
        let last = matches!(say, Say::Matches { .. });
        let at = if last { self.answers.len() } else { self.answers.iter().take_while(|say| !matches!(say, Say::Matches { .. })).count() };
        self.answers.insert(at, say);
    }

    /// See to what follows from how things are now.
    fn settle(&mut self, now: Time) -> Vec<Do> {
        self.heard |= self.is_heard();
        self.requests.see(&self.queue, self.is_heard());
        if let Some(current) = &self.queue.now
            && self.number().is_none()
        {
            let turn = current.turn;
            // A request is its pick; a song of the host's keeps the handle it had ahead, so that
            // what is pressed on it as it begins is answered as of a song that has begun.
            let pick = self.requests.of(current.song.request).map(|request| request.pick);
            let had = self.handles.get(&current.song.entry).copied().filter(|_| current.song.entry != 0);
            // With no randomness to be had it is asked for again the next time anything happens.
            self.song = pick.or(had).or_else(|| self.draw().map(SongId::from_bytes)).map(|song| (turn, song));
        }
        self.hand_out();
        let (state, song) = (self.state(), self.number());
        let mut todo = Vec::new();
        self.clear_next(&mut todo);
        let sounds = self.is_heard();
        // A request a guest's press began is theirs as it is left to begin it.
        let begun = self.begun();
        if let Some((_, actor, ..)) = begun {
            self.notes.steering(Some(actor), false, true);
        }
        self.note();
        if let Some((op, actor, mark, what)) = begun {
            self.notes.steering(None, false, false);
            self.steered(actor, Then::Began { what, mark });
            self.answer(Say::Applied(op, None));
        }
        let Some(run) = &mut self.run else { return Vec::new() };
        if sounds {
            run.quiet_since = None;
        } else {
            run.quiet_since.get_or_insert(now);
        }
        let sought = run.cover_for;
        if matches!(mode(state), Some(Mode::Playing)) {
            let songs = self.requests.held();
            if self.editing.is_none() && !self.unplaced && !songs.is_empty() {
                todo.push(Do::Queue { edit: self.edit(Editing::Place(songs.len())), songs, next: false });
            }
        } else {
            self.unplaced = false;
        }
        if state == app::Playing::Playing && sought != song && let Some(song) = song && let Some(run) = &mut self.run {
            (run.cover_for, run.cover) = (Some(song), None);
            let art = self.queue.now.as_ref().map(|now| now.song.cover_art.clone()).unwrap_or_default();
            if !art.is_empty() {
                todo.push(Do::Cover { song, art });
            }
        }
        todo
    }

    /// Compare what there is with what there was, for the history.
    fn note(&mut self) {
        if !self.is_recorded() {
            return;
        }
        // Taken out of the queue, and what that means is yet to be said ([`Host::edited`]).
        if let Some((_, Editing::Withdraw { mark, .. } | Editing::Clear { mark })) = self.editing
            && self.queue.now.iter().map(|now| now.song.request).chain(self.queue.ahead.iter().map(|entry| entry.mark)).all(|there| there != mark)
        {
            return;
        }
        let pick = self.number();
        let on = self.queue.now.as_ref().filter(|now| now.song.radio_url.is_empty()).zip(pick).map(|(now, pick)| On {
            turn: now.turn,
            pick,
            song: &now.song,
            by: self.requests.of(now.song.request).map(|request| request.by),
            heard: self.is_heard(),
            position_ms: self.measure.position_ms,
        });
        let silent = self.is_silent();
        // One that is still on its way into the queue may yet not come there.
        let coming = if let Some((_, Editing::Add { mark, .. })) = self.editing { mark } else { 0 };
        let waiting = self.requests.waiting(&self.queue, silent).filter(|request| request.mark != coming);
        self.notes.see(on, waiting, |pick| self.requests.is_over(pick));
    }

    fn face(&self) -> Option<Face> {
        let run = self.run.as_ref()?;
        let credit = |by: u64| run.credit.as_ref().is_none_or(|known| known.contains(&by));
        let by = self.queue.now.as_ref().and_then(|now| self.requests.of(now.song.request)).map(|request| request.by);
        Some(Face::new(self.state(), &self.queue, self.number(), by, &self.measure, self.waiting(), credit, self.ahead_shown()))
    }

    /// Nothing has been heard since Start, or nothing plays: the requests that wait are all the
    /// guests are shown of the queue, and nothing of the host's own has a handle.
    fn requests_only(&self) -> bool {
        !self.heard || self.state() == app::Playing::Waiting
    }

    /// A handle for each entry the guests may be shown: the first stretch ahead, and the requests
    /// that wait wherever they are (a request's is its pick). Each keeps its handle while it is in
    /// the queue, and is let go when it is not. With no randomness to be had, an entry is shown
    /// the next time anything happens.
    fn hand_out(&mut self) {
        if self.run.is_none() || self.requests_only() {
            self.handles.clear();
            return;
        }
        // A number on two entries: which is which can no longer be told, so neither is shown.
        let (mut there, mut twice) = (HashSet::new(), HashSet::new());
        for entry in self.queue.ahead.iter().map(|ahead| ahead.entry).filter(|entry| *entry != 0) {
            if !there.insert(entry) {
                twice.insert(entry);
            }
        }
        self.handles.retain(|entry, _| there.contains(entry) && !twice.contains(entry));
        let waits = self.waiting_marks();
        let playing = self.number();
        let wanted: Vec<(u64, Mark)> = self.queue.ahead.iter().enumerate()
            .filter(|(at, ahead)| ahead.entry != 0 && !twice.contains(&ahead.entry) && (*at < QUEUE_SHOWN || waits.contains(&ahead.mark)))
            .map(|(_, ahead)| (ahead.entry, ahead.mark))
            .collect();
        for (entry, mark) in wanted {
            let pick = self.requests.of(mark).map(|request| request.pick).filter(|pick| Some(*pick) != playing);
            // A request that waits is shown by its pick, as in the list of them: one that came to
            // wait again (moved back among those queued by hand) takes it up.
            match (self.handles.get(&entry), pick) {
                (Some(handle), Some(pick)) if *handle != pick && waits.contains(&mark) => {
                    self.handles.insert(entry, pick);
                }
                (Some(_), _) => {}
                (None, pick) => if let Some(handle) = pick.or_else(|| self.draw().map(SongId::from_bytes)) {
                    self.handles.insert(entry, handle);
                },
            }
        }
    }

    /// The first stretch of the queue ahead as the guests are shown it, by handles. `by` is
    /// whose request an entry is while it waits, and none otherwise.
    fn ahead_shown(&self) -> shown::Ahead {
        let (shuffle, repeat, steer) = (self.queue.shuffle, self.queue.repeat, self.steer);
        if self.requests_only() {
            let queue = self.waiting().take(QUEUE_SHOWN).map(|request| Entry {
                entry: request.pick,
                title: Shown::new(&request.song.title),
                artist: Shown::new(request.song.artist_label()),
                by: Some(request.by),
            }).collect();
            return shown::Ahead { queue, more: 0, shuffle, repeat, steer };
        }
        let waits = self.waiting_marks();
        let mut queue = Vec::new();
        let mut past = 0u64;
        for ahead in &self.queue.ahead {
            match self.handles.get(&ahead.entry) {
                Some(handle) if queue.len() < QUEUE_SHOWN => queue.push(Entry {
                    entry: *handle,
                    title: Shown::new(&ahead.title),
                    artist: Shown::new(&ahead.artist),
                    by: self.requests.of(ahead.mark).filter(|request| waits.contains(&request.mark)).map(|request| request.by),
                }),
                _ => past += 1,
            }
        }
        shown::Ahead { queue, more: past + self.queue.more, shuffle, repeat, steer }
    }

    /// Whether the guests would be shown something else than they were last told.
    fn is_stale(&self) -> bool {
        let Some(run) = &self.run else { return false };
        let Some((face, measure, library, search)) = run.told.as_ref().filter(|_| !run.again && !run.asked) else { return true };
        let duration = self.queue.now.as_ref().map_or(0, |now| u64::from(now.song.duration) * 1_000);
        (*library, *search) != (self.library, self.index.is_some())
            || face.state == app::Playing::Playing && !measure.foretells(&self.measure, duration)
            || !self.face().is_some_and(|now| face.same(&now))
    }

    /// A picture goes once for a song, after the state that has the song in it.
    fn has_cover(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.cover.as_ref().is_some_and(|(song, _)| Some(*song) == self.number()) && self.state() == app::Playing::Playing)
    }

    fn view(&mut self, now: Time) -> Option<HostView> {
        let face = self.face()?;
        let (library, search) = (self.library, self.index.is_some());
        // A state that shows only what waits names nothing of the host's: a Clear on it takes none.
        let newest = if self.requests_only() { 0 } else { self.queue.newest };
        // The requests it shows, by their picks: for any shown for the first time, this is the first.
        let shown: Vec<SongId> = face.picks.iter().map(|pick| pick.pick).chain(face.ahead.queue.iter().map(|entry| entry.entry)).collect();
        let run = self.run.as_mut()?;
        run.revision = run.revision.saturating_add(1);
        run.again = false;
        // What a guest's Clear on this state is to take, for as long as one may come.
        run.newest.push_back((run.revision, newest));
        while run.newest.len() > NEWEST_KEPT {
            run.newest.pop_front();
        }
        run.told = Some((face.clone(), self.measure, library, search));
        run.pulse_at = now.saturating_add(PULSE_MS);
        let view = face.view(run.revision, library, search, &self.measure, now);
        self.requests.shown(&shown, view.revision);
        Some(view)
    }

    /// The state, as the server may have asked for it. Only one said as such, or with an attach, is
    /// that: the one in an answer to a change names no grant, and the server goes on waiting.
    fn state_asked_for(&mut self, now: Time) -> Option<HostView> {
        let view = self.view(now)?;
        self.run.as_mut()?.asked = false;
        Some(view)
    }

    fn say(&mut self, say: Say, now: Time) -> Option<FromHost> {
        let run = self.run.as_ref().map(|run| (run.id, run.proof, run.generation));
        Some(match say {
            Say::Prepare(ask) => FromHost::Prepare(app::Ask { ask }),
            Say::Read(ask) => FromHost::Read(app::Ask { ask }),
            Say::Start(ask, draft) => {
                // Nobody has joined, so nobody is credited and nothing waits.
                let face = Face::new(self.state(), &self.queue, self.number(), None, &self.measure, std::iter::empty(), |_| false, self.ahead_shown());
                FromHost::Start(app::Start { ask, draft, view: face.view(1, self.library, self.index.is_some(), &self.measure, now), record: self.recorded.then_some(NOTICE) })
            }
            Say::End(ask, run, record, last) => FromHost::End(app::EndRun { ask, run, record: record.map(|record| *record), last }),
            Say::Attach(ask) => {
                let (run, proof, _) = run?;
                FromHost::Attach(app::Attach { ask, run, proof, view: self.state_asked_for(now)? })
            }
            Say::Remove(ask, participant) => FromHost::Remove(app::Remove { ask, run: run?.0, participant }),
            Say::Replace(ask) => FromHost::Replace(app::Replace { ask, run: run?.0, generation: run?.2 }),
            Say::Applied(op, pick) => FromHost::Applied(app::Applied { run: run?.0, op, pick, view: self.view(now)? }),
            Say::Refused(op, why) => FromHost::Refused(app::Refused { run: run?.0, op, why, view: self.is_stale().then(|| self.view(now)).flatten() }),
            Say::Matches { query, library, found, .. } => FromHost::Matches(app::Matches { run: run?.0, query, library, found }),
        })
    }

    /// The host's own word: its state if that has changed, then the picture, then the pulse, and
    /// what is for the history when there is none of those.
    fn word(&mut self, now: Time) -> Option<FromHost> {
        if !self.is_up() {
            return None;
        }
        if self.is_stale() {
            let (run, grant) = self.run.as_ref().map(|run| (run.id, run.grant))?;
            return Some(FromHost::Publish(app::Publish { run, grant, view: self.state_asked_for(now)? }));
        }
        let cover = self.has_cover();
        let run = self.run.as_mut()?;
        if cover {
            return run.cover.take().map(|(song, pixels)| FromHost::Cover(app::Cover { run: run.id, song, pixels }));
        }
        // (The state is the sign of life that matters: a note never goes in its place.)
        if now < run.pulse_at {
            return self.notes.take(run.id).map(FromHost::Record);
        }
        run.pulse_at = now.saturating_add(PULSE_MS);
        Some(FromHost::Pulse(app::Pulse { run: run.id, grant: run.grant, revision: run.revision, clock: now }))
    }
}
