//! December content stays local to one page and out of saved data.
use nexus_core::nexus::events::{december::ViewState, lookback::Lookback};
use super::PageData;
use crate::{search::Library, subsonic::Playlist};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Content;

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn project(
    _answer: Option<&Lookback>, _state: ViewState, _library: Option<&Library>, _playlists: &[Playlist],
) -> PageData {
    PageData { local: true, ..Default::default() }
}
