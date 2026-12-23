//! What the screens show of a Jam this person joins, is in, or was in: one view of everything,
//! made afresh by [`super::Joined::shown`], and every press they can make. Both apps paint from
//! it and decide nothing themselves. FROZEN for the apps on 23 Dec 2026: a change here is a
//! change to both.
//!
//! Every text is ready to show: one line, with nothing in it that turns the direction of what is
//! round it. Titles, artists and names were typed by strangers: show them as text and never as
//! markup, and never write them to a log. Nothing here shows them in `Debug`.
//!
//! Paint it as it stands. Nothing moves at a press (the position, a dragged row, shuffle): it
//! moves with the next view, and `working` says meanwhile what is on its way.
//!
//! What must be acted on once ([`Find::set`], [`Own::n`], [`Message::n`]) has a number that never
//! starts again from 0 while the machine lives, in a second Jam either. The last ones acted on are
//! kept beside the machine, for as long as it lives, never in a page.
//!
//! An `entry`, a `song` or a `handle` is kept for as long as the finger, drag or menu it belongs
//! to, never longer. The machine answers for one that has gone.

use super::super::Time;
use super::super::app::Repeat;
use super::super::ids::{Handle, SongId};
use std::fmt;
use std::sync::Arc;

/// Everything there is to show.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Shown {
    pub stage: Stage,
    /// The join page: what its two boxes hold and what is wrong with either.
    pub door: Door,
    /// There while, and only while, `stage` is [`Stage::In`].
    pub jam: Option<Jam>,
    /// There while, and only while, `stage` is [`Stage::Over`].
    pub ended: Option<Ended>,
    /// The last thing to say about what was pressed. It goes away by itself after nine seconds: the
    /// machine takes it away, in the call it asks for ([`super::Joined::due`]).
    pub message: Option<Message>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stage {
    /// In no Jam, and nothing on its way: the join page, whenever it is opened.
    #[default]
    Door,
    /// Join was pressed and there is no answer yet. The own music is not touched. "Cancel" and Back
    /// are [`Press::Leave`], which leads to [`Stage::Door`] with nothing said.
    Joining,
    /// In the Jam, through a lost line too: the player and the queue are the Jam's. It begins with
    /// the first view, when there is something to show and what guests may do is known. The own
    /// music is paused as this begins, and not before. Going to another page never leaves a Jam.
    In,
    /// Out of the Jam: the own player is back, still paused, and `ended` says why, on the Jam page
    /// until it is pressed away ([`Press::Dismiss`]) or Join is pressed again. (One who left goes
    /// straight to [`Stage::Door`], with "You left the Jam." as `message`.)
    Over,
}

// ----- Joining -------------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Default)]
pub struct Door {
    /// What the link box starts with when the page is opened: the last link, where joining again
    /// by it may work.
    pub link: String,
    /// What the name box starts with: the account's name, or the last one used here. Empty where
    /// that may not be a name in a Jam.
    pub name: String,
    /// Under the link box.
    pub link_wrong: Option<String>,
    /// Under the name box.
    pub name_wrong: Option<String>,
    /// Beside Join: what is wrong with neither.
    pub wrong: Option<String>,
    /// "Open in browser" stands beside `wrong`, and opens this address.
    pub browser: Option<String>,
}

/// How it ended, for somebody who was in.
#[derive(Clone, PartialEq, Eq)]
pub struct Ended {
    pub why: End,
    pub words: String,
    /// Joining again by the same link may work: `door` holds what to do it with.
    pub again: bool,
    /// "Open in browser" stands beside the words, and opens this address.
    pub browser: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The person pressed Leave, or the app did for them. Never in `ended`: see [`Stage::Over`].
    Left,
    Ended,
    LinkReplaced,
    /// It ended while this app was away: which of the two is not known.
    EndedOrReplaced,
    Removed,
    /// The place was let go while this app was away.
    PlaceGone,
    /// No way back for as long as a Jam can last.
    Lost,
    /// The server said something this app is too old, or too new, to read.
    Unreadable,
}

// ----- In the Jam ----------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct Jam {
    /// The one line that says there is a Jam: "In a Jam · 3 people here", "Reconnecting…" or
    /// "Waiting for the host…". The host is counted.
    pub strip: String,
    pub line: Line,
    /// The host lets guests choose what plays.
    pub steering: bool,
    /// What guests may do, as a sentence.
    pub rule: String,
    /// "You're in as …".
    pub me: Name,
    /// "Here now", the host first.
    pub people: Vec<Person>,
    /// None while nothing plays, and during a station.
    pub song: Option<Song>,
    /// What stands in the song's place where there is none.
    pub instead: String,
    pub controls: Controls,
    /// What plays next, in order: at most a hundred.
    pub queue: Vec<Row>,
    /// How many more come after these: "and N more after these".
    pub more: u64,
    /// Guests' songs among those more, in order. They have no place number and cannot be dragged.
    pub later: Vec<Row>,
    /// What was pressed and has no answer yet: "Skipping…". Empty when there is nothing.
    pub working: String,
    /// "2 of your 5 songs waiting.", or why no more can be added.
    pub room: String,
    pub find: Find,
    /// The last song pressed on one of the person's own pages ([`Press::Own`]).
    pub own: Option<Own>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    Steady,
    /// What is shown is the last there was: dim it. Nothing can be pressed but Leave.
    Reconnecting,
    /// The line is there and the host's player is not. Nothing can be pressed but Leave.
    HostAway,
}

/// A name in two parts: the number that tells one Sam from another must never be cut off with
/// the end of a long name.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Name {
    /// What may be cut short.
    pub start: String,
    /// " (2)", or nothing.
    pub number: String,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Person {
    /// "Host", with a look no name has, and "plays the music".
    Host,
    /// "You", with a look no name has, and the name.
    You(Name),
    Guest(Name),
}

/// Whose request a song is: "Picked by …".
#[derive(Clone, PartialEq, Eq)]
pub enum By {
    /// "You", with a look no name has.
    You,
    /// "Someone who left", with a look no name has.
    Gone,
    Guest(Name),
}

/// The song playing, or paused.
#[derive(Clone, PartialEq, Eq)]
pub struct Song {
    pub song: SongId,
    pub title: String,
    pub artist: String,
    /// Whose request it was. None: the host's own.
    pub by: Option<By>,
    /// 0: not known, and there is no seek bar.
    pub duration_ms: u64,
    pub position: Position,
    /// 64 by 64, three bytes a dot (red, green, blue), row by row. The same `Arc` until it
    /// changes. None: not come yet, or there is none.
    pub picture: Option<Arc<[u8]>>,
}

/// Where the song is. Kept so that the view is the same from one second to the next: the app
/// counts on by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Position {
    /// Where it was at `at`.
    pub ms: u64,
    /// By the clock the app hands to the machine.
    pub at: Time,
    /// It goes on from there. False while paused, and while the line is lost.
    pub runs: bool,
}

impl Position {
    /// Where it is now. Never past the end, where the length is known.
    pub fn now(&self, now: Time, duration_ms: u64) -> u64 {
        let on = if self.runs { now.saturating_sub(self.at) } else { 0 };
        self.ms.saturating_add(on).min(if duration_ms == 0 { u64::MAX } else { duration_ms })
    }
}

/// How a control stands. A `Grey` one that is pressed is still handed to the machine, which says
/// in `message` why it does nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Can {
    /// Not there at all.
    #[default]
    Hidden,
    Grey,
    Yes,
}

/// `play_pause`, `skip`, `back`, `shuffle`, `repeat` and `add` are never `Hidden`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Controls {
    /// The one Play / Pause button. A Play is [`Press::Play`] and a Pause [`Press::Pause`].
    pub play_pause: Can,
    /// Which of the two the button is: true, Pause. A song the host's player is still loading,
    /// after one that played, is not paused. During a station the server does not say
    /// whether it sounds, so that this is what the last answered press left it at; at first, Pause.
    pub sounding: bool,
    pub skip: Can,
    pub back: Can,
    /// `Grey`: the bar shows the position and cannot be moved. `Hidden`: no bar, for a station or
    /// a song whose length is not known.
    /// Without a `song` there is no bar either.
    pub seek: Can,
    pub shuffle: Can,
    pub shuffle_on: bool,
    pub repeat: Can,
    pub repeat_is: Repeat,
    /// "Clear queue", which asks first. `Hidden` with nothing in the queue.
    pub clear: Can,
    /// On every row: a tap plays it now, and Remove. On the rows of `queue` a drag moves it. (A row
    /// whose `take_back` is not `Hidden` shows Take back and no Remove.)
    pub rows: Can,
    /// "Add to queue", for a search result and for a song of one's own.
    pub add: Can,
    /// "Play next" and "Play now" for the same. (With this `Hidden` a tap on a result adds it.)
    pub next: Can,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Row {
    pub entry: SongId,
    pub title: String,
    pub artist: String,
    /// None: the host's own.
    pub by: Option<By>,
    /// "Take back", on one's own, in the place of Remove.
    pub take_back: Can,
    /// It is on its way out: "Taking back…".
    pub going: bool,
}

// ----- Finding a song ------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Default)]
pub struct Find {
    /// What the box holds, as typed.
    pub text: String,
    /// Rises when the machine itself puts `text` in the box. Write `text` into the box when the box
    /// is made, and after that only when this rises. What the person types comes back in `text`
    /// with this unchanged.
    pub set: u64,
    /// "Searching…", "No song like that here." and so on; empty when there is nothing to say.
    pub note: String,
    /// "Try again" stands beside the note: [`Press::SearchAgain`].
    pub again: bool,
    /// The last results, at most ten. They stay while the next are looked for.
    pub results: Vec<Found>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Found {
    pub handle: Handle,
    pub title: String,
    pub artist: String,
    pub stands: Stands,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stands {
    Ready,
    /// "Adding…". Nothing more of this row can be pressed until it is answered.
    Adding,
    /// "Added", until it has played or was taken back. A tap plays it now where that may be.
    Added,
}

/// What became of the last song pressed on the person's own pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Own {
    /// Rises with each.
    pub n: u64,
    pub is: Looked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Looked {
    /// It is being looked for in the host's library: `working` says "Searching…".
    Looking,
    /// Found and asked for, or refused: `message` and `working` say the rest.
    Settled,
    /// Open "Find a song", which holds the search and its nearest results; or, where the search was
    /// refused or the host too busy for it, says so and goes on there. Once for each `n`.
    OpenFind,
}

/// Something to say, once.
#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    /// Rises with each, so that the same words said twice are two.
    pub n: u64,
    pub words: String,
}

// ----- What the person presses ---------------------------------------------------------------

/// Every press there is. Only ever from a person: a sleep timer, a restored session or another
/// device's wish is none of these.
#[derive(Clone, PartialEq, Eq)]
pub enum Press {
    /// Join, with the two boxes as they stand.
    Join { link: String, name: String },
    /// Out of the Jam, or out of joining it. Also what the app says when the own music starts
    /// here (once it was seen to stop), on signing out, and when offline mode is switched on.
    Leave,
    /// `ended` was pressed away.
    Dismiss,

    Play,
    Pause,
    Skip,
    Back,
    /// On release of the bar. `song`: the one shown when the finger went down.
    Seek { song: SongId, to_ms: u64 },
    Shuffle(bool),
    Repeat(Repeat),

    /// Play this row now.
    Jump(SongId),
    /// Move this row behind `after`, or before everything ahead.
    Move { entry: SongId, after: Option<SongId> },
    Remove(SongId),
    TakeBack(SongId),
    /// The question was answered with yes.
    Clear,

    /// The search box holds this now, at every change of it.
    Type(String),
    /// The search key: look now.
    Search,
    SearchAgain,
    /// A tap on a search result: played now where guests steer, and added where not.
    Choose(Handle),
    /// From a result's buttons or its menu.
    Add(Handle, When),
    /// A song on one of the person's own pages.
    Own { title: String, artist: String, when: When },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// "Add to queue".
    Later,
    /// "Play next".
    Next,
    /// "Play now", and a plain tap on a song.
    Now,
}

// ----- What is never written down ------------------------------------------------------------

impl Name {
    pub fn whole(&self) -> String {
        format!("{}{}", self.start, self.number)
    }
}

macro_rules! unseen {
    ($($name:ident),+ $(,)?) => { $(
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(..)"))
            }
        }
    )+ };
}

unseen!(Door, Ended, Name, Person, By, Song, Row, Find, Found, Message, Press);

impl fmt::Debug for Jam {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Jam").field("line", &self.line).field("steering", &self.steering).field("controls", &self.controls).finish_non_exhaustive()
    }
}

impl fmt::Debug for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shown").field("stage", &self.stage).field("jam", &self.jam).field("ended", &self.ended.as_ref().map(|ended| ended.why)).finish_non_exhaustive()
    }
}
