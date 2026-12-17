//! What a Nexus peer frame is read as when it comes off the live line, before it reaches
//! the player.

/// A Nexus peer frame taken off the line. Build this from the Dispatch effect
/// at ingress before posting to the player. Decoding happens here so large
/// state and queue payloads arrive at the player as data.
pub struct MarkedPeer {
    pub(super) line: crate::nexus::client::LineId,
    pub(super) frame: crate::nexus::line::FromPeer,
    pub(super) decoded: PeerPayload,
}

impl MarkedPeer {
    pub fn carries_state_notice(&self) -> bool {
        matches!(self.decoded, PeerPayload::State(Some(_)))
    }

    pub fn carries_ordinary_state_notice(&self) -> bool {
        matches!(&self.decoded, PeerPayload::State(Some(state)) if !state.is_sound_notice())
    }
}

pub(super) enum PeerPayload {
    Ask(Option<(super::message::LiveAsk, u64, u64)>),
    Answer(Option<super::message::LiveAnswer>, Option<super::message::LiveState>),
    State(Option<super::message::LiveState>),
    Like(super::message::LikeHint),
    Playlist(super::message::PlaylistHint),
}

impl MarkedPeer {
    pub fn at_ingress(line: crate::nexus::client::LineId, frame: crate::nexus::line::FromPeer) -> Self {
        use crate::nexus::line::PeerKind;
        use super::message::{LikeHint, LiveAnswer, LiveAsk, LiveState, PlaylistHint};

        let decoded = match frame.kind {
            PeerKind::Ask => PeerPayload::Ask(LiveAsk::read_with_offer(&frame.payload)),
            PeerKind::Answer => {
                match LiveAnswer::read_with_state(&frame.payload) {
                    Some((result, state)) => PeerPayload::Answer(Some(result), state),
                    None => PeerPayload::Answer(None, LiveState::read(&frame.payload)),
                }
            }
            PeerKind::State if frame.number.is_none() => {
                if let Some(hint) = LikeHint::read(&frame.payload) {
                    PeerPayload::Like(hint)
                } else if let Some(hint) = PlaylistHint::read(&frame.payload) {
                    PeerPayload::Playlist(hint)
                } else {
                    PeerPayload::State(LiveState::read_notice(&frame.payload))
                }
            }
            PeerKind::State => PeerPayload::State(None),
        };
        Self { line, frame, decoded }
    }
}

impl std::fmt::Debug for MarkedPeer {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("MarkedPeer").field("line", &self.line).field("frame", &self.frame).finish()
    }
}
