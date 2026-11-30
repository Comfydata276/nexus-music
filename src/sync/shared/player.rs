//! Saved queue integration. Presses and playback keep their existing entry
//! points. Saving and resolving another device's queue happen on workers.

use std::collections::HashMap;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use nexus_core::{
    nexus::{account::DeviceId, queue::{self, AfterSave, Ownership, Queue, QueueClaim, SharingHere, SharingLook}, line::Nonce},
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
        if !changed || self.queue_quiet.get() || player.claim.get().pending().is_none() {
            return;
        }
        if let Some(permit) = player.sending.borrow_mut().take() {
            permit.store(false, Ordering::Release);
        }
        player.dirty.set(true);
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
        if self.link_host_fenced_save("shared queue") || self.link_handed_queue() {
            return;
        }
        let player = &self.sharing.player;
        let Some(network) = self.sharing.network.borrow().clone() else { return };
        let Some(clock) = self.queue_clock(network.scope()) else { return };
        if player.sending.borrow().is_some() {
            return;
        }
        if player.dirty.get() {
            self.save_queue(); // queue and claim are ahead of the reservation on Saver
        }
        let Some(generation) = player.generation.get() else { return };
        let Some(queue) = self.shared_queue_window() else { return };
        let claim = player.claim.get();
        let sounding = self.shared_sounding();
        let place = crate::nexus::sharing_line_place(network.scope());
        let Ok(Some(capture)) = claim.capture(queue, chrono::Utc::now().timestamp(), sounding, place) else { return };
        let Some(path) = self.sharing.entry.borrow().as_ref().map(|entry| entry.path.clone()) else { return };
        let shape = self.queue_saved.get();
        let serial = self.sharing.network_serial.get();
        let permit = Arc::new(AtomicBool::new(true));
        *player.sending.borrow_mut() = Some(permit.clone());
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
                let Some((answer, clock)) = network.save_queue(write, Some(clock.into()), permit.clone()) else {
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

fn queue_idle(serial: u64, permit: Arc<AtomicBool>) {
    post(move |ctl| {
        if ctl.sharing.network_serial.get() == serial {
            ctl.queue_idle_matching(&permit);
        }
    });
}
