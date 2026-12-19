//! Resolve covers and actions on the worker. Keep December out of the serialised page.
use nexus_core::nexus::events::{
    december::{self, Block, DecemberView, RowTarget, TargetKind, ViewState},
    lookback::Lookback,
};
use super::{PageData, stats::Sources};
use crate::{search::Library, subsonic::Playlist};

#[derive(Clone, PartialEq)]
pub(crate) struct Content {
    pub view: DecemberView,
    // A match with an empty cover still has an action. Never use a title as a lookup key.
    links: Vec<(RowTarget, String)>,
}

impl std::fmt::Debug for Content {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("December(..)")
    }
}

impl Content {
    pub fn art(&self, target: &RowTarget) -> Option<&str> {
        self.links.iter().find(|(key, _)| key == target).map(|(_, art)| art.as_str())
    }
}

// The route and live selection follow S5C. Until then only fixtures supply answers.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn project(
    answer: Option<&Lookback>, state: ViewState, library: Option<&Library>, playlists: &[Playlist],
) -> PageData {
    // Loading and failure can arrive alongside a retained answer. Avoid scanning the library.
    let sources = if state.phase == december::ViewPhase::Ready {
        Sources { library, playlists }
    } else {
        Sources { library: None, playlists: &[] }
    };
    let view = sources.with_candidates(|candidates| december::view(answer, candidates, state));
    let mut links = Vec::new();
    for block in &view.blocks {
        let Block::List(list) = block else { continue };
        for target in list.rows.iter().filter_map(|row| row.target.as_ref()) {
            let id = target.id.as_str();
            let cover = match target.kind {
                TargetKind::Song => sources.song(id).map(|s| s.cover_art.as_str()),
                TargetKind::Album => sources.album_cover(Some(id)),
                TargetKind::Artist => sources.artist_cover(Some(id)),
                TargetKind::Playlist => sources.playlist_cover(Some(id)),
                // As on Your stats, the recorded genre itself is the route key.
                TargetKind::Genre => Some(""),
            };
            if let Some(cover) = cover {
                links.push((target.clone(), cover.to_owned()));
            }
        }
    }
    PageData { local: true, december: Some(Box::new(Content { view, links })), ..Default::default() }
}
