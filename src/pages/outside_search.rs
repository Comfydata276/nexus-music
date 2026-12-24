//! One submitted search, from its first drawing to its answer. A chip shows another view of
//! the same answer, without asking again.

use super::*;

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
        let found = page.beyond.as_mut()?;
        if found.done {
            return None;
        }
        found.done = true;
        page.offers_retry = true;
        page.in_vain = Some(beyond::InVain(Some(nexus_core::nexus::asks::Trouble::NoAnswer)));
        page.offers_note = nexus_core::nexus::asks::under(Err(nexus_core::nexus::asks::Trouble::NoAnswer), &crate::asks::Here::of(None), |_| false).words.into();
        Some(page)
    }
}

impl PageData {
    /// What it shows from beyond the library was found under the connection there is now.
    pub(crate) fn search_session_current(&self) -> bool {
        self.beyond.as_ref().is_none_or(|found| crate::requests::current().is_some_and(|connection| connection.number == found.connection))
    }

    /// A card with the button it has now.
    pub(crate) fn card_ui(&self, card: &CardData) -> ui::Card {
        let mut shown = card.to_ui();
        if card.kind == Kind::Request && let Some(found) = &self.beyond {
            shown.offered = beyond::button(found.mark(&card.id));
            shown.part = found.album(&card.id).is_some_and(|album| album.in_part().is_some());
        }
        shown
    }
}

/// The part from beyond the library as one chip shows it.
pub(super) fn narrow(page: &mut PageData, filter: usize) {
    if !page.beyond.as_ref().is_some_and(|found| found.of_search()) {
        return;
    }
    if filter == 4 {
        // Nobody else's playlists are looked for.
        page.beyond = None;
        page.offers_title.clear();
        page.offers_note.clear();
        page.offers_retry = false;
        return;
    }
    // Said once, below: nothing here may yet be something there.
    if !page.offers_title.is_empty() {
        page.empty.clear();
    }
}

/// Every old item is an anchor. If its identity still occupies its slot, the
/// fixed geometry lets the live scroll view keep even a fractional wheel offset.
/// This also guards against treating a different query or filter as an update.
pub(crate) fn same_search_slots(old: &PageData, new: &PageData) -> bool {
    let search = |page: &PageData| page.beyond.as_ref().is_some_and(|found| found.of_search());
    if !search(old) || !search(new) || old.context != new.context
        || old.request_connection != new.request_connection || old.tail.len() != new.tail.len()
        || old.songs != new.songs || old.lead != new.lead || old.shelves != new.shelves
        || old.offers.len() > new.offers.len() {
        return false;
    }
    old.offers.iter().zip(&new.offers).all(|(a, b)| a.what == b.what)
        && old.tail.iter().zip(&new.tail).all(|(a, b)| a.title == b.title && a.wrap == b.wrap && a.cards.len() <= b.cards.len()
            && a.cards.iter().zip(&b.cards).all(|(x, y)| x.kind == y.kind && x.id == y.id))
}
