//! Likes and unlikes of songs made here, on their way to the music server (C59 closing round,
//! A1).
//!
//! What to send, when, and what a result means are decided in `nexus_core::likes`; here the
//! writes and checks are made, and the hearts and lists drawn:
//!
//! * a press shows at once (the heart, and Liked songs as kept and on screen), and a quiet sign
//!   beside the heart says it has not reached the server yet;
//! * the presses for one song reach the server one at a time and in order, so the last press is
//!   what the server ends with;
//! * a refusal of an older press never undoes a newer one; a refusal of the newest press puts
//!   every heart and list back, and the person is told once;
//! * a write whose result is not known is checked against the server before anything more is
//!   sent (each check numbered, one at a time, asked again after a back-off if it fails);
//! * what must survive a restart is written down in the file of what waits, as the ledger says
//!   (`Act::Save`): the newest press whenever it replaces one written down, whenever its result
//!   is not known, offline, and for every song not yet known to be on the server when the app
//!   ends ([`Controller::likes_exit`]); a press settled leaves nothing there to send again.
//!
//! The song on the player bar is read from the server by itself for its heart (C65): when it
//! comes to the bar and then at the lists' pace while the window is shown and online, as
//! `nexus_core::likes::BarHeart` says; what it says goes through the one heart source, and
//! Liked songs (kept and on screen) takes the song in or out as a like made here does.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use nexus_core::likes::{Act, BarHeart, HintWork, LikeInbox, Likes, Outcome, ReadSong, SongAsk};

use super::Controller;
use super::own_lists::LIKED;
use crate::config::Durable;
use crate::offline::Pending;
use crate::subsonic::{ApiError, Song};
use crate::ui;
use slint::ComponentHandle as _;

#[derive(Default)]
pub struct LikeLedger {
    likes: RefCell<Likes>,
    /// Each pending song's newest press.
    presses: RefCell<HashMap<String, Press>>,
    /// The words of the last refusal, to tell the person.
    refusal: RefCell<Option<String>>,
    /// A failed read-back's retry, by song, after its back-off.
    pub(crate) retries: RefCell<HashMap<String, slint::Timer>>,
    /// When to read the song on the player bar for its heart (C65), and the timer for it.
    bar: RefCell<BarHeart>,
    bar_timer: slint::Timer,
    inbox: RefCell<LikeInbox>,
}

#[derive(Clone)]
pub(crate) struct Press {
    /// As written down: for the recap, and the file of what waits.
    pub(crate) change: Pending,
    /// The song, to draw it in Liked songs (None for a press read back at start-up).
    pub(crate) song: Option<Song>,
    /// Written down in the file of what waits at some point (offline, its result not known, the
    /// app ended): for the recap, which notes a press held.
    pub(crate) held: bool,
}

impl Controller {
    /// The person pressed the hearts of `songs`, asking for `liked`.
    pub(crate) fn press_likes(self: &Rc<Self>, songs: &[Song], liked: bool) {
        if liked { self.adding_to_kept(LIKED, songs); }
        let offline = self.is_offline();
        let mut acts = Vec::new();
        for song in songs {
            // (One heart for a recording, whichever of its albums it was pressed on: the ledger,
            // the presses and what is written down all go by that.)
            let id = crate::ids::recording(&song.id).into_owned();
            let held = self.likes.presses.borrow().get(&id).is_some_and(|press| press.held);
            self.likes.presses.borrow_mut().insert(id.clone(), Press {
                change: Pending::star("id", id.clone(), liked),
                song: Some(song.clone()),
                held,
            });
            acts.extend(self.likes.likes.borrow_mut().press(&id, liked, offline));
            self.apply_star("id", &id, liked);
            self.liked_here(&id, liked, Some(song));
        }
        // Lists of liked albums are out of date (Liked songs holds songs only).
        self.invalidate("albums:");
        self.like_acts(acts);
        // The press itself shows whether it is on the server yet, wherever its heart is drawn
        // (an offline press, held, sends nothing that would show it).
        for song in songs {
            self.song_like_sign(&song.id);
        }
    }

    /// What is said at a press: offline (or with the server out of reach) it is not saved yet,
    /// and the words say so.
    pub(crate) fn like_words(&self, words: String) -> String {
        if self.is_offline() { format!("{words} (not saved yet)") } else { words }
    }

    /// Whether the server is not yet known to have the newest press for the song `id`.
    pub(crate) fn like_pending(&self, id: &str) -> bool {
        self.likes.likes.borrow().pending(id)
    }

    /// The pending presses, newest per song, with the song where known: what Liked songs shows
    /// over any reading of it.
    pub(crate) fn pending_likes(&self) -> Vec<(String, bool, Option<Song>)> {
        let presses = self.likes.presses.borrow();
        self.likes.likes.borrow().owed().into_iter()
            .map(|(id, liked)| {
                let song = presses.get(&id).and_then(|press| press.song.clone());
                (id, liked, song)
            })
            .collect()
    }

    /// The presses written down, to keep in the file of what waits: the newest per song, as the
    /// ledger says.
    pub(crate) fn held_likes(&self) -> Vec<Pending> {
        let presses = self.likes.presses.borrow();
        self.likes.likes.borrow().written().into_iter()
            .map(|(id, liked)| match presses.get(&id) {
                Some(press) if matches!(press.change, Pending::Star { starred, .. } if starred == liked) => press.change.clone(),
                _ => Pending::star("id", id, liked),
            })
            .collect()
    }

    /// The app is ending (Quit, the end of `main`, Windows ending the session): every press not
    /// yet known to be on the server is written down, waiting for the disk, so a restart settles
    /// it against the server and the last press is what the server ends with.
    pub(crate) fn likes_exit(&self) {
        if self.likes.likes.borrow_mut().exit() {
            self.mark_written();
            self.save_pending(Durable::Flushed);
        }
    }

    /// Notes, for the recap, which pending presses have been written down.
    fn mark_written(&self) {
        let likes = self.likes.likes.borrow();
        for (id, press) in self.likes.presses.borrow_mut().iter_mut() {
            press.held |= likes.is_written(id);
        }
    }

    /// A press written down before (read back with the account): held until the server is
    /// there, and checked against it then. Its heart shows it meanwhile.
    pub(crate) fn restore_like(&self, change: Pending) {
        let Pending::Star { id, starred, .. } = &change else { return };
        let id = &crate::ids::recording(id).into_owned();
        self.likes.likes.borrow_mut().restore(id, *starred);
        self.stars.borrow_mut().insert(id.clone(), *starred);
        self.likes.presses.borrow_mut().insert(id.clone(), Press { change: change.clone(), song: None, held: true });
    }

    /// The account is being left: every press not yet known to be on the server is written
    /// down under it (checked against the server at its next sign-in), and none is kept.
    pub(crate) fn leave_likes(&self) {
        self.likes.likes.borrow_mut().exit();
        self.mark_written();
        self.save_pending(Durable::Flushed);
        self.likes.likes.borrow_mut().forget();
        self.likes.presses.borrow_mut().clear();
        self.likes.retries.borrow_mut().clear();
        // (A reading of the bar's song still out is not taken for the next account.)
        self.likes.bar.borrow_mut().forget();
        self.likes.bar_timer.stop();
        self.likes.inbox.borrow_mut().forget();
        self.link_clear_likes();
    }

    /// The song on the player bar, the window or the connection may have changed: the bar's
    /// song is looked at shortly (C65), its heart read if that is due.
    pub(crate) fn bar_heart_soon(&self) {
        self.likes.bar_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(50), || {
            super::with(|ctl| ctl.bar_heart_look());
        });
    }

    /// Offline mode was switched on: no reading of the bar's song already out is taken.
    pub(crate) fn bar_heart_offline(&self) {
        let (now, song) = (self.list_now_ms(), self.bar_song());
        self.likes.bar.borrow_mut().look(now, song.as_deref(), false, true);
        self.likes.inbox.borrow_mut().forget();
        self.link_clear_likes();
        self.bar_heart_soon();
    }

    fn bar_song(&self) -> Option<String> {
        Some(self.ui.global::<ui::Player>().get_track_id().to_string()).filter(|id| !id.is_empty())
    }

    /// The song on the player bar is read from the server for its heart if that is due, and the
    /// next look armed (C65).
    pub(crate) fn bar_heart_look(self: &Rc<Self>) {
        if self.client().is_none() {
            return self.likes.bar_timer.stop();
        }
        let (now, song, shown, offline) = (self.list_now_ms(), self.bar_song(), self.window_shown(), self.is_offline());
        let reading = self.likes.bar.borrow_mut().look(now, song.as_deref(), shown, offline);
        if let Some(reading) = reading {
            self.read_bar_song(reading);
        }
        let next = self.likes.bar.borrow().next_ms(now, shown, offline);
        match next {
            None => self.likes.bar_timer.stop(),
            Some(at) => {
                let wait = std::time::Duration::from_millis(at.saturating_sub(now).max(250));
                self.likes.bar_timer.start(slint::TimerMode::SingleShot, wait, || {
                    super::with(|ctl| ctl.bar_heart_look());
                });
            }
        }
    }

    /// Reads one song for the bar's heart. Its answer is taken only as `BarHeart` and the ledger
    /// allow (the reading out, its song still on the bar, nothing of the song newer taken since);
    /// a failure says nothing to the person.
    fn read_bar_song(self: &Rc<Self>, reading: SongAsk) {
        let mark = self.likes.likes.borrow().mark();
        let asked = reading.id.clone();
        self.request(
            move |client| client.song(&asked),
            move |ctl, result| {
                let (liked, song) = match result {
                    Ok(song) => (Some(song.starred.is_some()), Some(song)),
                    // Not on the server: not liked there.
                    Err(ApiError::Server { code: 70, .. }) => (Some(false), None),
                    Err(_) => (None, None),
                };
                let taken = ctl.likes.bar.borrow_mut().answered(ctl.list_now_ms(), reading.number, liked);
                if let Some((id, liked)) = taken {
                    if let Some(song) = &song {
                        ctl.link_song_read(&id, &song.cover_art);
                    }
                    let turned = ctl.likes.likes.borrow_mut().read_song(&id, liked, mark);
                    if turned {
                        ctl.bar_heart_heard(&id, liked, song.as_ref());
                    }
                }
                ctl.like_hint_bar_done();
                ctl.bar_heart_look();
            },
        );
    }

    /// The server's word of the bar's song turned its heart: every heart of it follows, and
    /// Liked songs takes it in or out as a like made here does (a reading of the list asked
    /// before now is not taken: it may not have it).
    fn bar_heart_heard(self: &Rc<Self>, id: &str, liked: bool, song: Option<&Song>) {
        crate::search::note_liked(id, liked);
        self.hearts_changed_of(&[id.to_string()]);
        self.list_changing(LIKED);
        self.liked_here(id, liked, song);
        self.list_changed(LIKED);
    }

    pub(crate) fn like_hint_received(self: &Rc<Self>, hint: nexus_core::link::message::LikeHint) {
        if self.client().is_none() { return; }
        {
            let likes = self.likes.likes.borrow();
            self.likes.inbox.borrow_mut().receive(hint, self.window_shown(), self.is_offline(), &|id| likes.pending(id));
        }
        self.drain_like_inbox();
    }

    pub(crate) fn drain_like_inbox(self: &Rc<Self>) {
        if self.client().is_none() { return; }
        let (now, shown, offline, bar_song) = (self.list_now_ms(), self.window_shown(), self.is_offline(), self.bar_song());
        let (list_busy, list_wanted) = self.like_hint_list_state(now, self.likes.likes.borrow().list_known());
        let bar_busy = self.likes.bar.borrow().reading(now);
        let work = {
            let likes = self.likes.likes.borrow();
            self.likes.inbox.borrow_mut().drain(now, shown, offline, list_busy, list_wanted, bar_busy, bar_song.as_deref(), &|id| likes.pending(id))
        };
        for item in work {
            match item {
                HintWork::ReadSong(id) => self.read_hint_song(id, false),
                HintWork::ReadList => if !self.like_hint_read_list() { self.likes.inbox.borrow_mut().list_done(); },
                HintWork::ReadBar => {
                    let reading = { let mut bar = self.likes.bar.borrow_mut(); bar.wake(); bar.look(now, bar_song.as_deref(), shown, offline) };
                    if let Some(r) = reading {
                        self.read_bar_song(r);
                    } else {
                        self.likes.inbox.borrow_mut().bar_done();
                    }
                }
            }
        }
    }

    pub(crate) fn like_hint_list_done(self: &Rc<Self>) {
        self.likes.inbox.borrow_mut().list_done();
        self.drain_like_inbox();
    }
    fn like_hint_bar_done(self: &Rc<Self>) {
        self.likes.inbox.borrow_mut().bar_done();
        self.drain_like_inbox();
    }
    pub(crate) fn like_hint_line_lost(&self) { self.likes.inbox.borrow_mut().clear_pending(); }
    pub(crate) fn like_hint_has_owed(&self) -> bool { self.likes.inbox.borrow().has_owed() }

    fn read_hint_song(self: &Rc<Self>, id: String, retried: bool) {
        let (mark, asked) = (self.likes.likes.borrow().mark(), id.clone());
        self.request(move |client| client.song(&asked), move |ctl, result| {
            let (liked, song) = match result {
                Ok(song) => (Some(song.starred.is_some()), Some(song)),
                Err(ApiError::Server { code: 70, .. }) => (Some(false), None),
                Err(_) => (None, None),
            };
            let can_follow = !ctl.is_offline() && ctl.window_shown();
            if !ctl.is_offline() && let Some(liked) = liked {
                let out = ctl.likes.likes.borrow_mut().read_song_outcome(&id, liked, mark);
                match out {
                    ReadSong::Turned => ctl.bar_heart_heard(&id, liked, song.as_ref()),
                    ReadSong::Stale if !retried && can_follow && !ctl.like_pending(&id) => return ctl.read_hint_song(id, true),
                    ReadSong::Same | ReadSong::Stale => {}
                }
            }
            let can_follow = can_follow && !ctl.like_pending(&id);
            ctl.likes.inbox.borrow_mut().song_done(&id, can_follow);
            ctl.drain_like_inbox();
        });
    }

    /// The heart of the song `id` where it is known without the song (B1): the person's own
    /// press while the server does not have it, else what the server said of it since Liked
    /// songs was taken, else Liked songs as last taken; else (Liked songs not known yet) a press
    /// made here this session. None: only the song's own word is left.
    pub(crate) fn heart_known(&self, id: &str) -> Option<bool> {
        self.likes.likes.borrow().liked_known(id).or_else(|| self.stars.borrow().get(&*crate::ids::recording(id)).copied())
    }

    /// A reading of Liked songs was taken (as the server sent it): every heart follows it
    /// (B1). Kept copies stand for it only until a reading is known (`kept`).
    pub(crate) fn took_liked(self: &Rc<Self>, songs: &[Song], kept: bool) {
        use nexus_core::likes::Hearts;
        let ids = songs.iter().map(|song| song.id.as_str());
        let hearts = if kept {
            if self.likes.likes.borrow_mut().took_kept(ids) { Hearts::Any } else { Hearts::Same }
        } else {
            self.likes.likes.borrow_mut().take_list(ids)
        };
        match hearts {
            Hearts::Same => {}
            // (Only the hearts that changed are drawn again: a long list's rows are thousands.)
            Hearts::These(ids) => self.hearts_changed_of(&ids),
            Hearts::Any => self.hearts_changed(),
        }
    }

    /// The hearts of the songs `ids` drawn again from the one source, wherever they are.
    fn hearts_changed_of(self: &Rc<Self>, ids: &[String]) {
        let player = self.ui.global::<ui::Player>();
        for id in ids {
            let Some(liked) = self.heart_known(id) else { continue };
            if crate::ids::same(&player.get_track_id(), id) {
                let mut track = player.get_track();
                if std::mem::replace(&mut track.starred, liked) != liked {
                    player.set_track(track);
                }
            }
            self.each_row_like(id, |track| std::mem::replace(&mut track.starred, liked) != liked);
            self.suggestion_hearts(Some(id));
        }
        self.sync_mini();
        self.sync_tray();
    }

    /// The hearts in the open search suggestions (of the song `only`, or all) follow the one
    /// source, as every other heart does (D5).
    pub(crate) fn suggestion_hearts(&self, only: Option<&str>) {
        use slint::Model as _;
        let items = self.ui.global::<ui::Search>().get_items();
        for (row, suggestion) in self.suggestions.borrow().iter().enumerate() {
            let super::Suggestion::Song(song) = suggestion else { continue };
            if only.is_some_and(|id| !crate::ids::same(id, &song.id)) {
                continue;
            }
            let Some(liked) = self.heart_known(&song.id) else { continue };
            if let Some(mut item) = items.row_data(row)
                && std::mem::replace(&mut item.liked, liked) != liked
            {
                items.set_row_data(row, item);
            }
        }
    }

    /// Every heart drawn (the player bar, the mini player, the taskbar, every row) is drawn
    /// again from the one source, where it is known.
    pub(crate) fn hearts_changed(self: &Rc<Self>) {
        use slint::Model as _;
        let player = self.ui.global::<ui::Player>();
        let id = player.get_track_id();
        if let Some(liked) = Some(id).filter(|id| !id.is_empty()).and_then(|id| self.heart_known(&id)) {
            let mut track = player.get_track();
            if std::mem::replace(&mut track.starred, liked) != liked {
                player.set_track(track);
            }
        }
        for model in [&self.queue_model, &self.up_next_model, &self.history_model, &self.tracks_model] {
            for row in 0..model.row_count() {
                let Some(mut track) = model.row_data(row) else { continue };
                if let Some(liked) = self.heart_known(&track.id)
                    && std::mem::replace(&mut track.starred, liked) != liked
                {
                    model.set_row_data(row, track);
                }
            }
        }
        self.suggestion_hearts(None);
        self.sync_mini();
        self.sync_tray();
    }

    /// The server is there again: what was held is sent, what was not known is checked.
    pub(crate) fn likes_reconnected(self: &Rc<Self>) {
        let acts = self.likes.likes.borrow_mut().reconnected();
        self.like_acts(acts);
    }

    fn like_acts(self: &Rc<Self>, acts: Vec<Act>) {
        self.mark_written();
        let mut save = false;
        let mut backs: Vec<(String, bool, Option<Song>)> = Vec::new();
        let mut signs: Vec<String> = Vec::new();
        for act in acts {
            match act {
                Act::Send { id, write, liked } => {
                    signs.push(id.clone());
                    self.send_like(id, write, liked);
                }
                Act::Check { id, check } => {
                    signs.push(id.clone());
                    self.check_like(id, check);
                }
                Act::CheckLater { id, after_ms } => self.retry_like_check_after(id, after_ms),
                Act::Save => save = true,
                Act::Settled { id, liked } => {
                    let press = self.likes.presses.borrow_mut().remove(&id);
                    if let Some(press) = press {
                        if matches!(press.change, Pending::Star { starred, .. } if starred == liked) {
                            press.change.record(press.held);
                            if liked && let Some(song) = press.song { self.added_to_kept(LIKED, vec![song]); }
                        }
                    }
                    self.likes.retries.borrow_mut().remove(&id);
                    signs.push(id);
                }
                Act::Back { id, liked } => {
                    let press = self.likes.presses.borrow_mut().remove(&id);
                    if let Some(press) = &press {
                        press.change.refused();
                    }
                    self.likes.retries.borrow_mut().remove(&id);
                    backs.push((id, liked, press.and_then(|press| press.song)));
                }
            }
        }
        if save {
            self.save_pending(Durable::Flushed);
        }
        for (id, liked, song) in &backs {
            self.apply_star("id", id, *liked);
            self.liked_here(id, *liked, song.as_ref());
        }
        for id in signs.iter().chain(backs.iter().map(|(id, ..)| id)) {
            self.song_like_sign(id);
        }
        if !backs.is_empty() {
            let reason = self.likes.refusal.borrow_mut().take().unwrap_or_default();
            let what = match backs.as_slice() {
                [(_, _, Some(song))] => format!("“{}” couldn't be changed in Liked songs.", song.title),
                [_] => "A song couldn't be changed in Liked songs.".to_string(),
                more => format!("{} songs couldn't be changed in Liked songs.", more.len()),
            };
            self.toast(if reason.is_empty() { what } else { format!("{what} {reason}") });
        }
    }

    /// A failed read-back of `id` is asked again after `after_ms`, while the app is online (the
    /// server being there again asks it anyway).
    fn retry_like_check_after(self: &Rc<Self>, id: String, after_ms: u64) {
        let timer = slint::Timer::default();
        let asked = id.clone();
        timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(after_ms), move || {
            let asked = asked.clone();
            super::with(move |ctl| ctl.retry_like_check(&asked));
        });
        self.likes.retries.borrow_mut().insert(id, timer);
    }

    /// The back-off after a failed read-back of `id` is over.
    pub(crate) fn retry_like_check(self: &Rc<Self>, id: &str) {
        self.likes.retries.borrow_mut().remove(id);
        if self.is_offline() {
            return;
        }
        let acts = self.likes.likes.borrow_mut().retry_check(id);
        self.like_acts(acts);
    }

    fn send_like(self: &Rc<Self>, id: String, write: u64, liked: bool) {
        // A reading of Liked songs asked meanwhile may not have it, and is not taken.
        self.list_changing(LIKED);
        let sent = id.clone();
        self.request(
            move |client| client.set_starred("id", &sent, liked),
            move |ctl, result| {
                ctl.list_changed(LIKED);
                let outcome = match result {
                    Ok(()) => Outcome::Done,
                    Err(error @ ApiError::Server { .. }) if !error.sign_in_refused() => {
                        *ctl.likes.refusal.borrow_mut() = Some(error.to_string());
                        Outcome::Refused
                    }
                    Err(error) => {
                        // Not known whether it was done: the ledger has it written down until
                        // it is checked.
                        if matches!(error, ApiError::Network(_)) && !ctl.settings.borrow().offline {
                            ctl.set_unreachable(true);
                        }
                        Outcome::Unknown
                    }
                };
                let acts = ctl.likes.likes.borrow_mut().result(&id, write, outcome);
                ctl.like_acts(acts);
                if outcome == Outcome::Done {
                    ctl.link_like_settled(&id);
                }
            },
        );
    }

    fn check_like(self: &Rc<Self>, id: String, check: u64) {
        let asked = id.clone();
        self.request(
            move |client| client.song(&asked),
            move |ctl, result| {
                let server = match result {
                    Ok(song) => Some(song.starred.is_some()),
                    // Not on the server: not liked there.
                    Err(ApiError::Server { code: 70, .. }) => Some(false),
                    Err(_) => None,
                };
                let acts = ctl.likes.likes.borrow_mut().checked(&id, check, server);
                ctl.like_acts(acts);
            },
        );
    }
}
