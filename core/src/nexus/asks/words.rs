//! The sentence under a request, the same in both apps.

use super::{Row, State, What, Why};

impl Row {
    /// Fills in what may be done with it, from its state and why. (Asking again for what is
    /// not allowed, or cannot be told apart, would only end the same way.)
    pub fn with_buttons(self) -> Self {
        let pointless = self.state == State::Failed && matches!(self.why, Some(Why::NotAllowed | Why::Unclear));
        Self { may_take_back: self.state.may_take_back(), may_try_again: self.state.may_try_again() && !pointless, ..self }
    }

    /// When it came. (A server that does not say: when it was asked for.)
    pub fn came_ms(&self) -> u64 {
        self.arrived_ms.unwrap_or(self.asked_ms)
    }

    /// How it is with this request, in words for the person who made it.
    pub fn line(&self) -> String {
        let songs = || format!("{} of {} here", self.here, self.of);
        let is_album = matches!(self.what, What::Album(_));
        match (self.state, self.why) {
            (State::Asked, Some(Why::Unreachable)) => "Waiting for the server to pass it on".into(),
            (State::Asked, _) => "Asked for".into(),
            (State::Waiting, _) => "Looking for it".into(),
            (State::Coming, _) if is_album && self.of > 0 => format!("Downloading, {}", songs()),
            (State::Coming, _) => "Downloading".into(),
            (State::Check, _) => "Found something that may not be it. If nobody checks it in three days, it's looked for again".into(),
            (State::NotOut, _) => "Not released yet. It's looked for once it's out".into(),
            (State::Part, Some(Why::SourceFailed)) => format!("{}. The server has nowhere to download the rest from. Tell its admin", songs()),
            (State::Part, _) => format!("{}. The rest is looked for again every day", songs()),
            (State::Failed, Some(Why::SourceFailed)) => "The server has nowhere to download from. Tell its admin".into(),
            (State::Failed, Some(Why::NotAllowed)) => "You can't ask for this".into(),
            (State::Failed, Some(Why::Unclear)) if is_album => "This album can't be told apart from another. Ask for its songs one by one".into(),
            (State::Failed, Some(Why::Unclear)) => "This song can't be told apart from another".into(),
            (State::Failed, Some(Why::NotTaken)) => "The service that gets music couldn't take this just now. Nobody is looking for it until you try again".into(),
            (State::Failed, Some(Why::Gone)) => "The server lost track of it".into(),
            (State::Failed, _) => "Nobody had it. It's looked for again every day".into(),
            (State::Here, _) => match &self.what {
                What::Song(song) => song.album.as_ref().map_or_else(|| "In your library".into(), |album| format!("In your library, on \u{201c}{}\u{201d}", album.as_str())),
                What::Album(_) => "In your library".into(),
            },
            (State::TakenBack, _) => "Taken off the list".into(),
        }
    }
}
