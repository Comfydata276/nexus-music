//! Every way into this PC's player says, here, who chose it and what it touches.
//!
//! Two rules need to know of everything that happens to the player, and each used to keep
//! its own list: the order of choices that a command from another of the person's devices
//! is judged by (`link`), and whose the queue is (`sync`, by `nexus_core::handover`). There
//! is one list now. A function of the player that a way in reaches makes one statement,
//! [`Controller::way_in`] or [`Controller::came_in`], and what is owed for it is worked out
//! in one place (`nexus_core::ways`): whether the order moves on, and whether the queue is
//! this PC's own from this moment.
//!
//! **Who chose it** is the person at this PC unless something says otherwise. What says
//! otherwise:
//!
//! - a function the app runs by itself says [`Who::Nobody`]: the next song beginning, a
//!   song that failed being passed over, similar songs arriving, the sleep timer's pause,
//!   the sound device going, a queue another device saved being put in the player, the
//!   last run's queue being put back, a followed playlist changing, the stop at sign-out;
//! - (somebody else's choice carried out here, a command from another of the person's
//!   devices or a jam's guest, went with the relay's linking and jams in slice W7.)
//!
//! And **what is under way is one choice**: what a way in does on its way is part of it,
//! counted once and claimed once, and is whoever's the outermost is. The sleep timer
//! pauses by "pressing" Pause, and that is the app's own doing all the same.
//!
//! **What it touches:** [`What::Playing`] is what is in the player or how it is playing
//! (what a saved queue holds), and is the person's claim on the queue when a person chose
//! it; [`What::Manner`] is the volume, mute, repeat and the sleep timer being set, which a
//! command would act on and a saved queue does not hold.
//!
//! Nothing the person does is ever refused, delayed or dropped on account of any of this:
//! these calls keep count, and say whose the queue is.

use std::cell::RefCell;

use nexus_core::ways::{Owed, Ways};
pub use nexus_core::ways::{What, Who};

use crate::controller::Controller;

/// The kind of change at its actual entry point and the origin of the outer
/// choice. An inner local player function can be applying a remote command.
#[derive(Clone, Copy)]
pub(crate) struct PlayerPress {
    pub(crate) origin: Who,
    pub(crate) kind: What,
}

impl PlayerPress {
    pub(crate) fn claims_shared_queue(self) -> bool {
        self.kind == What::Playing && matches!(self.origin, Who::Here | Who::Guest)
    }
}

/// The choices under way in this PC's player. A choice is under way from when it is begun
/// or its first way in is taken until what that gave back is dropped, however the function
/// that holds it ends.
#[derive(Default)]
pub struct Choices(RefCell<Ways>);

/// A way into the player is being taken, or somebody's choice carried out, until this is
/// dropped.
pub struct WayIn<'a> {
    ways: &'a RefCell<Ways>,
}

impl Drop for WayIn<'_> {
    fn drop(&mut self) {
        self.ways.borrow_mut().end();
    }
}

impl Choices {
    pub(crate) fn begin(&self, origin: Who, counted: bool) -> WayIn<'_> {
        self.0.borrow_mut().begin(origin, counted);
        WayIn { ways: &self.0 }
    }

    /// A way in is taken: what is owed for it, and whose choice it is part of.
    pub fn enter(&self, who: Who, what: What) -> (WayIn<'_>, Owed, Option<Who>) {
        let mut ways = self.0.borrow_mut();
        let owed = ways.enter(who, what);
        (WayIn { ways: &self.0 }, owed, ways.whose())
    }

    pub(crate) fn taken(&self) -> bool {
        self.0.borrow().taken()
    }

    pub(crate) fn whose(&self) -> Option<Who> {
        self.0.borrow().whose()
    }
}

impl Controller {
    /// W13 brackets an inbound command with Elsewhere, or a handoff's
    /// internal apply with Nobody, before entering ordinary player functions.
    pub(crate) fn begin_player_action(&self, origin: Who, counted: bool) -> WayIn<'_> {
        self.ways.begin(origin, counted)
    }

    /// What is in the player, or how it sounds, is about to change. Called only once it is
    /// known that something will: a press that changes nothing (Next with nothing to go
    /// to) takes no place and claims nothing. `who` chose it unless a choice is already
    /// under way, whose it then is.
    pub fn way_in(&self, who: Who, what: What) -> WayIn<'_> {
        let (way, owed, whose) = self.ways.enter(who, what);
        self.owe(owed, PlayerPress { origin: whose.unwrap_or(who), kind: what });
        way
    }

    /// The same, for a change that is over as soon as it is made (a seek, a song queued,
    /// the volume).
    pub fn came_in(&self, who: Who, what: What) {
        let _way = self.way_in(who, what);
    }

    fn owe(&self, owed: Owed, press: PlayerPress) {
        self.link.counted(owed);
        self.link_host_pressed(press, owed.claim && press.claims_shared_queue());
        if owed.claim {
            if press.claims_shared_queue() || self.shared_enabled().is_none() {
                self.link_clear_mark();
            }
            self.claim_queue(press);
        }
    }

    /// Another of the person's devices put a whole queue in this PC's player (music moved
    /// here, a song tapped there), or started the queue it holds: it is this PC's own from
    /// now, whoever chose it. Its other presses claim nothing (`claims_shared_queue`).
    /// Without this a queue handed on before stays marked so, and nothing of it is saved until
    /// something is pressed here.
    pub(crate) fn queue_from_elsewhere(&self) {
        self.link_clear_mark();
        self.own_queue();
        // (The minute's save is not begun for a queue that was marked as the app started.)
        crate::controller::post(|ctl| ctl.resume_shared_queue_if_running());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: Owed = Owed { count: true, claim: true };
    const COUNT: Owed = Owed { count: true, claim: false };
    const CLAIM: Owed = Owed { count: false, claim: true };
    const NOTHING: Owed = Owed { count: false, claim: false };

    #[test]
    fn a_remote_apply_and_transfer_cannot_turn_inner_play_into_a_local_press() {
        let choices = Choices::default();
        let play = |origin| PlayerPress { origin, kind: What::Playing };
        let apply = choices.begin(Who::Elsewhere, true);
        assert_eq!(enter(&choices, Who::Here, What::Playing), (CLAIM, Some(Who::Elsewhere)));
        assert!(!play(Who::Elsewhere).claims_shared_queue());
        drop(apply);
        let transfer = choices.begin(Who::Nobody, true);
        assert_eq!(enter(&choices, Who::Here, What::Playing), (NOTHING, Some(Who::Nobody)));
        assert!(!play(Who::Nobody).claims_shared_queue());
        drop(transfer);
        assert!(play(Who::Here).claims_shared_queue());
        assert!(!PlayerPress { origin: Who::Here, kind: What::Manner }.claims_shared_queue());
    }

    /// What a way in owes and whose it is, without the guard that keeps it under way.
    fn enter(choices: &Choices, who: Who, what: What) -> (Owed, Option<Who>) {
        let (way, owed, whose) = choices.enter(who, what);
        drop(way);
        (owed, whose)
    }

    /// A function of the player that ends early, however it ends, has ended its way in:
    /// the next press is a press of its own.
    #[test]
    fn a_way_in_is_under_way_until_what_it_gave_back_is_dropped() {
        let choices = Choices::default();
        {
            let (_playing, owed, whose) = choices.enter(Who::Here, What::Playing);
            assert_eq!((owed, whose), (BOTH, Some(Who::Here)));
            // What it does on its way is part of it: counted once, claimed once.
            assert_eq!(enter(&choices, Who::Here, What::Playing), (NOTHING, Some(Who::Here)));
            assert_eq!(enter(&choices, Who::Nobody, What::Playing), (NOTHING, Some(Who::Here)));
        }
        // Over: the next is its own, and owes for itself.
        assert_eq!(enter(&choices, Who::Here, What::Playing), (BOTH, Some(Who::Here)));
        assert_eq!(enter(&choices, Who::Here, What::Manner), (COUNT, Some(Who::Here)));
        // A function that returns early (nothing to play) drops its way in as it returns.
        let early = |choices: &Choices| {
            let (_way, owed, _) = choices.enter(Who::Here, What::Playing);
            owed
        };
        assert_eq!((early(&choices), early(&choices)), (BOTH, BOTH));
    }

    /// The sleep timer pauses by running Pause's function; a failed song is passed over by
    /// running Next's. Each is the app's own doing, whatever the function inside says.
    #[test]
    fn what_the_app_does_by_itself_claims_nothing_whatever_it_runs() {
        let choices = Choices::default();
        let (timer, owed, whose) = choices.enter(Who::Nobody, What::Playing);
        assert_eq!((owed, whose), (COUNT, Some(Who::Nobody)));
        assert_eq!(enter(&choices, Who::Here, What::Playing), (NOTHING, Some(Who::Nobody)));
        drop(timer);
        // And a press straight after it is the person's again.
        assert_eq!(enter(&choices, Who::Here, What::Playing), (BOTH, Some(Who::Here)));
    }

}
