//! Transient state of one submitted search. Filter changes project this same
//! result, including the empty slots, without asking the services again.

use super::*;
use nexus_core::requests::SearchUpdate;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct OutsideSearch {
    pub done: bool,
    pub marks_ready: bool,
    requested: HashSet<String>,
    // A change confirmed on this window after the history read started wins.
    changes: HashMap<String, bool>,
}

pub(super) fn begin_outside(page: &mut PageData, number: u64) {
    page.local = true;
    page.request_connection = number;
    page.outside_search = Some(OutsideSearch::default());
    // A single empty state, in the fixed status area below the local results.
    page.empty.clear();
    page.offers_title = "Not in your library".into();
    page.offers_note = "Looking for songs, artists and albums beyond your library…".into();
}

pub(super) fn search_update(base: &PageData, stage: &SearchUpdate, done: bool) -> PageData {
    let mut page = with_outside(base, &stage.outside);
    let mut state = OutsideSearch { done, marks_ready: stage.marks_ready, ..Default::default() };
    state.requested.extend(stage.outside.albums.iter().filter(|a| a.requested).map(|a| a.album.clone()));
    state.requested.extend(page.offers.iter().filter(|s| s.requested).map(|s| s.album.clone()));
    page.outside_search = Some(state);
    page
}

impl super::Searches {
    /// End this fetch before touching the page. Its worker may still be
    /// blocked, and both an answer and a retry can be in the UI queue.
    pub(crate) fn expire(&mut self, key: &str, generation: u64, shown: Option<&PageData>) -> Option<PageData> {
        let visible = self.wanted(generation, key);
        self.finished(key, generation);
        if !visible {
            return None;
        }
        let mut page = shown?.clone();
        let state = page.outside_search.as_mut()?;
        if state.done {
            return None;
        }
        state.done = true;
        state.marks_ready = false;
        page.offers_retry = true;
        page.offers_note = "The search couldn't finish. Try again.".into();
        Some(page)
    }
}

impl PageData {
    pub(crate) fn search_session_current(&self) -> bool {
        self.outside_search.is_none() || crate::requests::current().is_some_and(|connection| {
            connection.server().is_some_and(|(_, _, number)| number == self.request_connection)
        })
    }

    pub(crate) fn can_request(&self, album: &str) -> bool {
        self.outside_search.as_ref().is_none_or(|state| state.marks_ready && !state.requested.contains(album))
    }

    pub(crate) fn requested(&self, album: &str) -> bool {
        self.outside_search.as_ref().is_some_and(|state| state.marks_ready && state.requested.contains(album))
    }
}

impl OutsideSearch {
    pub(super) fn changed(&mut self, album: &str, requested: bool) {
        self.changes.insert(album.into(), requested);
        if requested {
            self.requested.insert(album.into());
        } else {
            self.requested.remove(album);
        }
    }
}

pub(crate) fn carry_search_changes(page: &mut PageData, previous: &PageData) {
    let Some(old) = &previous.outside_search else { return };
    if page.request_connection != previous.request_connection || page.context != previous.context || old.done {
        return;
    }
    for (album, requested) in &old.changes {
        let card = previous.tail.iter().flat_map(|s| &s.cards).find(|c| c.kind == Kind::Request && &c.id == album);
        mark_search_album(page, album, *requested, card.map(|c| c.subtitle.as_str()));
    }
}

/// The two shelves share a fixed height in All. An individual tab has just
/// one kind, so its grid can grow downwards as items are appended.
pub(super) fn reserve(page: &mut PageData, filter: usize) {
    if page.outside_search.is_none() {
        return;
    }
    if filter == 4 {
        page.outside_search = None;
        page.offers_title.clear();
        page.offers_note.clear();
        page.offers_retry = false;
        return;
    }
    page.empty.clear();
    let mut shelves = std::mem::take(&mut page.tail);
    for kind in [2, 3] {
        if filter != 0 && filter != kind {
            continue;
        }
        let title = SEARCH_FILTERS[kind];
        let mut shelf = shelves.iter().position(|s| s.title == title).map(|index| shelves.remove(index))
            .unwrap_or_else(|| ShelfData { title: title.into(), ..Default::default() });
        shelf.wrap = filter != 0;
        if filter == 0 && shelf.cards.len() > 2 {
            shelf.route = format!("filter:{kind}");
        }
        page.tail.push(shelf);
    }
}

/// Every old item is an anchor. If its identity still occupies its slot, the
/// fixed geometry lets the live scroll view keep even a fractional wheel offset.
/// This also guards against treating a different query or filter as an update.
pub(crate) fn same_search_slots(old: &PageData, new: &PageData) -> bool {
    if old.outside_search.is_none() || new.outside_search.is_none() || old.context != new.context
        || old.request_connection != new.request_connection || old.tail.len() != new.tail.len()
        || old.songs != new.songs || old.lead != new.lead || old.shelves != new.shelves
        || old.offers.len() > new.offers.len() {
        return false;
    }
    old.offers.iter().zip(&new.offers).all(|(a, b)| a.album == b.album && a.title == b.title && a.artist == b.artist)
        && old.tail.iter().zip(&new.tail).all(|(a, b)| a.title == b.title && a.wrap == b.wrap && a.cards.len() <= b.cards.len()
            && a.cards.iter().zip(&b.cards).all(|(x, y)| x.kind == y.kind && x.id == y.id))
}
