//! A person in somebody else's Jam, inside one of our own apps (`docs/JAMS.md`, "A guest in an
//! app"): what the guest page does, as one state machine for both apps. No socket, clock, player
//! or randomness here, and nothing on disk.
//!
//! What the screens show, and what can be pressed, is [`shown`]; every sentence is in [`words`].

pub mod shown;
pub mod words;

#[cfg(test)]
mod tests;
