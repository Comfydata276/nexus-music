//! Jams, release 1 (`docs/JAMS.md`): one device plays, friends nearby join by a link and add
//! songs. Every rule the server and the hosting app decide by, as pure functions of what
//! happened: the caller hands in the time (milliseconds that only go forward, through sleep
//! too) and random bytes ([`Reach`]), and does what the [`Effect`]s say. No socket, clock,
//! disk or randomness here.
//!
//! Nothing here that names a person, a song, a search or a link shows itself in `Debug`.

#[macro_use]
mod form;
pub mod app;
pub mod guest;
pub mod hall;
/// For the Windows slice (J2), and empty until then: the host player's own rules. Occurrences
/// mapped to queue entries, the silent waiting list, the carry of waiting picks across a
/// replaced queue, and the checks at Apply. The messages they need are in [`app`].
pub mod host {}
pub mod ids;
pub mod life;
pub mod limits;
pub mod ops;
mod room;
pub mod search;
pub mod seat;
pub mod text;

pub use form::Upto;
pub use hall::{Effect, Hall, Reach, Who};

/// What a server that serves Jams says in its `hello`.
pub const HAS_JAMS: &str = "jams";
/// The app adds this header, with [`JAM_VALUE`], to the opening of its line. Only together
/// with `X-Nexus-Host: 1`.
pub const JAM_HEADER: &str = "X-Nexus-Jam";
pub const JAM_VALUE: &str = "1";

/// Milliseconds on the caller's clock, which only goes forward.
pub type Time = u64;

#[cfg(test)]
mod tests;
