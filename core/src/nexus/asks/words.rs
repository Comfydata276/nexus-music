//! The sentence under a request, the same in both apps.

use super::said::counted;
use super::{Row, State, WHO_DECIDES, What, Why, held};

impl Row {
    /// Whether this row's state and why allow trying again (asking again for what is not
    /// allowed, or cannot be told apart, would only end the same way).
    fn can_try_again(&self) -> bool {
        self.state.may_try_again() && !(self.state == State::Failed && matches!(self.why, Some(Why::NotAllowed | Why::Unclear)))
    }

    /// The one retry eligibility check for a row: on the Requests page, on cards and album
    /// pages, in the artist's count and in batches.
    pub fn retryable(&self) -> bool {
        self.may_try_again && self.can_try_again()
    }

    /// Fills in what may be done with it, from its state and why. (Asking again for what is
    /// not allowed, or cannot be told apart, would only end the same way.)
    ///
    /// A song with a file held for it waits for a check, whatever was known of it before: one
    /// that had failed may be looked for again, and the file is seen before its state is.
    pub fn with_buttons(mut self) -> Self {
        let goes_on = !matches!(self.state, State::Here | State::TakenBack);
        if goes_on && matches!(self.what, What::Song(_)) && !self.held.is_empty() {
            (self.state, self.why) = (State::Check, Some(Why::NeedsReview));
        }
        Self {
            may_take_back: self.state.may_take_back(),
            may_try_again: self.can_try_again(),
            may_decide: WHO_DECIDES.asker_may() && !self.held.is_empty() && goes_on,
            ..self
        }
    }

    /// When it came. (A server that does not say: when it was asked for.)
    pub fn came_ms(&self) -> u64 {
        self.arrived_ms.unwrap_or(self.asked_ms)
    }

    /// How it is with this request, in words for the person who made it.
    pub fn line(&self) -> String {
        // An album says how many; which they are, and why, is in the list of them.
        if let (What::Album(_), held @ 1..) = (&self.what, self.held.len()) {
            let check = format!("{} {} a check", counted(held, true), if held == 1 { "needs" } else { "need" });
            return match self.state {
                State::Check => format!("{check}. If nobody checks in three days, it's looked for again"),
                _ => format!("{}. {check}", self.line_without()),
            };
        }
        self.line_without()
    }

    fn line_without(&self) -> String {
        let songs = || format!("{} of {} here", self.here, self.of);
        let is_album = matches!(self.what, What::Album(_));
        // True also where Aurral could not get as far as a download, and of an album whose other
        // songs nobody had.
        let broke_off = || match is_album {
            false => "The download didn't come through".to_owned(),
            true if self.here > 0 => format!("{}. Not every download came through", songs()),
            true => "Not every download came through".to_owned(),
        };
        match (self.state, self.why) {
            (State::Asked, Some(Why::Unreachable)) => "Waiting for the server to pass it on".into(),
            (State::Asked, Some(Why::Interrupted)) => format!("{}. It's tried again by itself", broke_off()),
            (State::Asked, _) => "Asked for".into(),
            (State::Waiting, _) => "Looking for it".into(),
            (State::Coming, _) if is_album && self.of > 0 => format!("Downloading, {}", songs()),
            (State::Coming, _) => "Downloading".into(),
            (State::Check, _) => {
                let doubts = self.held.first().map(|held| held::said(&held.doubts)).filter(|said| !said.is_empty());
                let doubts = doubts.map(|said| format!(": {said}")).unwrap_or_default();
                format!("Found something that may not be it{doubts}. If nobody checks it in three days, it's looked for again")
            }
            (State::NotOut, _) => "Not released yet. It's looked for once it's out".into(),
            (State::Part, Some(Why::SourceFailed)) => format!("{}. The server has nowhere to download the rest from. Tell its admin", songs()),
            (State::Part | State::Failed, Some(Why::Interrupted)) => format!("{}. Try now, or it may be looked for again later", broke_off()),
            (State::Part, _) => format!("{}. The rest may be looked for again later", songs()),
            (State::Failed, Some(Why::SourceFailed)) => "The server has nowhere to download from. Tell its admin".into(),
            (State::Failed, Some(Why::NotAllowed)) => "You can't ask for this".into(),
            (State::Failed, Some(Why::Unclear)) if is_album => "This album can't be told apart from another. Ask for its songs one by one".into(),
            (State::Failed, Some(Why::Unclear)) => "This song can't be told apart from another".into(),
            (State::Failed, Some(Why::NotTaken)) => "The service that gets music couldn't take this just now. Nobody is looking for it until you try again".into(),
            (State::Failed, Some(Why::Gone)) => "The server lost track of it".into(),
            // Not that nobody had it: a file that was wrong, or could not be put away, ends the
            // same. And not that it surely looks again: Aurral's daily search passes over what is
            // not watched, or was cancelled there.
            (State::Failed, _) => "Couldn't get it. It may be looked for again later".into(),
            // (Not on which album: a song that was there already may be on another than was asked for.)
            (State::Here, _) => "In your library".into(),
            (State::TakenBack, _) => "Taken off the list".into(),
        }
    }
}
