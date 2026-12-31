//! Context menus, likes, and playlist management.

use std::rc::Rc;

use nexus_core::nexus::{jam::joined::aims::Asked, quality::words::File};
use slint::{ComponentHandle, ModelRc, VecModel, Model as _};

use crate::controller::{Controller, Route, with};
use crate::subsonic::Song;
use crate::ui;

/// Said for a playlist the server makes by itself: its songs are not a person's to change.
pub(crate) const READ_ONLY: &str = "Your music server makes this playlist itself, so it can't be changed.";

/// What an add to a playlist did, and that some of the songs chosen were left out of it.
fn and_left_out(did: String, left_out: bool) -> String {
    if left_out { format!("{did}. {}", crate::ids::LEFT_OUT) } else { did }
}

/// What a context menu was opened on.
#[derive(Clone, Default)]
pub enum Target {
    #[default]
    None,
    Song {
        song: Song,
        /// Set when the row is in a playlist: its id, and the song as the menu was opened on it
        /// (its id, and which copy of it in the list): acted on by that, never by a place the
        /// list may have moved under the open menu.
        playlist: Option<(String, (String, usize))>,
        /// Set when the row is in the queue: how far after the current track.
        upcoming: Option<usize>,
        /// Set when the row is in this PC's own queue: the entry it was opened on, which is the
        /// one acted on, never the song the queue has moved into its old place.
        opened_on: Option<crate::playback::OpenedOn>,
    },
    /// Several songs chosen together.
    Songs {
        songs: Vec<Song>,
        /// Set when they're rows of a playlist: its id, and the songs as the menu was opened on
        /// them (as for one song).
        playlist: Option<(String, Vec<(String, usize)>)>,
    },
    Album { id: String, title: String },
    Artist { id: String, name: String },
    Playlist { id: String, name: String },
    /// A row of the Requests page, drawn under this connection.
    Request { connection: u64, asked: Box<crate::pages::beyond::Asked> },
    /// Something that is not in the library, found under this connection, and the page to open
    /// for it.
    Outside { connection: u64, what: Box<nexus_core::nexus::asks::What>, page: Option<Route> },
}

impl Target {
    /// The route key of the page that lists exactly this target's songs, if there is one.
    fn route_key(&self) -> Option<String> {
        match self {
            Target::Album { id, .. } => Some(format!("album:{id}")),
            Target::Playlist { id, .. } => Some(format!("playlist:{id}")),
            _ => None,
        }
    }
}

const MENU_EDGE: f32 = 8.0;
const SUBMENU_OVERLAP: f32 = 2.0;
const MENU_PAD: f32 = 4.0;

/// Places a submenu horizontally beside its parent panel: right of the parent when it fits inside
/// `win_w`, flipped to the left when it does not, and always clamped inside the window margins.
pub(crate) fn place_submenu_x(parent_x: f32, parent_w: f32, sub_w: f32, win_w: f32) -> f32 {
    let right = parent_x + parent_w - SUBMENU_OVERLAP;
    let left = parent_x - sub_w + SUBMENU_OVERLAP;
    let max_x = (win_w - sub_w - MENU_EDGE).max(MENU_EDGE);
    if right + sub_w <= win_w - MENU_EDGE {
        right.clamp(MENU_EDGE, max_x)
    } else if left >= MENU_EDGE {
        left.clamp(MENU_EDGE, max_x)
    } else {
        let room_right = win_w - MENU_EDGE - right;
        let room_left = (parent_x + SUBMENU_OVERLAP) - MENU_EDGE;
        (if room_right >= room_left { right } else { left }).clamp(MENU_EDGE, max_x)
    }
}

/// Places a submenu vertically aligned with its parent row (`row_y`), shifting up when it would
/// pass the bottom of `win_h` and always staying inside the window margins.
pub(crate) fn place_submenu_y(row_y: f32, sub_h: f32, win_h: f32) -> f32 {
    let max_y = (win_h - sub_h - MENU_EDGE).max(MENU_EDGE);
    (row_y - MENU_PAD).clamp(MENU_EDGE, max_y)
}

#[cfg(test)]
pub(crate) fn place_submenu(
    parent_x: f32,
    parent_w: f32,
    row_y: f32,
    sub_w: f32,
    sub_h: f32,
    win_w: f32,
    win_h: f32,
) -> (f32, f32) {
    (
        place_submenu_x(parent_x, parent_w, sub_w, win_w),
        place_submenu_y(row_y, sub_h, win_h),
    )
}

#[derive(Default)]
pub struct MenuState {
    target: Target,
    december: bool,
}

pub enum PromptAction {
    Confirm(Confirmation<Rc<Controller>>),
    CreatePlaylist(Vec<Song>),
    /// The file or folder to import playlists from was typed in.
    ImportPath,
    /// A name for the equaliser as it's set now.
    SavePreset,
    /// A name for a new mix made to rules.
    NewMix,
    /// Something typed for one of a mix's rules: the mix, and which rule.
    RuleText { rule: u64, field: &'static str },
    /// The folder to keep downloads in was typed in.
    DownloadsFolder,
    /// The folder for songs kept as they play was typed in.
    SongsFolder,
    /// Ask for several things at once, under this connection: an artist's albums, or the songs
    /// an import didn't find, each with the playlist that waits for it.
    RequestAll { connection: u64, wants: Vec<nexus_core::nexus::asks::What>, fills: Vec<nexus_core::nexus::asks::Fill> },
    RenamePlaylist(String),
}

/// The effect stays here until the user explicitly chooses the destructive button.
pub struct Confirmation<T> {
    turn: u64,
    action: Box<dyn FnOnce(&T)>,
}

impl<T> Confirmation<T> {
    fn new(turn: u64, action: impl FnOnce(&T) + 'static) -> Self {
        Self { turn, action: Box::new(action) }
    }

    fn apply(self, turn: u64, target: &T) {
        if self.turn == turn {
            (self.action)(target);
        }
    }
}

#[cfg(test)]
mod confirmation_tests {
    use super::Confirmation;
    use std::cell::Cell;

    #[test]
    fn a_confirmation_is_inert_until_accepted_and_cannot_follow_another_account() {
        let changed = Cell::new(0);
        let pending = || Confirmation::new(7, |changed: &Cell<i32>| changed.set(changed.get() + 1));
        let displayed = pending();
        assert_eq!(changed.get(), 0);
        drop(displayed);
        assert_eq!(changed.get(), 0);
        pending().apply(8, &changed);
        assert_eq!(changed.get(), 0);
        pending().apply(7, &changed);
        assert_eq!(changed.get(), 1);
    }
}

impl Controller {
    pub(crate) fn entry(&self, id: &str, label: &str, icon: slint::Image) -> ui::MenuEntry {
        ui::MenuEntry {
            id: id.into(),
            label: label.into(),
            icon,
            separator: false,
            danger: false,
            submenu: false,
        }
    }

    fn separator(&self) -> ui::MenuEntry {
        ui::MenuEntry { separator: true, ..Default::default() }
    }

    pub(crate) fn open_menu(&self, target: Target, title: &str, entries: Vec<ui::MenuEntry>, x: f32, y: f32) {
        self.link_queue_menu(false);
        let menu = self.ui.global::<ui::Menu>();
        menu.set_title(title.into());
        menu.set_entries(ModelRc::new(VecModel::from(entries)));
        menu.set_x(x);
        menu.set_y(y);
        // A menu opens with no entry under the keyboard, whatever the last one left.
        menu.set_cursor(-1);
        menu.set_cursor_submenu(false);
        self.close_submenu();
        menu.set_open(true);
        *self.menu.borrow_mut() = MenuState { target, december: false };
    }

    /// The offline chip's menu, with the phone's words: with Offline mode on, turn it off or
    /// go to Downloads; with the server out of reach, try again or go to Downloads.
    pub(crate) fn open_offline_menu(&self, x: f32, y: f32, keyboard: bool) {
        let manual = self.settings.borrow().offline;
        if !manual && !self.unreachable.get() {
            return;
        }
        let entry = |id: &str, label: &str, icon: slint::Image| ui::MenuEntry { id: id.into(), label: label.into(), icon, ..Default::default() };
        let icons = self.ui.global::<ui::Icons>();
        let first = if manual {
            entry("offline-off", "Turn off offline mode", icons.get_wifi_off())
        } else if self.retrying.get() {
            // A try is out: it is not asked again until it is answered.
            entry("offline-trying", "Trying again…", icons.get_refresh_cw())
        } else {
            entry(self.offline_chip().first, "Try again", icons.get_refresh_cw())
        };
        let title = self.offline_chip().title;
        self.open_menu(Target::None, title, vec![first, entry("offline-downloads", "Downloads", icons.get_download())], x, y);
        // From the keyboard, the first choice is the one Enter takes.
        if keyboard {
            self.move_menu_cursor(1);
        }
    }

    pub(crate) fn close_menu(&self) {
        self.close_submenu();
        self.ui.global::<ui::Menu>().set_open(false);
    }

    pub(crate) fn close_submenu(&self) {
        let menu = self.ui.global::<ui::Menu>();
        menu.set_sub_open(false);
        menu.set_sub_owner("".into());
        menu.set_sub_row_y(-1.0);
        menu.set_sub_entries(ModelRc::default());
        menu.set_sub_cursor(-1);
        menu.set_sub_cursor_y(0.0);
    }

    pub(crate) fn open_submenu(&self, id: &str, row_y: f32, keyboard: bool) {
        let Some(entries) = self.submenu_entries(id) else {
            self.close_submenu();
            return;
        };
        let menu = self.ui.global::<ui::Menu>();
        menu.set_sub_owner(id.into());
        menu.set_sub_row_y(row_y);
        menu.set_sub_entries(ModelRc::new(VecModel::from(entries.clone())));
        if keyboard {
            if let Some(first) = entries.iter().position(|entry| !entry.separator) {
                let above: f32 = entries[..first].iter().map(|entry| if entry.separator { 9.0 } else { 38.0 }).sum();
                menu.set_sub_cursor(first as i32);
                menu.set_sub_cursor_y(4.0 + above);
            } else {
                menu.set_sub_cursor(-1);
                menu.set_sub_cursor_y(0.0);
            }
        } else {
            menu.set_sub_cursor(-1);
            menu.set_sub_cursor_y(0.0);
        }
        menu.set_sub_open(true);
    }

    fn open_submenu_from_keys(&self) {
        let menu = self.ui.global::<ui::Menu>();
        let chosen = usize::try_from(menu.get_cursor()).ok().and_then(|at| menu.get_entries().row_data(at));
        if let Some(entry) = chosen.filter(|entry| entry.submenu && !entry.separator) {
            self.open_submenu(&entry.id, -1.0, true);
        }
    }

    fn accept_menu(self: &Rc<Self>) {
        let menu = self.ui.global::<ui::Menu>();
        if menu.get_sub_open() && menu.get_sub_cursor() >= 0 {
            let chosen = usize::try_from(menu.get_sub_cursor()).ok().and_then(|at| menu.get_sub_entries().row_data(at));
            if let Some(entry) = chosen.filter(|entry| !entry.separator) {
                self.menu_activated(&entry.id);
            }
            return;
        }
        let chosen = usize::try_from(menu.get_cursor()).ok().and_then(|at| menu.get_entries().row_data(at));
        if let Some(entry) = chosen.filter(|entry| !entry.separator) {
            if entry.submenu {
                self.open_submenu(&entry.id, -1.0, true);
            } else {
                self.menu_activated(&entry.id);
            }
        }
    }

    /// The playlist `id` is gone from the server: a prompt or menu open on it ends, asking
    /// nothing of the server and saying nothing of its own (D2).
    pub(crate) fn playlist_retired_ui(&self, id: &str) {
        let prompt_on_it = matches!(&*self.prompt.borrow(),
            Some(PromptAction::RenamePlaylist(on)) if on == id);
        if prompt_on_it {
            self.dismiss_prompt();
        }
        let menu_on_it = match &self.menu.borrow().target {
            Target::Playlist { id: on, .. } => on == id,
            Target::Song { playlist: Some((on, _)), .. } => on == id,
            Target::Songs { playlist: Some((on, _)), .. } => on == id,
            _ => false,
        };
        if menu_on_it && self.ui.global::<ui::Menu>().get_open() {
            self.close_menu();
            self.menu.borrow_mut().target = Target::None;
        }
    }

    /// The offline chip's menu, if it is open and no longer fits what the chip says (the chip
    /// gone, or saying something else now): closed.
    pub(crate) fn close_stale_offline_menu(&self) {
        let menu = self.ui.global::<ui::Menu>();
        let first = menu.get_entries().row_data(0).map(|entry| entry.id.to_string()).unwrap_or_default();
        if !menu.get_open() || !first.starts_with("offline-") {
            return;
        }
        let fits = if self.settings.borrow().offline {
            first == "offline-off"
        } else if !self.unreachable.get() {
            false
        } else if self.retrying.get() {
            first == "offline-trying"
        } else {
            first == self.offline_chip().first
        };
        if !fits {
            self.close_menu();
        }
    }

    /// "Try again" on the offline chip: one ask of the server, shown on the chip while it is
    /// out, and not asked again until it is answered. Found: back online, as always. Not
    /// found: said, and the quiet retries go on.
    fn retry_connection(self: &Rc<Self>) {
        if self.retrying.get() || self.settings.borrow().offline {
            return;
        }
        self.retrying.set(true);
        // The person is waiting for the server (C32): an unverified Nexus session is checked
        // at once too.
        crate::nexus::person_waiting();
        self.ui.global::<ui::App>().set_offline_label(self.offline_label().into());
        self.ping_music(
            |ctl, result| {
                ctl.retrying.set(false);
                match result {
                    Ok(info) => {
                        ctl.ui.global::<ui::App>().set_server_version(info.version.into());
                        ctl.set_unreachable(false);
                        ctl.came_online();
                    }
                    // It is there, and does nothing more for a while: said as that.
                    Err(error @ crate::subsonic::ApiError::Busy(_)) => {
                        ctl.lost_touch(&error);
                        ctl.toast(error.to_string());
                    }
                    Err(error) => {
                        crate::diagnostics::music_connection_failed(&error);
                        ctl.set_unreachable(true);
                        ctl.toast(crate::offline::unreached(false, error.not_accepted(), "Still can't reach your server"));
                    }
                }
                ctl.ui.global::<ui::App>().set_offline_label(ctl.offline_label().into());
                ctl.close_stale_offline_menu();
            },
        );
    }

    /// Does what choosing `id` from the open menu would, if the menu offers it; either way
    /// the menu is closed. For keys that are shortcuts for a menu entry.
    pub fn act_on_menu(self: &Rc<Self>, id: &str) {
        let offered = self.ui.global::<ui::Menu>().get_entries().iter().any(|entry| entry.id == id);
        if offered {
            self.menu_activated(id);
        }
        self.close_menu();
    }

    /// An arrow key in a menu: moves to the next entry that way, round the ends.
    fn move_menu_cursor(&self, delta: i32) {
        let menu = self.ui.global::<ui::Menu>();
        if menu.get_sub_open() && menu.get_sub_cursor() >= 0 {
            let entries: Vec<ui::MenuEntry> = menu.get_sub_entries().iter().collect();
            let count = entries.len() as i32;
            if !entries.iter().any(|entry| !entry.separator) {
                return;
            }
            let mut at = menu.get_sub_cursor();
            loop {
                at = (at + delta.signum()).rem_euclid(count);
                if !entries[at as usize].separator {
                    break;
                }
            }
            let above: f32 = entries[..at as usize].iter().map(|entry| if entry.separator { 9.0 } else { 38.0 }).sum();
            menu.set_sub_cursor(at);
            menu.set_sub_cursor_y(4.0 + above);
            return;
        }
        if menu.get_sub_open() {
            self.close_submenu();
        }
        let entries: Vec<ui::MenuEntry> = menu.get_entries().iter().collect();
        let count = entries.len() as i32;
        if !entries.iter().any(|entry| !entry.separator) {
            return;
        }
        // From no entry, down lands on the first and up on the last.
        let mut at = if menu.get_cursor() < 0 && delta < 0 { count } else { menu.get_cursor() };
        loop {
            at = (at + delta.signum()).rem_euclid(count);
            if !entries[at as usize].separator {
                break;
            }
        }
        let above: f32 = entries[..at as usize].iter().map(|entry| if entry.separator { 9.0 } else { 38.0 }).sum();
        menu.set_cursor(at);
        menu.set_cursor_submenu(entries[at as usize].submenu);
        menu.set_cursor_y(4.0 + if menu.get_title().is_empty() { 0.0 } else { 34.0 } + above);
    }

    fn song_menu(&self, song: Song, playlist: Option<(String, (String, usize))>, upcoming: Option<usize>, x: f32, y: f32) {
        self.song_menu_on(song, playlist, upcoming, None, x, y);
    }

    fn song_menu_on(
        &self,
        song: Song,
        playlist: Option<(String, (String, usize))>,
        upcoming: Option<usize>,
        opened_on: Option<crate::playback::OpenedOn>,
        x: f32,
        y: f32,
    ) {
        // A row that only names a song an import couldn't find isn't a song in the library: none
        // of these actions apply to it.
        if song.id.is_empty() {
            return;
        }
        let icons = self.ui.global::<ui::Icons>();
        // Nor is an entry whose song isn't in the library, but for taking it out.
        if crate::ids::not_in_library(&song) {
            if playlist.is_some() {
                let title = song.title.clone();
                let entries = vec![self.entry("remove-playlist", "Remove from this playlist", icons.get_trash_2())];
                self.open_menu(Target::Song { song, playlist, upcoming, opened_on }, &title, entries, x, y);
            }
            return;
        }
        let mut entries = Vec::new();
        if crate::ids::may_like_or_add(&song) {
            let mut add = self.entry("add-to", "Add to playlist", icons.get_list_plus());
            add.submenu = true;
            entries.push(add);
            entries.push(if self.is_starred(&song) {
                self.entry("unstar", "Remove from Liked songs", icons.get_heart_fill())
            } else {
                self.entry("star", "Add to Liked songs", icons.get_heart())
            });
        }
        entries.push(self.entry("add-queue", "Add to queue", icons.get_list_end()));
        let downloading = self.downloads.borrow().to_come(&song.id);
        entries.push(if self.downloads.borrow().has(&song.id) {
            self.entry("remove-download", "Remove download", icons.get_circle_arrow_down())
        } else if downloading {
            self.entry("cancel-download", "Cancel download", icons.get_x())
        } else {
            self.entry("download", "Download", icons.get_download())
        });
        entries.push(self.separator());
        entries.push(self.entry("radio", "Start radio from this song", icons.get_radio()));
        // One "Go to artist" row: direct for one performer, submenu when several are credited.
        let credited: Vec<&crate::subsonic::Credit> = song.artists.iter().filter(|credit| !credit.id.is_empty()).collect();
        if credited.len() > 1 || !song.artist_link().is_empty() {
            let mut artist = self.entry("go-artist", "Go to artist", icons.get_user_round());
            artist.submenu = credited.len() > 1;
            entries.push(artist);
        }
        if !song.album_id.is_empty() {
            entries.push(self.entry("go-album", "Go to album", icons.get_disc_album()));
        }
        entries.push(self.entry("details", "Song details", icons.get_info()));
        if playlist.is_some() || upcoming.is_some() {
            entries.push(self.separator());
            if playlist.is_some() {
                entries.push(self.entry("remove-playlist", "Remove from this playlist", icons.get_trash_2()));
            }
            if upcoming.is_some() {
                entries.push(self.entry("remove-queue", "Remove from queue", icons.get_x()));
            }
        }
        let title = song.title.clone();
        self.open_menu(Target::Song { song, playlist, upcoming, opened_on }, &title, entries, x, y);
    }

    /// The menu for a song that isn't tied to the page on screen or the queue.
    pub fn open_song_menu(self: &Rc<Self>, song: Song, x: f32, y: f32) {
        self.song_menu(song, None, None, x, y);
    }

    /// The menu for several selected songs.
    fn songs_menu(&self, songs: Vec<Song>, playlist: Option<(String, Vec<(String, usize)>)>, x: f32, y: f32) {
        let icons = self.ui.global::<ui::Icons>();
        let mut entries = Vec::new();
        // Both pass over the songs they aren't for, and are offered while there is one they are for.
        let mut may = songs.iter().filter(|song| crate::ids::may_like_or_add(song)).peekable();
        if may.peek().is_some() {
            let mut add = self.entry("add-to", "Add to playlist", icons.get_list_plus());
            add.submenu = true;
            entries.push(add);
            // Adding skips the ones already liked; once they all are, the offer is to remove them.
            entries.push(if may.all(|song| self.is_starred(song)) {
                self.entry("unstar-all", "Remove from Liked songs", icons.get_heart_fill())
            } else {
                self.entry("star-all", "Add to Liked songs", icons.get_heart())
            });
        }
        entries.push(self.entry("add-queue", "Add to queue", icons.get_list_end()));
        // Offer whichever of these applies to at least one of the songs.
        let (saved, unsaved) = {
            let downloads = self.downloads.borrow();
            let saved = songs.iter().filter(|s| downloads.has(&s.id) || downloads.progress_of(&s.id) >= 0.0).count();
            // (Here only while a flow has it: it can still be asked for.)
            let passing = songs.iter().filter(|s| downloads.has(&s.id) && !downloads.stays(&s.id, None)).count();
            (saved, songs.len() - saved + passing)
        };
        if unsaved > 0 {
            entries.push(self.entry("download", "Download", icons.get_download()));
        }
        if saved > 0 {
            entries.push(self.entry("remove-download", "Remove downloads", icons.get_circle_arrow_down()));
        }
        if playlist.is_some() {
            entries.push(self.separator());
            entries.push(self.entry("remove-playlist", "Remove from this playlist", icons.get_trash_2()));
        }
        let title = format!("{} songs", songs.len());
        self.open_menu(Target::Songs { songs, playlist }, &title, entries, x, y);
    }

    /// `row` is the row as shown, which a filter or sort can put anywhere in the list.
    pub fn open_track_menu(self: &Rc<Self>, row: usize, x: f32, y: f32) {
        if self.december_songs().is_some() {
            if !crate::listening::december_current(self) { return; }
            let tracks = self.december_tracks();
            if !tracks.iter().any(|(i, _)| *i == row) { return; }
            let rows = self.rows_for(row);
            let mut songs: Vec<_> = tracks.into_iter().filter(|(i, _)| rows.contains(i)).map(|(_, s)| s).collect();
            if songs.len() > 1 {
                self.songs_menu(songs, None, x, y);
            } else if let Some(song) = songs.pop() {
                self.open_song_menu(song, x, y);
            }
            self.menu.borrow_mut().december = true;
            return;
        }
        // On the Requests page a row is something that's been asked for: its buttons, by name.
        if let Some(asked) = self.asked_row(row) {
            let icons = self.ui.global::<ui::Icons>();
            let mut entries = Vec::new();
            if asked.may_play { entries.push(self.entry("play-asked", "Play", icons.get_play_fill())); }
            if asked.may_try_again { entries.push(self.entry("try-now", "Try now", icons.get_refresh_cw())); }
            if let Some(page) = self.page_asked(&asked) {
                entries.push(self.entry("open-asked", if matches!(page, crate::controller::Route::Album(_)) { "Go to album" } else { "Open album" }, icons.get_disc_3()));
            }
            self.held_entries(&asked, &mut entries);
            if asked.may_take_back { entries.push(self.entry("take-off", "Take off the list", icons.get_x())); }
            if entries.is_empty() { return; }
            let (title, connection) = (asked.what.title().to_owned(), self.page.borrow().request_connection);
            return self.open_menu(Target::Request { connection, asked: Box::new(asked) }, &title, entries, x, y);
        }
        if self.page.borrow().request_page { return; }
        // Right-clicking inside a selection acts on all of it.
        let rows = self.rows_for(row);
        if rows.len() > 1 {
            let chosen = self.songs_on(&rows);
            let playlist = {
                let page = self.page.borrow();
                let ids: Vec<&str> = page.songs.iter().map(|song| song.id.as_str()).collect();
                page.playlist.as_ref().filter(|p| !nexus_core::playlists::read_only(&p.id)).map(|p| {
                    (p.id.clone(), nexus_core::own_lists::chosen_at(&ids, chosen.iter().map(|(index, _)| *index)))
                })
            };
            let songs: Vec<Song> = chosen
                .into_iter()
                .map(|(_, song)| song)
                .filter(|s| !s.id.is_empty())
                .collect();
            if songs.len() > 1 {
                return self.songs_menu(songs, playlist, x, y);
            }
        }
        let Some(index) = self.song_index(row) else { return };
        let (song, playlist) = {
            let page = self.page.borrow();
            let Some(song) = page.songs.get(index).cloned() else { return };
            let ids: Vec<&str> = page.songs.iter().map(|song| song.id.as_str()).collect();
            let chosen = nexus_core::own_lists::chosen_at(&ids, [index]).pop();
            (song, page.playlist.as_ref().filter(|p| !nexus_core::playlists::read_only(&p.id)).zip(chosen).map(|(p, chosen)| (p.id.clone(), chosen)))
        };
        self.song_menu(song, playlist, None, x, y);
    }

    /// `index` is the row in the queue panel, or -1 for the track that's playing.
    pub fn open_queue_menu(self: &Rc<Self>, index: i32, x: f32, y: f32) {
        // (The own queue, or a followed device's: neither is shown in a Jam.)
        if self.in_a_jam() {
            return;
        }
        let (song, opened_on) = if self.link_steering() {
            (self.link_song(index), None)
        } else {
            let mut pb = self.playback.borrow_mut();
            let at = (pb.cursor as i64 + 1 + index as i64) as usize;
            let opened_on = usize::try_from(index).ok().and_then(|offset| pb.opened_on(offset, self.queue_number.get()));
            (pb.order.get(at).and_then(|&i| pb.queue.get(i)).cloned(), opened_on)
        };
        if let Some(song) = song {
            self.song_menu_on(song, None, (index >= 0).then_some(index as usize), opened_on, x, y);
            if self.link_steering() {
                self.link_queue_menu(true);
            }
        }
    }

    fn collection_menu(&self, target: Target, title: &str, x: f32, y: f32) {
        let icons = self.ui.global::<ui::Icons>();
        let mut entries = vec![self.entry("play", "Play", icons.get_play_fill())];
        match &target {
            Target::Album { id, .. } => {
                let mut add = self.entry("add-to", "Add to playlist", icons.get_list_plus());
                add.submenu = true;
                entries.push(add);
                entries.push(self.entry("add-queue", "Add to queue", icons.get_list_end()));
                entries.push(self.entry("download", "Download", icons.get_download()));
                // (Nothing is asked of the server until it is pressed.)
                if crate::ids::release_group(id).is_some() && crate::requests::current().is_some() {
                    entries.push(self.separator());
                    entries.push(self.entry("find-rest", "Find the rest of this album", icons.get_search()));
                }
            }
            Target::Playlist { id, .. } => {
                entries.push(self.entry("add-queue", "Add to queue", icons.get_list_end()));
                entries.push(self.entry("download", "Download", icons.get_download()));
                entries.push(self.separator());
                entries.push(if self.settings.borrow().pinned_playlists.contains(id) {
                    self.entry("unpin", "Unpin", icons.get_pin())
                } else {
                    self.entry("pin", "Pin to top", icons.get_pin())
                });
                entries.push(self.entry("export", "Export as CSV", icons.get_file_down()));
                // (One Aurral makes is Aurral's to change.)
                if !nexus_core::playlists::read_only(id) {
                    entries.push(self.entry("rename", "Rename", icons.get_pencil()));
                    let mut delete = self.entry("delete", "Delete playlist", icons.get_trash_2());
                    delete.danger = true;
                    entries.push(delete);
                }
            }
            _ => {
                entries.push(self.entry("add-queue", "Add to queue", icons.get_list_end()));
            }
        }
        self.open_menu(target, title, entries, x, y);
    }

    pub fn open_card_menu(self: &Rc<Self>, card: &ui::Card, x: f32, y: f32) {
        let (id, title) = (card.id.to_string(), card.title.to_string());
        match card.kind {
            ui::CardKind::Album => self.collection_menu(Target::Album { id, title: title.clone() }, &title, x, y),
            ui::CardKind::Playlist => {
                self.collection_menu(Target::Playlist { id, name: title.clone() }, &title, x, y)
            }
            ui::CardKind::Artist => {
                self.collection_menu(Target::Artist { id, name: title.clone() }, &title, x, y)
            }
            ui::CardKind::Request => self.open_outside_card_menu(&id, x, y),
            ui::CardKind::Genre | ui::CardKind::Mix | ui::CardKind::OutsideArtist => {}
        }
    }

    pub fn open_header_menu(self: &Rc<Self>, x: f32, y: f32) {
        let target = {
            let page = self.page.borrow();
            match (&page.playlist, self.current_route()) {
                (Some(p), _) => Target::Playlist { id: p.id.clone(), name: p.name.clone() },
                (None, Some(Route::Album(id))) => Target::Album { id, title: page.title.clone() },
                // A mix is made afresh each day and changes over time: it can be kept as a
                // playlist, and one made to rules of your own can have those rules changed.
                (None, Some(Route::Mix(id))) => {
                    let rule = id.strip_prefix("rule:").and_then(|id| id.parse::<u64>().ok());
                    let (songs, title) = (page.songs.clone(), page.title.clone());
                    drop(page);
                    return self.mix_menu(rule, songs, &title, x, y);
                }
                _ => return,
            }
        };
        let title = match &target {
            Target::Playlist { name, .. } => name.clone(),
            Target::Album { title, .. } => title.clone(),
            _ => String::new(),
        };
        self.collection_menu(target, &title, x, y);
    }

    pub fn open_sleep_menu(&self, x: f32, y: f32) {
        let icons = self.ui.global::<ui::Icons>();
        let timed = self.sleep_at.get().is_some();
        let after_song = self.sleep_after_song.get();
        let tick = |on: bool| if on { icons.get_check() } else { slint::Image::default() };
        let mut entries = Vec::new();
        // With a timer running, the menu opens on how long it has left.
        if let Some(at) = self.sleep_at.get() {
            let minutes = at.saturating_duration_since(std::time::Instant::now()).as_secs().div_ceil(60).max(1);
            let label = if minutes == 1 { "1 minute left".to_string() } else { format!("{minutes} minutes left") };
            entries.push(self.entry("sleep:keep", &label, icons.get_moon()));
            entries.push(self.separator());
        }
        for minutes in [5u32, 10, 15, 30, 45, 60] {
            let label = if minutes == 60 { "1 hour".to_string() } else { format!("{minutes} minutes") };
            entries.push(self.entry(&format!("sleep:{minutes}"), &label, slint::Image::default()));
        }
        entries.push(self.entry("sleep:end", "End of this song", tick(after_song)));
        entries.push(self.separator());
        entries.push(self.entry("sleep:0", "Off", tick(!timed && !after_song)));
        // The menu opens above the button it belongs to.
        let height = entries.len() as f32 * 36.0 + 40.0;
        self.open_menu(Target::None, "Pause music after", entries, x, y - height);
    }

    /// The entries for a parent row's submenu, if that row opens one (never contains a Back row).
    pub(crate) fn submenu_entries(&self, id: &str) -> Option<Vec<ui::MenuEntry>> {
        let icons = self.ui.global::<ui::Icons>();
        match id {
            "go-artist" => {
                let state = self.menu.borrow();
                let Target::Song { song, .. } = &state.target else { return None };
                let credited: Vec<ui::MenuEntry> = song.artists.iter()
                    .filter(|credit| !credit.id.is_empty())
                    .map(|credit| self.entry(&format!("go-artist:{}", credit.id), &credit.name, icons.get_user_round()))
                    .collect();
                (credited.len() > 1).then_some(credited)
            }
            "add-to" => {
                let mut entries = vec![self.entry("pl-new", "New playlist", icons.get_plus())];
                let playlists = self.playlists.borrow();
                let open = || playlists.iter().filter(|playlist| !nexus_core::playlists::read_only(&playlist.id));
                if open().next().is_some() {
                    entries.push(self.separator());
                }
                for playlist in open() {
                    entries.push(self.entry(&format!("pl:{}", playlist.id), &playlist.name, icons.get_list_music()));
                }
                Some(entries)
            }
            "rule:played" | "rule:added" | "rule:order" | "rule:size" => {
                use crate::mixes::{ADDED, ORDERS, PLAYED, SIZES};
                let rule = self.menu_rule.get()?;
                let rules = self.settings.borrow().rule_mixes.iter().find(|rules| rules.id == rule).cloned()?;
                let (field, current, names): (&str, u8, Vec<String>) = match id {
                    "rule:played" => ("played", rules.played, PLAYED.iter().map(|choice| choice.0.to_string()).collect()),
                    "rule:added" => ("added", rules.added, ADDED.iter().map(|choice| choice.0.to_string()).collect()),
                    "rule:order" => ("order", rules.order, ORDERS.iter().map(|order| order.to_string()).collect()),
                    _ => ("size", rules.size, SIZES.iter().map(|size| format!("{size} songs")).collect()),
                };
                Some(names.iter().enumerate().map(|(index, name)| {
                    let icon = if index == current as usize { icons.get_check() } else { slint::Image::default() };
                    self.entry(&format!("rule-set:{field}:{index}"), name, icon)
                }).collect())
            }
            _ => None,
        }
    }

    /// Fetches the songs a menu target stands for, then continues on the UI thread.
    fn with_songs(
        self: &Rc<Self>,
        target: Target,
        then: impl FnOnce(&Rc<Controller>, Vec<Song>) + Send + 'static,
    ) {
        self.with_songs_or(target, then, |_| {});
    }

    /// As `with_songs`; `otherwise` runs if there turn out to be no songs to continue with.
    fn with_songs_or(
        self: &Rc<Self>,
        target: Target,
        then: impl FnOnce(&Rc<Controller>, Vec<Song>) + Send + 'static,
        otherwise: impl FnOnce(&Rc<Controller>) + Send + 'static,
    ) {
        self.with_songs_of(target, false, then, otherwise);
    }

    /// `with_songs_or`; `whole` leaves in the entries that stand for no song of the library.
    fn with_songs_of(
        self: &Rc<Self>,
        target: Target,
        whole: bool,
        then: impl FnOnce(&Rc<Controller>, Vec<Song>) + Send + 'static,
        otherwise: impl FnOnce(&Rc<Controller>) + Send + 'static,
    ) {
        type Then = Box<dyn FnOnce(&Rc<Controller>, Vec<Song>) + Send>;
        type Otherwise = Box<dyn FnOnce(&Rc<Controller>) + Send>;
        let finish = |ctl: &Rc<Controller>, result: crate::subsonic::ApiResult<Vec<Song>>, then: Then, otherwise: Otherwise| match result {
            Ok(songs) if songs.is_empty() => {
                otherwise(ctl);
                ctl.toast("There are no songs in that.")
            }
            Ok(songs) => then(ctl, songs),
            Err(e) => {
                otherwise(ctl);
                ctl.toast(e.to_string())
            }
        };
        // Whatever is asked of them, entries with no song of the library behind them are left out;
        // but for a playlist to be played, whose rows are counted with them (`play_songs` passes
        // over them, and says so when there is nothing else), and for songs to go in a playlist,
        // where it is said that some were left out.
        let then: Then = Box::new(then);
        let otherwise: Otherwise = Box::new(otherwise);
        let finish = move |ctl: &Rc<Controller>, result: crate::subsonic::ApiResult<Vec<Song>>, then: Then, otherwise: Otherwise| {
            let listed = result.as_ref().is_ok_and(|songs| !songs.is_empty());
            let result = if whole { result } else { result.map(crate::ids::in_library) };
            if listed && result.as_ref().is_ok_and(Vec::is_empty) {
                otherwise(ctl);
                return ctl.toast(crate::ids::NOT_IN_LIBRARY);
            }
            finish(ctl, result, then, otherwise)
        };
        match target {
            Target::None | Target::Request { .. } | Target::Outside { .. } => otherwise(self),
            Target::Song { song, .. } => then(self, vec![song]),
            Target::Songs { songs, .. } => finish(self, Ok(songs), then, otherwise),
            Target::Album { id, .. } => {
                enum AlbumSongs {
                    Found(Vec<Song>),
                    Local(Vec<Song>, bool),
                }
                let offline = self.is_offline();
                let downloads = self.downloads.borrow().songs();
                self.request(
                    move |client| {
                        if offline {
                            let local = crate::pages::local_album_songs(crate::search::current().as_deref(), &downloads, &id);
                            if !local.is_empty() {
                                return Ok(AlbumSongs::Found(local));
                            }
                        }
                        match client.album(&id) {
                            Ok(album) => Ok(AlbumSongs::Found(album.songs)),
                            Err(err @ (crate::subsonic::ApiError::Network(_) | crate::subsonic::ApiError::Gateway(_))) => {
                                let local = crate::pages::local_album_songs(crate::search::current().as_deref(), &downloads, &id);
                                if !local.is_empty() {
                                    return Ok(AlbumSongs::Local(local, client.busy_for().is_some()));
                                }
                                Err(err)
                            }
                            Err(err) => Err(err),
                        }
                    },
                    move |ctl, result| match result {
                        Ok(AlbumSongs::Local(songs, busy)) => {
                            if !busy && !ctl.settings.borrow().offline {
                                ctl.set_unreachable(true);
                            }
                            finish(ctl, Ok(songs), then, otherwise);
                        }
                        Ok(AlbumSongs::Found(songs)) => finish(ctl, Ok(songs), then, otherwise),
                        Err(e) => finish(ctl, Err(e), then, otherwise),
                    },
                );
            }
            Target::Playlist { id, .. } => {
                enum PlaylistSongs {
                    Found(crate::subsonic::Playlist),
                    Away(crate::subsonic::ApiError, bool),
                }
                let key = format!("playlist:{id}");
                let offline_key = key.clone();
                let ask = move |ctl: &Rc<Controller>, fallback: bool, then: Then, otherwise: Otherwise| {
                    let asked = std::time::Instant::now();
                    let mark = ctl.list_mark();
                    ctl.request(
                        move |client| match client.playlist(&id) {
                            Ok(playlist) => Ok(PlaylistSongs::Found(playlist)),
                            Err(err @ (crate::subsonic::ApiError::Network(_) | crate::subsonic::ApiError::Gateway(_))) if fallback => {
                                Ok(PlaylistSongs::Away(err, client.busy_for().is_some()))
                            }
                            Err(err) => Err(err),
                        },
                        move |ctl, result| match result {
                            Ok(PlaylistSongs::Found(playlist)) => {
                                let songs = playlist.songs.clone();
                                ctl.keep_downloaded_playlist(playlist, asked, mark);
                                finish(ctl, Ok(songs), then, otherwise);
                            }
                            Ok(PlaylistSongs::Away(err, busy)) => ctl.with_kept_list(&key, move |ctl, kept| {
                                if let Some(page) = kept {
                                    if !busy && !ctl.settings.borrow().offline {
                                        ctl.set_unreachable(true);
                                    }
                                    finish(ctl, Ok(page.songs), then, otherwise);
                                } else {
                                    finish(ctl, Err(err), then, otherwise);
                                }
                            }),
                            Err(err) => finish(ctl, Err(err), then, otherwise),
                        },
                    );
                };
                if self.is_offline() {
                    self.with_kept_list(&offline_key, move |ctl, kept| {
                        if let Some(page) = kept {
                            finish(ctl, Ok(page.songs), then, otherwise);
                        } else {
                            ask(ctl, false, then, otherwise);
                        }
                    });
                } else {
                    ask(self, true, then, otherwise);
                }
            }
            Target::Artist { id, .. } => {
                enum ArtistSongs {
                    Found(Vec<Song>),
                    Local(Vec<Song>, bool),
                    Waiting(String),
                }
                let waiting_id = id.clone();
                let offline = self.is_offline();
                let downloads = self.downloads.borrow().songs();
                self.request(
                    move |client| {
                        if offline {
                            let local = crate::pages::local_artist_songs(crate::search::current().as_deref(), &downloads, &id);
                            if !local.is_empty() {
                                return Ok(ArtistSongs::Found(local));
                            }
                        }
                        let artist = match client.artist(&id) {
                            // A guest, or a performer on a compilation: the songs their page is made of.
                            Err(crate::subsonic::ApiError::Server { code: 70, message }) => {
                                let index = crate::search::current();
                                // With no copy yet nobody knows whether a song credits them: say so,
                                // never a false "couldn't find".
                                if index.is_none() {
                                    return Ok(ArtistSongs::Waiting(message));
                                }
                                return crate::pages::artist_of_songs(index.as_deref(), &id)
                                    .map(|page| ArtistSongs::Found(page.songs))
                                    .ok_or(crate::subsonic::ApiError::Server { code: 70, message });
                            }
                            Err(err @ (crate::subsonic::ApiError::Network(_) | crate::subsonic::ApiError::Gateway(_))) => {
                                let local = crate::pages::local_artist_songs(crate::search::current().as_deref(), &downloads, &id);
                                if !local.is_empty() {
                                    return Ok(ArtistSongs::Local(local, client.busy_for().is_some()));
                                }
                                return Err(err);
                            }
                            answer => answer?,
                        };
                        let mut songs = Vec::new();
                        for album in artist.albums.iter().take(40) {
                            match client.album(&album.id) {
                                Ok(album) => songs.extend(album.songs),
                                Err(err @ (crate::subsonic::ApiError::Network(_) | crate::subsonic::ApiError::Gateway(_))) => {
                                    let local = crate::pages::local_artist_songs(crate::search::current().as_deref(), &downloads, &id);
                                    if !local.is_empty() {
                                        return Ok(ArtistSongs::Local(local, client.busy_for().is_some()));
                                    }
                                    return Err(err);
                                }
                                Err(err) => return Err(err),
                            }
                        }
                        Ok(ArtistSongs::Found(songs))
                    },
                    move |ctl, result| match result {
                        Ok(ArtistSongs::Waiting(message)) => {
                            let index = crate::search::current();
                            if index.is_some() {
                                let found = crate::pages::artist_of_songs(index.as_deref(), &waiting_id)
                                    .map(|page| page.songs)
                                    .ok_or(crate::subsonic::ApiError::Server { code: 70, message });
                                finish(ctl, found, then, otherwise);
                            } else {
                                otherwise(ctl);
                                ctl.toast(crate::search::missing().words());
                            }
                        }
                        Ok(ArtistSongs::Local(songs, busy)) => {
                            if !busy && !ctl.settings.borrow().offline {
                                ctl.set_unreachable(true);
                            }
                            finish(ctl, Ok(songs), then, otherwise);
                        }
                        Ok(ArtistSongs::Found(songs)) => finish(ctl, Ok(songs), then, otherwise),
                        Err(e) => finish(ctl, Err(e), then, otherwise),
                    },
                );
            }
        }
    }

    /// The equaliser's preset list, shown with the same menu as everything else.
    pub fn open_preset_menu(&self, x: f32, y: f32) {
        let icons = self.ui.global::<ui::Icons>();
        let settings = self.settings.borrow();
        let current = settings.eq_preset();
        let tick = |name: &str| if name == current { icons.get_check() } else { slint::Image::default() };
        let mut entries: Vec<ui::MenuEntry> = crate::config::EQ_PRESETS
            .iter()
            .enumerate()
            .map(|(index, (name, _))| self.entry(&format!("eq:{index}"), name, tick(name)))
            .collect();
        // Your own, then keeping the curve as it is now, then removing the one in use.
        if !settings.eq_saved.is_empty() {
            entries.push(self.separator());
            entries.extend(settings.eq_saved.iter().enumerate().map(|(index, (name, _))| self.entry(&format!("eq-mine:{index}"), name, tick(name))));
        }
        entries.push(self.separator());
        entries.push(self.entry("eq-save", "Save as a preset", icons.get_list_plus()));
        if let Some((index, (name, _))) = settings.eq_saved.iter().enumerate().find(|(_, (name, _))| *name == current) {
            let mut delete = self.entry(&format!("eq-delete:{index}"), &format!("Delete “{name}”"), icons.get_trash_2());
            delete.danger = true;
            entries.push(delete);
        }
        drop(settings);
        self.open_menu(Target::None, "Presets", entries, x, y);
    }

    pub fn open_device_menu(&self, x: f32, y: f32) {
        let icons = self.ui.global::<ui::Icons>();
        let devices = crate::audio::engine::output_devices();
        let current = self.settings.borrow().output_device.clone();
        let tick = |on: bool| if on { icons.get_check() } else { slint::Image::default() };
        let mut entries = vec![self.entry("device:default", "System default", tick(current.is_empty()))];
        for (index, (id, name)) in devices.iter().enumerate() {
            entries.push(self.entry(&format!("device:{index}"), name, tick(*id == current)));
        }
        *self.devices.borrow_mut() = devices;
        self.open_menu(Target::None, "Play through", entries, x, y);
    }

    pub fn open_track_sort_menu(&self, x: f32, y: f32) {
        let icons = self.ui.global::<ui::Icons>();
        let (current, descending) = {
            let state = self.track_view.borrow();
            (state.sort(), state.descending())
        };
        let own_order = if self.page.borrow().playlist.is_some() { "Custom order" } else { "Default order" };
        let entries = crate::controller::TRACK_SORTS
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let icon = match (index == current, index, descending) {
                    (false, ..) => slint::Image::default(),
                    (true, 0, _) => icons.get_check(),
                    (true, _, false) => icons.get_arrow_up(),
                    (true, _, true) => icons.get_arrow_down(),
                };
                self.entry(&format!("sort:{index}"), if index == 0 { own_order } else { name }, icon)
            })
            .collect();
        self.open_menu(Target::None, "Sort by", entries, x, y);
    }

    pub(crate) fn close_december_menu(&self) {
        if self.menu.borrow().december {
            self.close_menu();
            *self.menu.borrow_mut() = MenuState::default();
        }
    }

    // The list can change under a menu. Keep the IDs it opened on, but
    // require every one to still be available before applying the action.
    fn refresh_december_menu(self: &Rc<Self>) -> bool {
        if !crate::listening::december_current(self) { return false; }
        let tracks = self.december_tracks();
        let refresh = |song: &mut Song| {
            let Some((_, current)) = tracks.iter().find(|(_, s)| s.id == song.id) else { return false };
            *song = current.clone();
            true
        };
        match &mut self.menu.borrow_mut().target {
            Target::Song { song, .. } => refresh(song),
            Target::Songs { songs, .. } => songs.iter_mut().all(refresh),
            _ => false,
        }
    }

    pub(crate) fn menu_activated(self: &Rc<Self>, id: &str) {
        let december = self.menu.borrow().december;
        if december && !self.refresh_december_menu() {
            return self.close_december_menu();
        }
        match id {
            "offline-off" => {
                self.close_menu();
                return self.switch_offline(false);
            }
            "offline-retry" => {
                self.close_menu();
                return self.retry_connection();
            }
            "offline-check" => {
                // C84: core's check of the refused sign-in, which core allows once in 30 s; said
                // at once if none began, else by its answer (accepted: back online as ever).
                self.close_menu();
                if !crate::nexus::check_music_now() {
                    self.toast(self.offline_chip().still);
                }
                return;
            }
            "offline-trying" => return self.close_menu(),
            "offline-downloads" => {
                self.close_menu();
                return self.navigate(Route::Downloads);
            }
            _ => {}
        }
        if self.guest_menu(id) {
            return;
        }
        if let Some(artist) = id.strip_prefix("go-artist:") {
            let name = match &self.menu.borrow().target {
                Target::Song { song, .. } => song.artists.iter()
                    .find(|credit| credit.id == artist && !credit.name.is_empty())
                    .map(|credit| credit.name.clone())
                    .unwrap_or_default(),
                _ => String::new(),
            };
            self.close_menu();
            let hint = crate::pages::hint(crate::pages::Kind::Artist, &name, "", "");
            return self.navigate_with(Route::Artist(artist.to_string()), hint);
        }
        if let Some(index) = id.strip_prefix("eq:").and_then(|i| i.parse().ok()) {
            self.close_menu();
            return self.choose_preset(index);
        }
        if let Some(index) = id.strip_prefix("eq-mine:").and_then(|i| i.parse().ok()) {
            self.close_menu();
            return self.choose_saved_preset(index);
        }
        if let Some(index) = id.strip_prefix("eq-delete:").and_then(|i| i.parse().ok()) {
            self.close_menu();
            return self.confirm_delete_preset(index);
        }
        if id == "eq-save" {
            self.close_menu();
            *self.prompt.borrow_mut() = Some(PromptAction::SavePreset);
            return self.open_prompt("Name this preset", "Keeps the equaliser as it's set now.", "Save preset", Some(""), false);
        }
        if let Some(choice) = id.strip_prefix("sleep:") {
            self.close_menu();
            if choice == "keep" {
                // The time-left line is there to be read, not to change anything.
                return;
            }
            return self.set_sleep(if choice == "end" { None } else { Some(choice.parse().unwrap_or(0)) });
        }
        if let Some(device) = id.strip_prefix("device:") {
            self.close_menu();
            return self.choose_device(device.parse().ok());
        }
        if let Some(index) = id.strip_prefix("sort:").and_then(|i| i.parse().ok()) {
            self.close_menu();
            return self.set_track_sort(index);
        }
        match id {
            "new-playlist" => {
                self.close_menu();
                return self.prompt_new_playlist(Vec::new());
            }
            "import-spotify" => {
                self.close_menu();
                return self.start_import();
            }
            "new-mix" => {
                self.close_menu();
                *self.prompt.borrow_mut() = Some(PromptAction::NewMix);
                return self.open_prompt(
                    "Name your mix",
                    "A mix picks songs from your library by rules you set: a genre, how long since you played them. You choose the rules next, from the mix's menu.",
                    "Create mix",
                    Some(""),
                    false,
                );
            }
            rule if rule.starts_with("rule") => return self.rule_chosen(rule),
            "add-to" => return self.open_submenu("add-to", -1.0, true),
            "go-artist" if self.submenu_entries("go-artist").is_some() => return self.open_submenu("go-artist", -1.0, true),
            _ => {}
        }
        self.close_menu();
        let target = std::mem::take(&mut self.menu.borrow_mut().target);
        let name = match &target {
            Target::Song { song, .. } => song.title.clone(),
            Target::Songs { songs, .. } => format!("{} songs", songs.len()),
            Target::Album { title, .. } => title.clone(),
            Target::Artist { name, .. } | Target::Playlist { name, .. } => name.clone(),
            Target::Request { connection, asked } => return self.request_menu_chosen(id, *connection, asked),
            Target::Outside { connection, what, page } => return self.outside_menu_chosen(id, *connection, what, page.as_ref()),
            Target::None => return,
        };
        match (id, &target) {
            ("play", _) => self.play_target(target, name),
            ("add-queue", _) => {
                let choice = self.link_choice();
                self.with_songs_or(
                    target,
                    move |ctl, songs| {
                        if ctl.link_choice_done(choice) && !ctl.link_add(&songs, false) {
                            ctl.enqueue(songs, false);
                            ctl.toast("Added to queue");
                        }
                    },
                    move |ctl| { ctl.link_choice_done(choice); },
                )
            }
            ("pl-new", _) => self.with_songs_of(target, true, |ctl, songs| ctl.prompt_new_playlist(songs), |_| {}),
            ("save-playlist", Target::Songs { songs, .. }) => self.prompt_new_playlist(songs.clone()),
            ("export", Target::Playlist { id, name }) => self.export_playlist(id.clone(), name.clone()),
            ("star", Target::Song { song, .. }) | ("unstar", Target::Song { song, .. }) => {
                self.toggle_song_star(song)
            }
            ("find-rest", Target::Album { id, title }) => {
                if let Some(group) = crate::ids::release_group(id) {
                    let hint = crate::pages::hint(crate::pages::Kind::Request, title, "", "");
                    self.navigate_with(Route::OutsideAlbum(group.as_str().into()), hint);
                }
            }
            ("go-album", Target::Song { song, .. }) => self.navigate(Route::Album(song.album_id.clone())),
            ("details", Target::Song { song, .. }) => self.show_song_details(song),
            ("go-artist", Target::Song { song, .. }) => {
                let (id, credited) = song.linked_artist();
                let name = if credited.is_empty() { song.artist_label() } else { credited };
                let hint = crate::pages::hint(crate::pages::Kind::Artist, name, "", "");
                self.navigate_with(Route::Artist(id.to_string()), hint);
            }
            ("radio", Target::Song { song, .. }) => self.start_radio(song.clone()),
            ("remove-playlist", Target::Song { playlist: Some((playlist, chosen)), .. }) => {
                self.remove_chosen_from_playlist(playlist.clone(), std::slice::from_ref(chosen))
            }
            ("remove-queue", Target::Song { upcoming: Some(offset), opened_on, .. }) => {
                if !self.link_remove_from_menu(*offset) {
                    // This PC's own queue: the entry the menu was opened on, wherever it is now (J6).
                    // If it has come on since, or is gone, or the whole queue was replaced,
                    // nothing is taken.
                    let now = opened_on.as_ref().and_then(|opened| self.playback.borrow().place_now(opened, self.queue_number.get()));
                    match now {
                        Some(place) if !self.link_steering() => self.remove_upcoming(place),
                        _ => self.toast("The queue changed. Check it and try again."),
                    }
                }
            }
            ("star-all", Target::Songs { songs, .. }) | ("unstar-all", Target::Songs { songs, .. }) => {
                let like = id == "star-all";
                // Only the songs this changes anything for, each once.
                let chosen: Vec<Song> = songs.iter()
                    .filter(|song| self.is_starred(song) != like && crate::ids::may_like_or_add(song)).cloned().collect();
                let chosen = crate::ids::one_of_each(chosen, |song| &song.id);
                let changed = chosen.len();
                self.set_song_stars(chosen, like);
                self.toast(self.like_words(match (changed, like) {
                    (1, true) => "1 song added to Liked songs".to_string(),
                    (n, true) => format!("{n} songs added to Liked songs"),
                    (1, false) => "1 song removed from Liked songs".to_string(),
                    (n, false) => format!("{n} songs removed from Liked songs"),
                }));
            }
            ("remove-playlist", Target::Songs { playlist: Some((playlist, chosen)), .. }) => {
                self.remove_chosen_from_playlist(playlist.clone(), chosen)
            }
            ("download", _) => {
                let list = if let Target::Playlist { id, .. } = &target { Some(id.clone()) } else { None };
                if let Some(id) = &list {
                    self.keep_downloaded(id, true);
                }
                self.with_songs(target, move |ctl, songs| ctl.download_list(songs, list.as_deref()))
            }
            ("remove-download", Target::Song { song, .. }) => {
                if self.remove_downloads(std::slice::from_ref(&song.id)) {
                    self.toast("Download removed");
                }
            }
            ("pin", Target::Playlist { id, .. }) | ("unpin", Target::Playlist { id, .. }) => {
                use nexus_core::step::Change;
                let pinned = self.settings.borrow().pinned_playlists.contains(id);
                if self.choose(if pinned { Change::Unpin(id.clone()) } else { Change::Pin(id.clone()) }) {
                    self.show_playlists();
                }
            }
            ("cancel-download", Target::Song { song, .. }) => {
                self.cancel_downloads(std::slice::from_ref(&song.id));
                self.toast("Download cancelled");
            }
            ("remove-download", Target::Songs { songs, .. }) => {
                let ids: Vec<String> = songs.iter().map(|song| song.id.clone()).collect();
                self.confirm_remove_downloads(ids, None);
            }
            ("rename", Target::Playlist { id, name }) => {
                *self.prompt.borrow_mut() = Some(PromptAction::RenamePlaylist(id.clone()));
                self.open_prompt("Rename playlist", "", "Save", Some(name), false);
            }
            ("delete", Target::Playlist { id, name }) => {
                let id = id.clone();
                let message = crate::confirmation::Message::DeletePlaylist(&name).text();
                self.confirm_action("Delete this playlist?", &message, "Delete playlist", move |ctl| ctl.delete_playlist(id));
            }
            (other, _) => {
                if let Some(playlist_id) = other.strip_prefix("pl:") {
                    let playlist_id = playlist_id.to_string();
                    self.with_songs_of(target, true, move |ctl, songs| ctl.add_to_playlist(playlist_id, songs), |_| {});
                }
            }
        }
    }

    // ---- prompts -------------------------------------------------------------------------------

    pub fn open_prompt(&self, title: &str, message: &str, confirm: &str, text: Option<&str>, danger: bool) {
        let prompt = self.ui.global::<ui::Prompt>();
        prompt.set_cancel_label("Cancel".into());
        prompt.set_title(title.into());
        prompt.set_message(message.into());
        prompt.set_confirm_label(confirm.into());
        prompt.set_wants_text(text.is_some());
        prompt.set_text(text.unwrap_or_default().into());
        prompt.set_danger(danger);
        prompt.set_open(true);
        prompt.set_revision(prompt.get_revision().wrapping_add(1));
    }

    pub fn confirm_action(
        &self, title: &str, message: &str, button: &str, action: impl FnOnce(&Rc<Self>) + 'static,
    ) {
        *self.prompt.borrow_mut() = Some(PromptAction::Confirm(Confirmation::new(self.turn.get(), action)));
        self.open_prompt(title, message, button, None, true);
    }

    /// The menu on the + beside "Playlists".
    pub fn open_playlist_menu(&self, x: f32, y: f32) {
        let icons = self.ui.global::<ui::Icons>();
        let entries = vec![
            self.entry("new-playlist", "New playlist", icons.get_list_plus()),
            self.entry("new-mix", "New mix from rules", icons.get_list_music()),
            self.entry("import-spotify", "Import from Spotify", icons.get_download()),
        ];
        self.open_menu(Target::None, "", entries, x, y);
    }

    // ---- mixes made to rules -------------------------------------------------------------------

    /// The menu on a mix's page.
    fn mix_menu(&self, rule: Option<u64>, songs: Vec<Song>, title: &str, x: f32, y: f32) {
        let icons = self.ui.global::<ui::Icons>();
        let mut entries = Vec::new();
        if !songs.is_empty() {
            entries.push(self.entry("save-playlist", "Save as playlist", icons.get_list_plus()));
        }
        let rules = rule.and_then(|id| self.settings.borrow().rule_mixes.iter().find(|rules| rules.id == id).cloned());
        self.menu_rule.set(rules.as_ref().map(|rules| rules.id));
        if let Some(rules) = rules {
            use crate::mixes::{ADDED, ORDERS, PLAYED, SIZES};
            if !entries.is_empty() {
                entries.push(self.separator());
            }
            let pick = |index: u8, count: usize| (index as usize).min(count - 1);
            let years = match (rules.from_year, rules.to_year) {
                (0, 0) => "any".to_string(),
                (from, 0) => format!("from {from}"),
                (0, to) => format!("up to {to}"),
                (from, to) => format!("{from} to {to}"),
            };
            let mut choice = |id: &str, label: String, submenu: bool| {
                let mut entry = self.entry(id, &label, slint::Image::default());
                entry.submenu = submenu;
                entries.push(entry);
            };
            choice("rule:genre", format!("Genre: {}", if rules.genre.trim().is_empty() { "any" } else { rules.genre.trim() }), false);
            choice("rule:liked", format!("Liked songs only: {}", if rules.liked { "yes" } else { "no" }), false);
            choice("rule:years", format!("Years: {years}"), false);
            choice("rule:played", format!("Last played: {}", PLAYED[pick(rules.played, PLAYED.len())].0.to_lowercase()), true);
            choice("rule:added", format!("Added: {}", ADDED[pick(rules.added, ADDED.len())].0.to_lowercase()), true);
            choice("rule:order", format!("Order: {}", ORDERS[pick(rules.order, ORDERS.len())].to_lowercase()), true);
            choice("rule:size", format!("Length: {} songs", SIZES[pick(rules.size, SIZES.len())]), true);
            entries.push(self.separator());
            entries.push(self.entry("rule:rename", "Rename", icons.get_pencil()));
            let mut delete = self.entry("rule:delete", "Delete mix", icons.get_trash_2());
            delete.danger = true;
            entries.push(delete);
        }
        if !entries.is_empty() {
            self.open_menu(Target::Songs { songs, playlist: None }, title, entries, x, y);
        }
    }

    /// Something was chosen from a rule mix's menu.
    fn rule_chosen(self: &Rc<Self>, id: &str) {
        let Some(rule) = self.menu_rule.get() else { return self.close_menu() };
        let Some(rules) = self.settings.borrow().rule_mixes.iter().find(|rules| rules.id == rule).cloned() else {
            return self.close_menu();
        };
        // A choice from one of the lists below: "rule-set:<which>:<number>".
        if let Some((field, value)) = id.strip_prefix("rule-set:").and_then(|rest| rest.split_once(':')) {
            let value: u8 = value.parse().unwrap_or(0);
            self.close_menu();
            return self.change_rule(rule, |rules| match field {
                "played" => rules.played = value,
                "added" => rules.added = value,
                "order" => rules.order = value,
                _ => rules.size = value,
            });
        }
        let ask = |field: &'static str, title: &str, message: &str, now: String| {
            self.close_menu();
            *self.prompt.borrow_mut() = Some(PromptAction::RuleText { rule, field });
            self.open_prompt(title, message, "Set", Some(&now), false);
        };
        match id {
            "rule:played" | "rule:added" | "rule:order" | "rule:size" => self.open_submenu(id, -1.0, true),
            "rule:liked" => {
                self.close_menu();
                self.change_rule(rule, |rules| rules.liked = !rules.liked);
            }
            "rule:genre" => ask("genre", "Genre", "Part of a genre's name, such as “rock”. Leave it empty for any genre.", rules.genre.clone()),
            "rule:years" => {
                let now = match (rules.from_year, rules.to_year) {
                    (0, 0) => String::new(),
                    (from, 0) => format!("{from}-"),
                    (0, to) => format!("-{to}"),
                    (from, to) => format!("{from}-{to}"),
                };
                ask("years", "Years", "A year, or a range such as “1990-1999”, “2010-” or “-1985”. Leave it empty for any year.", now)
            }
            "rule:rename" => ask("name", "Rename the mix", "", rules.name.clone()),
            "rule:delete" => {
                self.close_menu();
                self.confirm_action(
                    "Delete this mix?",
                    &crate::confirmation::Message::DeleteMix(&rules.name).text(),
                    "Delete mix",
                    move |ctl| ctl.delete_mix(rule, &rules.name),
                );
            }
            _ => self.close_menu(),
        }
    }

    fn delete_mix(self: &Rc<Self>, id: u64, name: &str) {
        self.settings.borrow_mut().rule_mixes.retain(|rules| rules.id != id);
        self.rule_mixes_changed(id);
        self.toast(format!("Deleted “{name}”"));
        self.navigate(Route::Home);
    }

    /// Something typed for a rule. An empty answer clears the rule (but not the name).
    fn set_rule_text(self: &Rc<Self>, rule: u64, field: &str, text: &str) {
        let text = text.trim().to_string();
        self.change_rule(rule, |rules| match field {
            "genre" => rules.genre = text.clone(),
            "name" => {
                if !text.is_empty() {
                    rules.name = text.clone();
                }
            }
            _ => {
                // "1990-1999", "2010-", "-1985" or one year.
                let year = |part: &str| part.trim().parse::<u32>().ok().filter(|year| (1000..=9999).contains(year)).unwrap_or(0);
                (rules.from_year, rules.to_year) = match text.split_once(['-', '–']) {
                    Some((from, to)) => (year(from), year(to)),
                    None => (year(&text), year(&text)),
                };
            }
        });
    }

    fn new_rule_mix(self: &Rc<Self>, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let id = chrono::Utc::now().timestamp_millis() as u64;
        self.settings.borrow_mut().rule_mixes.push(crate::mixes::Rules { id, name: name.to_string(), size: 1, ..Default::default() });
        self.rule_mixes_changed(id);
        self.navigate(Route::Mix(format!("rule:{id}")));
        self.toast("Set its rules from the “…” menu");
    }

    fn change_rule(self: &Rc<Self>, rule: u64, change: impl FnOnce(&mut crate::mixes::Rules)) {
        if let Some(rules) = self.settings.borrow_mut().rule_mixes.iter_mut().find(|rules| rules.id == rule) {
            change(rules);
        }
        self.rule_mixes_changed(rule);
    }

    /// The rules of a mix changed (or it was made or deleted): keeps them, and has the mix
    /// and the row on Home that lists it made again.
    pub(crate) fn rule_mixes_changed(self: &Rc<Self>, rule: u64) {
        self.save_settings();
        crate::mixes::set_rules(self.settings.borrow().rule_mixes.clone());
        self.invalidate(&format!("mix:rule:{rule}"));
        let rules = self.settings.borrow().rule_mixes.iter().find(|rules| rules.id == rule).cloned();
        self.home_changed(|page| crate::pages::mix_changed(page, rule, rules.as_ref()));
        if self.current_route() == Some(Route::Mix(format!("rule:{rule}"))) {
            self.refresh();
        }
    }

    /// Everything the server says about a song, laid out to be read.
    fn show_song_details(&self, song: &Song) {
        let mut lines: Vec<String> = Vec::new();
        let mut line = |name: &str, value: String| {
            if !value.is_empty() {
                lines.push(format!("{name}: {value}"));
            }
        };
        let number = |n: u32, unit: &str| if n > 0 { format!("{n}{unit}") } else { String::new() };
        let date = |text: &str| {
            let at = crate::added::parse_time(text);
            if at > 0 { chrono::DateTime::from_timestamp(at, 0).map(|at| at.format("%-d %B %Y").to_string()).unwrap_or_default() } else { String::new() }
        };
        let artists = if song.artists.len() > 1 {
            song.artists.iter().map(|credit| credit.name.as_str()).collect::<Vec<_>>().join(", ")
        } else {
            song.artist_label().to_string()
        };
        line(if song.artists.len() > 1 { "Artists" } else { "Artist" }, artists);
        line("Album", song.album.clone());
        line("Track", match (song.disc_number, song.shown_track()) {
            (_, None) => String::new(),
            (disc, Some(track)) if disc > 1 => format!("{track}, disc {disc}"),
            (_, Some(track)) => track.to_string(),
        });
        line("Year", number(song.year, ""));
        line("Genre", song.genre.clone());
        line("Length", if song.duration > 0 { crate::controller::clock(song.duration) } else { String::new() });
        self.quality_wanted(song);
        let quality = self.file_quality(song);
        line("Format", File { suffix: &song.suffix, kbps: song.bit_rate, quality: quality.as_ref() }.details());
        line("Size", if song.size > 0 { format!("{:.1} MB", song.size as f64 / (1024.0 * 1024.0)) } else { String::new() });
        // (Aurral sends an empty set for a song it has no figure for.)
        let tags = self.tagged_since(song).as_ref().unwrap_or(song).replay_gain.clone().unwrap_or_default();
        let db = |of: &str, gain: Option<f32>| gain.map(|gain| format!("{of} {gain:+.1} dB"));
        let parts: Vec<String> = [db("song", tags.track_gain), db("album", tags.album_gain)].into_iter().flatten().collect();
        line("Levelling tags", if parts.is_empty() { "none".into() } else { parts.join(", ") });
        line("Played", match song.play_count {
            0 => "never".into(),
            1 => format!("once, on {}", date(&song.played)),
            n => format!("{n} times, last on {}", date(&song.played)),
        });
        line("Added to the library", date(&song.created));
        if let Some((kind, kbps)) = self.downloads.borrow().saved_as(song) {
            line("Downloaded as", format!("{}, about {kbps} kbps", kind.to_uppercase()));
        }
        self.close_menu();
        *self.prompt.borrow_mut() = None;
        let prompt = self.ui.global::<ui::Prompt>();
        self.open_prompt(&song.title, &lines.join("\n"), "Close", None, false);
        prompt.set_cancel_label("".into());
    }

    /// Asks which folder downloads should be kept in, then moves them there.
    pub fn change_downloads_folder(self: &Rc<Self>) {
        // A move unsettled: the way out is offered instead (C57-3 X2).
        if self.move_held() {
            return;
        }
        #[cfg(windows)]
        match crate::picker::pick_folder(&self.ui, "Choose a folder for downloads") {
            Some(Some(folder)) => return self.move_downloads(self.place_in(folder)),
            Some(None) => return,
            None => {}
        }
        // Without the system's folder window: ask for the place by name.
        *self.prompt.borrow_mut() = Some(PromptAction::DownloadsFolder);
        self.open_prompt("Downloads folder", "Type the folder to keep downloads in.", "Move downloads", Some(""), false);
    }

    /// The folder used when a person chooses `chosen`: one of 1.x's own inside it
    /// (`config::inside`), for 0.x may have kept its things there. The app's own folders, chosen
    /// by name, are what they are.
    pub(crate) fn place_in(&self, chosen: std::path::PathBuf) -> std::path::PathBuf {
        let own = [&self.paths.downloads, &self.paths.songs].iter().any(|own| chosen.starts_with(own));
        if own { chosen } else { crate::config::inside(&chosen) }
    }

    /// Asks which folder songs should be kept in as they play.
    pub fn change_songs_folder(self: &Rc<Self>) {
        #[cfg(windows)]
        match crate::picker::pick_folder(&self.ui, "Choose a folder for kept songs") {
            Some(Some(folder)) => return self.set_songs_folder(Some(self.place_in(folder))),
            Some(None) => return,
            None => {}
        }
        *self.prompt.borrow_mut() = Some(PromptAction::SongsFolder);
        self.open_prompt("Kept songs folder", "Type the folder to keep songs in as they play.", "Use this folder", Some(""), false);
    }

    /// Notes where songs are to be kept as they play (`None` for the app's own folder). The
    /// app goes on using the folder it started with until it's next opened; nothing is
    /// moved, since what's kept is only ever a copy of what's on the server.
    pub fn set_songs_folder(self: &Rc<Self>, folder: Option<std::path::PathBuf>) {
        if let Some(folder) = &folder {
            if std::fs::create_dir_all(folder).is_err() || !folder.is_dir() {
                return self.toast(format!("{} can't be used as a folder.", folder.display()));
            }
        }
        let text = folder.filter(|folder| *folder != self.paths.songs).map(|folder| folder.display().to_string()).unwrap_or_default();
        if self.settings.borrow().songs_dir == text {
            return;
        }
        self.settings.borrow_mut().songs_dir = text.clone();
        self.save_settings();
        self.push_settings();
        self.toast(if text.is_empty() {
            "Kept songs go back to the app's own folder the next time it starts.".to_string()
        } else {
            format!("Kept songs will go in {text} from the next time the app starts.")
        });
    }

    pub fn prompt_import_path(&self) {
        *self.prompt.borrow_mut() = Some(PromptAction::ImportPath);
        self.open_prompt(
            "Import from Spotify",
            "Type the folder your playlists were exported to, or the path of one file.",
            "Import",
            Some(""),
            false,
        );
    }

    pub fn prompt_new_playlist(self: &Rc<Self>, songs: Vec<Song>) {
        let (songs, left_out) = match crate::ids::for_a_playlist(songs) {
            Ok(songs) => songs,
            Err(why) => return self.toast(why),
        };
        *self.prompt.borrow_mut() = Some(PromptAction::CreatePlaylist(songs));
        self.open_prompt("Name your playlist", if left_out { crate::ids::LEFT_OUT } else { "" }, "Create playlist", Some(""), false);
    }

    /// Closing the popup returns the keyboard to the item that opened it.
    fn close_prompt(&self) {
        self.ui.global::<ui::Prompt>().set_open(false);
    }

    pub(crate) fn dismiss_prompt(&self) {
        self.prompt.borrow_mut().take();
        self.close_prompt();
    }

    pub(crate) fn prompt_confirmed(self: &Rc<Self>, text: &str) {
        self.close_prompt();
        let Some(action) = self.prompt.borrow_mut().take() else { return };
        let name = text.trim().to_string();
        match action {
            PromptAction::Confirm(action) => action.apply(self.turn.get(), self),
            PromptAction::RequestAll { connection, wants, fills } => self.request_all(connection, wants, fills),
            PromptAction::ImportPath => {
                if !name.is_empty() {
                    self.run_import(vec![std::path::PathBuf::from(name.trim_matches('"'))]);
                }
            }
            PromptAction::SavePreset => self.save_preset(&name),
            PromptAction::NewMix => self.new_rule_mix(&name),
            PromptAction::RuleText { rule, field } => self.set_rule_text(rule, field, &name),
            PromptAction::SongsFolder => {
                if !name.is_empty() {
                    self.set_songs_folder(Some(self.place_in(name.trim_matches('"').into())));
                }
            }
            PromptAction::DownloadsFolder => {
                if !name.is_empty() {
                    self.move_downloads(self.place_in(name.trim_matches('"').into()));
                }
            }
            PromptAction::CreatePlaylist(songs) => {
                if name.is_empty() {
                    return;
                }
                let ids: Vec<String> = songs.iter().map(|s| s.id.clone()).collect();
                let mut seen = std::collections::HashSet::new();
                let created_songs: Vec<Song> = songs.into_iter().filter(|s| seen.insert(s.id.clone())).collect();
                let label = name.clone();
                let observed = crate::journal::ActionTime::now();
                // A side bar reading asked meanwhile does not have it (C59 A2-5).
                self.sidebar_changing();
                self.request(
                    move |client| {
                        let playlist = crate::playlists::create(client, &name, &ids)?;
                        if let Some(observed) = &observed {
                            observed.playlist(crate::journal::recap::PlaylistChange::Created, &playlist.id, Some(&name), None);
                            observed.playlist_songs(crate::journal::recap::SongsChange::Added, &playlist.id, Some(&name), ids.iter().map(String::as_str));
                        }
                        Ok((playlist, ids))
                    },
                    move |ctl, result| match result {
                        Ok((mut playlist, ids)) => {
                            let at = chrono::Utc::now().timestamp();
                            let created_id = playlist.id.clone();
                            ctl.link_playlist_settled(Some(&created_id));
                            ctl.change_added(move |added| {
                                added.create(&created_id, &ids, at);
                            });
                            if !playlist.id.is_empty() && nexus_core::playlists::page_may_be_kept(&playlist.comment) {
                                if playlist.name.is_empty() {
                                    playlist.name = label.clone();
                                }
                                if playlist.songs.len() < created_songs.len() {
                                    playlist.songs = created_songs;
                                    playlist.song_count = playlist.songs.len() as u32;
                                    playlist.duration = playlist.songs.iter().map(|song| song.duration).sum();
                                }
                                let mut listed = playlist.clone();
                                listed.songs.clear();
                                let key = format!("playlist:{}", playlist.id);
                                let page = crate::pages::playlist_page(playlist);
                                ctl.keep_list(&key, &page);
                                let all = {
                                    let mut playlists = ctl.playlists.borrow_mut();
                                    if !playlists.iter().any(|p| p.id == listed.id) {
                                        playlists.push(listed);
                                        Some(playlists.clone())
                                    } else {
                                        None
                                    }
                                };
                                if let Some(all) = all {
                                    ctl.covers.playlists_listed(ctl, &all);
                                    ctl.playlist_picture(&key, false);
                                    ctl.show_playlists();
                                }
                            }
                            ctl.toast(format!("Created “{label}”"));
                            ctl.sidebar_changed();
                        }
                        Err(e) => {
                            ctl.sidebar_changed();
                            ctl.toast(e.to_string());
                        }
                    },
                );
            }
            PromptAction::RenamePlaylist(id) => {
                // (Deleted elsewhere meanwhile: nothing to rename, and nothing said: D2.)
                if name.is_empty() || self.list_is_gone(&format!("playlist:{id}")) {
                    return;
                }
                let key = format!("playlist:{id}");
                let prior_name = self.listening_playlist_name(&id);
                let observed = crate::journal::ActionTime::now();
                // A reading of the playlist, or of the side bar, asked meanwhile may have the
                // old name (C59).
                self.list_changing(&key);
                self.sidebar_changing();
                let renamed = (id.clone(), name.clone());
                self.request(
                    move |client| {
                        client.rename_playlist(&id, &name)?;
                        if let Some(observed) = &observed {
                            observed.playlist(crate::journal::recap::PlaylistChange::Renamed, &id, Some(&name), prior_name.as_deref());
                        }
                        Ok(())
                    },
                    move |ctl, result| {
                        ctl.list_changed(&key);
                        match result {
                            Ok(()) => {
                                // The side bar has the new name at once, and is read again.
                                ctl.playlist_renamed_here(&renamed.0, &renamed.1);
                                ctl.list_outdated(&key);
                                ctl.sidebar_changed();
                                ctl.link_playlist_settled(Some(&renamed.0));
                            }
                            Err(e) => {
                                ctl.sidebar_changed();
                                ctl.toast(e.to_string());
                            }
                        }
                    },
                );
            }
        }
    }

    fn delete_playlist(self: &Rc<Self>, id: String) {
        let key = format!("playlist:{id}");
        // (Deleted elsewhere meanwhile: already gone, and nothing said: D2.)
        if self.list_is_gone(&key) {
            return;
        }
        let page = Route::Playlist(id.clone());
        let name = self.listening_playlist_name(&id);
        let observed = crate::journal::ActionTime::now();
        self.sidebar_changing();
        self.request(
            move |client| {
                client.delete_playlist(&id)?;
                if let Some(observed) = &observed {
                    observed.playlist(crate::journal::recap::PlaylistChange::Deleted, &id, name.as_deref(), None);
                }
                Ok(())
            },
            move |ctl, result| match result {
                Ok(()) => {
                    // Its copies go, and none is made again by a reading on its way (C59).
                    ctl.list_deleted(&key);
                    // (Back to the usual choices, on every device.)
                    ctl.choose(nexus_core::step::Change::Usual { key: key.clone() });
                    if let Route::Playlist(id) = &page {
                        let id = id.clone();
                        ctl.link_playlist_settled(Some(&id));
                        ctl.change_added(move |added| {
                            added.forget(&id);
                        });
                    }
                    ctl.toast("Playlist deleted");
                    ctl.sidebar_changed();
                    if ctl.current_route() == Some(page) {
                        ctl.navigate(Route::Home);
                    }
                }
                Err(e) => {
                    ctl.sidebar_changed();
                    ctl.toast(e.to_string());
                }
            },
        );
    }

    // ---- playlists -----------------------------------------------------------------------------

    /// A playlist can't be changed offline (B2: no held playlist edits): the press is refused
    /// in words at once, and nothing changes. Returns whether it was.
    pub(crate) fn refuse_playlist_edit_offline(&self) -> bool {
        if !self.is_offline() {
            return false;
        }
        self.toast(if self.settings.borrow().offline {
            "Playlists can't be changed in Offline mode."
        } else {
            self.unreached("Playlists can't be changed while the server can't be reached.")
        });
        true
    }

    /// Adds songs to a playlist, but for those that are in it already: it holds a song once.
    pub fn add_to_playlist(self: &Rc<Self>, playlist_id: String, songs: Vec<Song>) {
        if self.refuse_playlist_edit_offline() {
            return;
        }
        if nexus_core::playlists::read_only(&playlist_id) {
            return self.toast(READ_ONLY);
        }
        let (songs, left_out) = match crate::ids::for_a_playlist(songs) {
            Ok(songs) => songs,
            Err(why) => return self.toast(why),
        };
        let id = playlist_id.clone();
        // The add ends in words by the limit from this press, check and add together (C66).
        let name = self.listening_playlist_name(&playlist_id).unwrap_or_else(|| "playlist".into());
        let untick_id = playlist_id.clone();
        let untick_songs: Vec<String> = songs.iter().map(|song| song.id.clone()).collect();
        let number = self.edit_waits(Box::new(move |ctl| {
            ctl.untick_recommended(&untick_id, &untick_songs);
            ctl.toast(format!("Not added to “{name}”. {}", crate::controller::own_lists::NO_ANSWER));
        }));
        let asked = std::time::Instant::now();
        let mark = self.list_mark();
        self.request(
            move |client| client.playlist(&id),
            move |ctl, result| {
                // (Answered after the limit said it was not added: nothing was.)
                if !ctl.edit_still_waits(number) {
                    return;
                }
                // If the playlist can't be read, add without the check: the add reads it
                // itself, and will report whatever is wrong.
                let Ok(playlist) = result else { return ctl.add_songs_to_playlist(playlist_id, songs, left_out, None, Some(number)) };
                ctl.keep_downloaded_playlist(playlist.clone(), asked, mark);
                // Note what's in it now, so the songs about to be added can be told apart.
                ctl.notice_added(&playlist_id, &playlist.songs);
                let now: Vec<String> = playlist.songs.iter().map(|song| song.id.clone()).collect();
                let mut fresh = crate::playlists::not_in(&now, songs.iter().map(|song| song.id.as_str()));
                if fresh.is_empty() {
                    ctl.edit_answered(number, &format!("playlist:{playlist_id}"));
                    return ctl.toast(and_left_out(crate::playlists::ALREADY.into(), left_out));
                }
                let mut new = songs;
                // (Each once, where it is chosen first.)
                new.retain(|song| fresh.iter().position(|id| *id == song.id).map(|at| fresh.remove(at)).is_some());
                ctl.add_songs_to_playlist(playlist_id, new, left_out, Some(now), Some(number));
            },
        );
    }

    /// The songs go in at once, wherever the playlist is shown, and the server is told (B2).
    /// `left_out`: others were chosen with them that no playlist takes, which is said.
    /// `read`: what the playlist holds, if that was just read; else songs may be in it already.
    /// Not answered by the limit (`limit`, begun at the press, or now), they come out again with
    /// words (C66).
    fn add_songs_to_playlist(self: &Rc<Self>, playlist_id: String, songs: Vec<Song>, left_out: bool, read: Option<Vec<String>>, limit: Option<u64>) {
        if self.refuse_playlist_edit_offline() {
            let untick: Vec<String> = songs.iter().map(|song| song.id.clone()).collect();
            self.untick_recommended(&playlist_id, &untick);
            if let Some(number) = limit {
                self.edit_answered(number, &format!("playlist:{playlist_id}"));
            }
            return;
        }
        let known_name = self.listening_playlist_name(&playlist_id);
        let name = known_name.clone().unwrap_or_else(|| "playlist".into());
        let observed = crate::journal::ActionTime::now();
        let ids: Vec<String> = songs.iter().map(|s| s.id.clone()).collect();
        let key = format!("playlist:{playlist_id}");
        // A reading of the playlist, or of the side bar (its count), asked meanwhile may not
        // have these songs (C59).
        self.list_changing(&key);
        self.sidebar_changing();
        let keep = self.adding_to_kept(&playlist_id, &songs).then(|| songs.clone());
        self.playlist_edited_here(&playlist_id, crate::controller::own_lists::ListEdit::Append(songs));
        let undo = (playlist_id.clone(), ids.clone());
        let at_limit: crate::controller::own_lists::AtLimit = {
            let (playlist_id, ids, key, name) = (playlist_id.clone(), ids.clone(), key.clone(), name.clone());
            Box::new(move |ctl| ctl.not_added(&playlist_id, ids, &key, &name, crate::controller::own_lists::NO_ANSWER))
        };
        let number = match limit {
            Some(number) => {
                self.edit_on_limit(number, at_limit);
                number
            }
            None => self.edit_waits(at_limit),
        };
        self.request(
            move |client| {
                let put = crate::playlists::add(client, &playlist_id, read, &ids)?;
                if let Some(observed) = observed.as_ref().filter(|_| !put.is_empty()) {
                    observed.playlist_songs(crate::journal::recap::SongsChange::Added, &playlist_id, known_name.as_deref(), put.iter().map(String::as_str));
                }
                let mut there = ids;
                there.retain(|id| !put.contains(id));
                Ok((playlist_id, put, there))
            },
            move |ctl, result| match result {
                Ok((playlist_id, ids, there)) => {
                    if let Some(mut songs) = keep {
                        songs.retain(|song| ids.contains(&song.id));
                        ctl.added_to_kept(&playlist_id, songs);
                    }
                    let at = chrono::Utc::now().timestamp();
                    let hinted = playlist_id.clone();
                    let nothing = ids.is_empty();
                    ctl.change_added(move |added| {
                        added.record(&playlist_id, &ids, at);
                    });
                    ctl.link_playlist_settled(Some(&hinted));
                    // (Answered after the limit said it was not added: the server's truth is
                    // read again, and nothing more said.)
                    if !ctl.edit_answered(number, &key) {
                        return;
                    }
                    if !there.is_empty() {
                        // Shown twice since the press: once again.
                        ctl.playlist_edited_here(&hinted, crate::controller::own_lists::ListEdit::Unappend(there));
                    }
                    ctl.list_changed(&key);
                    if !nothing {
                        ctl.recommended_after_add(&hinted);
                    }
                    let said = if nothing { crate::playlists::ALREADY.into() } else { format!("Added to “{name}”") };
                    ctl.toast(and_left_out(said, left_out));
                    // The playlist as kept (with the songs in) stays, and is asked for again:
                    // on screen, what else changed is taken in without a jump (C59).
                    ctl.list_outdated(&key);
                    ctl.sidebar_changed();
                }
                Err(e) => {
                    if ctl.edit_answered(number, &key) {
                        let (playlist_id, ids) = undo;
                        let gone = matches!(e, crate::subsonic::ApiError::Server { code: 70, .. });
                        let why = if gone { "That playlist is no longer on your server.".to_owned() } else { e.to_string() };
                        ctl.not_added(&playlist_id, ids, &key, &name, &why);
                        if gone {
                            ctl.playlist_gone(&key);
                            // (Said last: its page says that it was deleted.)
                            ctl.toast(format!("Not added to “{name}”. {why}"));
                        }
                    }
                }
            },
        );
    }

    /// Not added (D1), or not answered by the limit: the songs come out again wherever they
    /// went in (the rows, the count, the queue, both copies), and nothing else that changed
    /// meanwhile; the copy as it was stays, and is read again when it can be (if the add was
    /// done after all, that reading shows it).
    pub(crate) fn not_added(self: &Rc<Self>, playlist_id: &str, ids: Vec<String>, key: &str, name: &str, why: &str) {
        self.untick_recommended(playlist_id, &ids);
        self.playlist_edited_here(playlist_id, crate::controller::own_lists::ListEdit::Unappend(ids));
        self.list_changed(key);
        self.list_outdated(key);
        self.sidebar_changed();
        self.toast(format!("Not added to “{name}”. {why}"));
    }

    /// Takes songs out of the playlist on screen once the server confirms (C71 R3). While
    /// waiting, only the chosen rows dim and counts stay as the server has them; on confirmation
    /// the rows leave and the toast with Undo appears.
    fn remove_rows_from_playlist(self: &Rc<Self>, playlist_id: String, rows: &[usize]) {
        if self.refuse_playlist_edit_offline() {
            return;
        }
        let mut rows: Vec<usize> = rows.to_vec();
        rows.sort_unstable();
        rows.dedup();
        let before = {
            let page = self.page.borrow();
            if page.playlist.as_ref().is_none_or(|p| p.id != playlist_id) {
                return;
            }
            rows.retain(|&row| row < page.songs.len());
            page.songs.clone()
        };
        if rows.is_empty() {
            return;
        }
        let ids: Vec<String> = before.iter().map(|song| song.id.clone()).collect();
        let chosen = nexus_core::own_lists::chosen_at(&ids, rows.iter().copied());
        let dates = self.added.borrow().undo_dates(&playlist_id, &before, &rows);
        self.remove_playlist_confirming(playlist_id, ids, chosen, dates);
    }

    /// Writes a playlist out as a spreadsheet file: where the system's save window says, or
    /// (without one) into the app's own folder.
    fn export_playlist(self: &Rc<Self>, id: String, name: String) {
        let file = format!("{}.csv", crate::playlists::file_name(&name));
        #[cfg(windows)]
        let chosen = match crate::picker::pick_save(&self.ui, &file) {
            Some(None) => return,
            Some(path) => path,
            None => None,
        };
        #[cfg(not(windows))]
        let chosen: Option<std::path::PathBuf> = None;
        let native_picker = chosen.is_some();
        let path = chosen.unwrap_or_else(|| self.paths.exports.join(&file));
        match path.try_exists() {
            // The system's save dialog already asks before replacing a file. Only the
            // default export path needs a question from the app.
            Ok(true) if native_picker => self.export_playlist_to(id, name, path, true),
            Ok(true) => {
                let file = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                self.confirm_action(
                    "Replace this CSV file?",
                    &crate::confirmation::Message::ReplaceCsv(&file).text(),
                    "Replace file",
                    move |ctl| ctl.export_playlist_to(id, name, path, true),
                );
            }
            Ok(false) => self.export_playlist_to(id, name, path, false),
            Err(error) => self.toast(format!("Couldn't check {}. {error}", path.display())),
        }
    }

    fn export_playlist_to(self: &Rc<Self>, id: String, name: String, path: std::path::PathBuf, replace: bool) {
        self.request(
            move |client| client.playlist(&id).map(|playlist| (id, playlist)),
            move |ctl, result| {
                let (id, playlist) = match result {
                    Ok(found) => found,
                    Err(e) => return ctl.toast(format!("Couldn't export “{name}”. {e}")),
                };
                let added = ctl.added.borrow().dates(&id, &playlist.songs);
                let text = crate::playlists::csv(&playlist.songs, &added);
                if let Some(folder) = path.parent() {
                    let _ = std::fs::create_dir_all(folder);
                }
                // With a mark at the start that tells a spreadsheet the text is UTF-8.
                use std::io::Write;
                let bytes = format!("\u{feff}{text}");
                let written = if replace {
                    crate::config::write_surely(&path, bytes.as_bytes())
                } else {
                    std::fs::File::create_new(&path).and_then(|mut file| file.write_all(bytes.as_bytes()))
                };
                match written {
                    Ok(()) => ctl.toast(format!("Exported “{name}” to {}", path.display())),
                    Err(e) => ctl.toast(format!("Couldn't write {}. {e}", path.display())),
                }
            },
        );
    }

    /// Takes the songs a menu was opened on out of the playlist on screen, found by what they
    /// are and which copy, wherever the list has moved them since. If any of them has gone
    /// from it meanwhile, nothing is taken out and the person is told.
    fn remove_chosen_from_playlist(self: &Rc<Self>, playlist_id: String, chosen: &[(String, usize)]) {
        if self.page.borrow().playlist.as_ref().is_none_or(|p| p.id != playlist_id) {
            return;
        }
        match self.chosen_now(chosen) {
            Some(rows) => self.remove_rows_from_playlist(playlist_id, &rows),
            None => self.toast(if chosen.len() == 1 {
                "That song has changed place or gone from the playlist meanwhile. Nothing was removed."
            } else {
                "Some of those songs have changed place or gone from the playlist meanwhile. Nothing was removed."
            }),
        }
    }

    fn start_radio(self: &Rc<Self>, seed: Song) {
        let choice = self.link_choice();
        let asked = seed.clone();
        self.request(
            move |client| client.songs_like(&asked, 60, &Default::default()),
            move |ctl, result| {
                if !ctl.link_choice_done(choice) {
                    return;
                }
                match result {
                    Ok(similar) => ctl.play_radio_of(seed, similar),
                    Err(error) => ctl.toast(error.to_string()),
                }
            },
        );
    }

    /// `seed`, and then the songs like it.
    pub(crate) fn play_radio_of(self: &Rc<Self>, seed: Song, similar: Vec<Song>) {
        if similar.is_empty() {
            self.toast("No similar songs found.");
            return;
        }
        let context = format!("{} radio", seed.title);
        let origin = crate::journal::radio_origin(&seed.id);
        let mut songs = vec![seed];
        songs.extend(similar.into_iter().filter(|song| !crate::ids::same(&song.id, &songs[0].id)).collect::<Vec<_>>());
        self.play_songs_from_origin(songs, 0, &context, Asked::Radio, origin);
    }

    pub fn play_card(self: &Rc<Self>, card: &ui::Card, playing: bool) {
        let (id, title) = (card.id.to_string(), card.title.to_string());
        // The play button on what's already playing pauses and resumes it.
        let key = match card.kind {
            ui::CardKind::Album => format!("album:{id}"),
            ui::CardKind::Playlist => format!("playlist:{id}"),
            ui::CardKind::Mix => format!("mix:{id}"),
            _ => String::new(),
        };
        if self.in_a_jam() && !playing || self.link_controls_list(&key, playing) {
            return;
        }
        if !playing || self.is_playing_from(&key) {
            return self.set_playing(playing);
        }
        let target = match card.kind {
            ui::CardKind::Album => Target::Album { id, title: title.clone() },
            ui::CardKind::Playlist => Target::Playlist { id, name: title.clone() },
            ui::CardKind::Artist => Target::Artist { id, name: title.clone() },
            ui::CardKind::Genre | ui::CardKind::OutsideArtist => return,
            // The button on an album that isn't in the library asks for it.
            ui::CardKind::Request => {
                return self.ask_for_album_card(&id);
            }
            ui::CardKind::Mix => {
                // Made on the spot from the app's copy of the library.
                let Some(mix) = crate::search::current().and_then(|index| crate::mixes::one(&index, &id)) else { return };
                let list: Vec<String> = mix.songs.iter().map(|song| song.id.clone()).collect();
                let rows = (0..mix.songs.len()).collect();
                self.play_from.replace(Some(crate::playback::PlayFrom { key: format!("mix:{id}"), rows, list }));
                return self.play_songs(mix.songs, 0, &mix.title, Asked::List);
            }
        };
        self.play_target(target, title);
    }

    /// Plays an album, playlist or the like from the top (or shuffled, if it's set to be).
    fn play_target(self: &Rc<Self>, target: Target, name: String) {
        let source = target.route_key();
        let playlist = match &target {
            Target::Playlist { id, .. } => Some(id.clone()),
            _ => None,
        };
        let choice = self.link_choice();
        // One song from its menu is that song, and not a list with one in it (a Jam knows them apart).
        let asked = if matches!(target, Target::Song { .. }) { Asked::Song } else { Asked::List };
        self.with_songs_of(
            target,
            playlist.is_some(),
            move |ctl, all| {
                if !ctl.link_choice_done(choice) {
                    return;
                }
                // A playlist plays in the order its page shows it in.
                let rows: Vec<usize> = match &playlist {
                    Some(id) => ctl.playlist_order(id, &all),
                    None => (0..all.len()).collect(),
                };
                let songs: Vec<Song> = rows.iter().filter_map(|&row| all.get(row).cloned()).collect();
                let list = all.iter().map(|song| song.id.clone()).collect();
                ctl.play_from.replace(source.map(|key| crate::playback::PlayFrom { key, rows, list }));
                ctl.play_songs(songs, 0, &name, asked)
            },
            move |ctl| { ctl.link_choice_done(choice); },
        );
    }

    // ---- likes ---------------------------------------------------------------------------------

    pub fn toggle_song_star(self: &Rc<Self>, song: &Song) {
        if song.id.is_empty() {
            // A row that only names a song (one an import couldn't find), not one in the library.
            return;
        }
        if crate::ids::not_in_library(song) {
            return self.toast(crate::ids::NOT_IN_LIBRARY);
        }
        if !crate::ids::may_like_or_add(song) {
            return self.toast(crate::ids::NOT_YOURS);
        }
        let starred = !self.is_starred(song);
        self.press_likes(std::slice::from_ref(song), starred);
        self.toast(self.like_words(if starred { "Added to Liked songs" } else { "Removed from Liked songs" }.to_string()));
    }

    /// Likes or unlikes these songs. Liked songs shows it at once, open or not, online or
    /// offline (C59): a like goes in at the top, an unlike leaves it. Each song's presses reach
    /// the server in order (`press_likes`).
    fn set_song_stars(self: &Rc<Self>, songs: Vec<Song>, starred: bool) {
        self.press_likes(&songs, starred);
    }

    pub fn toggle_page_star(self: &Rc<Self>) {
        let Some((_, id)) = self.page.borrow().star.clone() else { return };
        let starred = !self.ui.global::<ui::View>().get_starred();
        self.set_star("albumId", id, starred);
        self.toast(if starred { "Added to liked albums" } else { "Removed from liked albums" });
    }

    pub(crate) fn apply_star(self: &Rc<Self>, kind: &str, id: &str, starred: bool) {
        self.stars.borrow_mut().insert(crate::ids::recording(id).into_owned(), starred);
        if kind == "id" {
            crate::search::note_liked(id, starred);
            self.song_star_changed(id, starred);
        } else if self.page.borrow().star.as_ref().is_some_and(|(_, page_id)| page_id == id) {
            self.ui.global::<ui::View>().set_starred(starred);
        }
    }

    fn set_star(self: &Rc<Self>, kind: &'static str, id: String, starred: bool) {
        self.star_saving(kind, id, starred, true);
    }

    /// `set_star` (an album; a song's like is `star_song_saving`); offline, `save` false
    /// leaves writing it down to the caller.
    fn star_saving(self: &Rc<Self>, kind: &'static str, id: String, starred: bool, save: bool) {
        self.apply_star(kind, &id, starred);
        // Lists of liked albums are now out of date (Liked songs holds songs only).
        self.invalidate("albums:");
        let change = crate::offline::Pending::star(kind, id.clone(), starred);
        self.submit_saving(change, move |ctl, reason| {
            ctl.apply_star(kind, &id, !starred);
            ctl.toast(format!("That didn't save. {reason}"));
        }, save);
    }

    // ---- callbacks from the interface ----------------------------------------------------------

    pub fn wire_actions(self: &Rc<Self>) {
        let menu = self.ui.global::<ui::Menu>();
        menu.on_activated(|id| {
            with(|ctl| ctl.menu_activated(&id));
        });
        menu.on_dismissed(|| {
            with(|ctl| ctl.close_menu());
        });
        menu.on_move(|delta| {
            with(|ctl| ctl.move_menu_cursor(delta));
        });
        menu.on_open_sub(|id, row_y, keyboard| {
            with(|ctl| ctl.open_submenu(&id, row_y, keyboard));
        });
        menu.on_open_sub_from_keys(|| {
            with(|ctl| ctl.open_submenu_from_keys());
        });
        menu.on_close_sub(|| {
            with(|ctl| ctl.close_submenu());
        });
        menu.on_accept(|| {
            with(|ctl| ctl.accept_menu());
        });
        let prompt = self.ui.global::<ui::Prompt>();
        prompt.on_confirmed(|text| {
            with(|ctl| ctl.prompt_confirmed(&text));
        });
        prompt.on_cancelled(|| {
            with(|ctl| {
                drop(ctl.prompt.borrow_mut().take());
                ctl.close_prompt();
            });
        });
        prompt.on_dismissed(|| {
            with(|ctl| {
                ctl.dismiss_prompt();
            });
        });
    }
}

#[cfg(test)]
mod recap_tests {
    use super::*;
    use crate::journal::tests::JournalProbe;
    use crate::subsonic::{Client, fake};
    use std::io::Write as _;
    use std::time::{Duration, Instant};

    #[test]
    fn recap_records_the_actions_that_the_windows_adapter_carries_out() {
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-recap-ui")));
        let paths = crate::config::Paths::in_dir(&folder);
        let event_loop = crate::controller::test_loop::take();
        let callbacks = &event_loop.jobs;
        let ctl = Controller::test_window(paths);
        let probe = JournalProbe::active();
        let address = fake::server(|target, _, stream| {
            let path = target.split_once('?').unwrap_or((target, "")).0;
            if target.contains("id=refused") {
                let body = r#"{"subsonic-response":{"status":"failed","error":{"code":70,"message":"gone"}}}"#;
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            } else if target.contains("id=queued") {
                let body = "not a Subsonic response";
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            } else {
                fake::ok(stream, match path {
                    "/rest/createPlaylist" => r#""playlist":{"id":"made","name":"Made"}"#,
                    "/rest/getPlaylists" => r#""playlists":{"playlist":[{"id":"p","name":"List","songCount":1}]}"#,
                    "/rest/getPlaylist" => r#""playlist":{"id":"p","name":"List","songCount":1,"entry":[{"id":"present","title":"Present"}]}"#,
                    _ => "",
                });
            }
        });
        let client = Client::new(&address, "fixture", "fixture");
        ctl.set_test_client(client.clone());

        let take = |count: usize| {
            let mut found = Vec::new();
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                found.extend(probe.actions());
                if found.len() >= count { break; }
                assert!(Instant::now() < until, "only recorded {found:?}");
                if let Ok(job) = callbacks.recv_timeout(Duration::from_millis(20)) { job(); }
            }
            assert_eq!(found.len(), count, "{found:?}");
            found
        };
        let kinds = |rows: Vec<serde_json::Value>| rows.into_iter().map(|row| row["kind"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        let song = |id: &str| Song { id: id.into(), title: "Present".into(), artist: "Fictional Artist".into(), ..Default::default() };

        ctl.toggle_song_star(&song("online"));
        assert_eq!(take(1)[0]["target_id"], "online");
        ctl.toggle_song_star(&song("refused"));
        let until = Instant::now() + Duration::from_secs(5);
        while ctl.stars.borrow().get("refused") != Some(&false) {
            callbacks.recv_timeout(until.saturating_duration_since(Instant::now())).unwrap()();
        }
        assert!(probe.actions().is_empty());

        ctl.prompt_new_playlist(vec![song("present")]);
        ctl.prompt_confirmed("Made");
        assert_eq!(kinds(take(2)), ["playlist_created", "playlist_songs_added"]);
        *ctl.prompt.borrow_mut() = Some(PromptAction::RenamePlaylist("p".into()));
        ctl.prompt_confirmed("Renamed");
        assert_eq!(kinds(take(1)), ["playlist_renamed"]);
        ctl.add_songs_to_playlist("p".into(), vec![song("added")], false, None, None);
        assert_eq!(take(1)[0]["song_ids"], serde_json::json!(["added"]));
        let expected = vec!["present".into()];
        ctl.edit_playlist("p".into(), expected.clone(),
            crate::playlists::Edit::Remove(vec![crate::playlists::spot(&expected, 0).unwrap()]));
        let removed = take(1);
        assert_eq!(removed[0]["kind"], "playlist_songs_removed");
        assert_eq!(removed[0]["song_ids"], serde_json::json!(["present"]));
        ctl.open_menu(Target::Playlist { id: "p".into(), name: "List".into() }, "List", Vec::new(), 0., 0.);
        ctl.menu_activated("delete");
        assert!(probe.actions().is_empty());
        ctl.prompt_confirmed("");
        assert_eq!(kinds(take(1)), ["playlist_deleted"]);

        let csv = folder.join("Imported.csv");
        std::fs::write(&csv, "Track Name,Artist Name\nPresent,Fictional Artist\n").unwrap();
        let index = crate::search::Index::new(crate::search::Library {
            songs: vec![song("present")], ..Default::default()
        });
        let observation = crate::journal::ActionTime::now().unwrap();
        let imported = crate::import::run(&client, &index, &[csv], Some(&observation)).unwrap();
        assert_eq!(imported[0].added, 1);
        assert_eq!(kinds(take(2)), ["playlist_created", "playlist_songs_added"]);

        crate::downloads::recap_test_complete_download(&ctl);
        assert_eq!(kinds(take(1)), ["download_added"]);
        // C57-3 (W1b, W2): while a stopped move is being finished or can't be settled, a
        // removal is held back (never asked, never done) and nothing new is downloaded.
        for standing in [
            nexus_core::moving::Standing::Finishing { chosen: "E:\\Music".into() },
            nexus_core::moving::Standing::Unsettled { chosen: "E:\\Music".into(), why: nexus_core::moving::Why::Stuck { back: None, count: 1 } },
        ] {
            *ctl.move_standing.borrow_mut() = standing;
            ctl.confirm_remove_downloads(vec!["downloaded".into()], None);
            ctl.prompt_confirmed("");
            ctl.download_songs(vec![song("held")]);
            assert!(ctl.downloads.borrow().has("downloaded") && ctl.downloads.borrow().pending_count() == 0);
            assert!(probe.actions().is_empty());
        }
        *ctl.move_standing.borrow_mut() = nexus_core::moving::Standing::Settled;
        ctl.confirm_remove_downloads(vec!["downloaded".into(), "downloaded".into()], None);
        assert!(probe.actions().is_empty());
        ctl.prompt_confirmed("");
        assert_eq!(kinds(take(1)), ["download_removed"]);
        ctl.confirm_remove_downloads(vec!["downloaded".into()], None);
        assert!(probe.actions().is_empty());
        // X2, X4: a move's record that can't be read: Change offers to give it up ("Keep
        // waiting" first); given up, the record is set aside (not deleted) and the hold lifts.
        let record_file = crate::downloads::move_record_file(&ctl.paths.settings, &ctl.account());
        std::fs::write(&record_file, b"{cut sh").unwrap();
        *ctl.move_standing.borrow_mut() = nexus_core::moving::Standing::Unsettled {
            chosen: String::new(), why: nexus_core::moving::Why::RecordUnread,
        };
        ctl.change_downloads_folder();
        let prompt = ctl.ui.global::<crate::ui::Prompt>();
        assert_eq!((prompt.get_title().as_str(), prompt.get_cancel_label().as_str(), prompt.get_confirm_label().as_str()),
            ("Give up the unfinished move?", "Keep waiting", "Give up the move"));
        assert!(prompt.get_message().contains("can't be read"));
        ctl.prompt_confirmed("");
        assert_eq!(*ctl.move_standing.borrow(), nexus_core::moving::Standing::Settled);
        assert!(!record_file.exists());
        assert!(std::fs::read_dir(record_file.parent().unwrap()).unwrap().flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains(".damaged-")), "set aside, not deleted");
        assert!(probe.actions().is_empty());

        ctl.toggle_song_star(&song("queued"));
        assert_eq!(take(1)[0]["target_id"], "queued");
        ctl.set_offline_mode(true);
        ctl.set_offline_mode(true);
        assert_eq!(kinds(take(1)), ["offline_switched"]);
        ctl.toggle_song_star(&song("offline"));
        assert_eq!(take(1)[0]["target_id"], "offline");
        ctl.set_song_stars(vec![song("all-a"), song("all-b")], true);
        assert_eq!(take(2).iter().map(|row| row["target_id"].as_str().unwrap()).collect::<Vec<_>>(), ["all-a", "all-b"]);
        ctl.set_offline_mode(false);
        assert_eq!(take(1)[0]["offline_mode"], false);
        ctl.release_test_window();
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// C87: a song that only waits for the server offers "Cancel download", which takes it off
    /// what waits, here and at the next start, and off what Retry failed would fetch.
    #[test]
    fn a_song_that_only_waits_for_the_server_can_be_cancelled() {
        let event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(format!("nexus-c87-cancel-{}", fastrand::u64(..)));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:1", "walker", "p"));
        let song = |id: &str| Song { id: id.into(), title: "Made-up Song".into(), artist: "Fictional Artist".into(), ..Default::default() };
        let file = crate::downloads::waiting_file(&ctl.paths.settings, &ctl.account());
        std::fs::write(&file, serde_json::to_vec(&[song("waits"), song("too")]).unwrap()).unwrap();
        ctl.restore_waiting();
        let offers = |id: &str| {
            ctl.song_menu(song(id), None, None, 0., 0.);
            let entries: Vec<String> = ctl.ui.global::<ui::Menu>().get_entries().iter().map(|entry| entry.id.to_string()).collect();
            ["download", "cancel-download", "remove-download"].into_iter().find(|id| entries.iter().any(|entry| entry == id))
        };
        assert_eq!(offers("other"), Some("download"));
        assert_eq!(offers("waits"), Some("cancel-download"));
        ctl.menu_activated("cancel-download");
        assert_eq!(offers("waits"), Some("download"));
        assert_eq!(ctl.downloads.borrow().pending_count(), 1);
        assert!(ctl.saver.flush());
        let kept: Vec<Song> = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(kept.iter().map(|song| song.id.as_str()).collect::<Vec<_>>(), ["too"]);
        // One that was tried and not reached: cancelled, it is no longer said as failed either.
        ctl.download_songs(vec![song("tried")]);
        let until = Instant::now() + Duration::from_secs(10);
        while ctl.downloads.borrow().trouble().is_empty() {
            event_loop.jobs.recv_timeout(until.saturating_duration_since(Instant::now())).unwrap()();
        }
        assert_eq!(offers("tried"), Some("cancel-download"));
        ctl.menu_activated("cancel-download");
        assert_eq!((offers("tried"), ctl.downloads.borrow().trouble().as_str()), (Some("download"), ""));
        assert_eq!(ctl.downloads.borrow().pending_count(), 1);
        ctl.turn.set(ctl.turn.get().wrapping_add(1));
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A song Aurral picked for a playlist of its own plays, queues and downloads; liked or put in a
/// playlist it would go into the library, past the Requests page: that is offered nowhere.
#[cfg(test)]
mod flow_tests {
    use super::*;

    #[test]
    fn a_song_of_a_flow_is_offered_no_heart_and_no_playlist_but_plays() {
        let _event_loop = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-flow")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&folder));
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = asked.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            heard.lock().unwrap().push(target.split('?').next().unwrap_or_default().to_string());
            crate::subsonic::fake::ok(stream, "")
        });
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        let song = |id: &str, size: u64| Song { id: id.into(), title: "Low tide".into(), size, duration: 240, suffix: "flac".into(), ..Default::default() };
        let (flow, own) = (song("flow-song:6f0d2f2e:81c0a9f8", 0), song("song:recording:low", 700));
        let offered = || ctl.ui.global::<ui::Menu>().get_entries().iter().map(|entry| entry.id.to_string()).filter(|id| !id.is_empty()).collect::<Vec<_>>();
        let barred = ["add-to", "star", "rate", "star-all"];
        let said = || ctl.ui.global::<ui::Toast>().get_text().to_string();

        ctl.open_song_menu(flow.clone(), 0., 0.);
        let menu = offered();
        assert!(["add-queue", "download", "details"].iter().all(|id| menu.iter().any(|there| there == id)), "{menu:?}");
        assert!(!menu.iter().any(|id| barred.contains(&id.as_str())), "{menu:?}");
        ctl.open_song_menu(own.clone(), 0., 0.);
        assert!(["add-to", "star"].iter().all(|id| offered().iter().any(|there| there == id)));
        ctl.songs_menu(vec![flow.clone(), flow.clone()], None, 0., 0.);
        assert!(!offered().iter().any(|id| barred.contains(&id.as_str())));

        // Of several, only the others.
        ctl.songs_menu(vec![flow.clone(), own.clone()], None, 0., 0.);
        assert!(["add-to", "star-all"].iter().all(|id| offered().iter().any(|there| there == id)));
        ctl.menu_activated("star-all");
        assert!(ctl.is_starred(&own) && !ctl.is_starred(&flow));

        // The heart of a row, of the bar and the small player, and of the taskbar: none; and a
        // press that gets there all the same (a drag on a playlist, say) asks the server nothing.
        assert!(ctl.track_row(&flow).no_heart && !ctl.track_row(&flow).unavailable && !ctl.track_row(&own).no_heart);
        ctl.play_songs(vec![flow.clone()], 0, "", Asked::Song);
        assert_eq!(ctl.playback.borrow().current().map(|song| song.id.clone()), Some(flow.id.clone()));
        assert!(ctl.ui.global::<ui::Player>().get_track().no_heart);
        ctl.sync_tray();
        assert_eq!(ctl.tray_can_like(), Some(false));
        for press in [
            &|| ctl.toggle_current_star(),
            &|| ctl.toggle_song_star(&flow),
            &|| ctl.add_to_playlist("p".into(), vec![flow.clone()]),
            &|| ctl.prompt_new_playlist(vec![flow.clone()]),
        ] as [&dyn Fn(); 4] {
            ctl.toast("");
            press();
            assert_eq!(said(), crate::ids::NOT_YOURS);
        }
        assert!(!ctl.is_starred(&flow) && !ctl.ui.global::<ui::Prompt>().get_open());
        assert!(!asked.lock().unwrap().iter().any(|path| path.contains("laylist")), "{asked:?}");

        // Left out of a mix, or missing from one: the question for the new playlist's name says so.
        let missing = song("shared-song:81c0a9f8:12", 0);
        ctl.prompt_new_playlist(vec![missing.clone()]);
        assert_eq!((said().as_str(), ctl.ui.global::<ui::Prompt>().get_open()), (crate::ids::NOT_IN_LIBRARY, false));
        for (songs, words) in [(vec![own.clone(), flow.clone()], crate::ids::LEFT_OUT), (vec![missing, own.clone()], crate::ids::LEFT_OUT), (vec![own.clone()], ""), (vec![], "")] {
            let kept = usize::from(!songs.is_empty());
            ctl.songs_menu(songs.clone(), None, 0., 0.);
            if songs.is_empty() { ctl.prompt_new_playlist(songs) } else { ctl.menu_activated("pl-new") }
            assert_eq!(ctl.ui.global::<ui::Prompt>().get_message(), words);
            assert!(matches!(&*ctl.prompt.borrow(), Some(PromptAction::CreatePlaylist(songs)) if songs.len() == kept));
            ctl.dismiss_prompt();
        }
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// WS2b: the menu of an artist the server can't find, though songs of the library credit them
    /// (a guest): Play, Play next and Add to queue take the songs their page shows. With nobody
    /// credited by that ID, what the server said, and the queue is left as it was.
    #[test]
    fn the_menu_of_a_guest_plays_and_queues_the_songs_that_credit_them() {
        let events = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-guest-menu")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&folder));
        let address = crate::subsonic::fake::server(|target, _, stream| match target.split('?').next() {
            Some("/rest/getArtist") => crate::subsonic::fake::failed(stream, 70),
            _ => crate::subsonic::fake::ok(stream, ""),
        });
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        let song = |id: &str, title: &str, guest: &str| Song {
            id: id.into(), title: title.into(), size: 700, duration: 240, artist_id: "art-pine".into(),
            artists: vec![crate::subsonic::Credit { id: guest.into(), ..Default::default() }], ..Default::default()
        };
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
            songs: vec![song("s-2", "Shade", "art-cedar"), song("s-1", "Leaves", "art-cedar"), song("s-3", "Roots", "art-pine")],
            ..Default::default()
        })));
        let said = || ctl.ui.global::<ui::Toast>().get_text().to_string();
        let queue = || ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
        let press = |artist: &str, entry: &str, done: &dyn Fn() -> bool| {
            ctl.toast("");
            ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Artist, id: artist.into(), title: "Cedar".into(), ..Default::default() }, 0., 0.);
            ctl.menu_activated(entry);
            while !done() {
                events.jobs.recv_timeout(std::time::Duration::from_secs(20)).expect("an answer")();
            }
        };
        let missing = "The server couldn't find that item.";
        press("art-cedar", "play", &|| !queue().is_empty() || said() == missing);
        assert_eq!(queue(), ["s-1", "s-2"], "{}", said());
        press("art-cedar", "add-queue", &|| said() == "Added to queue" || said() == missing);
        assert_eq!((said().as_str(), queue().len()), ("Added to queue", 4));
        assert!(!queue().iter().any(|id| id == "s-3"));
        for entry in ["play", "add-queue"] {
            press("art-juniper", entry, &|| said() == missing);
            assert_eq!(queue().len(), 4);
        }
        crate::search::set_current(None);
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// "Start radio from this song" of a flow's song, which Aurral has nothing like: its artist's.
    /// Told apart: nothing like it, and a server that can't be asked.
    #[test]
    fn a_radio_of_a_flows_song_is_its_artists_and_no_answer_is_not_nothing_found() {
        let events = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-flow-radio")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&folder));
        let address = crate::subsonic::fake::server(|target, _, stream| {
            let like = target.contains("getSimilarSongs") && target.contains("artist") && !target.contains("nobody");
            crate::subsonic::fake::ok(stream, if like { r#""similarSongs":{"song":[{"id":"song:recording:one"},{"id":"song:recording:two"}]}"# } else { "" });
        });
        ctl.set_test_client(crate::subsonic::Client::new(&address, "walker", "made-up"));
        let song = |artist: &str| Song { id: "flow-song:6f0d2f2e:81c0a9f8".into(), title: "Low tide".into(), artist_id: format!("artist:name:artist:{artist}"), ..Default::default() };
        let said = || ctl.ui.global::<ui::Toast>().get_text().to_string();
        let press = |artist: &str, done: &dyn Fn() -> bool| {
            ctl.toast("");
            ctl.open_song_menu(song(artist), 0., 0.);
            ctl.menu_activated("radio");
            while !done() {
                events.jobs.recv_timeout(std::time::Duration::from_secs(20)).expect("an answer")();
            }
        };
        press("the lanterns", &|| ctl.playback.borrow().queue.len() == 3 || !said().is_empty());
        let queue = || ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
        assert_eq!(queue(), ["flow-song:6f0d2f2e:81c0a9f8", "song:recording:one", "song:recording:two"]);
        press("nobody", &|| said().starts_with("No similar"));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "walker", "made-up"));
        press("the lanterns", &|| said().starts_with("Can't reach the server."));

        // Song details: a song Aurral has no figure for says so.
        for (tags, line) in [(Some(crate::subsonic::ReplayGain::default()), "Levelling tags: none"), (None, "Levelling tags: none"),
            (Some(crate::subsonic::ReplayGain { track_gain: Some(-6.5), ..Default::default() }), "Levelling tags: song -6.5 dB")] {
            ctl.open_song_menu(Song { replay_gain: tags, ..song("the lanterns") }, 0., 0.);
            ctl.menu_activated("details");
            let message = ctl.ui.global::<ui::Prompt>().get_message().to_string();
            assert!(message.lines().any(|said| said == line), "{message}");
            ctl.dismiss_prompt();
        }
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// BT2: song details omit implausible track numbers (> 9999, such as a date prefix on an
    /// untagged file) just like songs with no track number, while keeping ordinary track and disc
    /// numbers.
    #[test]
    fn song_details_omits_implausible_track_numbers_like_a_date_prefix() {
        let _loop = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-details-track")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&folder));
        let details = |disc: u32, track: u32| {
            ctl.open_song_menu(Song { id: "s1".into(), title: "Snow".into(), disc_number: disc, track, ..Default::default() }, 0., 0.);
            ctl.menu_activated("details");
            let message = ctl.ui.global::<ui::Prompt>().get_message().to_string();
            ctl.dismiss_prompt();
            message.lines().find(|line| line.starts_with("Track:")).map(str::to_owned)
        };
        assert_eq!(details(1, 0), None);
        assert_eq!(details(1, 20_241_224), None);
        assert_eq!(details(2, 10_000), None);
        assert_eq!(details(1, 7).as_deref(), Some("Track: 7"));
        assert_eq!(details(2, 7).as_deref(), Some("Track: 7, disc 2"));
        assert_eq!(details(1, 9999).as_deref(), Some("Track: 9999"));
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// WIN-MENUS item 7: Play next is absent from every app menu (song, multi-select, queue,
    /// album, artist, playlist) while Add to queue remains.
    #[test]
    fn play_next_is_absent_from_all_app_menus() {
        let _loop = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-no-play-next")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&folder));
        let song = |id: &str, title: &str| Song {
            id: id.into(),
            title: title.into(),
            artist: "Pine".into(),
            artist_id: "art1".into(),
            album: "Rain".into(),
            album_id: "alb1".into(),
            size: 700,
            duration: 240,
            ..Default::default()
        };
        let s1 = song("song:recording:one", "One");
        let s2 = song("song:recording:two", "Two");
        let entries = || -> Vec<(String, String)> {
            ctl.ui
                .global::<ui::Menu>()
                .get_entries()
                .iter()
                .filter(|entry| !entry.separator)
                .map(|entry| (entry.id.to_string(), entry.label.to_string()))
                .collect()
        };
        let check = |kind: &str| {
            let list = entries();
            assert!(
                !list.iter().any(|(id, label)| id == "play-next" || label == "Play next"),
                "{kind}: Play next must be removed: {list:?}",
            );
            assert!(
                list.iter().any(|(id, label)| id == "add-queue" && label == "Add to queue"),
                "{kind}: Add to queue must stay: {list:?}",
            );
        };

        ctl.open_song_menu(s1.clone(), 0., 0.);
        check("song");

        ctl.songs_menu(vec![s1.clone(), s2.clone()], None, 0., 0.);
        check("songs");

        {
            let mut pb = ctl.playback.borrow_mut();
            pb.queue = vec![s1.clone(), s2.clone()];
            pb.order = vec![0, 1];
            pb.cursor = 0;
        }
        ctl.open_queue_menu(0, 0., 0.);
        check("queue");

        for (kind, name) in [
            (ui::CardKind::Album, "album"),
            (ui::CardKind::Artist, "artist"),
            (ui::CardKind::Playlist, "playlist"),
        ] {
            ctl.open_card_menu(
                &ui::Card { kind, id: format!("{name}-1").into(), title: name.into(), ..Default::default() },
                0.,
                0.,
            );
            check(name);
        }

        // Activating "play-next" directly does nothing.
        ctl.toast("");
        ctl.open_song_menu(s1.clone(), 0., 0.);
        ctl.menu_activated("play-next");
        assert_eq!(ctl.playback.borrow().queue.len(), 2);
        assert_eq!(ctl.ui.global::<ui::Toast>().get_text().as_str(), "");

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// WIN-MENUS item 6: Rate and stars are absent from song menus, song details, and rule-mix
    /// menus, while Liked songs stay and stored rating fields remain untouched.
    #[test]
    fn rate_and_stars_are_absent_from_menus_details_and_mix_rules() {
        let _loop = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-no-rate")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&folder));
        let entries = || -> Vec<(String, String)> {
            ctl.ui
                .global::<ui::Menu>()
                .get_entries()
                .iter()
                .filter(|entry| !entry.separator)
                .map(|entry| (entry.id.to_string(), entry.label.to_string()))
                .collect()
        };

        let unrated = Song {
            id: "song:recording:unrated".into(),
            title: "Glass".into(),
            artist: "Pine".into(),
            artist_id: "art1".into(),
            album: "Rain".into(),
            album_id: "alb1".into(),
            size: 700,
            duration: 240,
            ..Default::default()
        };
        let rated = Song { id: "song:recording:rated".into(), user_rating: 4, ..unrated.clone() };

        for (kind, song) in [("unrated", &unrated), ("rated", &rated)] {
            ctl.open_song_menu(song.clone(), 0., 0.);
            let list = entries();
            assert!(
                !list.iter().any(|(id, label)| id == "rate" || label.contains("Rate") || label.contains("star")),
                "{kind}: Rate must be removed from song menu: {list:?}",
            );
            assert!(
                list.iter().any(|(id, label)| id == "star" && label == "Add to Liked songs"),
                "{kind}: Liked songs must stay: {list:?}",
            );
        }

        // Activating "rate" or "rate:4" does nothing.
        ctl.toast("");
        ctl.open_song_menu(unrated.clone(), 0., 0.);
        ctl.menu_activated("rate");
        assert_ne!(ctl.ui.global::<ui::Menu>().get_title().as_str(), "Rate");
        ctl.open_song_menu(unrated.clone(), 0., 0.);
        ctl.menu_activated("rate:4");
        assert!(ctl.pending.borrow().is_empty());
        assert_eq!(ctl.ui.global::<ui::Toast>().get_text().as_str(), "");

        // Song details omit "Your rating" even when a stored rating exists on the song.
        ctl.open_song_menu(rated.clone(), 0., 0.);
        ctl.menu_activated("details");
        let details = ctl.ui.global::<ui::Prompt>().get_message().to_string();
        assert!(
            !details.contains("Your rating") && !details.contains("4 stars"),
            "song details must not show ratings: {details}",
        );
        ctl.dismiss_prompt();

        // Rule mix menu omits "Rating:", while keeping the stored rating field untouched.
        let rules = crate::mixes::Rules { id: 1, name: "Night".into(), rating: 3, ..Default::default() };
        ctl.settings.borrow_mut().rule_mixes.push(rules);
        ctl.mix_menu(Some(1), vec![rated.clone()], "Night", 0., 0.);
        let mix_list = entries();
        assert!(
            !mix_list.iter().any(|(id, label)| id == "rule:rating" || label.starts_with("Rating:")),
            "mix menu must not offer Rating rule: {mix_list:?}",
        );
        for kept in ["rule:genre", "rule:liked", "rule:years", "rule:played", "rule:added", "rule:order", "rule:size", "rule:rename", "rule:delete"] {
            assert!(mix_list.iter().any(|(id, _)| id == kept), "mix menu missing {kept}: {mix_list:?}");
        }
        assert_eq!(ctl.settings.borrow().rule_mixes[0].rating, 3, "stored mix rating must stay untouched");

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// WIN-MENUS item 5: song, multi-select, queue, album, artist and playlist menus follow the
    /// ruled Spotify-like order and separator groups.
    #[test]
    fn action_menus_follow_the_ruled_order_and_groups() {
        let _loop = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-menu-order")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&folder));
        let song = |id: &str, title: &str| Song {
            id: id.into(),
            title: title.into(),
            artist: "Pine".into(),
            artist_id: "art1".into(),
            album: "Rain".into(),
            album_id: "alb1".into(),
            size: 700,
            duration: 240,
            ..Default::default()
        };
        let s1 = song("song:recording:one", "One");
        let s2 = song("song:recording:two", "Two");
        let shape = || -> Vec<String> {
            ctl.ui
                .global::<ui::Menu>()
                .get_entries()
                .iter()
                .map(|entry| if entry.separator { "---".to_string() } else { entry.id.to_string() })
                .collect()
        };

        // Single song on a playlist.
        ctl.song_menu(s1.clone(), Some(("pl1".into(), (s1.id.clone(), 0))), None, 0., 0.);
        assert_eq!(
            shape(),
            ["add-to", "star", "add-queue", "download", "---", "radio", "go-artist", "go-album", "details", "---", "remove-playlist"],
        );
        assert!(ctl.ui.global::<ui::Menu>().get_entries().row_data(0).unwrap().submenu);

        // Single song in the queue.
        {
            let mut pb = ctl.playback.borrow_mut();
            pb.queue = vec![s1.clone(), s2.clone()];
            pb.order = vec![0, 1];
            pb.cursor = 0;
        }
        ctl.open_queue_menu(0, 0., 0.);
        assert_eq!(
            shape(),
            ["add-to", "star", "add-queue", "download", "---", "radio", "go-artist", "go-album", "details", "---", "remove-queue"],
        );

        // Multi-select songs on a playlist.
        ctl.songs_menu(
            vec![s1.clone(), s2.clone()],
            Some(("pl1".into(), vec![(s1.id.clone(), 0), (s2.id.clone(), 1)])),
            0.,
            0.,
        );
        assert_eq!(shape(), ["add-to", "star-all", "add-queue", "download", "---", "remove-playlist"]);

        // Album, artist, and playlist card menus.
        ctl.open_card_menu(
            &ui::Card { kind: ui::CardKind::Album, id: "alb1".into(), title: "Rain".into(), ..Default::default() },
            0.,
            0.,
        );
        assert_eq!(shape(), ["play", "add-to", "add-queue", "download"]);

        ctl.open_card_menu(
            &ui::Card { kind: ui::CardKind::Artist, id: "art1".into(), title: "Pine".into(), ..Default::default() },
            0.,
            0.,
        );
        assert_eq!(shape(), ["play", "add-queue"]);

        ctl.open_card_menu(
            &ui::Card { kind: ui::CardKind::Playlist, id: "pl1".into(), title: "Road".into(), ..Default::default() },
            0.,
            0.,
        );
        assert_eq!(shape(), ["play", "add-queue", "download", "---", "pin", "export", "rename", "delete"]);

        ctl.open_card_menu(
            &ui::Card { kind: ui::CardKind::Playlist, id: "flow:1".into(), title: "Flow".into(), ..Default::default() },
            0.,
            0.,
        );
        assert_eq!(shape(), ["play", "add-queue", "download", "---", "pin", "export"]);

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// WIN-MENUS item 4: Go to artist is always one row ("Go to artist"); direct for one
    /// performer, submenu for several performers, and absent when no artist id is known.
    #[test]
    fn go_to_artist_is_direct_for_one_performer_and_submenu_for_several() {
        let _loop = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-go-artist-sub")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&folder));
        let credit = |id: &str, name: &str| crate::subsonic::Credit { id: id.into(), name: name.into(), ..Default::default() };
        let artist_rows = || -> Vec<(String, String, bool)> {
            ctl.ui
                .global::<ui::Menu>()
                .get_entries()
                .iter()
                .filter(|entry| entry.id.starts_with("go-artist"))
                .map(|entry| (entry.id.to_string(), entry.label.to_string(), entry.submenu))
                .collect()
        };

        // No artist id: no Go to artist row.
        let none = Song { id: "s0".into(), title: "Drift".into(), ..Default::default() };
        ctl.open_song_menu(none, 0., 0.);
        assert!(artist_rows().is_empty());

        // Single performer: one direct row (submenu == false), clicking opens their page.
        let one = Song {
            id: "s1".into(),
            title: "Leaves".into(),
            artist: "Birch".into(),
            artists: vec![credit("birch", "Birch")],
            ..Default::default()
        };
        ctl.open_song_menu(one, 0., 0.);
        assert_eq!(artist_rows(), [("go-artist".into(), "Go to artist".into(), false)]);
        ctl.menu_activated("go-artist");
        assert_eq!(ctl.current_route(), Some(Route::Artist("birch".into())));

        // Multiple performers: still ONE "Go to artist" row, marked as a submenu; activating it
        // keeps the menu open rather than jumping straight to the first artist, and choosing one
        // of the performers navigates to that performer.
        let many = Song {
            id: "s2".into(),
            title: "Shade".into(),
            artist: "Birch, Acacia & Cedar".into(),
            artists: vec![credit("birch", "Birch"), credit("acacia", "Acacia"), credit("cedar", "Cedar")],
            ..Default::default()
        };
        ctl.open_song_menu(many, 0., 0.);
        assert_eq!(artist_rows(), [("go-artist".into(), "Go to artist".into(), true)]);
        ctl.menu_activated("go-artist");
        assert!(ctl.ui.global::<ui::Menu>().get_open(), "opening the artist submenu must keep the menu open");
        assert_eq!(ctl.current_route(), Some(Route::Artist("birch".into())), "opening the submenu must not navigate");
        ctl.menu_activated("go-artist:acacia");
        assert_eq!(ctl.current_route(), Some(Route::Artist("acacia".into())));

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// WIN-MENUS item 3: opening Add to playlist, Go to artist (multiple performers) or a rule
    /// mix choice keeps the parent menu entries intact and never shows a Back panel.
    #[test]
    fn submenus_keep_parent_entries_and_never_show_a_back_panel() {
        let _loop = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-no-back-panel")));
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&folder));
        ctl.playlists.borrow_mut().push(crate::subsonic::Playlist {
            id: "pl1".into(),
            name: "Road".into(),
            ..Default::default()
        });
        let credit = |id: &str, name: &str| crate::subsonic::Credit { id: id.into(), name: name.into(), ..Default::default() };
        let song = Song {
            id: "song:recording:one".into(),
            title: "Shade".into(),
            artist: "Birch & Acacia".into(),
            artists: vec![credit("birch", "Birch"), credit("acacia", "Acacia")],
            album: "Rain".into(),
            album_id: "alb1".into(),
            size: 700,
            duration: 240,
            ..Default::default()
        };
        let parent_ids = || -> Vec<String> {
            ctl.ui
                .global::<ui::Menu>()
                .get_entries()
                .iter()
                .filter(|entry| !entry.separator)
                .map(|entry| entry.id.to_string())
                .collect()
        };

        ctl.open_song_menu(song.clone(), 0., 0.);
        let expected_song = parent_ids();
        assert!(expected_song.iter().any(|id| id == "add-to") && expected_song.iter().any(|id| id == "go-artist"));

        ctl.menu_activated("add-to");
        assert_eq!(parent_ids(), expected_song, "opening Add to playlist must not replace the parent menu");
        assert!(!parent_ids().iter().any(|id| id == "back"), "Back row must never appear");

        ctl.menu_activated("go-artist");
        assert_eq!(parent_ids(), expected_song, "opening Go to artist must not replace the parent menu");
        assert!(!parent_ids().iter().any(|id| id == "back"), "Back row must never appear");

        let rules = crate::mixes::Rules { id: 1, name: "Night".into(), ..Default::default() };
        ctl.settings.borrow_mut().rule_mixes.push(rules);
        ctl.mix_menu(Some(1), vec![song], "Night", 0., 0.);
        let expected_mix = parent_ids();
        ctl.menu_activated("rule:played");
        assert_eq!(parent_ids(), expected_mix, "opening a rule-mix submenu must not replace the parent menu");
        assert!(!parent_ids().iter().any(|id| id == "back"), "Back row must never appear");

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// WIN-MENUS item 3: pure Rust submenu placement helper keeps the second panel beside its
    /// parent and inside 820x560 and 1143x746, flipping left or shifting up near window edges.
    #[test]
    fn submenu_placement_fits_beside_parent_and_flips_or_shifts_at_820x560_and_1143x746() {
        // 1143x746: room on the right -> opens right with 2 px overlap, aligned with row.
        assert_eq!(place_submenu(300.0, 220.0, 180.0, 210.0, 160.0, 1143.0, 746.0), (518.0, 176.0));
        // 1143x746: near right edge -> flips left of parent with 2 px overlap.
        assert_eq!(place_submenu(900.0, 220.0, 180.0, 210.0, 160.0, 1143.0, 746.0), (692.0, 176.0));

        // 820x560: room on the right -> opens right.
        assert_eq!(place_submenu(120.0, 220.0, 140.0, 210.0, 160.0, 820.0, 560.0), (338.0, 136.0));
        // 820x560: near right edge -> flips left of parent and stays inside margins.
        assert_eq!(place_submenu(580.0, 220.0, 140.0, 210.0, 160.0, 820.0, 560.0), (372.0, 136.0));
        // 820x560: near bottom -> shifts up so bottom stays 8 px clear of the edge.
        assert_eq!(place_submenu(120.0, 220.0, 460.0, 210.0, 200.0, 820.0, 560.0), (338.0, 352.0));
        // 820x560: tall scrollable playlist submenu -> clamped to top margin 8 px.
        assert_eq!(place_submenu(120.0, 220.0, 400.0, 210.0, 544.0, 820.0, 560.0), (338.0, 8.0));

        // Narrow window where neither full side fits -> still clamped strictly inside margins.
        let (x, y) = place_submenu(180.0, 320.0, 100.0, 320.0, 160.0, 600.0, 560.0);
        assert!(x >= 8.0 && x + 320.0 <= 592.0, "x out of bounds: {x}");
        assert!(y >= 8.0 && y + 160.0 <= 552.0, "y out of bounds: {y}");
    }
}
