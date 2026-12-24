//! What became of a call that has no answer to show.

use super::{Answer, Refusal, read_reply};
use crate::nexus::account::{self, NotAllowed, Receipt, Reply, Wait};
use crate::nexus::client::AppResult;
use serde::{Deserialize, Serialize};

/// Where the server is busy and does not say for how long.
const BUSY_MS: u64 = 1_000;

/// Why a call has no answer to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "trouble", rename_all = "snake_case")]
pub enum Trouble {
    /// Nobody waits for it any more: signed out, Offline, or a search that was left.
    Stopped,
    /// No answer came, or none that could be read: whether it was done is not known.
    NoAnswer,
    /// The server had no turn for it, and did nothing. Nothing is asked again sooner.
    Busy { wait_ms: u64 },
    Refused { reason: Refusal },
}

impl Trouble {
    /// What the app's own call came to, where that was no answer. None: there is one to read
    /// ([`outcome`]).
    pub fn of_call(result: AppResult) -> Option<Self> {
        Some(match result {
            AppResult::Checked => return None,
            AppResult::Stopped => Self::Stopped,
            // The server says nothing of requests: they are not set up there.
            AppResult::NotAvailable => Self::Refused { reason: Refusal::NotSetUp },
            _ => Self::NoAnswer,
        })
    }

    /// For a request that was to be taken off or tried again, and wherever else there is no
    /// better sentence. (A press has [`super::Note::not_asked`], the page [`super::Page`].)
    pub fn sentence(self) -> &'static str {
        match self {
            Self::Refused { reason } => reason.sentence(),
            Self::Busy { .. } => Refusal::Busy.sentence(),
            Self::Stopped | Self::NoAnswer => "Requests can't be reached right now. Try again in a moment.",
        }
    }

    /// Whether the same press may be sent again as it was, with its request id: nothing says
    /// that it was turned down.
    pub fn may_have_been_taken(self) -> bool {
        !matches!(self, Self::Refused { .. })
    }

    /// Whether trying again in a moment can help.
    pub fn may_pass(self) -> bool {
        match self {
            Self::Refused { reason } => matches!(reason, Refusal::Busy | Refusal::Unreachable | Refusal::LinkNotReached | Refusal::NotDealtWith),
            _ => true,
        }
    }
}

/// Reads what the server sent. `ours`: whether the receipt is of the account and the server
/// that was asked, neither changed since; an answer made for another is none.
pub fn outcome(status: u16, body: &[u8], ours: impl Fn(&Receipt) -> bool) -> Result<Answer, Trouble> {
    match read_reply(status, body).map_err(|_| Trouble::NoAnswer)? {
        Reply::Done { result: Answer::Refused { reason }, receipt } if ours(&receipt) => Err(Trouble::Refused { reason }),
        Reply::Done { result, receipt } if ours(&receipt) => Ok(result),
        Reply::RefusedWithReceipt(refused) if ours(refused.receipt()) => Err(refusal(refused.reason())),
        Reply::Done { .. } | Reply::RefusedWithReceipt(_) => Err(Trouble::Stopped),
        Reply::Refused(reason) => Err(refusal(&reason)),
    }
}

fn refusal(reason: &account::Refusal) -> Trouble {
    let busy = |wait: Option<&Wait>| Trouble::Busy { wait_ms: wait.map_or(BUSY_MS, |wait| wait.seconds() * 1_000) };
    match reason {
        account::Refusal::Busy { retry_after_seconds } => busy(retry_after_seconds.as_ref()),
        account::Refusal::TooManyTries(wait) => busy(Some(wait)),
        account::Refusal::NotAllowed(NotAllowed::Denied) => Trouble::Refused { reason: Refusal::SwitchedOff },
        account::Refusal::NotSignedIn(_) | account::Refusal::NotAllowed(NotAllowed::AccountOff | NotAllowed::NoSuchDevice) => Trouble::Stopped,
        account::Refusal::NotAllowed(_) | account::Refusal::Malformed | account::Refusal::NotDealtWith => Trouble::Refused { reason: Refusal::NotDealtWith },
    }
}

#[cfg(test)]
mod tests;
