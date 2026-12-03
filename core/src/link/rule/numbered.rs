//! One replay window for a sender place in the current recipient epoch.

use crate::nexus::{account::RequestId, line::{FromPeer, Nonce, Payload}};

#[derive(Debug, Default)]
pub(in crate::link) struct AskWindow(Option<Ask>);

#[derive(Debug)]
struct Ask {
    number: RequestId,
    nonce: Nonce,
    asked: Payload,
    answer: Option<Payload>,
}

pub(in crate::link) enum SeenAsk {
    New,
    Pending,
    Answer(Payload),
    OldOrDifferent,
}

impl AskWindow {
    /// Update the cached reply while retaining the request's replay fence.
    pub fn map_answer(&mut self, replace: impl FnOnce(&Payload) -> Option<Payload>) {
        if let Some(ask) = self.0.as_mut()
            && let Some(answer) = ask.answer.as_ref().and_then(replace)
        {
            ask.answer = Some(answer);
        }
    }

    pub fn see(&mut self, number: RequestId, frame: FromPeer) -> SeenAsk {
        if let Some(old) = self.0.as_ref() {
            if number.get() < old.number.get() {
                return SeenAsk::OldOrDifferent;
            }
            if number == old.number {
                if frame.nonce != old.nonce || frame.payload.bytes() != old.asked.bytes() {
                    return SeenAsk::OldOrDifferent;
                }
                return old.answer.clone().map_or(SeenAsk::Pending, SeenAsk::Answer);
            }
        }
        self.0 = Some(Ask { number, nonce: frame.nonce, asked: frame.payload, answer: None });
        SeenAsk::New
    }

    pub fn pending(&self, number: RequestId, nonce: Nonce) -> bool {
        self.0.as_ref().is_some_and(|ask| ask.number == number && ask.nonce == nonce && ask.answer.is_none())
    }

    pub fn answer(&mut self, number: RequestId, nonce: Nonce, answer: Payload) -> bool {
        if let Some(ask) = self.0.as_mut().filter(|ask| ask.number == number && ask.nonce == nonce && ask.answer.is_none()) {
            ask.answer = Some(answer);
            true
        } else {
            false
        }
    }
}
