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
pub mod history;
pub mod host;
pub mod ids;
pub mod joined;
pub mod life;
pub mod limits;
pub mod ops;
mod room;
pub mod search;
pub mod seat;
pub mod text;

pub use form::Upto;
pub use hall::{Effect, Hall, Reach, Who};

/// What a server that serves Jams says in its `hello`, and an app that can host one looks for.
/// Another word whenever what the two say to each other changes: each then passes over the word
/// of an older or a newer one, and shows nothing of Jams.
///
/// `jams3` (J6): guests steer the host's player, and what a guest steered is written in Jam
/// history under nine more words. Nothing new is stored for it: the words go in the table and
/// columns `jams2` made, and the store keeps its form.
pub const HAS_JAMS: &str = "jams3";
/// The words there have been before it.
#[cfg(test)]
pub(super) const HAD_JAMS: &[&str] = &["jams", "jams2"];
/// The app adds this header, with [`JAM_VALUE`], to the opening of its line. Only together
/// with `X-Nexus-Host: 1`.
pub const JAM_HEADER: &str = "X-Nexus-Jam";
pub const JAM_VALUE: &str = "1";

/// Milliseconds on the caller's clock, which only goes forward.
pub type Time = u64;

#[cfg(test)]
mod tests;
