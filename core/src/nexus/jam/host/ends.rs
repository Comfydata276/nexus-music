//! What ends a Jam, as the host's app sees it. The server has its own clocks and rules and says
//! `over`; this is what the app must not wait to be told.

use crate::nexus::jam::app::Ending;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The host pressed End.
    Pressed,
    SignedOut,
    /// Another account, another server, or this device taken off the account.
    AccountChanged,
    /// The server's data were put back.
    Restored,
    Quit,
    Offline,
    /// The host is in the car.
    Car,
    /// The account's judge has another device playing.
    OtherDevice,
    /// The line has been down for longer than there is to come back.
    LineGone,
    /// The server no longer offers Jams.
    NotOffered,
    /// The server said so.
    Told(Ending),

    // What happens in the course of a Jam, and ends none.
    LineDown,
    QueueReplaced,
    SongChanged,
    Paused,
    /// The queue ran out.
    RanOut,
    /// A song, or the music server, would not be had.
    MusicRefused,
    LibraryChanged,
    LinkReplaced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct End {
    pub why: Ending,
    /// Whether the server is told: at once if the line is there to tell it by, or on the next.
    /// Otherwise it knows, or finds out by the line.
    pub tell: bool,
}

pub fn ends(event: Event) -> Option<End> {
    let end = |why, tell| Some(End { why, tell });
    match event {
        Event::Pressed => end(Ending::Ended, true),
        Event::SignedOut | Event::AccountChanged => end(Ending::SignedOut, true),
        Event::Restored => end(Ending::Restored, false),
        Event::Quit | Event::Offline => end(Ending::Left, true),
        Event::Car => end(Ending::Car, true),
        Event::OtherDevice => end(Ending::OtherDevice, true),
        Event::LineGone | Event::NotOffered => end(Ending::HostLost, false),
        Event::Told(why) => end(why, false),
        Event::LineDown | Event::QueueReplaced | Event::SongChanged | Event::Paused | Event::RanOut | Event::MusicRefused | Event::LibraryChanged
        | Event::LinkReplaced => None,
    }
}
