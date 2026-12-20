//! Saved queue integration. Presses and playback keep their existing entry
//! points. Saving and resolving another device's queue happen on workers.

use std::collections::HashMap;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use nexus_core::{
    nexus::{account::DeviceId, queue::{self, AfterSave, Ownership, Queue, QueueClaim, SharingHere, SharingLook}, line::{Nonce, PlaceId}},
    ways::Owed,
};
use crate::config::{QueuePlace, SavedQueue};
use crate::nexus::clock::Observation;
use crate::subsonic::Song;

use super::*;
use super::profile::Choice;

#[derive(Default)]
pub(super) struct PlayerSharing {
    generation: Cell<Option<u64>>,
    claim: Cell<QueueClaim>,
    choice: Cell<Option<Choice>>,
    dirty: Cell<bool>,
    last_queue: Cell<Option<(u64, usize)>>,
    revision: Cell<u64>,
    dismissed: Cell<u64>,
    clock: Cell<Option<Observation>>,
    sending: RefCell<Option<Arc<AtomicBool>>>,
    offer: RefCell<Option<Offer>>,
    continuing: Cell<Option<(Nonce, u64)>>,
    settle: slint::Timer,
    sounding: slint::Timer,
    last_resolved: Cell<u64>,
    /// The last save, asked for as this PC leaves (LEFT-PLACE B): set once its answer has come
    /// or it was given up on. Nothing else is saved after it.
    last: RefCell<Option<Arc<AtomicBool>>>,
    /// The quit's wait for that answer, kept until it has run.
    last_wait: RefCell<Option<Rc<slint::Timer>>>,
}

impl PlayerSharing {
    pub(super) fn keep_choice(&self, choice: Option<Choice>) {
        self.choice.set(choice);
    }
}

struct Offer {
    revision: u64,
    source: DeviceId,
    claimed_at: i64,
    queue: Queue,
    resolved: Vec<Option<Song>>,
}

impl Controller {
    pub(super) fn clear_shared_queue_network(&self) {
        let player = &self.sharing.player;
        if let Some(permit) = player.sending.borrow_mut().take() {
            permit.store(false, Ordering::Release);
        }
        player.clock.set(None);
        player.revision.set(0);
        player.continuing.set(None);
        player.dismissed.set(0);
        player.last_resolved.set(0);
        player.sounding.stop();
        self.clear_shared_offer();
    }

    pub(super) fn end_shared_queue(&self) {
        let player = &self.sharing.player;
        player.claim.set(QueueClaim::default());
        player.keep_choice(None);
        player.generation.set(None);
        player.dirty.set(false);
        player.last_queue.set(None);
        player.settle.stop();
        // The last save's mark goes with the queue: a queue shared again later saves as usual.
        // A quit already waiting keeps its own copy of the mark, so its wait is unchanged.
        player.last.borrow_mut().take();
        self.clear_shared_queue_network();
    }

    fn clear_shared_offer(&self) {
        if self.sharing.player.offer.borrow_mut().take().is_some() {
            self.ui.global::<crate::ui::Player>().set_elsewhere("".into());
        }
    }

    pub(crate) fn shared_queue_press(&self, at: i64) {
        if self.shared_enabled().is_none() {
            return;
        }
        let player = &self.sharing.player;
        if let Some(permit) = player.sending.borrow_mut().take() {
            permit.store(false, Ordering::Release);
        }
        let mut claim = player.claim.get();
        claim.chose(Owed { claim: true, count: true }, at, player.revision.get());
        player.claim.set(claim);
        let generation = fastrand::u64(1..=u64::MAX);
        player.generation.set(Some(generation));
        player.dirty.set(true);
        if !self.link_applying_continue() {
            player.dismissed.set(player.revision.get());
            self.clear_shared_offer();
        }
        self.settle_shared_queue();
        // A press changes the player before this job runs. Persist the resulting
        // queue even if its content stayed the same, such as Play then Pause.
        slint::Timer::single_shot(Duration::ZERO, move || {
            with(|ctl| {
                if ctl.sharing.player.generation.get() == Some(generation) {
                    ctl.save_queue();
                }
            });
        });
    }

    pub(crate) fn shared_queue_progress(&self, shape: u64, cursor: usize) {
        let player = &self.sharing.player;
        if self.shared_enabled().is_none() {
            return;
        }
        let changed = player.last_queue.replace(Some((shape, cursor))) != Some((shape, cursor));
        if player.last.borrow().is_some() {
            return;
        }
        let pending = player.claim.get().pending().is_some();
        // B2: with no choice waiting, a change is the queue moving on by itself (the next song
        // came on): saved while this PC plays its own queue, so the server has the song playing
        // now, not the one before it, until the next minute's save. Playing, not yet sounding, is
        // enough here (the next song may still be coming in): the save, after the settle, says
        // whether it sounds then.
        let host_sounding = !pending && changed && player.generation.get().is_some()
            && !self.link_handed_queue() && !self.link_steering() && self.playback.borrow().playing;
        if !progress_saves(changed, self.queue_quiet.get(), pending, host_sounding) {
            return;
        }
        if let Some(permit) = player.sending.borrow_mut().take() {
            permit.store(false, Ordering::Release);
        }
        if pending {
            player.dirty.set(true);
        }
        self.settle_shared_queue();
    }

    fn settle_shared_queue(&self) {
        self.sharing.player.settle.start(
            slint::TimerMode::SingleShot, Duration::from_secs(queue::SAVE_SETTLE_SECONDS),
            || { with(|ctl| ctl.save_shared_queue()); },
        );
    }

    pub(crate) fn shared_queue_place(&self) -> Option<u64> {
        self.shared_enabled()?;
        self.sharing.player.generation.get()
    }

    pub(crate) fn shared_queue_needs_keep(&self) -> bool {
        self.shared_enabled().is_some() && self.sharing.player.dirty.replace(false)
    }

    pub(crate) fn shared_queue_restored(&self, generation: Option<u64>) {
        if self.shared_enabled().is_some() {
            self.sharing.player.generation.set(generation);
        }
    }

    pub(super) fn shared_queue_waiting(&self) -> bool {
        let player = &self.sharing.player;
        player.choice.get().is_some_and(|choice| {
            choice.shape == self.queue_saved.get() && Some(choice.generation) == player.generation.get()
        })
    }

    pub(crate) fn shared_queue_kept(&self, queue: PathBuf, place: PathBuf, shape: u64) {
        let Some(entry) = self.sharing.entry.borrow().clone() else { return };
        let player = &self.sharing.player;
        let (Some(claim), Some(generation)) = (player.claim.get().pending(), player.generation.get()) else { return };
        let serial = self.sharing.serial.get();
        self.saver.transaction(move || {
            let durable = (|| {
                let saved = SavedQueue::load(&queue)?;
                let kept = QueuePlace::load(&place)?;
                let actual = config::queue_shape(
                    &saved.songs, &saved.order, &saved.context, &saved.source, &saved.origins, &saved.source_list,
                );
                if actual != shape || kept.shape != shape || kept.sharing_generation != Some(generation)
                    || saved.sharing_generation != Some(generation)
                {
                    return None;
                }
                let path = entry.local_path();
                let choice = Choice { shape, generation, claim };
                if path == entry.path {
                    let mut writer = Writer::open(&path).ok()?;
                    writer.queue.choose_queue(choice);
                    writer.keep().ok().map(|()| choice)
                } else {
                    let mut profile = Profile::read(&path).ok()?;
                    profile.writer.choose_queue(choice);
                    profile.keep(&path).ok().map(|()| choice)
                }
            })();
            post(move |ctl| {
                let player = &ctl.sharing.player;
                if ctl.sharing.serial.get() != serial || player.generation.get() != Some(generation) {
                    return;
                }
                if let Some(choice) = durable {
                    player.keep_choice(Some(choice));
                    ctl.update_sharing_waiting();
                } else {
                    player.dirty.set(true);
                }
            });
        });
    }

    pub(crate) fn fence_shared_queue_handoff(&self) {
        let player = &self.sharing.player;
        if let Some(permit) = player.sending.borrow_mut().take() {
            permit.store(false, Ordering::Release);
        }
        player.settle.stop();
    }

    pub(crate) fn resume_shared_queue_handoff(&self) {
        if self.sharing.player.claim.get().pending().is_some() {
            self.settle_shared_queue();
        }
    }

    /// The one-host fence has lifted: the shared saves resume if the shared session is running.
    pub(crate) fn resume_shared_queue_if_running(self: &Rc<Self>) {
        if self.sharing.network.borrow().as_ref().is_some_and(Session::active) {
            self.resume_shared_queue();
        }
    }

    pub(super) fn resume_shared_queue(self: &Rc<Self>) {
        let player = &self.sharing.player;
        if self.link_handed_queue() {
            return;
        }
        player.sounding.start(
            slint::TimerMode::Repeated, Duration::from_secs(queue::SOUND_SAVE_EVERY),
            || { with(|ctl| { if ctl.shared_sounding() { ctl.save_shared_queue(); } }); },
        );
        if player.claim.get().pending().is_some() {
            self.settle_shared_queue();
            return;
        }
        let Some(generation) = player.generation.get() else { return };
        let shape = self.queue_saved.get();
        let serial = self.sharing.network_serial.get();
        let Some(path) = self.sharing.entry.borrow().as_ref().map(|entry| entry.path.clone()) else { return };
        self.saver.transaction(move || {
            let resumed = Writer::open(&path).ok().and_then(|writer| writer.queue.resume_queue(shape));
            post(move |ctl| {
                let player = &ctl.sharing.player;
                if ctl.sharing.network_serial.get() != serial || player.generation.get() != Some(generation) {
                    return;
                }
                if let Some((_, claim)) = resumed.filter(|(held, _)| *held == generation) {
                    player.claim.set(claim);
                    ctl.settle_shared_queue();
                }
            });
        });
    }

    fn shared_queue_window(&self) -> Option<Queue> {
        let pb = self.playback.borrow();
        let songs = pb.order.iter().filter_map(|&index| pb.queue.get(index)).collect::<Vec<_>>();
        queue::saved_window(&songs, pb.cursor, pb.position, pb.queued_ahead(), &pb.context).ok()?
    }

    fn queue_clock(&self, scope: AppScope) -> Option<queue::ClockReading> {
        self.sharing.player.clock.get().and_then(Observation::reading)
            .or_else(|| crate::nexus::sharing_line_clock(scope).and_then(Observation::reading))
    }

    pub(crate) fn save_shared_queue(self: &Rc<Self>) {
        if self.sharing.player.last.borrow().is_some() {
            return; // the last save, as this PC leaves, has been asked for: nothing after it
        }
        self.send_shared_queue(false);
    }

    /// LEFT-PLACE B: as this PC leaves (the tray's Quit, the window closed with the tray off,
    /// the Windows session ending), one last save of the place the player is at now, under the
    /// claim it already holds, saying it is not sounding: so a phone that carries on from it
    /// starts where this PC was, not at the last minute's save, and never takes the turn from a
    /// device that claimed later and plays. Only for this PC's own queue (not followed, handed
    /// on or fenced), only when owed (`last_save_owed`), and once: asked again, the same one.
    /// Gives what to wait on: set once its answer has come, or it was given up on.
    pub(crate) fn save_shared_queue_at_leaving(self: &Rc<Self>) -> Option<Arc<AtomicBool>> {
        let player = &self.sharing.player;
        if let Some(done) = player.last.borrow().as_ref() {
            return Some(done.clone());
        }
        if self.shared_enabled().is_none() || self.link_handed_queue() || self.link_steering()
            || !last_save_owed(self.shared_sounding(), player.settle.running(), player.claim.get().pending().is_some())
        {
            return None;
        }
        // It takes the place of a save under way, of a press settling and of the minute's save.
        player.settle.stop();
        player.sounding.stop();
        if let Some(permit) = player.sending.borrow_mut().take() {
            permit.store(false, Ordering::Release);
        }
        let done = self.send_shared_queue(true)?;
        *player.last.borrow_mut() = Some(done.clone());
        crate::nexus::trace(format_args!("left-place: last save asked for"));
        Some(done)
    }

    /// The bound of a quit's wait for its last save: the line's own (`LEAVE_MS`), from now.
    pub(crate) fn last_save_until(&self) -> u64 {
        crate::nexus::link_now_ms().saturating_add(crate::link::LEAVE_MS)
    }

    /// The quit's `then` once the last save has answered, or at `until` (the quit's bound),
    /// whichever comes first; at once when there is nothing to wait for. A timer on this thread:
    /// the windows are hidden meanwhile, and nothing here sleeps.
    pub(crate) fn after_last_save(
        self: &Rc<Self>, last: Option<Arc<AtomicBool>>, until: u64, then: impl FnOnce(&Rc<Controller>) + 'static,
    ) {
        // Asked again while a quit waits: the wait under way keeps its bound and its `then`.
        if self.sharing.player.last_wait.borrow().as_ref().is_some_and(|wait| wait.running()) {
            return;
        }
        let Some(done) = last.filter(|done| last_save_waits(done.load(Ordering::Acquire), crate::nexus::link_now_ms(), until)) else {
            return then(self);
        };
        let _ = slint::ComponentHandle::hide(&self.ui);
        if let Some(mini) = self.mini.borrow().as_ref() {
            let _ = slint::ComponentHandle::hide(mini);
        }
        let then = Cell::new(Some(then));
        let timer = Rc::new(slint::Timer::default());
        let me = Rc::downgrade(&timer);
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(10), move || {
            if last_save_waits(done.load(Ordering::Acquire), crate::nexus::link_now_ms(), until) {
                return;
            }
            if let Some(timer) = me.upgrade() {
                timer.stop();
            }
            if let Some(then) = then.take() {
                crate::nexus::trace(format_args!("left-place: last save answered {}", done.load(Ordering::Acquire)));
                with(|ctl| then(ctl));
            }
        });
        *self.sharing.player.last_wait.borrow_mut() = Some(timer);
    }

    /// The Windows session's end, which must not return before it is done: waits for the last
    /// save's answer, or until `until` (its bound), whichever comes first.
    #[cfg_attr(not(windows), allow(dead_code))] // Windows session end only.
    pub(crate) fn last_save_wait(&self, last: Option<Arc<AtomicBool>>, until: u64) {
        let Some(done) = last else { return };
        while last_save_waits(done.load(Ordering::Acquire), crate::nexus::link_now_ms(), until) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Sends a save of the shared queue as the player has it now. `leaving`: the last one, as
    /// this PC leaves (it says it is not sounding). Gives what is set once the save's answer has
    /// come or it was given up on, if it got as far as being asked for.
    fn send_shared_queue(self: &Rc<Self>, leaving: bool) -> Option<Arc<AtomicBool>> {
        if self.link_host_fenced_save("shared queue") || self.link_handed_queue() {
            return None;
        }
        let player = &self.sharing.player;
        let network = self.sharing.network.borrow().clone()?;
        let clock = self.queue_clock(network.scope())?;
        if player.sending.borrow().is_some() {
            return None;
        }
        if player.dirty.get() {
            self.save_queue(); // queue and claim are ahead of the reservation on Saver
        }
        let generation = player.generation.get()?;
        let queue = self.shared_queue_window()?;
        let claim = player.claim.get();
        let (sounding, place) = sound_to_say(leaving, self.shared_sounding(), crate::nexus::sharing_line_place(network.scope()));
        let Ok(Some(capture)) = claim.capture(queue, chrono::Utc::now().timestamp(), sounding, place) else { return None };
        let path = self.sharing.entry.borrow().as_ref().map(|entry| entry.path.clone())?;
        let shape = self.queue_saved.get();
        let serial = self.sharing.network_serial.get();
        let permit = Arc::new(AtomicBool::new(true));
        *player.sending.borrow_mut() = Some(permit.clone());
        let done = Arc::new(AtomicBool::new(false));
        let answered = Answered(done.clone());
        self.saver.transaction(move || {
            let reserved = (|| {
                if !network.active() || !permit.load(Ordering::Acquire) {
                    return None;
                }
                let mut writer = Writer::open(&path).ok()?;
                if !writer.enabled || claim.pending().is_some() && !writer.queue.resume_queue(shape).is_some_and(|(kept, _)| kept == generation) {
                    return None;
                }
                let before = writer.queue.clone();
                if let Some(old) = writer.queue.prepared_queue(generation) {
                    if old.queue().ids() != capture.queue().ids() || old.queue().index() != capture.queue().index()
                        || old.queue().queued() != capture.queue().queued() || old.queue().context() != capture.queue().context()
                        || old.sounding() != capture.sounding() || old.place() != capture.place()
                    {
                        writer.queue.abandon_queue_capture();
                    }
                }
                let write = writer.queue.reserve_queue(generation, capture).ok()?;
                if writer.queue != before {
                    writer.keep().ok()?;
                }
                Some(write)
            })();
            let Some(write) = reserved else { return queue_idle(serial, permit) };
            let capture = write.payload.clone();
            HTTP.writes.spawn(move || {
                let sent = network.save_queue(write, Some(clock.into()), permit.clone());
                drop(answered);
                let Some((answer, clock)) = sent else {
                    return queue_idle(serial, permit);
                };
                let fresh_opportunity = matches!(
                    answer.outcome,
                    queue::Outcome::Refused(queue::Refused::Late | queue::Refused::TooOld | queue::Refused::ConflictingReuse)
                );
                post(move |ctl| {
                    if ctl.sharing.network_serial.get() != serial || !permit.load(Ordering::Acquire) || !network.active() {
                        return queue_idle(serial, permit);
                    }
                    ctl.saver.transaction(move || {
                        let outcome = (|| {
                            if !network.active() || !permit.load(Ordering::Acquire) {
                                return None;
                            }
                            let mut writer = Writer::open(&path).ok()?;
                            let outcome = writer.queue.finish_queue(generation, &answer)?;
                            writer.keep().ok()?;
                            Some((outcome, writer.queue.waiting_choice()))
                        })();
                        post(move |ctl| {
                            if ctl.sharing.network_serial.get() != serial || !ctl.queue_idle_matching(&permit) || !network.active() {
                                return;
                            }
                            let player = &ctl.sharing.player;
                            if let Some(clock) = clock {
                                player.clock.set(Some(clock));
                            }
                            let outcome = outcome.map(|(outcome, choice)| {
                                player.keep_choice(choice);
                                ctl.update_sharing_waiting();
                                outcome
                            });
                            if matches!(outcome, Some(AfterSave::Stored | AfterSave::ReadQueue)) {
                                let mut claim = player.claim.get();
                                claim.stored(&capture);
                                player.claim.set(claim);
                                // The same scoped refresh supplies the losing save's queue read.
                                ctl.refresh_shared();
                            } else {
                                if outcome == Some(AfterSave::Refused) && fresh_opportunity {
                                    ctl.settle_shared_queue();
                                }
                                ctl.write_shared_record();
                            }
                        });
                    });
                });
            });
        });
        Some(done)
    }

    fn queue_idle_matching(&self, permit: &Arc<AtomicBool>) -> bool {
        let mut sending = self.sharing.player.sending.borrow_mut();
        if sending.as_ref().is_some_and(|current| Arc::ptr_eq(current, permit)) {
            sending.take();
            return true;
        }
        false
    }

    pub(super) fn fetch_queue(self: &Rc<Self>, network: Session, fetch: Fetch) {
        let clock = self.queue_clock(network.scope()).map(Into::into);
        let serial = self.sharing.network_serial.get();
        HTTP.reads.spawn(move || {
            let result = network.queue_page(clock);
            post(move |ctl| {
                let current = ctl.sharing.network_serial.get() == serial && network.active();
                let cursor = result.filter(|_| current).map(|(view, clock)| ctl.apply_queue_view(network, view, clock));
                fetch.done(cursor);
            });
        });
    }

    fn apply_queue_view(
        self: &Rc<Self>, network: Session, view: queue::View, sample: Option<Observation>,
    ) -> u64 {
        let player = &self.sharing.player;
        if view.revision < player.revision.get() {
            return player.revision.get();
        }
        player.revision.set(view.revision);
        if let Some(sample) = sample {
            player.clock.set(Some(sample));
        }
        if player.claim.get().pending().is_some() && !player.settle.running() {
            self.settle_shared_queue();
        }
        let revision = view.revision;
        let Some(device) = self.sharing.entry.borrow().as_ref().map(|entry| entry.scope.device) else { return revision };
        let local = self.shared_queue_window();
        let taken = self.queue_owner.taken();
        let stamp = self.queue_stamp.get();
        let ownership = if self.playback.borrow().queue.is_empty() {
            Ownership::Empty
        } else if let Some(revision) = taken.as_deref().and_then(|taken| taken.strip_prefix("nexus:")).and_then(|value| value.parse().ok()) {
            Ownership::Following { revision, claimed_at: stamp }
        } else {
            Ownership::from_released(stamp, taken.as_deref())
        };
        let here = SharingHere { device, ownership, sounding: self.shared_sounding(), queue: local.as_ref(),
            dismissed_through: player.dismissed.get() };
        let looked = queue::sharing_look(&view, &here, self.queue_clock(network.scope()), chrono::Utc::now().timestamp());
        if player.continuing.get().is_some() {
            return revision;
        }
        let offered = match looked {
            SharingLook::Nothing => {
                self.clear_shared_offer();
                player.last_resolved.set(0);
                return revision;
            }
            SharingLook::TakeUp(offered) | SharingLook::Continue(offered) => offered,
        };
        if player.last_resolved.replace(revision) == revision {
            return revision;
        }
        self.clear_shared_offer();
        let claimed_at = offered.claimed_at.earliest;
        let source = offered.authority.device;
        let queue = offered.authority.queue.clone();
        let client = self.client();
        let known = self.known_shared_songs();
        let serial = self.sharing.network_serial.get();
        let generation = player.generation.get();
        self.api_pool.spawn(move || {
            let mut known = known;
            let resolved = queue.ids().iter().map(|id| {
                known.entry(id.clone()).or_insert_with(|| client.as_ref().and_then(|client| client.song(id).ok())).clone()
            }).collect::<Vec<_>>();
            post(move |ctl| {
                let player = &ctl.sharing.player;
                if ctl.sharing.network_serial.get() != serial || player.revision.get() != revision
                    || player.generation.get() != generation || player.dismissed.get() >= revision || !network.active()
                {
                    return;
                }
                let offer = Offer { revision, source, claimed_at, queue, resolved };
                let Some(title) = ctl.pickup_label(&offer) else {
                    player.last_resolved.set(0);
                    return;
                };
                *player.offer.borrow_mut() = Some(offer);
                ctl.ui.global::<crate::ui::Player>().set_elsewhere(title.into());
                ctl.link_show_elsewhere_device(source);
            });
        });
        revision
    }

    pub(super) fn known_shared_songs(&self) -> HashMap<String, Option<Song>> {
        self.playback.borrow().queue.iter().cloned()
            .chain(self.history.borrow().iter().map(|played| played.song.clone()))
            .chain(self.downloads.borrow().songs())
            .map(|song| (song.id.clone(), Some(song)))
            .collect()
    }

    fn playable_slots<'a>(&self, offer: &'a Offer) -> Vec<Option<&'a Song>> {
        offer.resolved.iter().map(|song| song.as_ref().filter(|song| !self.is_offline() || self.plays_offline(song))).collect()
    }

    fn pickup_label(&self, offer: &Offer) -> Option<String> {
        let pickup = queue::pickup(&offer.queue, &self.playable_slots(offer))?;
        let song = pickup.songs.get(pickup.index)?;
        Some(format!("{} — {}", song.title, song.artist_label()))
    }

    pub(crate) fn continue_shared_queue(self: &Rc<Self>) -> bool {
        if self.shared_enabled().is_none() {
            return false;
        }
        if !self.sharing.network.borrow().as_ref().is_some_and(Session::active) {
            self.clear_shared_offer();
            return true;
        }
        let player = &self.sharing.player;
        if player.continuing.get().is_some() {
            return true;
        }
        let offered = player.offer.borrow().as_ref().map(|offer| (offer.source, offer.revision));
        if let Some((source, revision)) = offered
            && !self.link_continue_from(source, revision)
        {
            let offer = player.offer.borrow_mut().take();
            if let Some(offer) = offer {
                self.ui.global::<crate::ui::Player>().set_elsewhere("".into());
                self.pickup_queue(offer);
            }
        }
        true
    }

    pub(crate) fn shared_queue_continue_started(&self, nonce: Nonce, revision: u64) {
        self.sharing.player.continuing.set(Some((nonce, revision)));
    }

    pub(crate) fn shared_queue_continuing(&self) -> Option<Nonce> {
        self.sharing.player.continuing.get().map(|(nonce, _)| nonce)
    }

    pub(crate) fn shared_queue_continue_ended(&self, nonce: Nonce) {
        let continuing = &self.sharing.player.continuing;
        if continuing.get().is_some_and(|(active, _)| active == nonce) {
            continuing.set(None);
        }
    }

    pub(crate) fn shared_queue_continued(self: &Rc<Self>, nonce: Nonce, saved: bool) {
        let player = &self.sharing.player;
        let Some((_, revision)) = player.continuing.get().filter(|(active, _)| *active == nonce) else { return };
        player.continuing.set(None);
        if !saved {
            player.dismissed.set(player.dismissed.get().max(revision));
        }
        let offer = player.offer.borrow_mut().take_if(|offer| offer.revision == revision);
        if let Some(offer) = offer {
            self.ui.global::<crate::ui::Player>().set_elsewhere("".into());
            if saved {
                self.pickup_queue(offer);
            }
        }
    }

    fn pickup_queue(self: &Rc<Self>, offer: Offer) {
        let Some(pickup) = queue::pickup(&offer.queue, &self.playable_slots(&offer)) else {
            self.toast("Those songs can't play here right now.");
            return;
        };
        let player = &self.sharing.player;
        player.dismissed.set(offer.revision);
        player.generation.set(None);
        player.claim.set(QueueClaim::default());
        self.engine.set_playing(false);
        self.engine.stop();
        self.queue_stamp.set(offer.claimed_at);
        self.queue_owner.taken_up(format!("nexus:{}", offer.revision));
        self.replace_queue_at(pickup.songs.into_iter().cloned().collect(), pickup.index, pickup.position, pickup.queued, pickup.context);
        self.toggle_play();
    }
}

/// What a save says of sound (LEFT-PLACE). A place goes only with sound: core refuses, as
/// malformed, a capture that is not sounding and names a place, so a save made while paused
/// with the line up was never sent. A save made as this PC leaves says it is not sounding (it is
/// about to stop), so it never holds the turn against a device that plays on.
pub(crate) fn sound_to_say(leaving: bool, sounding: bool, place: Option<PlaceId>) -> (bool, Option<PlaceId>) {
    let sounding = sounding && !leaving;
    (sounding, place.filter(|_| sounding))
}

/// Whether a last save of the place is owed as this PC leaves (LEFT-PLACE B): while it sounds
/// (its place has moved on since the last save), while a press is settling (such as a seek in
/// the last 3 s, playing or paused), or while a choice is not yet stored. A paused queue already
/// saved owes nothing.
pub(crate) fn last_save_owed(sounding: bool, settling: bool, pending: bool) -> bool {
    sounding || settling || pending
}

/// Whether the quit still waits for the last save (LEFT-PLACE B): only while it is under way
/// and the quit's bound (`until_ms`, `LEAVE_MS` from the quit) has not come.
pub(crate) fn last_save_waits(done: bool, now_ms: u64, until_ms: u64) -> bool {
    !done && now_ms < until_ms
}

/// Whether a change of the queue or its place, noticed as the queue is kept on this PC, asks
/// for a shared save (after the settle): a choice not yet saved, as before, or (B2) the queue
/// moving on by itself while this PC plays its own queue (`host_sounding`).
pub(crate) fn progress_saves(changed: bool, quiet: bool, pending: bool, host_sounding: bool) -> bool {
    changed && !quiet && (pending || host_sounding)
}

/// Sets its flag when dropped: the save's answer has come, or it was given up on (whichever
/// way the save's jobs end, they let go of it).
struct Answered(Arc<AtomicBool>);

impl Drop for Answered {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn queue_idle(serial: u64, permit: Arc<AtomicBool>) {
    post(move |ctl| {
        if ctl.sharing.network_serial.get() == serial {
            ctl.queue_idle_matching(&permit);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place() -> PlaceId {
        PlaceId::from_bytes([7; 16])
    }

    /// The queue as this PC has it: three songs, the second `at` seconds in.
    fn window(at: f64) -> Queue {
        let songs: Vec<Song> = ["lantern", "harbour", "meadow"].iter()
            .map(|id| Song { id: id.to_string(), ..Default::default() }).collect();
        let refs: Vec<&Song> = songs.iter().collect();
        queue::saved_window(&refs, 1, at, 0, "Glass Walk").unwrap().unwrap()
    }

    /// LEFT-PLACE: a save says sound only with its place, as core's form has it, and a save made
    /// as this PC leaves says neither. So a paused queue's save, with the line up, is one core
    /// takes (it named the line's place, core refused the capture as malformed, and nothing was
    /// sent), and the last save as this PC leaves carries the player's place then, under the
    /// claim already held, not sounding.
    #[test]
    fn a_save_says_sound_only_with_its_place_and_never_as_this_pc_leaves() {
        let mut claim = QueueClaim::default();
        claim.chose(Owed { claim: true, count: true }, 1_700_000_000, 4);
        // Playing, the line up or not: sounding, at its place if it has one, as before.
        assert_eq!(sound_to_say(false, true, Some(place())), (true, Some(place())));
        assert_eq!(sound_to_say(false, true, None), (true, None));
        // Paused, with the line up: not sounding, and so no place.
        let (sounding, at) = sound_to_say(false, false, Some(place()));
        assert_eq!((sounding, at), (false, None), "a save that is not sounding names no place");
        let paused = claim.capture(window(30.0), 1_700_000_005, sounding, at);
        assert!(matches!(paused, Ok(Some(_))), "core takes the paused save: {paused:?}");
        // The minute's save while playing is stored: the claim is held, no longer pending.
        let tick = claim.capture(window(30.0), 1_700_000_010, true, Some(place())).unwrap().unwrap();
        assert!(claim.stored(&tick));
        assert_eq!(claim.pending(), None);
        // Leaving while it plays, 44 s on: the place now, not sounding, under the same claim.
        let (sounding, at) = sound_to_say(true, true, Some(place()));
        assert_eq!((sounding, at), (false, None), "leaving says it is not sounding");
        let last = claim.capture(window(74.0), 1_700_000_054, sounding, at).unwrap().unwrap();
        assert_eq!((last.queue().current(), last.queue().position_ms()), ("harbour", 74_000));
        assert_eq!((last.sounding(), last.place()), (false, None));
        assert_eq!((last.claimed_at(), last.observed_revision()), (tick.claimed_at(), tick.observed_revision()));
    }

    /// LEFT-PLACE B: a last save is owed as this PC leaves while it sounds (its place has moved
    /// on since the last save), while a press is settling (a seek within the last 3 s, playing
    /// or paused), or while a choice is not yet stored; a paused queue already saved owes nothing.
    #[test]
    fn a_last_save_is_owed_while_sounding_or_with_a_choice_not_yet_saved() {
        assert!(last_save_owed(true, false, false), "playing");
        assert!(last_save_owed(true, true, true), "a seek while playing, quit within 3 s");
        assert!(last_save_owed(false, true, true), "a seek while paused, quit within 3 s");
        assert!(last_save_owed(false, false, true), "a press whose save is not yet stored");
        assert!(!last_save_owed(false, false, false), "paused and saved: nothing new");
    }

    /// LEFT-PLACE B: the quit waits for the last save only while it is under way, and only
    /// inside the bound it already had for the line (`LEAVE_MS` from the quit).
    #[test]
    fn the_quit_waits_for_the_last_save_only_inside_its_bound() {
        let until = 10_000 + crate::link::LEAVE_MS;
        assert!(last_save_waits(false, 10_000, until), "under way, inside the bound");
        assert!(last_save_waits(false, until - 1, until));
        assert!(!last_save_waits(true, 10_000, until), "answered or given up: on at once");
        assert!(!last_save_waits(false, until, until), "at the bound: never past it");
        assert!(!last_save_waits(false, until + 5_000, until));
    }

    /// LEFT-PLACE B (the lead's ruling of 20 Dec, option 1): the last save first, then the line's
    /// leave with what is left of the same bound. A server that never answers takes the whole
    /// bound and the line gets none, so the quit ends at the bound (2 s from its start), never
    /// later, and `quitting` then lets no ask go out: nothing is sent after it. A server that
    /// answers in 0.2 s leaves the line 1.8 s; a line that closes at once ends the quit soon after.
    #[test]
    fn a_server_that_never_answers_the_last_save_ends_the_quit_inside_its_bound() {
        let start = 10_000;
        let until = start + crate::link::LEAVE_MS;
        // A quit a tick (10 ms) at a time, as its timers have it: the save's wait, then the line's
        // leave, both against the one `until`. Gives when the line was told and when the quit ended.
        let quit = |answered_at: Option<u64>, line_closes_after: Option<u64>| -> (u64, u64) {
            let mut now = start;
            while last_save_waits(answered_at.is_some_and(|at| now >= at), now, until) {
                now += 10;
            }
            let told = now;
            while line_closes_after.is_none_or(|after| now < told + after) && now < until {
                now += 10;
            }
            (told, now)
        };
        assert_eq!(quit(None, None), (until, until), "a silent server: the save takes the bound, the line none");
        assert_eq!(quit(None, Some(100)), (until, until));
        assert_eq!(quit(Some(start + 200), None), (start + 200, until), "the line gets what is left");
        assert_eq!(quit(Some(start + 200), Some(100)), (start + 200, start + 300));
        assert_eq!(quit(Some(start), Some(0)), (start, start), "nothing to wait for: on at once");
        // The line's leave has no bound of its own from when it is told (which gave a silent
        // server's quit 2 s more, or, with the word first, refused the save): it is given `until`.
        let link = include_str!("../../link.rs");
        assert!(!link.contains("let until = crate::nexus::link_now_ms().saturating_add(LEAVE_MS);"), "the leave is given the quit's bound");
        // Once the quit's bound has come, `quitting` grants no ask its send.
        let signin = include_str!("../../nexus/signin.rs");
        assert!(signin.contains("!OFFLINE.load(Ordering::SeqCst) && !QUITTING.load(Ordering::SeqCst)"));
        assert!(include_str!("../../nexus/mod.rs").contains("pub fn quitting() {\n    signin::stop();"));
    }

    /// LEFT-PLACE B, the real wait at a quit: nothing to wait for (the line down, so no queue clock
    /// and no save; or paused and saved, so none owed, as walked on 20 Dec) goes on at once, and
    /// so does an answered save or a bound already come. Asked again while a quit waits (the
    /// tray's Quit twice, or the session ending meanwhile), the wait under way keeps its bound
    /// and its `then`; no second wait starts from later.
    #[test]
    fn a_quit_with_nothing_to_wait_for_goes_on_at_once_and_waits_once() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-left-wait")));
        let ctl = crate::controller::Controller::test_window(crate::config::Paths::in_dir(&dir));
        assert!(!last_save_owed(false, false, false), "paused and saved: no last save");
        let now = crate::nexus::link_now_ms();
        let ran = std::rc::Rc::new(std::cell::Cell::new(0));
        for (last, until) in [(None, now + 2_000), (Some(Arc::new(AtomicBool::new(true))), now + 2_000), (Some(Arc::new(AtomicBool::new(false))), now)] {
            let ran = ran.clone();
            ctl.after_last_save(last, until, move |_| ran.set(ran.get() + 1));
        }
        assert_eq!(ran.get(), 3, "each went on at once");
        assert!(ctl.sharing.player.last_wait.borrow().is_none(), "no wait was started");
        // A save under way: the quit waits, once.
        let waiting = Arc::new(AtomicBool::new(false));
        ctl.after_last_save(Some(waiting.clone()), now + 60_000, |_| {});
        let first = ctl.sharing.player.last_wait.borrow().clone().expect("a wait under way");
        ctl.after_last_save(Some(waiting.clone()), now + 120_000, |_| {});
        let kept = ctl.sharing.player.last_wait.borrow().clone().expect("still waiting");
        assert!(std::rc::Rc::ptr_eq(&first, &kept), "the wait under way is kept, with its bound");
        first.stop();
        drop((first, kept));
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LEFT-PLACE B2: the next song coming on by itself while this PC plays its own queue is a
    /// change to save (after the same settle as a press); a choice not yet saved is saved as
    /// before; nothing when the place did not change, while the player is put back quietly, or
    /// when this PC is not playing its own queue (following another device, handed on, paused).
    #[test]
    fn a_song_change_by_itself_while_playing_its_own_queue_is_saved() {
        assert!(progress_saves(true, false, false, true), "the next song came on by itself");
        assert!(progress_saves(true, false, true, false), "a choice not yet saved, as before");
        assert!(!progress_saves(true, false, false, false), "following, handed on or paused");
        assert!(!progress_saves(false, false, false, true), "the place did not change");
        assert!(!progress_saves(true, true, false, true), "put back quietly");
        assert!(!progress_saves(true, true, true, false));
    }

    /// LEFT-PLACE B, the reader's fix: the mark that this PC's last save has gone out (which
    /// holds back every later save) goes when the shared queue ends (signed out, sharing
    /// switched off), so a queue shared again afterwards is saved as usual.
    #[test]
    fn the_last_save_mark_goes_with_the_shared_queue() {
        let _event_loop = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-left-mark")));
        let ctl = crate::controller::Controller::test_window(crate::config::Paths::in_dir(&dir));
        *ctl.sharing.player.last.borrow_mut() = Some(Arc::new(AtomicBool::new(true)));
        ctl.end_shared_queue();
        assert!(ctl.sharing.player.last.borrow().is_none(), "a later save is not held back");
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
