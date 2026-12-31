//! One optional lookup per edit. The popup hands its lookup to Enter.
//! Only the projected rows go to the window. The ordinary search and
//! Requests keep their own unmodified copy, including in the page cache.
use super::*;
use crate::app_nexus_calls::{self, Context};
use nexus_core::nexus::lyrics::{self, Answer};
use nexus_core::search::lyrics::{Source, View, merge};
use std::sync::{Arc, LazyLock, atomic::{AtomicBool, Ordering}};

const QUIET: Duration = Duration::from_millis(250);
const LIMIT: Duration = Duration::from_millis(lyrics::WITHIN_MS);
static WORKER: LazyLock<Pool> = LazyLock::new(|| Pool::new("lyric-search", 1, true));

/// (Also of a copy that is not the library as it is now, read while music was coming in: a hit it
/// does not have is left out by itself.)
fn eligible(index: &crate::search::Index, words: &str) -> bool {
    index.recordings > 0 && lyrics::query_words(words).is_some()
}

/// Every song here goes by its recording: the index names one of its copies, and the page or the
/// library may show another.
struct Matches {
    answer: Answer,
    songs: HashMap<String, Song>,
}

impl Matches {
    // Resolve on the worker, keeping only the few songs named by the answer.
    fn resolve(library: &crate::search::Library, mut answer: Answer) -> Self {
        for hit in &mut answer.hits {
            hit.id = crate::ids::recording(&hit.id).into_owned();
        }
        let wanted: HashSet<_> = answer.hits.iter().map(|hit| hit.id.as_str()).collect();
        let found = library.songs.iter().filter(|s| wanted.contains(&*crate::ids::recording(&s.id))).collect();
        let songs = crate::ids::one_of_each(found, |s: &&Song| &s.id).into_iter()
            .map(|s| {
                let mut song = s.clone();
                song.starred = crate::search::is_liked(s).then(|| s.starred.clone().unwrap_or_default());
                (crate::ids::recording(&s.id).into_owned(), song)
            }).collect();
        Self { answer, songs }
    }

    fn project(&self, whole: &PageData, shown: &mut PageData, filter: usize) {
        let view = match filter {
            0 => View::All,
            1 => View::Songs,
            _ => return,
        };
        let listed: Vec<_> = whole.songs.iter().map(|s| crate::ids::recording(&s.id)).collect();
        let rows = |view| merge(view, listed.iter().map(|id| &**id), &self.answer.hits, |id| self.songs.contains_key(id));
        let chosen = rows(view);
        if filter == 0 && rows(View::Songs).len() > chosen.len() {
            shown.tracks_route = "filter:1".into();
        }
        let by_id: HashMap<_, _> = listed.iter().map(|id| &**id).zip(&whole.songs).rev().collect();
        shown.songs = chosen.into_iter().map(|row| {
            let song = if matches!(row.source, Source::Lyrics(_)) { &self.songs[row.id] } else { by_id[row.id] };
            if let Source::Both(line) | Source::Lyrics(line) = row.source {
                shown.lyric_matches.insert(song.id.clone(), line.unwrap_or_default().to_owned());
            }
            song.clone()
        }).collect();
        if !shown.songs.is_empty() {
            shown.empty.clear();
        }
    }

    fn preview(&self, ctl: &Controller, places: usize) {
        let search = ctl.ui.global::<ui::Search>();
        let items = search.get_items();
        let Some(rows) = items.as_any().downcast_ref::<VecModel<ui::Suggestion>>() else { return };
        let mut list = ctl.suggestions.borrow_mut();
        let spare = places.saturating_sub(list.len());
        let ids: Vec<_> = list.iter().filter_map(|s| match s { Suggestion::Song(song) => Some(crate::ids::recording(&song.id).into_owned()), _ => None }).collect();
        let mut extra = Vec::new();
        for row in merge(View::Preview { spare }, ids.iter().map(String::as_str), &self.answer.hits, |id| self.songs.contains_key(id)) {
            let (Source::Lyrics(line) | Source::Both(line)) = row.source else { continue };
            let song = &self.songs[row.id];
            let mut label = format!("Lyrics match • {}", song.artist_label());
            if let Some(line) = line {
                label.push_str(" • ");
                label.push_str(line);
            }
            if let Some(i) = list.iter().position(|s| matches!(s, Suggestion::Song(s) if crate::ids::same(&s.id, row.id))) {
                if let Some(mut item) = rows.row_data(i) {
                    item.subtitle = label.into();
                    rows.set_row_data(i, item);
                }
            } else {
                extra.push((song, label));
            }
        }
        for (song, label) in extra {
            list.push(Suggestion::Song(song.clone()));
            rows.push(ui::Suggestion {
                kind: 2, title: song.title.as_str().into(), subtitle: label.into(), cover: song.cover_art.as_str().into(),
                liked: ctl.heart_known(&song.id).unwrap_or_else(|| crate::search::is_liked(song)),
            });
        }
        let any = !list.is_empty();
        drop(list);
        search.set_open(any);
    }
}

#[derive(Default)]
pub(super) struct State {
    preview: RefCell<Option<Lookup>>,
    page: RefCell<Option<Lookup>>,
    // The normal preview may finish after the lyric answer.
    preview_ready: Cell<bool>,
    // Keep the ordinary targets through their next refresh, even when this
    // edit shortened the query to one word and has no new lyric lookup.
    continuing: Cell<bool>,
}

struct Lookup {
    ticket: Arc<Ticket>,
    matches: Option<Matches>,
    visible: bool,
}

struct Ticket {
    words: String,
    who: Context,
    number: u64,
    cancelled: Arc<AtomicBool>,
}

enum Target { Popup, Page }

impl State {
    // Enter moves ownership. The same edit may already have a result or
    // still be in debounce, in the queue or in flight.
    fn carry(&self, words: &str, current: impl Fn(&Ticket) -> bool) -> bool {
        let valid = |lookup: &Lookup| lookup.ticket.words == words && current(&lookup.ticket);
        if let Some(mut lookup) = self.preview.take().filter(valid) {
            lookup.visible = lookup.matches.is_some();
            self.page.replace(Some(lookup));
            true
        } else if self.page.borrow().as_ref().is_some_and(valid) {
            true
        } else {
            self.page.take();
            false
        }
    }

    fn accept(&self, ticket: &Arc<Ticket>, matches: Matches) -> Option<Target> {
        // The words alone cannot distinguish an edit followed by an undo.
        for (slot, target) in [(&self.preview, Target::Popup), (&self.page, Target::Page)] {
            if let Some(lookup) = slot.borrow_mut().as_mut().filter(|l| Arc::ptr_eq(ticket, &l.ticket)) {
                lookup.matches = Some(matches);
                return Some(target);
            }
        }
        None
    }
}

impl Drop for Lookup {
    fn drop(&mut self) {
        self.ticket.cancelled.store(true, Ordering::Release);
    }
}

impl Ticket {
    fn current(&self) -> bool {
        !self.cancelled.load(Ordering::Acquire)
            && crate::nexus::lyrics_enabled()
            && app_nexus_calls::active(self.who)
            && crate::search::numbered().is_some_and(|(number, _)| number == self.number)
    }
}

impl Lookup {
    /// This lookup for the copy of the library in use now. What the server answered stands, and
    /// is resolved anew; with no answer yet, it is asked again. None if it isn't the copy that changed.
    fn renewed(&mut self) -> Option<Self> {
        let (words, who) = (self.ticket.words.clone(), self.ticket.who);
        if !crate::nexus::lyrics_enabled() || !app_nexus_calls::active(who) { return None; }
        let Some(had) = self.matches.take() else { return Self::start(&words, false) };
        let (number, index) = crate::search::numbered()?;
        if !eligible(&index, &words) { return None; }
        let matches = Matches::resolve(&index.library, had.answer);
        let ticket = Arc::new(Ticket { words, who, number, cancelled: Arc::new(AtomicBool::new(false)) });
        Some(Self { ticket, matches: Some(matches), visible: self.visible })
    }

    fn start(words: &str, continuing: bool) -> Option<Self> {
        if !crate::nexus::lyrics_enabled() { return None; }
        let who = app_nexus_calls::current().filter(|c| c.verified && !c.offline)?;
        let (number, index) = crate::search::numbered()?;
        if !eligible(&index, words) { return None; }
        let ticket = Arc::new(Ticket { words: words.into(), who, number, cancelled: Arc::new(AtomicBool::new(false)) });
        // Avoid retaining a large copy during debounce. A replaced copy cancels us.
        let work = ticket.clone();
        slint::Timer::single_shot(QUIET, move || {
            if !work.current() {
                if continuing { with(|ctl| ctl.end_lyric_wait(&work)); }
                return;
            }
            let until = Instant::now() + LIMIT;
            if continuing {
                // The queue, transport and UI share one deadline. A lost answer
                // must not strand the waiting row or cause a second lookup.
                let expiry = work.clone();
                slint::Timer::single_shot(LIMIT, move || { with(|ctl| ctl.end_lyric_wait(&expiry)); });
            }
            WORKER.spawn(move || {
                let stop = || Instant::now() >= until || !work.current();
                let answer = if stop() { None } else {
                    crate::nexus::lookup_lyrics(work.who, work.words.clone(), work.cancelled.clone(), until)
                };
                // Busy, or not in time.
                let Some(answer) = answer.filter(|_| !stop()) else {
                    return post(move |ctl| ctl.no_lyric_answer(&work));
                };
                let found = Some(answer).filter(|a| !a.hits.is_empty())
                    .and_then(|answer| {
                        let (n, index) = crate::search::numbered()?;
                        (n == work.number).then(|| Matches::resolve(&index.library, answer))
                    })
                    .filter(|m| !m.songs.is_empty());
                if found.is_none() && !continuing { return; }
                post(move |ctl| match found {
                    Some(found) if Instant::now() < until && work.current() => ctl.receive_lyrics(&work, found),
                    Some(_) => ctl.no_lyric_answer(&work),
                    None => ctl.end_lyric_wait(&work),
                });
            });
        });
        Some(Self { ticket, matches: None, visible: false })
    }
}

impl Controller {
    pub(super) fn edit_lyrics(&self, words: &str) {
        let state = &self.lyric_search;
        if !crate::nexus::lyrics_enabled() && state.preview.borrow().is_none() { return; }
        let projected = state.preview.take().is_some_and(|l| l.visible);
        if projected { self.remove_lyric_suggestions(); }
        let words = words.trim();
        let continuing = (projected || state.continuing.get()) && !words.is_empty()
            && self.ui.global::<ui::Search>().get_open();
        self.cancel_preview();
        state.continuing.set(continuing);
        if !self.is_offline() {
            if self.lyric_search.page.borrow().as_ref().is_some_and(|l| !l.visible && l.ticket.words != words) {
                self.lyric_search.page.take();
            }
            state.preview.replace(Lookup::start(words, continuing));
        }
        if state.preview.borrow().is_none() { self.close_empty_preview(); }
    }

    fn close_empty_preview(&self) {
        if self.suggestions.borrow().is_empty() { self.close_preview(); }
    }

    fn end_lyric_wait(&self, ticket: &Arc<Ticket>) {
        let state = &self.lyric_search;
        if state.preview.borrow().as_ref().is_some_and(|l| Arc::ptr_eq(ticket, &l.ticket) && !l.visible) {
            state.continuing.set(false);
            self.close_empty_preview();
        }
    }

    /// The lookup ended with no answer, which says nothing of the words: it isn't kept as if it
    /// were still on its way, so Enter (or a refresh of the page) asks again.
    fn no_lyric_answer(&self, ticket: &Arc<Ticket>) {
        self.end_lyric_wait(ticket);
        // (With a newer copy of the library, `discard_stale_lyrics` asks again.)
        if !ticket.current() { return; }
        for slot in [&self.lyric_search.preview, &self.lyric_search.page] {
            slot.borrow_mut().take_if(|lookup| Arc::ptr_eq(ticket, &lookup.ticket));
        }
    }

    pub(super) fn continuing_preview(&self) -> bool { self.lyric_search.continuing.get() }

    pub(super) fn has_lyric_preview(&self) -> bool { self.lyric_search.preview.borrow().is_some() }

    // Leave ordinary suggestions and drawn rows available for a click. A
    // waiting row has no action, but the press must not hit the page below.
    pub(super) fn leave_lyric_preview(&self) {
        let pending = self.lyric_search.preview.borrow_mut().take_if(|lookup| !lookup.visible);
        if pending.is_some() && self.continuing_preview() && self.suggestions.borrow().is_empty() {
            self.cancel_preview();
            if DOWN.get() {
                post(|ctl| {
                    if !ctl.has_lyric_preview() { ctl.close_empty_preview(); }
                });
            } else {
                self.close_preview();
            }
        }
    }

    pub(super) fn cancel_preview(&self) {
        self.ui.global::<ui::Search>().set_preview_wanted(false);
        let next = self.preview_count.get().wrapping_add(1);
        self.preview_count.set(next);
        self.preview_latest.store(next, Ordering::Relaxed);
        self.lyric_search.preview_ready.set(false);
        self.lyric_search.continuing.set(false);
        self.lyric_search.preview.take();
    }

    pub(crate) fn clear_lyrics(&self) {
        if self.continuing_preview() { self.close_empty_preview(); }
        self.cancel_preview();
        self.lyric_search.page.take();
    }

    pub(super) fn resubmit_lyrics(self: &Rc<Self>, query: &str) {
        if self.lyric_search.page.borrow().as_ref().is_some_and(|l| l.visible && l.ticket.current()) {
            self.cancel_preview();
            return;
        }
        if !crate::nexus::lyrics_enabled() { return; }
        self.lyrics_route(&Route::Search(query.into()));
        let ticket = self.lyric_search.page.borrow().as_ref().filter(|l| l.visible).map(|l| l.ticket.clone());
        if let Some(ticket) = ticket { self.reveal_lyrics(&ticket); }
    }

    pub(super) fn lyrics_route(&self, route: &Route) {
        let state = &self.lyric_search;
        if !crate::nexus::lyrics_enabled() && state.preview.borrow().is_none() && state.page.borrow().is_none() {
            return;
        }
        // A press can still choose a drawn suggestion. Once navigation replaces
        // the words, neither that row nor its keyboard highlight belongs here.
        let words = match route { Route::Search(query) => query.as_str(), _ => "" };
        if self.ui.global::<ui::App>().get_search_text() != words {
            self.close_preview();
        } else {
            // Even a same-query refresh takes the lookup away from the popup.
            self.close_empty_preview();
        }
        if self.is_offline() {
            self.clear_lyrics();
            return;
        }
        if let Route::Search(query) = route {
            if !state.carry(query, Ticket::current) {
                state.page.replace(Lookup::start(query, false));
            }
            self.cancel_preview();
        } else {
            self.clear_lyrics();
        }
    }

    fn receive_lyrics(self: &Rc<Self>, ticket: &Arc<Ticket>, matches: Matches) {
        match self.lyric_search.accept(ticket, matches) {
            Some(Target::Popup) => self.preview_lyrics(),
            Some(Target::Page) => self.reveal_lyrics(ticket),
            None => {}
        }
    }

    pub(super) fn local_preview_ready(&self) {
        if !self.has_lyric_preview() {
            self.lyric_search.continuing.set(false);
            return;
        }
        self.lyric_search.preview_ready.set(true);
        self.preview_lyrics();
    }

    fn preview_lyrics(&self) {
        if !self.lyric_search.preview_ready.get() { return; }
        let mut preview = self.lyric_search.preview.borrow_mut();
        let Some(lookup) = preview.as_mut().filter(|l| !l.visible && l.ticket.current()) else { return };
        if !self.ui.get_lyric_focus() || self.ui.global::<ui::App>().get_search_text().trim() != lookup.ticket.words {
            preview.take();
            self.close_empty_preview();
            return;
        }
        let Some(matches) = &lookup.matches else { return };
        let window = self.ui.window();
        let height = window.size().height as f32 / window.scale_factor();
        matches.preview(self, ((height - 100.0) / 56.0) as usize);
        lookup.visible = true;
    }

    pub(super) fn project_lyrics(&self, whole: &PageData, shown: &mut PageData) {
        let page = self.lyric_search.page.borrow();
        let Some(lookup) = page.as_ref().filter(|l| l.visible && l.ticket.current()) else { return };
        if let Some(found) = &lookup.matches {
            found.project(whole, shown, self.search_filter.get());
        }
    }

    // An edit and a new library both retire just the lyric projection. Keep
    // ordinary slots, their actions and their keyboard target in place.
    fn remove_lyric_suggestions(&self) {
        let search = self.ui.global::<ui::Search>();
        let keep = self.ordinary_suggestions.get();
        let mut list = self.suggestions.borrow_mut();
        list.truncate(keep);
        let items = search.get_items();
        if let Some(rows) = items.as_any().downcast_ref::<VecModel<ui::Suggestion>>() {
            while rows.row_count() > keep { rows.remove(rows.row_count() - 1); }
            for (i, suggestion) in list.iter().enumerate() {
                if let (Suggestion::Song(song), Some(mut row)) = (suggestion, rows.row_data(i)) {
                    row.subtitle = format!("Song • {}", song.artist_label()).into();
                    rows.set_row_data(i, row);
                }
            }
        }
        if search.get_highlight() >= keep as i32 { search.set_highlight(-1); }
    }

    pub(crate) fn discard_stale_lyrics(self: &Rc<Self>) {
        let state = &self.lyric_search;
        if state.preview.borrow().as_ref().is_some_and(|l| self.is_offline() || !l.ticket.current()) {
            state.continuing.set(false);
            if state.preview.take().is_some_and(|lookup| lookup.visible) {
                self.remove_lyric_suggestions();
            }
            self.close_empty_preview();
        }
        if state.page.borrow().as_ref().is_some_and(|l| self.is_offline() || !l.ticket.current()) {
            let Some(mut old) = state.page.take() else { return };
            // Just a newer copy of the library: the same words, looked for in that one.
            let renewed = if self.is_offline() { None } else { old.renewed() };
            // (Answered, and waiting for the pointer to leave the list: it waits on.)
            let waits = renewed.as_ref().filter(|l| l.matches.is_some() && !l.visible).map(|l| l.ticket.clone());
            state.page.replace(renewed);
            if let Some(ticket) = waits { return self.reveal_lyrics(&ticket); }
            if old.visible && old.ticket.words == *self.search_filter_query.borrow()
                && self.current_route() == Some(Route::Search(old.ticket.words.clone())) {
                // A shorter track list resets the keyboard and selection. Follow
                // only the chosen songs that are still in the ordinary results.
                let ids: Vec<_> = self.tracks_model.iter().map(|row| row.id).collect();
                let selected = self.selection.borrow().clone();
                let anchor = self.selection_anchor.get();
                let cursor = self.selection_cursor.get();
                self.redraw_lyrics();
                let places: HashMap<_, _> = self.tracks_model.iter().enumerate().map(|(i, row)| (row.id, i)).collect();
                let place = |i: usize| places.get(ids.get(i)?).copied();
                self.set_selection(selected.into_iter().filter_map(place).collect());
                self.selection_anchor.set(anchor.and_then(place));
                self.set_cursor_row(cursor.and_then(place), false);
            }
        }
    }

    fn redraw_lyrics(self: &Rc<Self>) {
        let whole = self.search_whole.borrow().clone();
        if let Some(data) = whole {
            self.draw_page(data, self.ui.global::<ui::View>().get_scroll_y(), true);
        }
    }
}

// Observe pointer state on the same window event stream as keyboard focus.
// A ticket may finish during a press, a scroll or a drag onto another list.
thread_local! {
    static POINTER: Cell<Option<(f32, f32)>> = const { Cell::new(None) };
    static DOWN: Cell<bool> = const { Cell::new(false) };
    static WHEEL: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub(crate) fn moved(position: Option<(f32, f32)>) { POINTER.set(position); }
pub(crate) fn pressed(down: bool) { DOWN.set(down); }
pub(crate) fn scrolled() { WHEEL.set(Some(Instant::now())); }

impl Controller {
    fn reveal_lyrics(self: &Rc<Self>, ticket: &Arc<Ticket>) {
        if !ticket.current() { return; }
        let view = self.ui.global::<ui::View>();
        let mut page = self.lyric_search.page.borrow_mut();
        let Some(lookup) = page.as_mut().filter(|l| Arc::ptr_eq(ticket, &l.ticket)) else { return };
        if *self.search_filter_query.borrow() != ticket.words || view.get_loading() || self.search_filter.get() > 1 {
            // The first paint of this page or chip will project the matches.
            lookup.visible = true;
            return;
        }
        let hover = POINTER.get().is_some_and(|(x, y)| self.ui.invoke_lyric_hover(x, y));
        let wheeling = WHEEL.get().is_some_and(|at| at.elapsed() < Duration::from_millis(200));
        if DOWN.get() || wheeling || self.selection.borrow().len() > 1 || hover || self.ui.global::<ui::Menu>().get_open() {
            let again = ticket.clone();
            slint::Timer::single_shot(Duration::from_millis(80), move || {
                with(|ctl| ctl.reveal_lyrics(&again));
            });
            return;
        }
        lookup.visible = true;
        drop(page);
        let old_count = self.tracks_model.row_count();
        let scroll = view.get_scroll_y();
        let below = view.get_after_songs() > 0.0 && -scroll >= view.get_after_songs();
        let selected = self.selection.borrow().clone();
        let anchor = self.selection_anchor.get();
        let cursor = self.selection_cursor.get();
        self.redraw_lyrics();
        // The rows already drawn form an unchanged prefix, including keyboard targets.
        let added = self.tracks_model.row_count().saturating_sub(old_count);
        if added > 0 {
            self.set_selection(selected);
            self.selection_anchor.set(anchor);
            self.set_cursor_row(cursor, false);
            if below {
                // 56px tracks, 44px heading and 8px layout gaps.
                let heading = if old_count == 0 { 52.0 } else { 0.0 };
                view.set_scroll_y(scroll - added as f32 * 64.0 - heading);
            }
        }
    }

    pub(super) fn sync_lyric_marks(&self) {
        let page = self.page.borrow();
        for (i, mut track) in self.tracks_model.iter().enumerate() {
            let line = page.lyric_matches.get(track.id.as_str());
            let text = line.map_or("", String::as_str);
            if track.lyric_match != line.is_some() || track.lyric_line != text {
                track.lyric_match = line.is_some();
                track.lyric_line = text.into();
                self.tracks_model.set_row_data(i, track);
            }
        }
    }
}

#[cfg(test)]
mod tests;
