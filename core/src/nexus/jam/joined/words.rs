//! Every word of joining a Jam, for both apps. Where the guest page
//! (`server/src/jam/page.html`) has a sentence for something it is this one, letter for letter;
//! what the page has no need of is under "The apps' own".

use super::shown::End;
use crate::nexus::jam::guest::{Outcome, State};

// ----- The page's ----------------------------------------------------------------------------

pub const YOUR_NAME: &str = "Your name";
pub const NAME_RULE: &str = "Up to 24 characters. Any name will do.";
pub const NAME_LONG: &str = "That name is too long. Use 24 characters or fewer.";
pub const NAME_NONE: &str = "Type a name first.";
pub const NAME_REFUSED: &str = "That name can't be used here. Pick another.";
pub const JOIN: &str = "Join";
pub const JOINING: &str = "Joining…";
pub const LEAVE: &str = "Leave";

pub const DEAD_LINK: &str = "This link no longer works. Ask the host for a new one.";
pub const FULL_JAM: &str = "This Jam is full. Try again when somebody has left.";
pub const BUSY: &str = "Too many people are joining. Try again in a minute.";
pub const LOST: &str = "The connection was lost. Join again.";

pub const RECONNECTING: &str = "Reconnecting…";
pub const CONNECTED: &str = "Connected again.";
pub const HOST_AWAY: &str = "Waiting for the host…";
pub const STATION: &str = "A station is playing: there is no queue to change.";

pub const NOT_ALLOWED: &str = "The host is choosing what plays. You can still add songs.";
pub const FAILED: &str = "That didn't go through. Try again.";
pub const CLEARS: &str = "The queue can be cleared twice a minute. Try again in a minute.";
pub const CLEARED: &str = "Queue cleared.";
pub const TRIED: &str = "The host's player is busy, and nothing was changed. Try again in a moment.";
pub const SONG_ENDED: &str = "That song has ended.";
pub const AWAY: &str = "The host is away. Try again when they're back.";
pub const CHANGED: &str = "The queue changed. Have another look.";
pub const SKIPPED: &str = "Already skipped.";
pub const SOMEBODY_FIRST: &str = "Somebody else was first.";

pub const FIND_A_SONG: &str = "Find a song";
pub const FIND_HINT: &str = "Title or artist";
pub const SEARCHING: &str = "Searching…";
pub const STILL_SEARCHING: &str = "Still searching…";
pub const SEARCH_LATER: &str = "That's a lot of searches. The next goes in a moment…";
pub const SEARCH_BUSY: &str = "The host's player is too busy to search just now.";
pub const SEARCH_NONE: &str = "No song like that here.";
pub const SEARCH_BLANK: &str = "Search for a title or an artist.";
pub const SEARCH_OFF: &str = "Nothing can be searched for just now.";
pub const SEARCH_LONG: &str = "Search for at most 64 characters.";
pub const TRY_AGAIN: &str = "Try again";
pub const ADD: &str = "Add";
pub const ADDING: &str = "Adding…";
pub const ADDED: &str = "Added";

pub const HERE_NOW: &str = "Here now";
pub const HOST: &str = "Host";
pub const HOST_DOES: &str = "plays the music";
pub const YOU: &str = "You";
pub const GONE: &str = "Someone who left";
pub const PICKED_BY: &str = "Picked by";
pub const TAKE_BACK: &str = "Take back";
pub const TAKING_BACK: &str = "Taking back…";
pub const PLAY_NOW: &str = "Play now";
pub const PLAY_NEXT: &str = "Play next";
pub const REMOVE: &str = "Remove";
pub const CLEAR_QUEUE: &str = "Clear queue";
pub const CLEAR_QUESTION: &str = "Clear the whole queue? Songs from everyone go.";

/// What stands where no song does.
pub fn instead(state: State) -> &'static str {
    match state {
        State::Waiting => "Waiting for the first song",
        State::Changing => "Changing music…",
        State::Radio => STATION,
        State::HostAway => HOST_AWAY,
        State::Playing => "",
    }
}

/// What became of a change, where that is a sentence of its own. (The rest say nothing, or name
/// a song.)
pub fn outcome(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::AlreadyWaiting => "That song is already waiting to play.",
        Outcome::Playing => "That song has already begun.",
        Outcome::Full => "The list is full. Try again when a song has played.",
        Outcome::FiveWaiting => "You have as many songs waiting as one person can.",
        Outcome::Gone => "That song isn't in the queue any more.",
        Outcome::NotAllowed => NOT_ALLOWED,
        Outcome::Radio => STATION,
        Outcome::Changed => CHANGED,
        Outcome::Cleared => CLEARED,
        Outcome::NotYours => "Only who asked for a song can take it back.",
        Outcome::HostAway => AWAY,
        Outcome::Unavailable => "That song can't be played just now, so it wasn't added. The list is up to date.",
        Outcome::SearchAgain => "Those results were too old. Here they are again: tap the song once more.",
        Outcome::Unknown => "The host's player didn't say whether that was done. Look at the list before you try again.",
        Outcome::Busy | Outcome::TooFast => TRIED,
        Outcome::Already => SOMEBODY_FIRST,
        Outcome::Added | Outcome::Withdrawn | Outcome::Moved | Outcome::Removed | Outcome::Skipped | Outcome::Done => "",
    }
}

pub fn ended(why: End) -> &'static str {
    match why {
        End::Left => "You left the Jam.",
        End::Ended => "The Jam has ended.",
        End::LinkReplaced => DEAD_LINK,
        End::EndedOrReplaced => "The Jam has ended, or its link was replaced.",
        End::Removed => "The host removed you from the Jam.",
        End::PlaceGone => "Your place in this Jam was let go while you were away. Join again.",
        End::Lost => LOST,
        End::Unreadable => NEEDS_NEWER,
    }
}

pub fn in_as(name: &str) -> String {
    format!("You're in as {name}.")
}

pub fn added(title: &str) -> String {
    format!("Added: {title}")
}

pub fn taken_back(title: &str) -> String {
    format!("Taken back: {title}")
}

pub fn more_after(more: u64) -> String {
    format!("and {more} more after these")
}

pub fn most_waiting(most: u64) -> String {
    format!("You have {most} songs waiting, the most at once. Take one back, or wait until one has played.")
}

pub fn list_full(most: usize) -> String {
    format!("The list is full: {most} songs are waiting. Wait until one has played.")
}

/// How many of one's own wait, and a word when everybody's are nearly too many.
pub fn room(mine: u64, most: u64, all: Option<(usize, usize)>) -> String {
    let mine = if mine > 0 { format!("{mine} of your {most} songs waiting.") } else { format!("You can have {most} songs waiting at once.") };
    match all {
        Some((all, list)) => format!("{mine} The list is nearly full: {all} of {list} songs."),
        None => mine,
    }
}

// ----- The apps' own -------------------------------------------------------------------------

pub const JOIN_A_JAM: &str = "Join a Jam";
pub const JAM_LINK: &str = "Jam link";
pub const PASTE: &str = "Paste";
pub const NOT_A_LINK: &str = "That isn't a Jam link.";
pub const WHERE_IT_PLAYS: &str = "The music plays on the host's computer. Yours pauses.";
/// Always said: only the page's own text says whether the host's server keeps one.
pub const MAY_BE_KEPT: &str = "The host's server may keep a history of the Jam: your name, and what you add or change.";
pub const IN_A_JAM: &str = "In a Jam";
pub const YOU_CHOOSE: &str = "You can choose what plays.";
pub const UP_NEXT: &str = "It's up next: it couldn't be started straight away.";
pub const NOT_FROM_THE_APP: &str = "This Jam can't be joined from the app.";
pub const NEEDS_NEWER: &str = "This Jam needs a newer Nexus Music. You can still join in a browser.";
pub const OPEN_IN_BROWSER: &str = "Open in browser";
pub const LEAVE_QUESTION: &str = "Leave the Jam and play here?";
pub const LEAVE_AND_PLAY: &str = "Leave and play";
pub const STAY: &str = "Stay";
pub const HOSTING: &str = "You're hosting a Jam. End it before you join another.";
pub const ONE_AT_A_TIME: &str = "Add songs to a Jam one at a time.";

/// `here`: the guests there are, as the view counts them. The host is one more.
pub fn strip(here: u64) -> String {
    format!("{IN_A_JAM} · {} people here", here.max(1) + 1)
}
