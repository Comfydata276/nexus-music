use super::{Press, View};
use crate::link::{command::Command, device::LivePeer, message::{Against, LiveAsk}};
use serde::{Deserialize, Serialize};

/// Immutable presentation and the exact state that queue rows or controls saw.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RemoteView {
    pub peer: LivePeer,
    pub against: Against,
    pub can_set_volume: bool,
    pub stale: bool,
    /// The other device was heard sounding on the current line.
    pub confirmed_playing: bool,
    /// The controls include a request that a later state can confirm or correct.
    pub pending: bool,
    pub player: View,
}

impl RemoteView {
    /// A row press continues to quote this view's queue number even if the
    /// app obtains a newer view before it handles the press.
    pub fn ask(&self, press: Press) -> Option<LiveAsk> {
        if self.stale || matches!(press, Press::Volume(_)) && !self.can_set_volume {
            return None;
        }
        Some(LiveAsk::Do { command: press.command(&self.player)?, against: self.against })
    }

    pub(in crate::link) fn projects(command: &Command) -> bool {
        matches!(command, Command::Play | Command::Pause | Command::Seek { .. } | Command::Volume { .. })
    }

    /// Project control positions and play/pause without claiming audible playback.
    pub fn project(&mut self, command: &Command, now_ms: u64) {
        if Self::projects(command) {
            self.pending = true;
            self.player.at_once(command, now_ms);
        }
    }
}

/// Use the authenticated caller classification for each media session event.
/// MayPlay is reserved for an identified local person's missed start path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneOrigin {
    App,
    Notification,
    System,
    Headset,
    AuthorizedController,
    ColdReceiver,
    OwnDevice,
    HostedJamGuest,
    Untrusted,
    LocalMayPlay,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneInput {
    Control(Press),
    /// A chosen song/list, voice selection, empty play or a pressed resume card.
    Start,
    /// Service resumption discovery without a person requesting playback.
    ResumeProbe,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneAction {
    Existing,
    Remote(Press),
    RemoteStart,
    TakeOver,
    Ignore,
    TakeOverAndCountFallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PhoneDecision {
    origin: PhoneOrigin,
    action: PhoneAction,
}

impl PhoneDecision {
    pub fn origin(self) -> PhoneOrigin {
        self.origin
    }

    pub fn action(self) -> PhoneAction {
        self.action
    }
}

/// The player's presentation snapshot for system callbacks. A remote press
/// remains remote even if delivery fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PhoneRouting {
    steering: bool,
    friend_jam: bool,
    displayed_playing: bool,
}

impl PhoneRouting {
    pub(in crate::link) fn new(steering: bool, friend_jam: bool, displayed_playing: bool) -> Self {
        Self { steering, friend_jam, displayed_playing }
    }

    pub fn steering(self) -> bool {
        self.steering
    }

    pub fn displayed_playing(self) -> bool {
        self.displayed_playing
    }

    pub fn decide(self, origin: PhoneOrigin, input: PhoneInput) -> PhoneDecision {
        use PhoneAction::*;
        use PhoneInput::*;
        use PhoneOrigin::*;

        let action = match (origin, input) {
            _ if self.friend_jam || !self.steering => Existing,
            (Untrusted, _) | (_, ResumeProbe) => Ignore,
            (ColdReceiver, _) => Existing,
            (OwnDevice | HostedJamGuest, _) => Ignore,
            (LocalMayPlay, Start | Control(Press::Play(true) | Press::Toggle)) => TakeOverAndCountFallback,
            (LocalMayPlay, _) => Ignore,
            (App, Control(press)) => Remote(press),
            (App, Start) => RemoteStart,
            (Notification | System | Headset | AuthorizedController, Start) => TakeOver,
            (Notification | System | Headset | AuthorizedController, Control(press)) => match press {
                Press::Play(true) => TakeOver,
                Press::Toggle if !self.displayed_playing => TakeOver,
                Press::Next | Press::Previous => Remote(press),
                _ => Ignore,
            },
        };
        PhoneDecision { origin, action }
    }
}
