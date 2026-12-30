//! What the host is told of the Jam: every sentence that is not a part of one app's own screens,
//! in one place, so that the PC and the phone say the same thing of the same event.
//!
//! One of them names the device it stands on ([`Here`]). A Jam says "this computer" of a PC, and
//! not "this PC" as linking does.

use super::panel::Panel;
use super::{Blocked, NotStarted};
use crate::link::words::Here;
use crate::nexus::jam::app::{Ending, Why};

/// Why Start is not to be had. `read`: there is a copy of the library here, whatever is in it.
pub fn blocked(why: Blocked, read: bool, here: Here) -> &'static str {
    match why {
        Blocked::NotOffered => "Your server doesn't offer Jams.",
        Blocked::SignedOut => "Sign in to start a Jam.",
        Blocked::Offline => "Offline mode is on. A Jam needs your server.",
        Blocked::Car => "Music is playing in the car.",
        Blocked::NoLine => "Waiting for the connection to your server.",
        Blocked::NoLibrary if read => "Your library is empty, so there's nothing to search. Add music first, then start a Jam.",
        Blocked::NoLibrary => "Your library isn't ready to search yet. Give it a moment.",
        Blocked::OtherDevice => match here {
            Here::Pc => "The music is on another device. Bring it to this computer first, then start the Jam.",
            Here::Phone => "The music is on another device. Bring it to this phone first, then start the Jam.",
        },
    }
}

/// Where a Start that came to nothing is said, in the panel. Empty: nothing is said, and what
/// was said there before goes.
pub fn not_started(why: NotStarted) -> &'static str {
    match why {
        NotStarted::NoAnswer => "Your server didn't answer, so no Jam was started. Try again.",
        NotStarted::Refused(Why::Busy) => "Your server has as many Jams as it can hold. Try again later.",
        NotStarted::Over(Ending::OtherDevice) => "The music moved to another device, so no Jam was started.",
        NotStarted::Over(Ending::Ended | Ending::Left | Ending::SignedOut) => "",
        NotStarted::Over(_) => "No Jam was started. Try again.",
        NotStarted::Refused(_) => "Your server couldn't start a Jam just now. Try again.",
    }
}

/// That the Jam is over. Nothing is said of an end the host asked for.
pub fn over(why: Ending) -> Option<&'static str> {
    Some(match why {
        Ending::Ended | Ending::Left | Ending::SignedOut => return None,
        Ending::OtherDevice => "Your Jam has ended: the music moved to another device.",
        Ending::Car => "Your Jam has ended: the music moved to the car.",
        Ending::Quiet => "Your Jam has ended: nothing had played for 15 minutes.",
        Ending::TwelveHours => "Your Jam has ended after 12 hours. You can start another.",
        Ending::HostLost => "Your Jam has ended: the connection to your server was lost.",
        Ending::Erased => "Your Jam has ended: your listening history was deleted, and this Jam’s with it.",
        _ => "Your Jam has ended.",
    })
}

/// What is left, in whole minutes, once it matters: of the quiet while it is quiet, and of the
/// twelve hours in their last half hour.
pub fn left(lasts: u64, quiet: Option<u64>) -> String {
    let minutes = |count: u64| if count == 1 { "1 minute".to_owned() } else { format!("{count} minutes") };
    match quiet {
        Some(left) => format!("Ends in {} if nothing plays.", minutes(left.max(1))),
        None if lasts <= 30 => format!("Ends in {}.", minutes(lasts.max(1))),
        None => String::new(),
    }
}

/// What stands where the song playing would, when none does.
pub fn state(panel: &Panel) -> &'static str {
    if panel.changing {
        "Changing music…"
    } else if panel.waiting {
        "Waiting for the first song"
    } else {
        ""
    }
}

// ----- Said once -----------------------------------------------------------------------------

/// The host cleared a request, and it plays.
pub const BEGUN: &str = "That song has already begun.";
/// A request was chosen that is in the queue no more.
pub const GONE: &str = "That song isn't in the queue any more.";
/// "Play first request" was pressed on one its guest has just taken back.
pub const TAKEN_BACK: &str = "That song was taken back just now.";
pub const INCOMPLETE: &str = "Jam history incomplete. The Jam and your music go on.";
pub const UNCONFIRMED: &str = "Your server didn't answer in time. Check the Jam panel for how things stand, and try again if you need to.";

// ----- Asked first ---------------------------------------------------------------------------

/// Something the host is asked before it is done: a title, what it means, and the button that
/// does it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Question {
    pub title: &'static str,
    pub message: &'static str,
    pub button: &'static str,
}

pub const END: Question = Question {
    title: "End this Jam?",
    message: "Everyone leaves it and the link stops working. Your music and your queue stay as they are.",
    button: "End Jam",
};
pub const REPLACE: Question = Question {
    title: "Replace the link?",
    message: "Everyone here now is sent out, and the old link stops working for good. Songs already asked for stay in your queue. Share the new link with the people you want back.",
    button: "Replace link",
};

/// Before the music is moved to another device, which ends the Jam. The message is [`moving`].
pub const MOVE: &str = "Move the music?";
pub const MOVE_AND_END: &str = "Move and end Jam";

/// `to`: the other device's name, or nothing if it has none.
pub fn moving(to: &str) -> String {
    let to = if to.is_empty() { "another device" } else { to };
    format!("Moving the music to {to} ends your Jam. Everyone leaves it and the link stops working.")
}
