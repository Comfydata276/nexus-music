//! Saved queue integration. Presses and playback keep their existing entry
//! points. Saving and resolving another device's queue happen on workers.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, atomic::{AtomicBool, AtomicU64, Ordering}};

use nexus_core::{
    nexus::{account::DeviceId, queue::{self, AfterSave, Ownership, Queue, QueueClaim, SharingHere, SharingLook}, line::{Nonce, PlaceId}},
    ways::Owed,
};
use crate::config::{QueuePlace, SavedQueue};
use crate::nexus::clock::Observation;
use crate::search::Index;
use crate::subsonic::{ApiError, ApiResult, Song};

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
    sought: RefCell<Arc<Sought>>,
    /// The last save, asked for as this PC leaves (LEFT-PLACE B): set once its answer has come
    /// or it was given up on. Nothing else is saved after it.
    last: RefCell<Option<Arc<AtomicBool>>>,
    /// The quit's wait for that answer, kept until it has run.
    last_wait: RefCell<Option<Rc<slint::Timer>>>,
}

/// What the music server was asked of a list that is another device's too: what it plays, or
/// Recently played. Such a list comes again every minute or at every song, and the server allows
/// an account so many calls (the contract: 5,000 in 15 minutes): each song this PC doesn't have is
/// asked for once, not every time.
#[derive(Default)]
pub(super) struct Sought {
    /// The newest save there is. Looking for the songs of an older one stops.
    pub(super) newest: AtomicU64,
    /// Which copy of the library it was that lacked them, and what the server said: the song, or
    /// that it hasn't got it.
    answers: Mutex<(u64, HashMap<String, Option<Song>>)>,
}

impl Sought {
    /// The songs of the list `ids` as it was at `revision`: `known` here, in the `copy` of the
    /// library (with its number), or on the server. None if there is a newer save meanwhile.
    pub(super) fn look_up(
        &self, revision: u64, ids: &[String], known: &HashMap<String, Song>, copy: Option<(u64, Arc<Index>)>,
        ask: impl Fn(&str) -> ApiResult<Song>,
    ) -> Option<Vec<Option<Song>>> {
        let answers = || self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        let number = copy.as_ref().map_or(0, |(number, _)| *number);
        let listed: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let mut missing: HashSet<&str> = listed.iter().copied().filter(|id| !known.contains_key(*id)).collect();
        let mut found = {
            let mut answers = answers();
            // (Another copy: the server may have by now what it hadn't.)
            let same = std::mem::replace(&mut answers.0, number) == number;
            answers.1.retain(|id, song| listed.contains(id.as_str()) && (same || song.is_some()));
            missing.retain(|id| !answers.1.contains_key(*id));
            answers.1.iter().filter_map(|(id, song)| Some((id.clone(), song.clone()?))).collect::<HashMap<_, _>>()
        };
        if let Some((_, index)) = copy.filter(|_| !missing.is_empty()) {
            let here = in_the_copy(&index, &missing);
            missing.retain(|id| !here.contains_key(*id));
            found.extend(here);
        }
        let mut failed = 0;
        for id in ids.iter().map(String::as_str) {
            if !missing.remove(id) {
                continue;
            }
            if self.newest.load(Ordering::Acquire) != revision {
                return None;
            }
            let song = match ask(id) {
                Ok(song) if crate::ids::same(&song.id, id) => Some(Song { id: id.to_owned(), ..song }),
                Ok(_) => None,
                Err(ApiError::Server { code: 70, .. }) => None,
                // (Refused for a reason of its own, which may pass.)
                Err(error) if matches!(error, ApiError::Server { .. }) && !error.not_accepted() => continue,
                // No answer: asked for at the next save. The rest too, if it isn't this song's doing.
                Err(error) => {
                    failed += 1;
                    if failed == 3 || matches!(error, ApiError::Busy(_)) || error.not_accepted() {
                        break;
                    }
                    continue;
                }
            };
            answers().1.insert(id.to_owned(), song.clone());
            found.extend(song.map(|song| (id.to_owned(), song)));
        }
        Some(ids.iter().map(|id| known.get(id).or_else(|| found.get(id)).cloned()).collect())
    }
}

/// Those of `ids` the library has, each under the ID it was asked for by: exactly that song, or
/// the same recording under another ID (as `Library::song` finds one, for many at once).
fn in_the_copy(index: &Index, ids: &HashSet<&str>) -> HashMap<String, Song> {
    let songs = &index.library.songs;
    let mut found: HashMap<String, Song> = songs.iter().filter(|song| ids.contains(song.id.as_str()))
        .map(|song| (song.id.clone(), song.clone())).collect();
    let others: Vec<_> = ids.iter().filter(|id| !found.contains_key(**id) && crate::ids::ok(id))
        .map(|id| (*id, crate::ids::recording(id))).collect();
    let wanted: HashSet<&str> = others.iter().map(|(_, recording)| &**recording).collect();
    if wanted.is_empty() {
        return found;
    }
    let same = songs.iter().filter(|song| wanted.contains(&*crate::ids::recording(&song.id))).collect();
    let same = crate::ids::one_of_each(same, |song| &song.id);
    let same: HashMap<_, _> = same.into_iter().map(|song| (crate::ids::recording(&song.id), song)).collect();
    for (id, recording) in &others {
        if let Some(song) = same.get(recording) {
            found.insert((*id).to_owned(), Song { id: (*id).to_owned(), ..(*song).clone() });
        }
    }
    found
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
        player.sought.borrow().newest.store(0, Ordering::Release);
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
        // (Another account's next: its songs are asked for anew.)
        player.sought.take();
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
        // (Begun for a queue handed on too, which `send_shared_queue` doesn't send: a press here
        // may make it this PC's own, and nothing else begins this then.)
        player.sounding.start(
            slint::TimerMode::Repeated, Duration::from_secs(queue::SOUND_SAVE_EVERY),
            || { with(|ctl| { if ctl.shared_sounding() { ctl.save_shared_queue(); } }); },
        );
        if self.link_handed_queue() {
            return;
        }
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
        player.sought.borrow().newest.store(view.revision, Ordering::Release);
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
        let (known, copy) = (self.known_shared_songs(), crate::search::numbered());
        let sought = player.sought.borrow().clone();
        let serial = self.sharing.network_serial.get();
        let generation = player.generation.get();
        self.api_pool.spawn(move || {
            let ask = |id: &str| client.as_ref().map_or_else(|| Err(ApiError::Network(String::new())), |client| client.song(id));
            let Some(resolved) = sought.look_up(revision, queue.ids(), &known, copy, ask) else { return };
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

    pub(super) fn known_shared_songs(&self) -> HashMap<String, Song> {
        self.playback.borrow().queue.iter().cloned()
            .chain(self.history.borrow().iter().map(|played| played.song.clone()))
            .chain(self.downloads.borrow().songs())
            .map(|song| (song.id.clone(), song))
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

    /// "Continue here" in the queue: the queue another device is on, taken up or asked for.
    pub fn continue_here(self: &Rc<Self>) {
        if !self.sharing.network.borrow().as_ref().is_some_and(Session::active) {
            return self.clear_shared_offer();
        }
        let player = &self.sharing.player;
        if player.continuing.get().is_some() {
            return;
        }
        self.link_ask_music();
        let offered = player.offer.borrow().as_ref().map(|offer| (offer.source, offer.revision));
        if let Some((source, revision)) = offered
            && !self.link_continue_from(source, revision)
        {
            let offer = player.offer.borrow_mut().take();
            if let Some(offer) = offer {
                self.ui.global::<crate::ui::Player>().set_elsewhere("".into());
                self.pickup_queue_once_asked(offer);
            }
        }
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
        if saved && self.in_a_jam() {
            // Joined while it was on its way. The own player is not begun under a Jam, and the
            // offer stays for when it is over.
            return;
        }
        if !saved {
            player.dismissed.set(player.dismissed.get().max(revision));
        }
        let offer = player.offer.borrow_mut().take_if(|offer| offer.revision == revision);
        if let Some(offer) = offer {
            self.ui.global::<crate::ui::Player>().set_elsewhere("".into());
            if saved {
                self.pickup_queue_once_asked(offer);
            }
        }
    }

    /// `pickup_queue`, once the music server has said whether it is there, where the song it
    /// would start with needs it. What is chosen here meanwhile stands.
    fn pickup_queue_once_asked(self: &Rc<Self>, offer: Offer) {
        let needs_it = queue::pickup(&offer.queue, &self.playable_slots(&offer))
            .and_then(|pickup| pickup.songs.get(pickup.index).map(|song| !self.plays_offline(song)))
            .unwrap_or(false);
        if !needs_it {
            return self.pickup_queue(offer);
        }
        let as_it_is = |ctl: &Controller| (ctl.queue_number.get(), ctl.turn.get(), ctl.in_a_jam());
        let (pressed, revision) = (as_it_is(self), self.sharing.player.revision.get());
        self.link_once_asked(move |ctl| {
            if as_it_is(ctl) != pressed {
                return;
            }
            // No answer in time, and not known to be away: it may only be slow. Nothing starts.
            if ctl.link_no_answer() && !ctl.is_offline() {
                ctl.toast(CANT_PLAY_HERE_NOW);
                return ctl.offer_again(offer, revision);
            }
            ctl.pickup_queue(offer);
        });
    }

    /// The offer and its row as they were before the press, unless there is another by now, the
    /// other devices' queue has moved on from `revision`, or a press here has dismissed it.
    fn offer_again(&self, offer: Offer, revision: u64) {
        let player = &self.sharing.player;
        if player.offer.borrow().is_some() || player.revision.get() != revision || player.dismissed.get() >= offer.revision {
            return;
        }
        let Some(title) = self.pickup_label(&offer) else { return };
        *player.offer.borrow_mut() = Some(offer);
        self.ui.global::<crate::ui::Player>().set_elsewhere(title.into());
    }

    fn pickup_queue(self: &Rc<Self>, offer: Offer) {
        let Some(pickup) = queue::pickup(&offer.queue, &self.playable_slots(&offer)) else {
            self.toast(CANT_PLAY_HERE_NOW);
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

const CANT_PLAY_HERE_NOW: &str = "Those songs can't play here right now.";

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

/// For the tests of what a press or a move here does to the saved queue.
#[cfg(test)]
impl Controller {
    /// This PC shares its queue with the account's other devices, with no session to send by.
    pub(crate) fn test_shares_queue(&self) {
        use nexus_core::nexus::{account::AccountId, proto::BackendId};
        let scope = Scope {
            backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(), device: DeviceId::new(1).unwrap(), restore: 0,
        };
        let path = self.paths.settings.with_file_name("sharing-fixture.json");
        *self.sharing.entry.borrow_mut() = Some(Entry { scope, life: 0, path, kept: false });
        self.sharing.enabled.set(true);
    }

    /// What a save made `at` says while this PC sounds; none where it saves nothing.
    pub(crate) fn test_queue_save(&self, at: i64) -> Option<queue::Capture> {
        let player = &self.sharing.player;
        if self.link_handed_queue() || player.generation.get().is_none() {
            return None;
        }
        player.claim.get().capture(self.shared_queue_window()?, at, true, None).ok()?
    }

    /// A save is set going, and goes out as things have settled.
    pub(crate) fn test_queue_settling(&self) -> bool {
        self.sharing.player.settle.running()
    }

    /// The save has gone out, and the server has it.
    pub(crate) fn test_queue_stored(&self, capture: &queue::Capture) -> bool {
        let player = &self.sharing.player;
        player.settle.stop();
        let mut claim = player.claim.get();
        let stored = claim.stored(capture);
        player.claim.set(claim);
        stored
    }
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

    fn listed(ids: impl IntoIterator<Item = String>) -> Vec<String> {
        ids.into_iter().collect()
    }

    fn copy(number: u64, ids: &[String]) -> Option<(u64, Arc<Index>)> {
        let songs = ids.iter().map(|id| Song { id: id.clone(), title: "Of the library".into(), ..Default::default() }).collect();
        Some((number, Arc::new(Index::new(crate::search::Library { songs, ..Default::default() }))))
    }

    /// Looks up what a list holds at `revision`, as it is saved, with a server that knows the
    /// songs of a flow and nothing else. How many calls it took is counted.
    fn asked(sought: &Sought, revision: u64, ids: &[String], copy: Option<(u64, Arc<Index>)>) -> (Vec<Option<Song>>, usize) {
        sought.newest.store(revision, Ordering::Release);
        let calls = Cell::new(0);
        let songs = sought.look_up(revision, ids, &HashMap::new(), copy, |id| {
            calls.set(calls.get() + 1);
            if id.starts_with("flow-song:") {
                Ok(Song { id: id.into(), title: "Of the flow".into(), ..Default::default() })
            } else {
                Err(ApiError::Server { code: 70, message: "not found".into() })
            }
        });
        (songs.expect("the newest"), calls.get())
    }

    /// AUR-DEVICES M1: a list of 400 songs on the phone, saved every minute, was 400 calls a
    /// minute from every open PC: more than Aurral allows the account, and then the music stops.
    #[test]
    fn a_list_of_songs_this_pc_has_asks_the_server_nothing() {
        let ids = listed((0..400).map(|n| format!("song:recording:{n}")));
        let sought = Sought::default();
        for revision in 1..=3 {
            let (songs, calls) = asked(&sought, revision, &ids, copy(1, &ids));
            assert_eq!(calls, 0, "save {revision}");
            assert!(songs.iter().zip(&ids).all(|(song, id)| song.as_ref().is_some_and(|song| song.id == *id && song.title == "Of the library")));
        }
    }

    /// What the library doesn't have is asked for once for as long as it is in the list: a flow's
    /// own songs, and one that is gone. Only that last is asked for again, once the copy of the
    /// library is another.
    #[test]
    fn a_song_this_pc_lacks_is_asked_for_once() {
        let flow = |ids: std::ops::Range<usize>| ids.map(|n| format!("flow-song:6f0d2f2e:{n}"));
        let had = listed((0..20).map(|n| format!("song:recording:{n}")));
        let ids = listed(had.iter().cloned().chain(flow(0..30)).chain(["song:name:gone".into()]));
        let sought = Sought::default();
        let calls = [(1, 1), (2, 1), (3, 1), (4, 2), (5, 2)].map(|(revision, number)| {
            let (songs, calls) = asked(&sought, revision, &ids, copy(number, &had));
            assert_eq!(songs.iter().filter(|song| song.is_some()).count(), 50);
            assert!(songs[25].as_ref().is_some_and(|song| song.title == "Of the flow") && songs[50].is_none());
            calls
        });
        assert_eq!(calls, [31, 0, 0, 1, 0]);
        // The list goes on by five songs: five calls.
        let ids = listed(flow(5..35));
        assert_eq!(asked(&sought, 6, &ids, copy(2, &had)).1, 5);
        // With no copy yet, each is asked for once all the same.
        let sought = Sought::default();
        assert_eq!([1, 2].map(|revision| asked(&sought, revision, &ids, None).1), [30, 0]);
    }

    /// A recording the library has on another album than the list says plays under the ID the
    /// list has, which is what the other device knows it by.
    #[test]
    fn a_song_from_another_album_is_found_in_the_copy() {
        let ids = listed(["album-song:4:recording:low".into(), "album-song:9:recording:high".into()]);
        let had = listed(["song:recording:low".into(), "album-song:12:recording:low".into(), "album-song:9:recording:high".into()]);
        let (songs, calls) = asked(&Sought::default(), 1, &ids, copy(1, &had));
        assert_eq!(calls, 0);
        assert_eq!(songs.iter().flatten().map(|song| song.id.clone()).collect::<Vec<_>>(), ids);
    }

    /// A server that can't be asked is no answer: the rest isn't tried then, and all of it is at
    /// the next save. A newer save ends the search for an older one, and what that found is kept.
    #[test]
    fn a_search_ends_with_the_connection_and_with_a_newer_save() {
        let ids = listed((0..30).map(|n| format!("flow-song:6f0d2f2e:{n}")));
        let sought = Sought::default();
        sought.newest.store(1, Ordering::Release);
        let calls = Cell::new(0);
        let away = |_: &str| { calls.set(calls.get() + 1); Err(ApiError::Busy(60)) };
        let songs = sought.look_up(1, &ids, &HashMap::new(), copy(1, &[]), away).expect("the newest");
        assert_eq!((calls.get(), songs.iter().flatten().count()), (1, 0));
        calls.set(0);
        let lost = |_: &str| { calls.set(calls.get() + 1); Err(ApiError::Network("dropped".into())) };
        assert!(sought.look_up(1, &ids, &HashMap::new(), copy(1, &[]), lost).is_some());
        assert_eq!(calls.get(), 3);
        calls.set(0);
        let found = sought.look_up(1, &ids, &HashMap::new(), copy(1, &[]), |id| {
            calls.set(calls.get() + 1);
            if calls.get() == 10 { sought.newest.store(2, Ordering::Release) }
            Ok(Song { id: id.into(), ..Default::default() })
        });
        assert_eq!((calls.get(), found.is_none()), (10, true));
        assert_eq!(asked(&sought, 2, &ids, copy(1, &[])).1, 20);
    }

    /// WIN-OFFER-ASKS-FIRST: "Continue here" from the saved queue, whose song isn't here, with a
    /// music server that gives no answer in time. What this PC holds stays, also where a later
    /// song of that queue is here; it says so; and the app isn't away for it (M1). The server may
    /// only be slow: the row stays, for the next press (M2; on 59d69fa4 it was used up).
    #[test]
    fn a_saved_queue_is_not_taken_up_where_the_server_says_nothing() {
        use crate::controller::jam_guest::tests::{own, song};
        let events = crate::controller::test_loop::take();
        for later_here in [false, true] {
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-continue-silent")));
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
            let server = crate::subsonic::fake::server(|_, _, _| std::thread::sleep(Duration::from_secs(6)));
            ctl.set_test_client(crate::subsonic::Client::new(&server, "made-up", "made-up"));
            ctl.replace_queue_at(vec![song("before")], 0, 0.0, 0, "");
            if later_here {
                ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: song("meadow"), file: "meadow.flac".into(), bytes: 5, at: 1 });
            }
            let resolved = ["lantern", "harbour", "meadow"].map(|id| Some(song(id))).to_vec();
            *ctl.sharing.player.offer.borrow_mut() = Some(Offer { revision: 9, source: DeviceId::new(4).unwrap(), claimed_at: 1_700_000_000, queue: window(30.0), resolved });
            let before = (own(&ctl), ctl.queue_number.get());
            let toast = ctl.ui.global::<crate::ui::Toast>();
            toast.set_text("".into());
            // (As the press on "Continue here" asks.)
            ctl.link_ask_music();
            let nonce = Nonce::from_bytes([3; 16]);
            ctl.shared_queue_continue_started(nonce, 9);
            ctl.shared_queue_continued(nonce, true);
            assert_eq!((own(&ctl), ctl.queue_number.get()), before, "it waits for the answer");
            while toast.get_text().is_empty() && ctl.queue_number.get() == before.1 {
                events.jobs.recv_timeout(Duration::from_secs(8)).expect("the question runs out")();
            }
            assert_eq!((own(&ctl), ctl.queue_number.get()), before, "a later song here: {later_here}");
            assert_eq!(toast.get_text().as_str(), "Those songs can't play here right now.");
            assert_eq!(ctl.sharing.player.offer.borrow().as_ref().map(|offer| offer.revision), Some(9), "still offered");
            assert!(!ctl.ui.global::<crate::ui::Player>().get_elsewhere().is_empty(), "and its row is there");
            assert!(!ctl.is_offline());
            // (What it asked is answered in its own window, not in the next one's.)
            events.rest(&ctl);
            ctl.release_test_window();
            drop(toast);
            drop(ctl);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// JAM-W1: "Continue here" waits for the other device to save its queue. In a Jam joined
    /// meanwhile that answer begins nothing here, and presses nothing on the host.
    #[test]
    fn a_queue_that_comes_over_once_in_a_jam_waits_until_it_is_left() {
        use crate::controller::jam_guest::tests::{Server, own, song, with_window};
        for jam in [false, true] {
            with_window(|ctl| {
                let mut server = jam.then(|| Server::joined(ctl, true));
                let (player, nonce) = (&ctl.sharing.player, Nonce::from_bytes([3; 16]));
                let resolved = ["lantern", "harbour", "meadow"].map(|id| Some(song(id))).to_vec();
                *player.offer.borrow_mut() = Some(Offer { revision: 9, source: DeviceId::new(4).unwrap(), claimed_at: 1_700_000_000, queue: window(30.0), resolved });
                let before = own(ctl).0;
                ctl.shared_queue_continue_started(nonce, 9);
                ctl.shared_queue_continued(nonce, true);
                assert_eq!(own(ctl).0, if jam { before.as_str() } else { "harbour meadow" });
                assert_eq!((player.offer.borrow().is_some(), player.continuing.get().is_some()), (jam, false));
                if let Some(server) = &mut server {
                    assert!(server.presses().is_empty() && ctl.in_a_jam(), "a press on the host");
                }
            });
        }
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

    /// CH1's older gap: the app was closed with its queue handed on, and is started again. A
    /// press here makes the queue this PC's own, and from then it is saved each minute too, not
    /// only at that press, at a song change and at closing.
    #[test]
    fn a_press_after_a_restart_with_the_queue_handed_on_brings_the_minutes_save_back() {
        crate::controller::jam_guest::tests::with_window(|ctl| {
            ctl.test_shares_queue();
            ctl.queue_owner.restored(Some(nexus_core::handover::HANDED.into()));
            // The session begins, as after a start of the app. Marked, nothing is saved.
            ctl.resume_shared_queue();
            assert!(ctl.link_handed_queue() && ctl.test_queue_save(chrono::Utc::now().timestamp()).is_none());
            assert!(!ctl.test_queue_settling());
            ctl.seek_here(12.0);
            assert!(!ctl.link_handed_queue() && ctl.test_queue_settling(), "the press's own save");
            assert!(ctl.sharing.player.sounding.running(), "the minute's save was never begun");
        });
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
