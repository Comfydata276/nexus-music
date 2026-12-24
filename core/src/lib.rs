//! The parts of Nexus Music that every app on an account must do identically.
//!
//! The Windows app is built on this, and the Android app will be: a rule that lives here is
//! written once and gives both the same answer. So nothing here draws anything, keeps a
//! file, starts a thread or opens a connection; whatever it needs from the world, the app
//! hands it.

#![forbid(unsafe_code)]

pub mod address;
pub mod asked;
pub mod bulk;
pub mod chosen;
pub mod cover;
pub mod discover;
pub mod gate;
pub mod handover;
pub mod holdings;
pub mod http;
pub mod ids;
pub mod library;
pub mod levelling;
pub mod lidarr;
pub mod likes;
pub mod link;
pub mod listenbrainz;
pub mod model;
pub mod moving;
pub mod musicbrainz;
pub mod nexus;
pub mod notes;
pub mod offer;
pub mod origin;
pub mod own_lists;
pub mod playlists;
pub mod queue;
pub mod queue_keys;
pub mod record;
pub mod redirect;
pub mod renamed;
pub mod requests;
pub mod search;
pub mod step;
pub mod sync;
pub mod text;
pub mod time;
pub mod title_bar;
pub mod update;
pub mod ways;
pub mod whole;
