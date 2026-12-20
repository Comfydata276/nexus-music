//! Place the core view in order, including its spoken labels. No calendar or counting logic.
use nexus_core::nexus::events::december::{Block, TargetKind, TITLE};
use slint::{ModelRc, SharedString, VecModel};
use crate::{pages::december::Content, ui};

use super::{Controller, Route};
use slint::ComponentHandle;
use std::rc::Rc;

impl Controller {
    pub(crate) fn set_december_entry(&self, route: Option<Route>, label: String) {
        self.nav.borrow_mut().december_entry = route;
        self.ui.global::<ui::View>().set_december_entry(label.into());
    }

    pub(crate) fn offers_december(&self, route: &Route) -> bool {
        self.nav.borrow().december_entry.as_ref() == Some(route)
    }

    pub(crate) fn clear_december(&self) {
        if self.page.borrow_mut().december.take().is_some() {
            self.ui.global::<ui::View>().set_december(Default::default());
        }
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
                if let Some(song) = library.and_then(|l| l.library.songs.iter().find(|s| s.id == id).cloned()) {
                    self.play_songs(vec![song], 0, TITLE, false);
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

fn model<T: Clone + 'static>(items: impl Iterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items.collect::<Vec<_>>()))
}

fn lines(words: &[String]) -> ModelRc<SharedString> {
    model(words.iter().map(|s| s.as_str().into()))
}

fn optional(words: &Option<String>) -> SharedString {
    words.as_deref().unwrap_or_default().into()
}

pub(super) fn install(view: &ui::View<'_>, old: Option<&Content>, next: Option<&Content>) {
    if old == next { return; }
    let Some(page) = next else { return view.set_december(ui::DecemberPage::default()) };
    let announce = old.is_none_or(|old| old.view.status != page.view.status);
    view.set_december(content(page, announce));
}

fn content(page: &Content, announce: bool) -> ui::DecemberPage {
    let view = &page.view;
    let blocks = model(view.blocks.iter().enumerate().filter_map(|(index, block)| {
        // Keep the original core slot for row activation even when a block is skipped.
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
                heading: list.heading.as_str().into(), summary: optional(&list.summary),
                note: list.note.as_str().into(), notes: lines(&list.footnotes),
                rows: model(list.rows.iter().map(|row| {
                    let art = row.target.as_ref().and_then(|target| page.art(target));
                    ui::DecemberRow {
                        name: row.name.as_str().into(), detail: row.detail.as_str().into(),
                        count: row.count.as_str().into(), spoken: row.spoken.as_str().into(),
                        available: art.is_some(), art: art.unwrap_or_default().into(),
                    }
                })),
                ..Default::default()
            },
            // Days has its own spoken summary. Its bars and the Habits charts come in 7e.
            Block::Days(days) => ui::DecemberBlock {
                heading: days.heading.as_str().into(), lines: lines(&days.lines),
                notes: lines(&days.notes), spoken: days.spoken.as_str().into(), ..Default::default()
            },
            Block::Habits(_) => return None,
        };
        out.slot = index as i32;
        Some(out)
    }));
    ui::DecemberPage {
        title: view.title.as_str().into(), subtitle: view.subtitle.as_str().into(), rule: view.rule_note.as_str().into(),
        back_label: view.back_label.as_str().into(), refresh_label: view.refresh_label.as_str().into(),
        announcement: if announce { view.accessible_summary.as_str().into() } else { SharedString::default() },
        notices: lines(&view.notices),
        message: view.status_message.as_ref().or(view.empty_message.as_ref()).map_or_else(Default::default, |s| s.as_str().into()),
        empty_notes: lines(&view.empty_notes), blocks,
        about_heading: view.about.as_ref().map_or_else(Default::default, |a| a.heading.as_str().into()),
        about: view.about.as_ref().map_or_else(Default::default, |a| lines(&a.lines)),
    }
}

#[cfg(test)]
mod tests;
