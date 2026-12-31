//! Working without the server: offline mode, noticing when the server can't be reached, and
//! holding on to likes, ratings and play counts until they can be sent.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

use crate::config::Durable;
use crate::controller::{Controller, Route, with};
use crate::subsonic::{ApiError, ApiResult, Client};
use crate::ui;

/// C81: whether the 15 s retry asks the music server now. Not with a refused sign-in: its ping
/// goes unsent (design 6.3) and only notes the same fault again, which the Nexus server is sent
/// and reads after, every 15 s. Core's check of it, or a newer one, asks again
/// (`music_login_renewed`). A server out of reach is asked as ever.
fn retry_due(refused: bool) -> bool {
    !refused
}

/// C84: core holds the music login as refused, as the sign-in last showed it (kept here: what plays names no Nexus code).
pub(crate) static MUSIC_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// C84: the offline chip's words, its menu's title and first row (what Try again asks), and what
/// a Try again that changed nothing says: while core holds the music sign-in as refused, about the
/// sign-in, and Try again is core's check of it; a server out of reach keeps its words and ping.
pub(crate) struct Chip { pub label: &'static str, pub title: &'static str, pub first: &'static str, pub still: &'static str }

pub(crate) fn chip(manual: bool, retrying: bool, refused: bool) -> Chip {
    let (label, title, first, still) = if refused {
        ("Sign-in not accepted", "The music server didn't accept the sign-in", "offline-check", "Still not accepted. Checking again by itself.")
    } else {
        ("Can't reach server", "Can't reach your server", "offline-retry", "Still can't reach your server")
    };
    match (manual, retrying) {
        (true, _) => Chip { label: "Offline mode", title: "Offline mode is on", first: "offline-off", still },
        (false, true) => Chip { label: "Trying again…", title, first: "offline-trying", still },
        (false, false) => Chip { label, title, first, still },
    }
}

/// C86: what to say where the app would say the server can't be reached (`words`): while the
/// music sign-in is refused, that, in the phone's words. Offline mode keeps its own.
pub(crate) fn unreached(manual: bool, refused: bool, words: &str) -> &str {
    if refused && !manual { crate::subsonic::REFUSED } else { words }
}

/// C89: what a page said of the connection, as the chip has it now (`away`: its words out of reach).
pub(crate) fn reworded(said: &str, away: &str, manual: bool, refused: bool) -> String {
    let now = unreached(manual, refused, away);
    said.replace(if now == away { crate::subsonic::REFUSED } else { away }, now)
}

/// Something to tell the server once it can be reached.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Pending {
    Star {
        kind: String,
        id: String,
        starred: bool,
        #[serde(default, skip_serializing_if = "crate::journal::StarAction::skip_pending_copy")]
        recap: Option<crate::journal::StarAction>,
    },
    Rating { id: String, rating: u8 },
    /// A song that was played, and when (milliseconds since 1970).
    Played { id: String, at: i64 },
}

impl Pending {
    pub(crate) fn star(kind: &str, id: String, starred: bool) -> Self {
        Self::Star { kind: kind.into(), id, starred, recap: crate::journal::StarAction::now() }
    }

    fn send(&self, client: &Client) -> ApiResult<()> {
        match self {
            Pending::Star { kind, id, starred, .. } => client.set_starred(kind, id, *starred),
            Pending::Rating { id, rating } => client.set_rating(id, *rating),
            Pending::Played { id, at } => client.scrobble_at(id, *at),
        }
    }
}

impl Pending {
    pub(crate) fn record(&self, held: bool) {
        if let Self::Star { kind, id, starred, recap: Some(action) } = self {
            action.record(kind, id, *starred, held);
        }
    }

    pub(crate) fn refused(&self) {
        if let Self::Star { recap: Some(action), .. } = self {
            action.refused();
        }
    }

    /// What the change is about. Changes to the same thing have to reach the server in order.
    fn id(&self) -> &str {
        match self {
            Pending::Star { id, .. } | Pending::Rating { id, .. } | Pending::Played { id, .. } => id,
        }
    }
}

/// Writes down the changes still to be sent. While one of them is a like or a rating, every
/// write of the file waits for the disk, whatever asked for it: a play counted, or an answer
/// from the network, writes the person's press again too. Only plays: as `asked`.
fn write_pending(path: &std::path::Path, held: &[&Pending], asked: Durable) -> bool {
    let durable = if held.iter().any(|change| !matches!(change, Pending::Played { .. })) { Durable::Flushed } else { asked };
    let saved = serde_json::to_vec(held).ok().is_some_and(|json|
        crate::config::write_whole(path, &json, durable, &crate::config::REPLACING).is_ok()
    );
    if saved {
        for change in held { change.record(true); }
    }
    saved
}

pub fn load_pending(path: &std::path::Path) -> Vec<Pending> {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// How a round of sending held changes went.
#[derive(Debug)]
struct Sent {
    /// How many the server dealt with.
    done: usize,
    /// The ones still to send, in the order they were made.
    kept: Vec<Pending>,
    /// The server stopped answering part-way.
    lost_touch: bool,
    /// The server is there, and does nothing more for a while (429).
    busy: bool,
}

/// Sends held changes in order, keeping every one the server hasn't dealt with.
fn send_all(waiting: &[Pending], mut send: impl FnMut(&Pending) -> ApiResult<()>) -> Sent {
    let mut sent = Sent { done: 0, kept: Vec::new(), lost_touch: false, busy: false };
    // Things with a change that was kept: later changes to them wait behind it.
    let mut held: Vec<&str> = Vec::new();
    let mut strange = 0;
    for (index, change) in waiting.iter().enumerate() {
        if held.contains(&change.id()) {
            sent.kept.push(change.clone());
            continue;
        }
        match send(change) {
            Ok(()) => {
                change.record(true);
                (sent.done, strange) = (sent.done + 1, 0);
            }
            // The server is there and said no (the song has gone, say): asking again won't help.
            Err(error @ ApiError::Server { .. }) if !error.sign_in_refused() => {
                change.refused();
                (sent.done, strange) = (sent.done + 1, 0);
            }
            // Something in front of the server answered in its place (a proxy's error page):
            // keep the change and carry on, unless that's all that comes back.
            Err(ApiError::NotSubsonic(_) | ApiError::Gateway(_)) if strange < 2 => {
                strange += 1;
                held.push(change.id());
                sent.kept.push(change.clone());
            }
            // It went, and no answer came: it may be there, and a play sent again counts twice.
            // Let go; the rest wait.
            Err(ApiError::Lost) => {
                sent.done += 1;
                sent.kept.extend_from_slice(&waiting[index + 1..]);
                sent.lost_touch = true;
                break;
            }
            // Asked for too much at once: this one and the rest wait as long as it says.
            Err(ApiError::Busy(_)) => {
                sent.kept.extend_from_slice(&waiting[index..]);
                sent.busy = true;
                break;
            }
            // No server to speak of: this one and the rest wait.
            Err(_) => {
                sent.kept.extend_from_slice(&waiting[index..]);
                sent.lost_touch = true;
                break;
            }
        }
    }
    sent
}

impl Controller {
    /// True when nothing should be expected of the server: offline mode is on, or the
    /// server isn't answering.
    pub fn is_offline(&self) -> bool {
        self.settings.borrow().offline || self.unreachable.get()
    }

    /// Writes down what's still to be sent. Changes on their way to the server stay on file
    /// until it has answered, so closing the app part-way can't lose them.
    /// Songs' likes held are kept with them: the newest press for each song, not yet known
    /// to be on the server (`Controller::held_likes`).
    pub(crate) fn save_pending(&self, durable: Durable) -> bool {
        let Some(path) = self.pending_path() else { return false };
        let likes = self.held_likes();
        let (sending, pending) = (self.sending.borrow(), self.pending.borrow());
        let held: Vec<&Pending> = sending.iter().chain(pending.iter()).chain(likes.iter()).collect();
        write_pending(&path, &held, durable)
    }

    /// Sends a change to the server, or keeps it for later when that isn't possible.
    /// `refused` runs if the server answers but says no.
    pub fn submit(self: &Rc<Self>, change: Pending, refused: impl FnOnce(&Rc<Controller>, String) + Send + 'static) {
        self.submit_saving(change, refused, true);
    }

    /// `submit`; offline, `save` false leaves writing it down to the caller, once for many
    /// (`save_pending_for_press`).
    pub(crate) fn submit_saving(self: &Rc<Self>, change: Pending, refused: impl FnOnce(&Rc<Controller>, String) + Send + 'static, save: bool) {
        self.submit_saving_then(change, refused, save, |_| {});
    }

    /// `submit_saving`, and `settled` once the change is no longer on its way: the server
    /// answered (done or refused), or it is held to be sent later (offline, or the server out
    /// of reach). What is held is counted again when it is sent (`flush_pending`).
    pub(crate) fn submit_saving_then(
        self: &Rc<Self>, change: Pending, refused: impl FnOnce(&Rc<Controller>, String) + Send + 'static, save: bool,
        settled: impl FnOnce(&Rc<Controller>) + Send + 'static,
    ) {
        if self.is_offline() {
            // A like or a rating is the person's press, and waits for the disk; a play counted
            // is playback moving on, and doesn't (unless a like is waiting too: `write_pending`).
            let durable = if matches!(change, Pending::Played { .. }) { Durable::InPassing } else { Durable::Flushed };
            self.pending.borrow_mut().push(change);
            if save { self.save_pending(durable); }
            return settled(self);
        }
        let sent = change.clone();
        self.request(
            move |client| {
                sent.send(client)?;
                sent.record(false);
                Ok(())
            },
            move |ctl, result| match result {
                Ok(()) => settled(ctl),
                // The server said no.
                Err(error @ ApiError::Server { .. }) if !error.sign_in_refused() => {
                    settled(ctl);
                    refused(ctl, error.to_string());
                }
                // A play that went and had no answer: let go (`send_all`).
                Err(ApiError::Lost) => {
                    settled(ctl);
                    ctl.set_unreachable(true);
                }
                // It couldn't be asked: no connection, or a proxy answering in its place.
                // (An answer from the network: in passing.)
                Err(error) => {
                    settled(ctl);
                    ctl.pending.borrow_mut().push(change);
                    ctl.save_pending(Durable::InPassing);
                    ctl.lost_touch(&error);
                }
            },
        );
    }

    /// Sends everything that was held back while offline.
    fn flush_pending(self: &Rc<Self>) {
        let Some(client) = self.client() else { return };
        // One round at a time: what a round is sending is in `sending` until it's over.
        if !self.sending.borrow().is_empty() || self.pending.borrow().is_empty() {
            return;
        }
        // (A song's like is not among them: the ledger of likes sends it, `likes_reconnected`.)
        let waiting = std::mem::take(&mut *self.pending.borrow_mut());
        *self.sending.borrow_mut() = waiting.clone();
        let (account, path) = (self.account(), self.pending_path());
        self.api_pool.spawn(move || {
            let sent = send_all(&waiting, |change| change.send(&client));
            crate::controller::post(move |ctl| {
                if ctl.account() != account {
                    // Someone else has signed in meanwhile. What wasn't sent stays in the
                    // file of the account it was made under, ahead of anything there already.
                    if let Some(path) = path {
                        let mut held = sent.kept;
                        // (What follows the round in the file: anything added after it, and
                        // that account's likes held, which were never in the round.)
                        held.extend(load_pending(&path).into_iter().skip(waiting.len()));
                        write_pending(&path, &held.iter().collect::<Vec<_>>(), Durable::InPassing);
                    }
                    return;
                }
                ctl.sending.borrow_mut().clear();
                // Anything changed while this was going on comes after what was kept.
                ctl.pending.borrow_mut().splice(0..0, sent.kept);
                ctl.save_pending(Durable::InPassing);
                if sent.lost_touch && ctl.client().is_some() {
                    ctl.set_unreachable(true);
                }
                if sent.busy {
                    ctl.wait_while_busy();
                }
            });
        });
    }

    /// Shows whether the app is offline, and why. Also at start-up: the saved setting is
    /// what the window shows, or its switch would say "off" while the app is offline, and
    /// asking for "on" again (all a click on it can do) would change nothing.
    pub fn sync_offline(self: &Rc<Self>) {
        let manual = self.settings.borrow().offline;
        let app = self.ui.global::<ui::App>();
        app.set_offline(manual || self.unreachable.get());
        app.set_offline_label(self.offline_label().into());
        // The chip's menu is about what the chip says: it goes with the chip, or when the chip
        // comes to say something else.
        self.close_stale_offline_menu();
        self.ui.global::<ui::Settings>().set_offline(manual);
        self.sync_playlists_note();
        let (view, away, refused) = (self.ui.global::<ui::View>(), self.page_away.borrow(), MUSIC_REFUSED.load(std::sync::atomic::Ordering::SeqCst));
        view.set_error(reworded(&view.get_error(), &away, manual, refused).into());
        if view.get_liked_songs() { view.set_notice(reworded(&view.get_notice(), &away, manual, refused).into()); }
        // Connect says why linking can't work while offline or out of reach (W28). Posted: this
        // is also reached from inside the Nexus component's own work.
        crate::controller::post(|ctl| ctl.link_account());
        // Songs that can't be played right now are shown dimmed: the rows drawn again where
        // they change, keeping the selection and the view (B5: the server going out of reach
        // is an update that comes by itself).
        self.redraw_unavailable();
        self.sync_queue();
        self.sync_history();
    }

    /// What the offline chip says.
    pub(crate) fn offline_label(&self) -> &'static str {
        self.offline_chip().label
    }

    pub(crate) fn offline_chip(&self) -> Chip {
        chip(self.settings.borrow().offline, self.retrying.get(), MUSIC_REFUSED.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// A gateway error (502/503/504) means the proxy answered while the music server behind it may
    /// have stopped. Confirm quietly with a ping, at most once per 15 s; a healthy ping changes
    /// nothing and reloads no page (WIN-SERVER-502).
    pub(crate) fn confirm_gateway_error(self: &Rc<Self>, error: &ApiError) {
        if matches!(error, ApiError::Gateway(_)) && !self.is_offline() && Arc::strong_count(&self.server_checks.borrow()) == 1 {
            let now = self.list_now_ms();
            if now >= self.gateway_check_after_ms.get() {
                self.gateway_check_after_ms.set(now + 15_000);
                self.check_server();
            }
        }
    }

    /// C89: the page on screen couldn't be read: said, and kept for when the chip says otherwise.
    pub(crate) fn page_failed(self: &Rc<Self>, error: &ApiError) {
        self.confirm_gateway_error(error);
        let (said, answered) = (error.to_string(), matches!(error, ApiError::Server { .. }) || error.not_accepted());
        self.page_away.replace(if answered { "Can't reach your server." } else { &said }.into());
        self.ui.global::<ui::View>().set_error(said.into());
    }

    /// The same, as things stand now (`unreached`).
    pub(crate) fn unreached<'a>(&self, words: &'a str) -> &'a str {
        unreached(self.settings.borrow().offline, MUSIC_REFUSED.load(std::sync::atomic::Ordering::SeqCst), words)
    }

    /// Turns offline mode on or off.
    pub fn set_offline_mode(self: &Rc<Self>, on: bool) {
        if self.settings.borrow().offline == on {
            return;
        }
        let observed = crate::journal::ActionTime::now();
        self.settings.borrow_mut().offline = on;
        if on {
            self.discard_stale_lyrics();
            self.stop_lyrics_ahead();
        }
        self.save_settings();
        if let Some(observed) = observed {
            observed.offline_switched(on);
        }
        if let Some(client) = self.client() {
            client.set_offline(on);
        }
        // On: no reading of a list already on its way is taken (C59).
        self.lists_offline(on);
        self.sync_offline();
        if on {
            self.toast("Offline mode: only downloaded songs will play");
            self.navigate(Route::Downloads);
            self.look_if_missing();
        } else {
            // With no copy of the library yet, the page that waits for one names Offline mode no
            // longer: it is looked at now, and what comes of that is said there.
            if crate::search::current().is_none() {
                crate::search::set_missing(nexus_core::library::Missing::Coming);
                self.fill_from_library();
                self.look_if_missing();
            }
            // Find out whether the server is really there before assuming so.
            self.check_connection();
            if self.page.borrow().local {
                self.refresh_page();
            }
        }
    }

    /// Save Offline off before the sign-out is sent. The outgoing music client
    /// stays fenced until the player releases it, so nothing resumes on its behalf.
    pub(crate) fn leave_offline_for_sign_out(self: &Rc<Self>) -> bool {
        if !self.settings.borrow().offline {
            return false;
        }
        self.settings.borrow_mut().offline = false;
        self.save_settings();
        self.sync_offline();
        self.look_for_an_update_again();
        true
    }

    /// Notes that the server has stopped, or started, answering.
    pub fn set_unreachable(self: &Rc<Self>, unreachable: bool) {
        if self.unreachable.replace(unreachable) == unreachable {
            return;
        }
        self.sync_offline();
        if unreachable {
            self.discard_stale_lyrics();
            self.stop_lyrics_ahead();
            // Keep trying quietly until it's back.
            self.reconnect_timer.start(slint::TimerMode::Repeated, Duration::from_secs(15), || {
                with(|ctl| {
                    if retry_due(ctl.client().is_some_and(|client| client.refused())) {
                        ctl.check_connection();
                    }
                });
            });
        } else {
            self.reconnect_timer.stop();
            if !self.settings.borrow().offline {
                self.toast("Back online");
                // An own list on screen and the side bar are asked for as the lists' rules say
                // (in a shown window); any other page is reloaded.
                let own = self.current_route().is_some_and(|route| crate::controller::own_lists::own_key(&route).is_some());
                if !own {
                    self.refresh_page();
                }
                self.lists_back_online();
            }
        }
    }

    /// What was asked didn't come, for `error`. A server that has been asked for too much at once
    /// (429) is there all the same: the app isn't offline, and what is held goes when the
    /// server's wait is over.
    pub(crate) fn lost_touch(self: &Rc<Self>, error: &ApiError) {
        if matches!(error, ApiError::Busy(_)) {
            self.set_unreachable(false);
            self.wait_while_busy();
        } else {
            self.set_unreachable(true);
        }
    }

    /// Once the server's wait is over, sends what is held and carries on with a song that waits.
    pub(crate) fn wait_while_busy(self: &Rc<Self>) {
        if self.busy_timer.running() {
            return;
        }
        let left = self.client().and_then(|client| client.busy_for()).unwrap_or_default();
        self.busy_timer.start(slint::TimerMode::SingleShot, left + Duration::from_millis(500), || {
            with(|ctl| ctl.busy_over());
        });
    }

    pub(crate) fn busy_over(self: &Rc<Self>) {
        if self.client().is_some() && !self.is_offline() {
            self.came_online();
        }
    }

    /// Each outstanding ping holds one reference until its reply is handled or dropped.
    /// A replacement window can reuse the turn number, but never this window's reference.
    pub(crate) fn ping_music(&self, done: impl FnOnce(&Rc<Self>, ApiResult<crate::subsonic::ServerInfo>) + Send + 'static) {
        let check = self.server_checks.borrow().clone();
        self.request(Client::ping, move |ctl, result| {
            if !Arc::ptr_eq(&check, &ctl.server_checks.borrow()) { return; }
            drop(check);
            done(ctl, result);
            ctl.page_looked();
        });
    }

    /// Asks the server whether it's there, and catches up with it if so.
    pub fn check_connection(self: &Rc<Self>) {
        if self.settings.borrow().offline {
            return;
        }
        self.ping_music(
            |ctl, result| match result {
                Ok(info) => {
                    ctl.ui.global::<ui::App>().set_server_version(info.version.into());
                    ctl.set_unreachable(false);
                    ctl.came_online();
                }
                // No answer, an error from the server, or a proxy answering in its place: none
                // of those is a reason to sign out. Carry on with what's on this PC and keep
                // trying. Nor is a sign-in the music server refuses: the client has already
                // stopped sending it and asked for the current one (`Client::was_refused`,
                // design 6.3), and what is on this PC plays meanwhile.
                Err(error) => {
                    crate::diagnostics::music_connection_failed(&error);
                    ctl.lost_touch(&error);
                }
            },
        );
    }

    /// A quick look at whether the server is still there, while music plays. Finding it gone
    /// starts the usual checks for its return; finding it there changes nothing.
    pub fn check_server(self: &Rc<Self>) {
        if self.is_offline() {
            return;
        }
        let Some(client) = self.client() else { return };
        self.ping_music(move |ctl, answer| {
            if let Err(error) = answer
                && !ctl.is_offline() && ctl.client().is_some_and(|current| current.is(&client))
            {
                crate::diagnostics::music_connection_failed(&error);
                ctl.lost_touch(&error);
            }
        });
    }

    /// `check_server`, unless the server is being asked already: that answer will do.
    pub(crate) fn look_at_server(self: &Rc<Self>) {
        if Arc::strong_count(&self.server_checks.borrow()) == 1 {
            self.check_server();
        }
    }

    /// The server is reachable: send what was held back, and top up downloaded playlists.
    pub(crate) fn came_online(self: &Rc<Self>) {
        self.flush_pending();
        self.likes_reconnected();
        self.covers.retry_failed(self);
        self.resume_waiting();
        self.ask_waiting();
        self.ask_for_lyrics_again();
        self.sync_collections();
        self.refresh_shared();
        self.look_if_missing();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn star(id: &str, starred: bool) -> Pending {
        Pending::Star { kind: "song".into(), id: id.into(), starred, recap: None }
    }

    fn ids(changes: &[Pending]) -> Vec<&str> {
        changes.iter().map(Pending::id).collect()
    }

    /// C81: a refused sign-in's ping goes unsent, so the 15 s retry does not ask again; it only
    /// noted the same fault anew, and that note sent on to the Nexus server set off its reads
    /// every 15 s without end. A server out of reach is still asked every 15 s.
    #[test]
    fn a_refused_sign_in_is_not_retried_every_15_seconds() {
        let client = Client::new("http://127.0.0.1:1", "fixture", "fixture");
        assert!(retry_due(client.refused()), "a server out of reach is asked again");
        client.set_aside();
        assert!(matches!(client.ping(), Err(ApiError::Network(text)) if text == crate::subsonic::REFUSED));
        assert!(!retry_due(client.refused()), "a refused sign-in was asked again every 15 s");
    }

    /// C86: while the music sign-in is refused nothing says the server can't be reached, be it
    /// from a request's failure (the refusal itself, one unsent since, one that waited on the
    /// ping that was refused) or from being cut off; Offline mode and a server out of reach
    /// keep their words.
    #[test]
    fn a_refused_sign_in_is_never_said_as_out_of_reach() {
        let words = "The music server didn't accept the sign-in. Checking again by itself.";
        assert_eq!(crate::subsonic::REFUSED, words, "as on the phone");
        let refused = ApiError::Server { code: 40, message: "Wrong username or password".into() };
        for error in [ApiError::Network(words.into()), ApiError::Network(format!("io: {words}")), ApiError::Network(refused.to_string()), refused] {
            assert_eq!((error.to_string().as_str(), error.not_accepted()), (words, true));
        }
        let gone = ApiError::Network("timed out".into());
        assert_eq!((gone.to_string().as_str(), gone.not_accepted()), ("Can't reach the server. timed out", false));
        assert_eq!(unreached(false, true, "can't be reached"), words);
        assert_eq!(unreached(false, false, "can't be reached"), "can't be reached");
        assert_eq!(unreached(true, true, "can't be reached"), "can't be reached", "Offline mode is the person's choice");
    }

    /// C89: words already on a page go over from "can't be reached" to the refusal and back as
    /// the chip does; what isn't about the connection stays as it is, as does all of it when
    /// nothing has changed. Offline mode takes back nothing of its own.
    #[test]
    fn a_page_s_words_go_over_to_what_the_chip_says_and_back() {
        let refused = crate::subsonic::REFUSED;
        let away = "Can't reach the server. timed out";
        assert_eq!(reworded(away, away, false, true), refused);
        assert_eq!(reworded(refused, away, false, false), away);
        assert_eq!(reworded(away, away, false, false), away);
        assert_eq!(reworded(refused, away, false, true), refused);
        let rest = "The rest of Liked songs isn't kept on this PC. ";
        assert_eq!(reworded(&format!("{rest}{away}"), away, false, true), format!("{rest}{refused}"));
        assert_eq!(reworded(&format!("{rest}{refused}"), away, false, false), format!("{rest}{away}"));
        for other in ["", "The server says: not found (70)"] {
            assert_eq!((reworded(other, away, false, true), reworded(other, away, false, false)), (other.to_string(), other.to_string()));
        }
        assert_eq!(reworded(refused, away, true, true), away, "Offline mode's words, as everywhere");
    }

    /// C84: while core holds the music sign-in as refused, the chip, its menu and Try again
    /// are about the sign-in, and Try again is core's check, not a ping. A server out of reach,
    /// Offline mode, and a try already out keep today's words.
    #[test]
    fn a_refused_sign_in_is_said_as_refused_and_try_again_checks_it() {
        let refused = chip(false, false, true);
        assert_eq!((refused.label, refused.title, refused.first), ("Sign-in not accepted", "The music server didn't accept the sign-in", "offline-check"));
        assert_eq!(refused.still, "Still not accepted. Checking again by itself.");
        let out_of_reach = chip(false, false, false);
        assert_eq!((out_of_reach.label, out_of_reach.title, out_of_reach.first, out_of_reach.still),
            ("Can't reach server", "Can't reach your server", "offline-retry", "Still can't reach your server"));
        assert_eq!((chip(false, true, false).label, chip(false, true, false).first), ("Trying again…", "offline-trying"));
        for refused in [false, true] {
            let manual = chip(true, false, refused);
            assert_eq!((manual.label, manual.title, manual.first), ("Offline mode", "Offline mode is on", "offline-off"));
        }
    }

    #[test]
    fn keeps_what_the_server_has_not_dealt_with() {
        let waiting = [star("a", true), star("b", true), star("c", true), star("d", true)];
        // Everything goes through.
        let sent = send_all(&waiting, |_| Ok(()));
        assert_eq!((sent.done, sent.kept.len(), sent.lost_touch), (4, 0, false));
        // The connection drops at the third: it and the rest wait, in order.
        let mut calls = 0;
        let sent = send_all(&waiting, |_| {
            calls += 1;
            if calls >= 3 { Err(ApiError::Network("gone".into())) } else { Ok(()) }
        });
        assert_eq!((sent.done, ids(&sent.kept), sent.lost_touch), (2, vec!["c", "d"], true));
        // The server refuses one for good: it isn't asked again, and the rest go.
        let sent = send_all(&waiting, |change| {
            if change.id() == "b" { Err(ApiError::Server { code: 70, message: "not found".into() }) } else { Ok(()) }
        });
        assert_eq!((sent.done, sent.kept.len()), (4, 0));
        // A sign-in the server no longer accepts refuses nothing in particular: all of it waits.
        let sent = send_all(&waiting, |_| Err(ApiError::Server { code: 40, message: "wrong password".into() }));
        assert_eq!((sent.done, sent.kept.len(), sent.lost_touch), (0, 4, true));
        // Asked for too much at once: they wait, and the server isn't out of reach.
        let sent = send_all(&waiting, |change| if change.id() == "b" { Err(ApiError::Busy(60)) } else { Ok(()) });
        assert_eq!((sent.done, ids(&sent.kept), sent.lost_touch, sent.busy), (1, vec!["b", "c", "d"], false, true));
    }

    #[test]
    fn a_play_that_had_no_answer_is_let_go_and_the_rest_wait() {
        let waiting = ["a", "b", "c"].map(|id| Pending::Played { id: id.into(), at: 5 });
        let sent = send_all(&waiting, |change| if change.id() == "b" { Err(ApiError::Lost) } else { Ok(()) });
        assert_eq!((sent.done, ids(&sent.kept), sent.lost_touch), (2, vec!["c"], true));
    }

    #[test]
    fn keeps_a_change_that_a_proxy_answered_for() {
        let page = || Err(ApiError::NotSubsonic("502".into()));
        // One odd answer: that change waits, and so does a later change to the same song.
        let waiting = [star("a", true), star("b", true), star("a", false), star("c", true)];
        let sent = send_all(&waiting, |change| if change.id() == "a" { page() } else { Ok(()) });
        assert_eq!((sent.done, ids(&sent.kept), sent.lost_touch), (2, vec!["a", "a"], false));
        // Nothing but error pages: stop asking and keep the lot.
        let waiting = [star("a", true), star("b", true), star("c", true), star("d", true)];
        let mut calls = 0;
        let sent = send_all(&waiting, |_| {
            calls += 1;
            page()
        });
        assert_eq!((sent.done, ids(&sent.kept), sent.lost_touch, calls), (0, vec!["a", "b", "c", "d"], true, 3));
    }

    #[test]
    fn only_a_like_with_a_held_copy_needs_a_durable_claim() {
        let probe = crate::journal::tests::JournalProbe::active();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-like-claims")));
        let root = folder.join("listening-journal");
        let online = Pending::star("id", "online".into(), true);
        online.record(false);
        probe.write(&root);
        assert_eq!(probe.stored_actions(&root).len(), 1);
        assert!(!probe.claims(&root).exists());

        let held = Pending::star("id", "held".into(), true);
        let pending = folder.join("pending.json");
        assert!(write_pending(&pending, &[&held], Durable::Flushed));
        probe.write(&root);
        assert_eq!(probe.stored_actions(&root).len(), 2);
        assert_eq!(std::fs::read_dir(probe.claims(&root)).unwrap().count(), 1);
        assert_eq!(send_all(&load_pending(&pending), |_| Ok(())).done, 1);
        probe.write(&root);
        assert_eq!(probe.stored_actions(&root).len(), 2);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn pending_likes_enter_the_journal_once_on_durable_save_or_success() {
        use crate::journal::tests::JournalProbe;
        let probe = JournalProbe::active();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-recap-pending")));
        let root = folder.join("listening-journal");
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("pending.json");

        // The failed save leaves the press in memory. Its successful send
        // keeps the original id, even when another save races the success.
        let offline = Pending::star("id", "failed-save".into(), true);
        assert!(!write_pending(&folder, &[&offline], Durable::Flushed));
        assert!(probe.actions().is_empty());
        let sent = send_all(std::slice::from_ref(&offline), |_| Ok(()));
        assert_eq!((sent.done, sent.kept.len()), (1, 0));
        probe.write(&root);
        let first = probe.stored_actions(&root);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["event"]["target_id"], "failed-save");
        // A later successful pending-file write cannot account for that row
        // or cause it to be offered again.
        assert!(write_pending(&path, &[&offline], Durable::Flushed));
        assert!(probe.actions().is_empty());

        // This is a new process' pending copy, including a new volatile
        // ticket state. Disk, not that state, recognizes the duplicate.
        let loaded = load_pending(&path);
        assert_eq!(send_all(&loaded, |_| Ok(())).done, 1);
        probe.write(&root);
        assert_eq!(probe.stored_actions(&root), first);

        // An ordinary offline "Like all" keep and a retry after lost touch.
        let changes = [Pending::star("id", "first".into(), true), Pending::star("id", "second".into(), false)];
        assert_eq!(send_all(&changes, |_| Err(ApiError::Network("offline".into()))).kept.len(), 2);
        assert!(write_pending(&path, &changes.iter().collect::<Vec<_>>(), Durable::Flushed));
        probe.write(&root);
        let queued = probe.stored_actions(&root);
        assert_eq!(queued.iter().map(|row| row["event"]["kind"].as_str().unwrap()).collect::<Vec<_>>(),
            ["like", "like", "unlike"]);
        assert_eq!(send_all(&load_pending(&path), |_| Ok(())).done, 2);
        probe.write(&root);
        assert_eq!(probe.stored_actions(&root), queued);

        // A definite refusal before a durable save never enters the journal.
        let refused = Pending::star("id", "refused".into(), true);
        assert_eq!(send_all(std::slice::from_ref(&refused), |_| Err(ApiError::Server { code: 70, message: "gone".into() })).done, 1);
        assert!(write_pending(&path, &[&refused], Durable::Flushed));
        assert_eq!(send_all(&load_pending(&path), |_| Ok(())).done, 1);
        probe.write(&root);
        assert_eq!(probe.stored_actions(&root), queued);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn while_a_like_waits_every_write_of_the_file_waits_for_the_disk() {
        let dir = std::env::temp_dir().join(format!("nexus-pending-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pending-someone.json");
        crate::config::mark_window_thread();
        let flushes = crate::config::window_flushes;
        let played = |id: &str| Pending::Played { id: id.into(), at: 1 };
        let liked = Pending::Star { kind: "id".into(), id: "b".into(), starred: true, recap: None };
        let rated = Pending::Rating { id: "c".into(), rating: 4 };
        let before = flushes();
        // Only plays: in passing, as asked.
        write_pending(&path, &[&played("a")], Durable::InPassing);
        assert_eq!(flushes(), before, "a write holding only plays waited for the disk");
        // A like waiting, and a play counted (or an answer from the network) writes it again:
        // that write waits for the disk too. So does one while a rating waits.
        write_pending(&path, &[&liked, &played("a")], Durable::InPassing);
        assert_eq!(flushes(), before + 1, "a write holding a like went in passing");
        write_pending(&path, &[&played("a"), &rated], Durable::InPassing);
        assert_eq!(flushes(), before + 2, "a write holding a rating went in passing");
        assert_eq!(load_pending(&path).len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }
}
