//! The one rule a device applies to a command from another of the person's devices.
//!
//! The rule exists for one purpose: so that a command from another device is judged against
//! what is true on this one. It never judges what the person does on this device itself:
//! nothing they press here is refused, delayed or dropped because of it.
//!
//! **A device has a generation,** a number that starts at 1 with the app and moves on
//! ([`Rule::moved`]) whenever what a command would act on changes: a choice made here
//! being carried out (not one that changes nothing: Next with nothing to go to), the next
//! song starting, autoplay adding songs, a timer's pause, the output being lost, a command
//! from another device being carried out.
//!
//! **Busy.** A choice made here whose work is still to do (a Play whose songs are being
//! looked up) marks the device busy from the press ([`Rule::wait`]) until the work is done
//! or has come to nothing ([`Rule::done`]). Its state says so, and a command from another
//! device is refused meanwhile: the state it was made against is about to change. Being
//! busy changes nothing for the person at the device, and several choices can be waiting
//! at once, each as it would be without this. A wait ends by itself after the time it
//! was given, so a look-up that never answers cannot leave a device busy for ever.
//!
//! **A command** quotes the generation and the minute of the state it was made against.
//! It is accepted ([`Rule::admit`]) only if the device is not busy, that is its generation
//! now, and its minute now is that minute or the one after; and it is carried out
//! ([`Rule::finish`]) only if it is still the command that was accepted and all of that
//! still holds at the moment the player is changed, under the same session. So a command
//! delivered twice, one held back, and one overtaken by something chosen at the device all
//! fail the same way, and nothing is remembered about past commands but which one was
//! carried out last ([`Rule::by`]).
//!
//! **Only what changed the player counts.** Being let through is leave to change the
//! player, not a change. When the player has been asked ([`Rule::carried`]) it says whether
//! anything was changed: if so the generation moves and the command is the one that made
//! this state; if not (a Play when it was playing, a seek on a radio) nothing moves, and
//! the state the command was made against still stands for the next one.

use super::Nonce;
use super::message::{At, Why};

/// How long a command that has been accepted may wait for its work (songs being looked
/// up, a player that has still to say what it did) before it is given up. **Every wait has
/// an end:** a look-up that never answers, an app that never comes back to a command,
/// cannot leave a device busy for ever, or let the command be carried out long after.
pub const OPEN_MS: u64 = 30_000;

/// The most choices that can be waiting at once. More than this and the oldest stops
/// counting: a device does not stay busy on the strength of a pile of forgotten look-ups.
const MOST_WAITING: usize = 32;

/// A choice made on this device whose work is still to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waiting(u64);

/// A command the rule has let through, while the player is asked to do it: the device is
/// busy with it until [`Rule::carried`] says what came of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Carrying(u64);

/// A command from another device that has been accepted and not yet carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reservation {
    id: u64,
    /// Relative volume reservations have no player generation fence.
    generation: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    generation: u64,
    /// The choices that are waiting, and when each stops counting (the app's clock, in
    /// milliseconds).
    waiting: Vec<(u64, u64)>,
    /// The command that has been accepted and not yet carried out, and when it is given up
    /// if it still has not been.
    command: Option<(u64, u64)>,
    /// What the next wait or command is called.
    next: u64,
    /// The command that was last carried out, if nothing has changed since.
    by: Option<Nonce>,
}

impl Default for Rule {
    fn default() -> Rule {
        Rule { generation: 1, waiting: Vec::new(), command: None, next: 1, by: None }
    }
}

impl Rule {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether a choice made here is waiting for its work, or a command is being carried
    /// out. Neither counts past the time it was given.
    pub fn busy(&self, now_ms: u64) -> bool {
        self.command.is_some_and(|(_, until)| until > now_ms) || self.local_busy(now_ms)
    }

    pub(super) fn local_busy(&self, now_ms: u64) -> bool {
        self.waiting.iter().any(|(_, until)| *until > now_ms)
    }

    pub fn by(&self) -> Option<Nonce> {
        self.by
    }

    fn name(&mut self) -> u64 {
        let id = self.next;
        self.next = self.next.wrapping_add(1);
        id
    }

    /// A choice is made here whose work is still to do: the device is busy until [`done`]
    /// is called for it, or `for_ms` has passed, whichever comes first. Nothing else
    /// changes: whatever else is waiting goes on waiting.
    ///
    /// [`done`]: Rule::done
    pub fn wait(&mut self, now_ms: u64, for_ms: u64) -> Waiting {
        self.waiting.retain(|(_, until)| *until > now_ms);
        if self.waiting.len() >= MOST_WAITING {
            self.waiting.remove(0);
        }
        let id = self.name();
        self.waiting.push((id, now_ms.saturating_add(for_ms)));
        Waiting(id)
    }

    /// The work for a choice is over: it was carried out (which moved the generation by
    /// itself, if it changed anything), or it came to nothing.
    pub fn done(&mut self, waiting: Waiting) {
        self.waiting.retain(|(id, _)| *id != waiting.0);
    }

    /// What a command would act on has changed.
    pub fn moved(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.by = None;
    }

    /// A command arrives, made against `at`; `minute` is this device's minute now and
    /// `now_ms` its clock. Checked before any work is done for it.
    pub fn admit(&mut self, at: At, minute: u64, now_ms: u64) -> Result<Reservation, Why> {
        self.reserve(at, minute, now_ms, Some(at.generation))
    }

    /// A negotiated relative volume step acts on the player it reaches. Keep
    /// the same busy, minute and reservation limits without a player version fence.
    pub(super) fn admit_relative_volume(&mut self, at: At, minute: u64, now_ms: u64) -> Result<Reservation, Why> {
        self.reserve(at, minute, now_ms, None)
    }

    fn reserve(&mut self, at: At, minute: u64, now_ms: u64, generation: Option<u64>) -> Result<Reservation, Why> {
        if self.busy(now_ms) {
            return Err(Why::Busy);
        }
        if generation.is_some_and(|generation| generation != self.generation) {
            return Err(Why::Changed);
        }
        in_time(at, minute)?;
        // (One that was accepted before and has outlived its time is given up by this: it
        // can no longer be the command that is open.)
        let id = self.name();
        self.command = Some((id, now_ms.saturating_add(OPEN_MS)));
        Ok(Reservation { id, generation })
    }

    /// A command that was accepted turns out not to be one this device can carry out (the
    /// song it names is no longer in the queue; none of the songs it brings are in this
    /// library). Nothing was changed for it, so nothing moves: the device is no longer
    /// busy with it, and that is all.
    pub fn refuse(&mut self, reservation: Reservation) {
        if self.command.is_some_and(|(id, _)| id == reservation.id) {
            self.command = None;
        }
    }

    /// The moment the player is changed for a command. `Ok`: ask the player to do it now,
    /// and then say what came of it ([`Rule::carried`]); the device stays busy with it
    /// until then. `Err`: change nothing. `same_session` is whether the sign-in and the
    /// secret the command arrived under are still the ones in use, and inside their time.
    ///
    /// Only the command that is open can be finished, and only once; and only inside the
    /// time it was given ([`OPEN_MS`]): work that took longer than that is too late.
    pub fn finish(&mut self, reservation: Reservation, at: At, minute: u64, now_ms: u64, same_session: bool) -> Result<Carrying, Why> {
        let Some((_, until)) = self.command.filter(|(id, _)| *id == reservation.id) else { return Err(Why::Changed) };
        let refused = if until <= now_ms && until != u64::MAX {
            // (A deadline at the end of the clock's range is no deadline.)
            Some(Why::Late)
        } else if reservation.generation.is_some_and(|generation| generation != self.generation) {
            Some(Why::Changed)
        } else if !same_session {
            Some(Why::Cannot)
        } else {
            in_time(at, minute).err()
        };
        match refused {
            Some(why) => {
                self.command = None;
                Err(why)
            }
            None => Ok(Carrying(reservation.id)),
        }
    }

    /// The player has been asked to do what a command said, and `changed` is whether it
    /// changed anything. If it did, the generation moves, and `nonce` names the command
    /// that made this state. If it did not, nothing moves: the device is as it was, and no
    /// longer busy with the command.
    ///
    /// (If the command was given up while the player was at it, because its time ran out,
    /// what the player changed has still changed: the generation moves, and no command is
    /// named as having made the state.)
    ///
    /// `by` is that command's nonce; or nothing, for a command that changed something and
    /// was not carried out (told to stop for a move, the player changed and went on
    /// playing): then it is a change that no command is named for.
    pub fn carried(&mut self, carrying: Carrying, changed: bool, by: Option<Nonce>) {
        let open = self.command.is_some_and(|(id, _)| id == carrying.0);
        if open {
            self.command = None;
        }
        if changed {
            self.moved();
            if open {
                self.by = by;
            }
        }
    }
}

/// The minute a command was made against, or the one after.
fn in_time(at: At, minute: u64) -> Result<(), Why> {
    match minute.checked_sub(at.minute) {
        Some(0 | 1) => Ok(()),
        _ => Err(Why::Late),
    }
}

/// The decisions the reviews asked for, each as what arrives and what must be decided.
/// `docs/linking-vectors.py` runs the same sequences against a model written separately.
#[cfg(test)]
mod tests {
    use super::*;

    const X: Nonce = [1; 24];
    const Y: Nonce = [2; 24];
    /// How long a look-up is given.
    const LOOK_UP: u64 = 60_000;

    fn at(rule: &Rule, minute: u64) -> At {
        At { generation: rule.generation(), minute }
    }

    /// A command that arrives and is carried out at once, as a Pause is.
    fn command(rule: &mut Rule, at: At, minute: u64, nonce: Nonce) -> Result<(), Why> {
        let reservation = rule.admit(at, minute, minute.saturating_mul(60_000))?;
        finish(rule, reservation, at, minute, minute.saturating_mul(60_000), true, nonce)
    }

    /// The moment a command is carried out, with a player that does what it says.
    fn finish(rule: &mut Rule, reservation: Reservation, at: At, minute: u64, now_ms: u64, same_session: bool, nonce: Nonce) -> Result<(), Why> {
        rule.finish(reservation, at, minute, now_ms, same_session).map(|carrying| rule.carried(carrying, true, Some(nonce)))
    }

    /// Leave to change the player is not a change: a command that was let through and
    /// found the player already as it asked, or unable to do it, moves nothing.
    #[test]
    fn a_command_that_changed_nothing_moves_nothing() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        let reservation = rule.admit(seen, 0, 0).unwrap();
        let carrying = rule.finish(reservation, seen, 0, 0, true).unwrap();
        // While the player is asked, the device is busy with it, and nothing else is let in.
        assert!(rule.busy(0));
        assert_eq!(rule.admit(seen, 0, 0), Err(Why::Busy));
        rule.carried(carrying, false, Some(X));
        assert_eq!((rule.generation(), rule.by(), rule.busy(0)), (1, None, false));
        // The state it was made against still stands: the next command made against it is
        // carried out, and one that does change the player is the one that made the state.
        assert_eq!(command(&mut rule, seen, 0, Y), Ok(()));
        assert_eq!((rule.generation(), rule.by()), (2, Some(Y)));
        // It is said once. Said again, and as having changed something: what is said to
        // have changed has changed, and no command is named as having made the state.
        rule.carried(carrying, true, Some(X));
        assert_eq!((rule.generation(), rule.by()), (3, None));
        // A player that takes longer than the command was given: the command is given up,
        // another is let in; what the player then says it changed has changed all the same.
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        let reservation = rule.admit(seen, 0, 0).unwrap();
        let carrying = rule.finish(reservation, seen, 0, 0, true).unwrap();
        assert!(!rule.busy(OPEN_MS));
        let next = rule.admit(seen, 0, OPEN_MS).unwrap();
        rule.carried(carrying, true, Some(X));
        assert_eq!((rule.generation(), rule.by()), (2, None));
        // And the one let in meanwhile was made against a state that is no longer there.
        assert_eq!(finish(&mut rule, next, seen, 0, OPEN_MS, true, Y), Err(Why::Changed));
    }

    /// A command is accepted, and whatever was to be done for it never comes back.
    #[test]
    fn a_command_whose_work_never_ends_is_given_up_after_half_a_minute() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        let reservation = rule.admit(seen, 0, 1_000).unwrap();
        // Until then the device is busy with it, and nothing else is accepted.
        assert!(rule.busy(1_000 + OPEN_MS - 1));
        assert_eq!(rule.admit(seen, 0, 1_000 + OPEN_MS - 1), Err(Why::Busy));
        // From then it is not; and the work coming back at last carries nothing out.
        assert!(!rule.busy(1_000 + OPEN_MS));
        assert_eq!(finish(&mut rule.clone(), reservation, seen, 0, 1_000 + OPEN_MS, true, X), Err(Why::Late));
        assert_eq!((rule.generation(), rule.by()), (1, None));
        // Another command is accepted in its place, and the first can no longer be the one
        // that is open, however soon its work then comes back.
        let later = rule.admit(seen, 0, 1_000 + OPEN_MS).unwrap();
        assert_eq!(finish(&mut rule, reservation, seen, 0, 1_000 + OPEN_MS, true, X), Err(Why::Changed));
        // (Which touched nothing of the one that is open: it is carried out as it would be.)
        assert!(rule.busy(1_000 + OPEN_MS));
        assert_eq!(finish(&mut rule, later, seen, 0, 1_000 + OPEN_MS + 5, true, Y), Ok(()));
        assert_eq!((rule.generation(), rule.by(), rule.busy(1_000 + OPEN_MS + 5)), (2, Some(Y), false));
    }

    /// A command that is accepted and then found to be one this device cannot carry out
    /// (the song it names has gone from the queue) changes nothing and leaves nothing open.
    #[test]
    fn a_command_that_cannot_be_carried_out_is_let_go_and_moves_nothing() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        let reservation = rule.admit(seen, 0, 0).unwrap();
        assert!(rule.busy(0));
        rule.refuse(reservation);
        assert_eq!((rule.busy(0), rule.generation(), rule.by()), (false, 1, None));
        // It cannot be finished afterwards, and the next command is taken as usual.
        assert_eq!(finish(&mut rule, reservation, seen, 0, 0, true, X), Err(Why::Changed));
        assert_eq!(command(&mut rule, seen, 0, Y), Ok(()));
        // Letting go of a command that is not the open one touches nothing.
        let open = rule.admit(at(&rule, 0), 0, 0).unwrap();
        rule.refuse(reservation);
        assert!(rule.busy(0));
        assert_eq!(finish(&mut rule, open, At { generation: 2, minute: 0 }, 0, 0, true, X), Ok(()));
    }

    #[test]
    fn a_command_against_the_current_state_is_carried_out_and_named() {
        let mut rule = Rule::default();
        let seen = at(&rule, 3);
        assert_eq!(command(&mut rule, seen, 3, X), Ok(()));
        assert_eq!((rule.generation(), rule.by(), rule.busy(180_000)), (2, Some(X), false));
    }

    #[test]
    fn double_skip_the_frame_delivered_twice() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        assert_eq!(command(&mut rule, seen, 0, X), Ok(()));
        // The same frame again, and a faulty sender asking anew against what it last saw.
        assert_eq!(command(&mut rule, seen, 0, X), Err(Why::Changed));
        assert_eq!(command(&mut rule, seen, 0, Y), Err(Why::Changed));
        // The refusal still says the first was carried out: that is how its sender knows.
        assert_eq!((rule.generation(), rule.by()), (2, Some(X)));
    }

    #[test]
    fn held_play_refused_once_anything_changes_at_the_device() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        rule.moved();
        assert_eq!(command(&mut rule, seen, 0, X), Err(Why::Changed));
        assert_eq!(rule.by(), None);
    }

    #[test]
    fn held_play_carried_out_a_minute_on_and_not_two() {
        let (mut on_time, mut late) = (Rule::default(), Rule::default());
        let seen = at(&on_time, 5);
        assert_eq!(command(&mut on_time, seen, 6, X), Ok(()));
        assert_eq!(command(&mut late, seen, 7, X), Err(Why::Late));
        // Refused for its age, it has taken no place: the device is as it was.
        assert_eq!((late.generation(), late.busy(0)), (1, false));
        // A minute from before the device's own count began is not one to act on either.
        assert_eq!(command(&mut late, At { generation: 1, minute: 9 }, 7, X), Err(Why::Late));
    }

    #[test]
    fn a_command_that_arrives_in_time_and_whose_work_outlasts_the_minute() {
        let mut rule = Rule::default();
        let seen = at(&rule, 5);
        let reservation = rule.admit(seen, 6, 0).unwrap();
        assert!(rule.busy(0));
        assert_eq!(finish(&mut rule, reservation, seen, 7, 0, true, X), Err(Why::Late));
        assert_eq!((rule.by(), rule.busy(0), rule.generation()), (None, false, 1));
    }

    /// Review 2's sequence 14, as review 3 corrected it: Play is pressed at the device on a
    /// list that has to be looked up, and a Pause made before the press arrives meanwhile.
    #[test]
    fn sequence_14_a_held_pause_against_a_play_still_looking_its_songs_up() {
        let mut rule = Rule::default();
        let before = at(&rule, 0);
        let play = rule.wait(1_000, LOOK_UP);
        // The held Pause, and one from a device that looked during the look-up.
        assert_eq!(command(&mut rule, before, 0, X), Err(Why::Busy));
        let during = at(&rule, 0);
        assert_eq!(command(&mut rule, during, 0, Y), Err(Why::Busy));
        // The look-up answers and the Play goes ahead: that is what moves the generation.
        rule.done(play);
        rule.moved();
        assert_eq!(command(&mut rule, before, 0, X), Err(Why::Changed));
        assert_eq!((rule.generation(), rule.by(), rule.busy(2_000)), (2, None, false));
    }

    /// What the rule must never do: decide between two things the person did here.
    #[test]
    fn nothing_chosen_at_the_device_displaces_anything_else_chosen_there() {
        let mut rule = Rule::default();
        // Play on an album, then Next with nothing to go to (which changes nothing), then
        // Play on another album: both look-ups are still waiting, each as it was.
        let first = rule.wait(0, LOOK_UP);
        let second = rule.wait(500, LOOK_UP);
        assert!(rule.busy(600));
        // The second fails. The first answers and plays.
        rule.done(second);
        assert!(rule.busy(700));
        rule.done(first);
        rule.moved();
        assert_eq!((rule.busy(800), rule.generation()), (false, 2));
        // The volume is nudged and a song ends while a look-up waits: each moves the
        // generation, and the look-up is still waiting.
        let third = rule.wait(1_000, LOOK_UP);
        rule.moved();
        rule.moved();
        assert!(rule.busy(1_100));
        rule.done(third);
        // Done twice, or for a wait that ran out, it changes nothing.
        rule.done(third);
        assert_eq!((rule.busy(1_200), rule.generation()), (false, 4));
    }

    #[test]
    fn a_look_up_that_never_answers_does_not_leave_the_device_busy_for_ever() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        let _never = rule.wait(1_000, LOOK_UP);
        assert_eq!(rule.admit(seen, 0, 60_999), Err(Why::Busy));
        // Its time is up. Nothing changed meanwhile, so the command stands.
        assert!(!rule.busy(61_000));
        let reservation = rule.admit(seen, 1, 61_000).unwrap();
        assert_eq!(finish(&mut rule, reservation, seen, 1, 61_000, true, X), Ok(()));
        // However many are left waiting, only so many count, and each for its own time.
        let mut rule = Rule::default();
        for n in 0..100 {
            rule.wait(n, LOOK_UP);
        }
        assert_eq!(rule.waiting.len(), MOST_WAITING);
        assert!(rule.busy(60_050) && !rule.busy(60_100));
    }

    #[test]
    fn a_choice_at_the_device_while_a_command_s_work_is_under_way() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        let reservation = rule.admit(seen, 0, 0).unwrap();
        rule.moved();
        assert_eq!(finish(&mut rule, reservation, seen, 0, 0, true, X), Err(Why::Changed));
        assert_eq!((rule.by(), rule.busy(0)), (None, false));
    }

    #[test]
    fn a_pause_that_crosses_the_start_of_the_next_song_is_refused_once() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        rule.moved();
        assert_eq!(command(&mut rule, seen, 0, X), Err(Why::Changed));
        let again = at(&rule, 0);
        assert_eq!(command(&mut rule, again, 0, X), Ok(()));
    }

    #[test]
    fn two_devices_at_the_same_instant() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        assert_eq!((command(&mut rule, seen, 0, X), command(&mut rule, seen, 0, Y)), (Ok(()), Err(Why::Changed)));
        assert_eq!(rule.by(), Some(X));
        // And while one is being carried out, the other is told the device is busy.
        let mut rule = Rule::default();
        let first = rule.admit(seen, 0, 0).unwrap();
        assert_eq!(rule.admit(seen, 0, 0), Err(Why::Busy));
        assert_eq!(finish(&mut rule, first, seen, 0, 0, true, X), Ok(()));
    }

    #[test]
    fn an_old_volume_delivered_again_after_a_newer_one() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        assert_eq!(command(&mut rule, seen, 0, X), Ok(()));
        rule.moved();
        assert_eq!(command(&mut rule, seen, 0, X), Err(Why::Changed));
        assert_eq!(rule.by(), None);
    }

    /// The secret is reset between a Pause arriving and the player being changed.
    #[test]
    fn the_secret_rolling_over_at_the_moment_of_carrying_out() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        let reservation = rule.admit(seen, 0, 0).unwrap();
        assert_eq!(finish(&mut rule, reservation, seen, 0, 0, false, X), Err(Why::Cannot));
        // It is not carried out and not named, and the device is as it was and free.
        assert_eq!((rule.by(), rule.busy(0), rule.generation()), (None, false, 1));
    }

    /// Only the command that is open can be finished, and only once.
    #[test]
    fn a_command_is_finished_once_and_only_while_it_is_the_open_one() {
        let mut rule = Rule::default();
        let seen = at(&rule, 0);
        let reservation = rule.admit(seen, 0, 0).unwrap();
        assert_eq!(finish(&mut rule, reservation, seen, 0, 0, true, X), Ok(()));
        // The same reservation again: the player must not be changed a second time.
        assert_eq!(finish(&mut rule, reservation, seen, 0, 0, true, X), Err(Why::Changed));
        assert_eq!((rule.generation(), rule.by()), (2, Some(X)));
        // One that was refused at the last step is over too.
        let seen = at(&rule, 0);
        let reservation = rule.admit(seen, 0, 0).unwrap();
        assert_eq!(finish(&mut rule, reservation, seen, 5, 0, true, Y), Err(Why::Late));
        assert_eq!(finish(&mut rule, reservation, seen, 0, 0, true, Y), Err(Why::Changed));
        assert_eq!((rule.generation(), rule.by()), (2, Some(X)));
    }

    #[test]
    fn the_numbers_cannot_run_out_or_wrap() {
        let mut rule = Rule { generation: u64::MAX, next: u64::MAX, ..Rule::default() };
        rule.moved();
        let waiting = rule.wait(u64::MAX, u64::MAX);
        rule.done(waiting);
        assert_eq!(rule.generation(), u64::MAX);
        assert_eq!(command(&mut Rule::default(), At { generation: 1, minute: u64::MAX }, 0, X), Err(Why::Late));
        assert_eq!(command(&mut Rule::default(), At { generation: 1, minute: u64::MAX - 1 }, u64::MAX, X), Ok(()));
    }
}

mod numbered;
pub(super) use numbered::{AskWindow, SeenAsk};
