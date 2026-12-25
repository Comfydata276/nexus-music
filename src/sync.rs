//! Keeping devices in step, through the Nexus server.
//!
//! What is shared between copies of the app signed in to the same account (pins, each
//! list's shuffle and sort, the theme, when songs were added to playlists, Recently played,
//! and the queue with the place in it) is asked of the Nexus server and kept beside the
//! settings: see `shared` and `profile`. Here is what the rest of the app does with it: a
//! choice made, a press that makes the queue this PC's own, and what is said in Account.

mod profile;
pub(crate) mod shared;
mod network;

use std::collections::HashMap;
use std::rc::Rc;

use slint::ComponentHandle as _;

use nexus_core::step::Change;
pub use nexus_core::sync::HISTORY_LENGTH;

use crate::config::Settings;
use crate::controller::Controller;
use crate::ways::PlayerPress;

/// Whose the queue in the player is.
#[derive(Default)]
pub struct QueueOwner {
    /// Set while the queue is one taken up from another device and not yet touched here:
    /// which save of it that was, or that it was handed on (`nexus_core::handover::HANDED`).
    taken: std::cell::RefCell<Option<String>>,
}

impl QueueOwner {
    /// **The person did something to the queue, or to playing it, here**: whatever it was
    /// before, it is this PC's own from this moment. Said at the press itself
    /// (`Controller::way_in`), not found out afterwards from the queue looking different:
    /// a seek while paused, or Play and then Pause inside a second, changes nothing a look
    /// at the queue would notice.
    pub fn claimed(&self) {
        *self.taken.borrow_mut() = None;
    }

    /// Another device's queue was put in this one's place. It is that device's, and not
    /// this PC's to save, until something is done to it here.
    pub fn taken_up(&self, from: String) {
        *self.taken.borrow_mut() = Some(from);
    }

    /// As it was left when the app last closed.
    pub fn restored(&self, taken: Option<String>) {
        *self.taken.borrow_mut() = taken;
    }

    pub fn taken(&self) -> Option<String> {
        self.taken.borrow().clone()
    }
}

/// What the window is to be told after the shared choices have changed.
#[derive(Debug, Default, PartialEq)]
pub struct Told {
    /// The pins, the theme, a list's choices are no longer as they were shown.
    pub pins: bool,
    pub theme: bool,
    pub lists: bool,
}

fn shown(settings: &Settings) -> (Vec<String>, String, HashMap<String, crate::config::ListPrefs>) {
    (settings.pinned_playlists.clone(), settings.theme.clone(), settings.lists.clone())
}

impl Controller {
    /// Starts keeping in step for whoever has just signed in.
    pub fn start_sync(self: &Rc<Self>) {
        self.shared_session_changed();
    }

    pub fn stop_sync(&self) {
        self.end_shared_profile();
        self.sync_says("");
        self.ui.global::<crate::ui::Player>().set_elsewhere("".into());
    }

    /// The person changed one of the choices that are shared between devices: a pin, a
    /// list's shuffle or sort, the theme. It is kept as the change, for the account signed
    /// in, and is **on the disk before it is shown as made**. Returns whether the caller is
    /// to draw it: not for an account's own, which is drawn once its writer has kept it.
    pub fn choose(&self, change: Change) -> bool {
        self.choose_saving(change, crate::config::Durable::Flushed)
    }

    /// `choose`, written as `durable` says: in passing for a choice that came from afar (a
    /// jam's guest turning shuffle on). Still kept before it is shown as made.
    pub fn choose_saving(&self, change: Change, durable: crate::config::Durable) -> bool {
        if self.choose_shared(&change) {
            return false;
        }
        let before = self.settings.borrow().choices.clone();
        {
            let mut settings = self.settings.borrow_mut();
            let account = settings.account();
            settings.choices.change(&account, change);
            settings.show();
        }
        if !self.settings.borrow().save_checked(&self.paths.settings, durable) {
            {
                let mut settings = self.settings.borrow_mut();
                settings.choices = before;
                settings.show();
            }
            self.toast("That couldn't be saved, so it hasn't been changed.");
            return false;
        }
        true
    }

    /// What is said in Account when this PC isn't sharing as it should,
    /// and noted in the diagnostics when it changes. Empty when all is well.
    fn sync_says(&self, words: &str) {
        let refusal = self.shared_seed_refusal();
        let words = refusal.as_deref().unwrap_or(words);
        if *self.sync_note.borrow() == words {
            return;
        }
        *self.sync_note.borrow_mut() = words.to_string();
        if !words.is_empty() {
            let mut said = self.said.borrow_mut();
            said.push_back((chrono::Utc::now().timestamp(), format!("In step: {words}")));
            if said.len() > 40 {
                said.pop_front();
            }
        }
        self.ui.global::<crate::ui::Settings>().set_sync_note(words.into());
    }

    /// Draws whichever of the shared choices changed.
    fn tell(&self, told: &Told) {
        if told.pins {
            self.show_playlists();
        }
        if told.theme {
            self.apply_theme();
            self.push_settings();
        }
        if told.lists {
            self.sync_page_shuffle();
            // A sort chosen on another device redraws the list that is open in that sort.
            self.resort_page();
        }
    }

    /// The queue is this PC's own from this moment, by the person's own doing: no longer
    /// another device's that was taken up, changed now by this PC's clock, and to be saved
    /// for the other devices once things have settled. (It borrows nothing of the player: a
    /// press can be half-way through changing it.)
    ///
    /// **When that is, is not decided here.** Every way into the player says who chose it
    /// and what it touches (`ways`), and this is called for the ones a person chose that
    /// touch what a saved queue holds: a row played, a song queued, moved or removed, the
    /// queue cleared or jumped in, Play, Pause, Next, Previous, a seek, shuffle; from the
    /// window, the tray, the taskbar, the mini player, the media keys or a guest in a jam.
    /// What the app does by itself claims nothing, nor, where the queue is shared, does a
    /// press on another of the person's devices; but for a queue put in or started from there
    /// (`queue_from_elsewhere`).
    pub(crate) fn claim_queue(&self, press: PlayerPress) {
        if self.shared_enabled().is_some() && !press.claims_shared_queue() {
            return;
        }
        self.own_queue();
    }

    pub(crate) fn own_queue(&self) {
        self.queue_stamp.set(chrono::Utc::now().timestamp());
        self.queue_owner.claimed();
        self.shared_queue_press(self.queue_stamp.get());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a queue is to be taken for is told by who last did something to it here; what is
    /// put back at a start is as it was left.
    #[test]
    fn only_the_persons_own_action_makes_a_queue_taken_up_this_pcs_own() {
        let owner = QueueOwner::default();
        assert_eq!(owner.taken(), None);
        owner.taken_up("nexus:7".into());
        assert_eq!(owner.taken().as_deref(), Some("nexus:7"));
        // A press here (a seek with the song paused, which changes nothing a save would
        // notice): this PC's own, there and then.
        owner.claimed();
        assert_eq!(owner.taken(), None);
        owner.restored(Some("nexus:7".into()));
        assert_eq!(owner.taken().as_deref(), Some("nexus:7"));
    }
}
