//! Place the core view in order, including its spoken labels. No calendar or counting logic.
use nexus_core::nexus::events::december::{Block, ChartBar, ERROR_MESSAGE, ListSection, TargetKind, TITLE};
use nexus_core::nexus::jam::joined::aims::Asked;
use slint::{ModelRc, SharedString, VecModel};
use crate::{pages::december::Content, ui};

use super::{Controller, Route};
use slint::{ComponentHandle, Model};
use std::rc::Rc;

impl Controller {
    pub(crate) fn set_december_entry(&self, route: Option<Route>, label: String) {
        if route.is_none() { self.ui.global::<ui::View>().set_focus_december_entry(false); }
        self.nav.borrow_mut().december_entry = route;
        self.ui.global::<ui::View>().set_december_entry(label.into());
    }

    pub(crate) fn offers_december(&self, route: &Route) -> bool {
        self.nav.borrow().december_entry.as_ref() == Some(route)
    }

    pub(crate) fn clear_december(&self) {
        if self.page.borrow_mut().december.take().is_some() {
            self.close_december_menu();
            self.ui.global::<ui::View>().set_december(Default::default());
            self.clear_selection();
            crate::listening::december_closed();
        }
    }

    /// Remove obsolete visits even from Forward. An active visit always has
    /// its parent immediately before it, including after a row was opened.
    pub(crate) fn retire_december(&self, keep: Option<&Route>) -> bool {
        let mut nav = self.nav.borrow_mut();
        let retain = |r: &Route| !matches!(r, Route::December { .. }) || Some(r) == keep;
        let removed = nav.history.get(nav.index).is_some_and(|h| !retain(&h.route));
        let index = nav.history.iter().take(nav.index + 1).filter(|h| retain(&h.route)).count();
        let len = nav.history.len();
        nav.history.retain(|h| retain(&h.route));
        if nav.history.len() == len { return false; }
        nav.index = index.saturating_sub(1);
        nav.returning = None;
        self.ui.global::<ui::View>().set_december_returning(false);
        let app = self.ui.global::<ui::App>();
        app.set_can_go_back(nav.index > 0);
        app.set_can_go_forward(nav.index + 1 < nav.history.len());
        drop(nav);
        if removed { self.clear_december(); }
        removed
    }

    // The live song controls are embedded in the ranked list. Keep the
    // page track list empty so the app never draws or stores a second copy.
    pub(crate) fn december_songs(&self) -> Option<ui::DecemberBlock> {
        self.ui.global::<ui::View>().get_december().blocks.iter().find(|b| b.songs)
    }

    // Keep the displayed row number alongside each match. Missing songs occupy
    // a rank but never a position in the queue or in a menu selection.
    pub(crate) fn december_tracks(&self) -> Vec<(usize, crate::subsonic::Song)> {
        let Some(block) = self.december_songs() else { return vec![] };
        let Some(index) = crate::search::current() else { return vec![] };
        block.rows.iter().enumerate().filter_map(|(i, row)| {
            let id = row.track.id;
            if id.is_empty() { return None; }
            index.library.songs.iter().find(|s| s.id == id.as_str()).map(|s| (i, s.clone()))
        }).collect()
    }

    pub(super) fn december_activate(self: &Rc<Self>, slot: i32, row: i32) {
        use TargetKind::*;
        if !crate::listening::december_current(self) { return; }
        let target = {
            let page = self.page.borrow();
            let Some(content) = &page.december else { return };
            let Some(Block::List(list)) = content.view.blocks.get(slot as usize) else { return };
            let Some(target) = list.rows.get(row as usize).and_then(|r| r.target.clone()) else { return };
            if content.art(&target).is_none() { return; }
            target
        };
        let library = crate::search::current();
        let id = target.id;
        let route = match target.kind {
            Song => {
                let tracks = self.december_tracks();
                if let Some(at) = tracks.iter().position(|(i, s)| *i == row as usize && s.id == id) {
                    self.play_songs(tracks.into_iter().map(|(_, song)| song).collect(), at, TITLE, Asked::Song);
                }
                return;
            }
            Artist if library.as_ref().is_some_and(|l| l.library.artists.iter().any(|a| a.id == id)) => Route::Artist(id),
            Album if library.as_ref().is_some_and(|l| l.library.albums.iter().any(|a| a.id == id)) => Route::Album(id),
            Playlist if self.playlists.borrow().iter().any(|p| p.id == id) => Route::Playlist(id),
            Genre => Route::Genre(id),
            _ => return,
        };
        self.navigate(route);
    }
}

pub(super) fn loading(data: &crate::pages::PageData) -> bool {
    data.december.as_ref().is_some_and(|page|
        page.view.status == nexus_core::nexus::events::december::PageStatus::Loading)
}

fn model<T: Clone + 'static>(items: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items.collect::<Vec<_>>()))
}

fn lines(words: &[String]) -> ModelRc<SharedString> {
    model(words.iter().map(|s| s.as_str().into()))
}

fn bars(items: &[ChartBar]) -> ModelRc<ui::HabitBar> {
    model(items.iter().map(|bar| ui::HabitBar {
        tick: bar.tick.as_str().into(), caption: bar.spoken.as_str().into(),
        steps: i32::from(bar.height), emphasis: bar.emphasis, today: false,
    }))
}

fn optional(words: &Option<String>) -> SharedString {
    words.as_deref().unwrap_or_default().into()
}

fn same_section(a: &Block, b: &Block) -> bool {
    match (a, b) {
        (Block::List(a), Block::List(b)) => a.section == b.section,
        _ => std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

pub(super) fn install(view: &ui::View<'_>, old: Option<&Content>, next: Option<&Content>) {
    if old == next { return; }
    let Some(page) = next else { return view.set_december(ui::DecemberPage::default()) };
    // A failed refresh keeps the current status. Speak only the new notice.
    let failed = |p: &Content| p.view.notices.iter().any(|notice| notice == ERROR_MESSAGE);
    let announcement = match old {
        Some(previous) if previous.view.status == page.view.status => {
            if failed(page) && !failed(previous) { ERROR_MESSAGE } else { "" }
        }
        _ => page.view.accessible_summary.as_str(),
    };
    let mut next = content(page, announcement);
    let blocks = view.get_december().blocks;
    if let Some(old) = old && let Some(current) = blocks.as_any().downcast_ref::<VecModel<ui::DecemberBlock>>() {
        // Core emits each section once, in a fixed order. Insert new sections
        // and remove skipped ones so Slint moves the surviving focus scopes.
        let mut remaining = old.view.blocks.as_slice();
        for (i, mut block) in next.blocks.iter().enumerate() {
            let section = &page.view.blocks[i];
            let Some(skip) = remaining.iter().position(|prior| same_section(prior, section)) else {
                current.insert(i, block);
                continue;
            };
            for _ in 0..skip { current.remove(i); }
            let prior = &remaining[skip];
            remaining = &remaining[skip + 1..];
            let previous = current.row_data(i).unwrap();
            if let (Block::List(a), Block::List(b)) = (prior, section)
                && a.rows.iter().map(|r| &r.target).eq(b.rows.iter().map(|r| &r.target)) {
                for (j, row) in block.rows.iter().enumerate() { previous.rows.set_row_data(j, row); }
                block.rows = previous.rows;
            }
            // Habits has one focus scope per series. Core emits the named
            // weekday and hour series in order. Only the bars own slot identity.
            if previous.charts.row_count() > 0 && previous.charts.iter().map(|c| c.heading)
                .eq(block.charts.iter().map(|c| c.heading)) {
                for (j, mut chart) in block.charts.iter().enumerate() {
                    let slots = previous.charts.row_data(j).unwrap().bars;
                    if slots.row_count() == chart.bars.row_count() {
                        for (k, bar) in chart.bars.iter().enumerate() { slots.set_row_data(k, bar); }
                        chart.bars = slots;
                    }
                    previous.charts.set_row_data(j, chart);
                }
                block.charts = previous.charts;
            }
            current.set_row_data(i, block);
        }
        while current.row_count() > next.blocks.row_count() {
            current.remove(current.row_count() - 1);
        }
        next.blocks = blocks;
    }
    view.set_december(next);
}

fn content(page: &Content, announcement: &str) -> ui::DecemberPage {
    let view = &page.view;
    let blocks = model(view.blocks.iter().enumerate().map(|(index, block)| {
        let mut out = match block {
            Block::Overview(a) => {
                let first = &a.first_song;
                ui::DecemberBlock {
                    heading: first.heading.as_str().into(), song: first.title.as_str().into(),
                    artist: optional(&first.artist), album: optional(&first.album), playlist: optional(&first.playlist),
                    time: first.when.as_str().into(), spoken: first.spoken.as_str().into(),
                    figures: model(a.figures.iter().map(|f| ui::DecemberFigure {
                        value: optional(&f.value), label: f.label.as_str().into(), spoken: f.spoken.as_str().into(),
                    })),
                    notes: lines(&a.notes), ..Default::default()
                }
            }
            Block::List(list) => ui::DecemberBlock {
                songs: list.section == ListSection::Songs,
                kind: match list.section {
                    ListSection::Songs | ListSection::Albums => ui::CardKind::Album,
                    ListSection::Artists => ui::CardKind::Artist,
                    ListSection::Genres => ui::CardKind::Genre,
                    ListSection::Playlists => ui::CardKind::Playlist,
                },
                heading: list.heading.as_str().into(), summary: optional(&list.summary),
                note: list.note.as_str().into(), notes: lines(&list.footnotes),
                rows: model(list.rows.iter().map(|row| {
                    let art = row.target.as_ref().and_then(|target| page.art(target));
                    let track = match &row.target {
                        Some(t) if t.kind == TargetKind::Song && art.is_some() => ui::Track {
                            id: t.id.as_str().into(), title: row.name.as_str().into(),
                            artist: row.detail.as_str().into(), added: row.count.as_str().into(),
                            cover: art.unwrap_or_default().into(), progress: -1., ..Default::default()
                        },
                        _ => ui::Track::default(),
                    };
                    ui::DecemberRow {
                        track, name: row.name.as_str().into(), detail: row.detail.as_str().into(),
                        count: row.count.as_str().into(), spoken: row.spoken.as_str().into(),
                        available: art.is_some(), art: art.unwrap_or_default().into(),
                    }
                })),
                ..Default::default()
            },
            Block::Days(days) => ui::DecemberBlock {
                heading: days.heading.as_str().into(), days: bars(&days.bars), lines: lines(&days.lines),
                notes: lines(&days.notes), spoken: days.spoken.as_str().into(), ..Default::default()
            },
            Block::Habits(habits) => ui::DecemberBlock {
                heading: habits.heading.as_str().into(), spoken: habits.spoken.as_str().into(),
                charts: model(habits.charts.iter().map(|series| ui::DecemberSeries {
                    heading: series.heading.as_str().into(), summary: series.summary.as_str().into(),
                    bars: bars(&series.bars),
                })),
                notes: lines(&habits.notes), ..Default::default()
            },
        };
        out.slot = index as i32;
        out
    }));
    ui::DecemberPage {
        title: view.title.as_str().into(), subtitle: view.subtitle.as_str().into(), rule: view.rule_note.as_str().into(),
        back_label: view.back_label.as_str().into(), refresh_label: view.refresh_label.as_str().into(),
        announcement: announcement.into(),
        notices: lines(&view.notices),
        message: view.status_message.as_ref().or(view.empty_message.as_ref()).map_or_else(Default::default, |s| s.as_str().into()),
        empty_notes: lines(&view.empty_notes), blocks,
        about_heading: view.about.as_ref().map_or_else(Default::default, |a| a.heading.as_str().into()),
        about: view.about.as_ref().map_or_else(Default::default, |a| lines(&a.lines)),
    }
}

#[cfg(test)]
mod tests;
