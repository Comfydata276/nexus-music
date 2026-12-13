//! What the server sees of a hosting device, and what that does to its run. The judge
//! decides the seat; this only reads its decision.

use super::Time;
use super::app::{Ending, Playing};
use crate::nexus::account::{DeviceId, SessionId};
use crate::nexus::line::{Act, PlaceId};

/// The judge's seat, as much as a Jam needs of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seat {
    pub device: DeviceId,
    pub act: Act,
    pub away: bool,
    pub sounding: bool,
    pub car: bool,
    pub quiet_since: Option<Time>,
}

/// One thing that happened to an account's lines, in the order it happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fact {
    /// The seat is now this.
    Seat(Option<Seat>),
    /// A line closed. `grace`: for a reason, and heard from lately enough, that its device may
    /// come back.
    Closed { device: DeviceId, place: PlaceId, grace: bool },
    /// The device said it is closing its line on purpose.
    Leaving(DeviceId),
    /// The device said it is in the car.
    Car(DeviceId),
    /// The session a run was started in has ended, or its account is off.
    SignedOut(SessionId),
    /// The server's data was put back, or too much happened to follow.
    Restored,
}

/// What the host may do now: a number that rises whenever its line, seat or activation
/// changes, and whether it has published under that number.
#[derive(Debug, Clone)]
pub struct Grant {
    pub device: DeviceId,
    pub session: SessionId,
    pub place: PlaceId,
    number: u64,
    seat: Option<Act>,
    proved: bool,
}

/// What a fact does to a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    Nothing,
    /// Work bound to the old grant is stale, and the host must publish afresh.
    Grant,
    LineLost,
    Over(Ending),
}

impl Grant {
    pub fn new(device: DeviceId, session: SessionId, place: PlaceId, seat: Option<Seat>) -> Self {
        Self { device, session, place, number: 1, seat: Self::ours(device, seat), proved: true }
    }

    fn ours(device: DeviceId, seat: Option<Seat>) -> Option<Act> {
        seat.filter(|seat| seat.device == device && !seat.away).map(|seat| seat.act)
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    fn rise(&mut self) {
        self.number += 1;
        self.proved = false;
    }

    /// The host is back on a new line.
    pub fn attach(&mut self, place: PlaceId, seat: Option<Seat>) {
        self.place = place;
        self.seat = Self::ours(self.device, seat);
        self.rise();
    }

    /// The host published, or pulsed, under this number.
    pub fn prove(&mut self, number: u64) {
        self.proved |= number == self.number;
    }

    /// Whether what the host last said it is doing may be shown and changed: proved since the
    /// last change, and, if it plays, with the seat its own.
    pub fn holds(&self, playing: Playing) -> bool {
        self.proved && match playing {
            Playing::Waiting => true,
            Playing::Playing | Playing::Radio => self.seat.is_some(),
            Playing::Changing => false,
        }
    }

    pub fn happened(&mut self, fact: Fact) -> Moved {
        match fact {
            Fact::Seat(Some(seat)) if seat.device != self.device => Moved::Over(Ending::OtherDevice),
            Fact::Seat(Some(seat)) if seat.car => Moved::Over(Ending::Car),
            Fact::Seat(seat) => {
                let ours = Self::ours(self.device, seat);
                if ours == self.seat {
                    return Moved::Nothing;
                }
                self.seat = ours;
                self.rise();
                Moved::Grant
            }
            Fact::Closed { device, place, grace } if device == self.device && place == self.place => {
                if grace { Moved::LineLost } else { Moved::Over(Ending::HostLost) }
            }
            Fact::Leaving(device) if device == self.device => Moved::Over(Ending::Left),
            Fact::Car(device) if device == self.device => Moved::Over(Ending::Car),
            Fact::SignedOut(session) if session == self.session => Moved::Over(Ending::SignedOut),
            Fact::Restored => Moved::Over(Ending::Restored),
            _ => Moved::Nothing,
        }
    }
}
