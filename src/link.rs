//! The Windows player adapter for the Nexus account line.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}};

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use nexus_core::link::{
    bind::MarkedPeer,
    command::Command,
    device::{AskId, Brief, Carried, LiveDevice, LiveEffect, LiveFacts, LivePeer, LivePlayer, LiveTurn, Ready},
    message::{Entry, Full, Handed, LiveAsk, Want},
    news::News,
    moving::{InstalledMark, MarkKey, MarkResult, MarkRequest, PlayerVersion},
    rule::Waiting,
    view::{Press, RemoteView},
    words::{self, Here},
};
use nexus_core::nexus::{
    account::{DeviceId, DeviceKind},
    client::{DeviceRow, LineEffect, LineEvent},
    line::{Nonce, PlaceList},
};
use nexus_core::requests::{AlbumRef, Library, SongRef};
use nexus_core::ways::{Owed, Who};

use crate::config::{self, QueuePlace, SavedQueue};
use crate::controller::{Controller, post};
use crate::subsonic::Song;
use crate::ui;

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| crate::nexus::live_line_enabled() && crate::nexus::shared_state_enabled())
}

fn nonce() -> Option<Nonce> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(Nonce::from_bytes(bytes))
}

pub(crate) struct Link {
    device: Option<RefCell<LiveDevice>>,
    pub(crate) caught: Cell<u64>,
    shown: RefCell<Option<RemoteView>>,
    steering: Cell<bool>,
    devices: RefCell<Vec<DeviceRow>>,
    rows: RefCell<Vec<(String, LivePeer)>>,
    kinds: RefCell<HashMap<u64, DeviceKind>>,
    queue_menu: RefCell<Option<RemoteView>>,
    volume_before_mute: Cell<Option<f64>>,
    account: Cell<Option<u64>>,
    mark: RefCell<Option<MarkAttempt>>,
    lookup: Cell<bool>,
    applying_continue: Cell<bool>,
    news: RefCell<News>,
    telling: RefCell<VecDeque<LivePeer>>,
}

impl Link {
    pub(crate) fn new() -> Self {
        Self {
            device: enabled().then(|| RefCell::new(LiveDevice::new(Here::Pc))),
            caught: Cell::new(0),
            shown: RefCell::default(),
            steering: Cell::new(false),
            devices: RefCell::default(),
            rows: RefCell::default(),
            kinds: RefCell::default(),
            queue_menu: RefCell::default(),
            volume_before_mute: Cell::new(None),
            account: Cell::new(None),
            mark: RefCell::default(),
            lookup: Cell::new(false),
            applying_continue: Cell::new(false),
            news: RefCell::default(),
            telling: RefCell::default(),
        }
    }

    pub(crate) fn counted(&self, owed: Owed) {
        if owed.count && let Some(device) = &self.device {
            // The only ordinary player advance inside a core turn is catch_up.
            // It enters Ways already counted. The core counts its return value.
            device.borrow_mut().counted(owed);
            if let Some(mark) = self.mark.borrow().as_ref() {
                mark.fence.store(false, Ordering::Release);
            }
        }
    }
}

/// Called in the C12 reduction order, before an inbound message crosses to the
/// window. The player still checks C12's current roster at every application.
pub(crate) fn ingress(effect: LineEffect) {
    match effect {
        LineEffect::Ready { line, ready } => {
            post(move |ctl| {
                ctl.remember_link_kinds(&ready.places);
                ctl.link.news.borrow_mut().forget();
                ctl.link.telling.borrow_mut().clear();
                ctl.link_turn(|device, turn| device.ready(line, ready, turn.now_ms));
            });
        }
        LineEffect::Places { line, places } => {
            post(move |ctl| {
                ctl.remember_link_kinds(&places);
                ctl.link_turn(|device, turn| device.places(line, places, turn.now_ms));
            });
        }
        LineEffect::Cancel { line } => {
            let at_ms = crate::nexus::link_now_ms();
            post(move |ctl| ctl.link_turn(|device, _| device.close(line, at_ms)));
        }
        LineEffect::Dispatch { line, peer } => {
            let marked = MarkedPeer::at_ingress(line, peer);
            post(move |ctl| ctl.link_apply(|device, turn| device.receive(marked, turn)));
        }
        LineEffect::Delivery { line, reply } => {
            post(move |ctl| ctl.link_apply(|device, _| device.delivery(line, reply)));
        }
        _ => {}
    }
}

fn authorized(peer: LivePeer, now_ms: u64) -> bool {
    crate::nexus::link_has_peer(peer, now_ms)
}

#[derive(Default)]
struct Songs(HashMap<String, Song>);

impl Library for Songs {
    fn albums(&self) -> Box<dyn Iterator<Item = AlbumRef<'_>> + '_> {
        Box::new(std::iter::empty())
    }

    fn songs(&self) -> Box<dyn Iterator<Item = SongRef<'_>> + '_> {
        Box::new(std::iter::empty())
    }

    fn artists(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        Box::new(std::iter::empty())
    }

    fn has_songs(&self, ids: &[String]) -> Vec<bool> {
        ids.iter().map(|id| self.0.contains_key(id)).collect()
    }
}

impl Controller {
    fn link_with<T>(
        self: &Rc<Self>, songs: &Songs,
        event: impl FnOnce(&mut LiveDevice, &mut LiveTurn<'_>) -> T,
    ) -> Option<T> {
        let mut device = self.link.device.as_ref()?.borrow_mut();
        let mut player = Player { ctl: self, songs };
        let mut turn = LiveTurn { now_ms: crate::nexus::link_now_ms(), authorized: &authorized, player: &mut player };
        Some(event(&mut device, &mut turn))
    }

    // Inbound state and acknowledgements are painted together on the player
    // tick. Explicit controls and roster changes get an immediate paint.
    fn link_apply(self: &Rc<Self>, event: impl FnOnce(&mut LiveDevice, &mut LiveTurn<'_>) -> Vec<LiveEffect>) {
        if let Some(effects) = self.link_with(&Songs::default(), event) {
            self.link_effects(effects);
        }
    }

    fn link_turn(self: &Rc<Self>, event: impl FnOnce(&mut LiveDevice, &mut LiveTurn<'_>) -> Vec<LiveEffect>) {
        self.link_apply(event);
        self.show_link();
    }

    pub(crate) fn link_tick(self: &Rc<Self>) {
        if !enabled() {
            return;
        }
        self.link_account();
        self.link_turn(|device, turn| {
            let mut effects = device.poll(nonce(), turn);
            let looks = device.looks_due(turn.now_ms);
            if looks.is_empty() && effects.is_empty() {
                return self.link_news(device, turn);
            }
            for (peer, want) in looks {
                if let Some(effect) = nonce().and_then(|nonce| device.ask(peer, LiveAsk::Look(want), nonce, turn)) {
                    effects.push(effect);
                }
            }
            effects
        });
    }

    fn link_news(&self, device: &mut LiveDevice, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        let facts = turn.player.facts();
        let sounding = facts.sounding_queue == Some(facts.queue_number);
        // A start's confirmed audio is the news for that player generation.
        // The periodic looks still answer normally while the player buffers.
        if facts.playing && !sounding {
            return Vec::new();
        }
        let mut telling = self.link.telling.borrow_mut();
        if telling.is_empty() {
            let brief = turn.player.brief();
            let mut hash = DefaultHasher::new();
            (device.rule().generation(), facts.queue_number, device.rule().busy(turn.now_ms),
                sounding, facts.can_set_volume, brief.title, brief.artist, device.steering()).hash(&mut hash);
            let peers = device.rows(turn.now_ms, &authorized);
            if self.link.news.borrow_mut().due(hash.finish(), peers.len(), turn.now_ms) {
                telling.extend(peers.into_iter().map(|row| row.peer));
            }
        }
        // Space out a roster-wide update. Each notice can cause a fresh look
        // and a reply, even if this device has nothing else to send.
        telling.pop_front().and_then(|peer| device.publish(peer, nonce()?, Want::Brief, turn)).into_iter().collect()
    }

    fn link_effects(self: &Rc<Self>, effects: Vec<LiveEffect>) {
        for effect in effects {
            match effect {
                LiveEffect::Send { line, peer } => crate::nexus::send_link(LineEvent::Peer { line, peer }),
                LiveEffect::Work { id, command: Command::Add { ids, .. } } => self.link_find(id, ids, Find::Add),
                LiveEffect::Work { id, command: Command::Adopt(adopt) } => self.link_find(id, adopt.songs, Find::Adopt),
                LiveEffect::Work { id, .. } => self.link_finish(id, Find::Add, Songs::default()),
                LiveEffect::LoadPull { id, queue } => self.link_find(id, queue.songs, Find::Pull),
                LiveEffect::ContinueSaved(id) => self.shared_queue_continued(id.nonce, true),
                LiveEffect::Continued(id) => self.shared_queue_continued(id.nonce, false),
                LiveEffect::WriteMark(request) => self.write_link_mark(request),
                LiveEffect::PauseMarked(key) => self.link_turn(|device, turn| device.pause_marked(key, turn)),
                LiveEffect::UndoMark(key) => self.undo_link_mark(key),
                LiveEffect::Say(words) => {
                    self.ui.global::<ui::Linked>().set_note(words.as_str().into());
                    self.toast_note(words);
                }
                LiveEffect::Answered { .. } | LiveEffect::NotDelivered(_) | LiveEffect::Unknown(_) => {}
            }
        }
        if let Some(nonce) = self.shared_queue_continuing()
            && !self.link.device.as_ref().is_some_and(|device| device.borrow().continuing(nonce))
        {
            self.shared_queue_continue_ended(nonce);
        }
    }

    fn link_finish(self: &Rc<Self>, id: AskId, purpose: Find, songs: Songs) {
        self.link.applying_continue.set(matches!(purpose, Find::Pull) && self.shared_queue_continuing() == Some(id.nonce));
        let effects = self.link_with(&songs, |device, turn| match purpose {
            Find::Add | Find::Adopt => device.finish(id, &songs, &[], turn),
            Find::Pull => device.finish_pull(id, &songs, turn),
        });
        self.link.applying_continue.set(false);
        if let Some(effects) = effects {
            self.link_effects(effects);
        }
    }

    fn link_find(self: &Rc<Self>, id: AskId, ids: Vec<String>, purpose: Find) {
        if self.link.lookup.replace(true) {
            return self.link_apply(|device, turn| device.lookup_busy(id, turn));
        }
        let index = crate::search::current();
        let client = matches!(purpose, Find::Add).then(|| self.client()).flatten();
        self.api_pool.spawn(move || {
            let unique: HashSet<_> = ids.iter().map(String::as_str).collect();
            let mut found: HashMap<String, Song> = index.as_ref().into_iter()
                .flat_map(|index| index.library.songs.iter())
                .filter(|song| song.radio_url.is_empty() && unique.contains(song.id.as_str()))
                .map(|song| (song.id.clone(), song.clone())).collect();
            if let Some(client) = client {
                for key in unique {
                    if !authorized(id.peer, crate::nexus::link_now_ms()) {
                        break;
                    }
                    if !found.contains_key(key)
                        && let Ok(song) = client.song(key)
                        && song.id == key && song.radio_url.is_empty()
                    {
                        found.insert(key.to_owned(), song);
                    }
                }
            }
            post(move |ctl| {
                ctl.link.lookup.set(false);
                ctl.link_finish(id, purpose, Songs(found));
            });
        });
    }
}

impl Controller {
    pub(crate) fn link_steering(&self) -> bool {
        self.link.steering.get()
    }

    pub(crate) fn link_controls_remote(&self) -> bool {
        self.link.device.as_ref()
            .and_then(|device| device.borrow().selected_peer())
            .is_some_and(|peer| authorized(peer, crate::nexus::link_now_ms()))
    }

    fn link_route_press(self: &Rc<Self>) -> bool {
        // A local choice after a drop ends the remembered selection. If C12
        // is ahead of the window, leave retirement of pending asks to ingress.
        if self.ways.whose().is_some() {
            return false;
        }
        if self.link_controls_remote() {
            return true;
        }
        if let Some(device) = &self.link.device {
            let mut device = device.borrow_mut();
            if device.selected_peer().is_none() {
                device.let_go();
            }
        }
        if self.link_steering() {
            self.show_link();
        }
        false
    }

    pub(crate) fn link_song(&self, row: i32) -> Option<Song> {
        let view = self.link.shown.borrow();
        let queue = &view.as_ref()?.player.full;
        let entry = if row < 0 { queue.now.as_ref()? } else { queue.queue.get(row as usize)? };
        Some(song_of(entry))
    }

    pub(crate) fn link_press(self: &Rc<Self>, press: Press) -> bool {
        // Programmatic local actions run with an explicit outer Ways origin.
        if !self.link_route_press() {
            return false;
        }
        let view = self.link.shown.borrow().clone();
        self.link_press_view(view.as_ref(), press);
        true
    }

    fn link_press_view(self: &Rc<Self>, view: Option<&RemoteView>, press: Press) {
        self.link_turn(|device, turn| nonce().map_or_else(
            || vec![LiveEffect::Say(words::no_random(Here::Pc))],
            |nonce| device.press_on_player(view, press, nonce, turn),
        ));
    }

    pub(crate) fn link_queue_menu(&self, opened: bool) {
        *self.link.queue_menu.borrow_mut() = if opened { self.link.shown.borrow().clone() } else { None };
    }

    pub(crate) fn link_remove_from_menu(self: &Rc<Self>, offset: usize) -> bool {
        let Some(view) = self.link.queue_menu.borrow_mut().take() else { return false };
        if self.link_controls_remote() {
            self.link_press_view(Some(&view), Press::Remove(offset));
        } else {
            self.toast(words::STEERING_VIEW_CHANGED);
        }
        true
    }

    pub(crate) fn link_choice(&self) -> LinkChoice {
        let Some(device) = &self.link.device else { return LinkChoice::Local(None) };
        if self.is_offline() || !self.ui.global::<ui::Linked>().get_available() {
            return LinkChoice::Local(None);
        }
        let mut device = device.borrow_mut();
        if let Some(peer) = device.selected_peer().filter(|peer| authorized(*peer, crate::nexus::link_now_ms())) {
            LinkChoice::Remote(peer)
        } else {
            if device.selected_peer().is_none() {
                device.let_go();
            }
            LinkChoice::Local(Some(device.local_wait(crate::nexus::link_now_ms(), 60_000)))
        }
    }

    pub(crate) fn link_choice_done(&self, choice: LinkChoice) -> bool {
        let Some(device) = &self.link.device else { return true };
        let mut device = device.borrow_mut();
        let still = match choice {
            LinkChoice::Local(None) => true,
            LinkChoice::Local(Some(waiting)) => {
                device.local_done(waiting);
                device.selected_peer().is_none_or(|peer| !authorized(peer, crate::nexus::link_now_ms()))
            }
            LinkChoice::Remote(peer) => device.selected_peer() == Some(peer) && authorized(peer, crate::nexus::link_now_ms()),
        };
        drop(device);
        if !still {
            self.toast(words::STEERING_VIEW_CHANGED);
        }
        still
    }

    pub(crate) fn link_audio_started(self: &Rc<Self>) {
        if !enabled() || self.is_offline()
            || self.link.device.as_ref().is_none_or(|device| device.try_borrow().is_err())
        {
            return;
        }
        if self.link_facts().sounding_queue.is_some() {
            self.link_turn(|device, turn| device.poll(nonce(), turn));
        }
    }

    fn remember_link_kinds(&self, places: &PlaceList) {
        *self.link.kinds.borrow_mut() = places.as_slice().iter().map(|place| (place.device.get(), place.kind)).collect();
    }

    pub(crate) fn link_mute(self: &Rc<Self>) -> bool {
        if !self.link_route_press() {
            return false;
        }
        let volume = self.link.shown.borrow().as_ref().map_or(0.0, |view| view.player.full.volume);
        let new = if volume > 0.0 {
            self.link.volume_before_mute.set(Some(volume));
            0.0
        } else {
            self.link.volume_before_mute.take().unwrap_or(0.5)
        };
        self.link_press(Press::Volume(new))
    }

    pub(crate) fn link_add(self: &Rc<Self>, songs: &[Song], next: bool) -> bool {
        if !self.link_route_press() {
            return false;
        }
        let ids: Vec<_> = songs.iter().filter(|song| song.radio_url.is_empty()).map(|song| song.id.clone()).collect();
        self.link_turn(|device, turn| nonce().map_or_else(
            || vec![LiveEffect::Say(words::no_random(Here::Pc))],
            |nonce| device.add(&ids, next, nonce, turn).unwrap_or_default(),
        ));
        true
    }

    pub(crate) fn link_play(self: &Rc<Self>, songs: &[Song], start: usize, context: &str) -> bool {
        if !self.link_route_press() {
            return false;
        }
        let ids: Vec<_> = songs.iter().map(|song| {
            if song.radio_url.is_empty() { song.id.clone() } else { String::new() }
        }).collect();
        self.link_turn(|device, turn| nonce().map_or_else(
            || vec![LiveEffect::Say(words::no_random(Here::Pc))],
            |nonce| device.play(&ids, start, context, nonce, turn).unwrap_or_default(),
        ));
        true
    }

    fn link_choose(self: &Rc<Self>, key: &str, pause: bool) {
        let peer = self.link.rows.borrow().iter().find(|(place, _)| key == place).map(|(_, peer)| *peer);
        let Some(peer) = peer else { return self.toast_note(words::STEERING_VIEW_CHANGED) };
        self.link_turn(|device, turn| {
            let Some(nonce) = nonce() else { return vec![LiveEffect::Say(words::no_random(Here::Pc))] };
            if pause {
                device.pause_row(peer, nonce, turn)
            } else {
                device.choose(peer, false, nonce, turn)
            }
        });
    }

    pub(crate) fn link_continue_from(self: &Rc<Self>, source: DeviceId, revision: u64) -> bool {
        let nonce = nonce();
        let Some(effects) = self.link_with(&Songs::default(), |device, turn| device.continue_from(source, nonce, turn)).flatten() else {
            self.show_link();
            return false;
        };
        if let Some(nonce) = nonce {
            self.shared_queue_continue_started(nonce, revision);
        }
        self.link_effects(effects);
        self.show_link();
        true
    }

    pub(crate) fn link_applying_continue(&self) -> bool {
        self.link.applying_continue.get()
    }

    pub(crate) fn link_let_go(self: &Rc<Self>) {
        if let Some(device) = &self.link.device {
            device.borrow_mut().let_go();
            self.show_link();
        }
    }

    pub(crate) fn link_account(self: &Rc<Self>) {
        if !enabled() {
            return;
        }
        let account = crate::nexus::link_account();
        let generation = account.map(|(scope, _)| scope.generation);
        if self.link.account.replace(generation) != generation {
            self.link.devices.borrow_mut().clear();
            self.ui.global::<ui::Linked>().set_note("".into());
            self.link_let_go();
        }
        let global = self.ui.global::<ui::Linked>();
        let capability = account.and_then(|(_, capability)| capability);
        let available = capability == Some(true);
        global.set_available(available);
        global.set_on(available);
        if !available {
            global.set_open(false);
            self.link_let_go();
        }
    }

    pub(crate) fn link_devices(self: &Rc<Self>, devices: &[DeviceRow]) {
        if enabled() {
            self.link_account();
            *self.link.devices.borrow_mut() = devices.to_vec();
            self.show_link();
        }
    }

    pub(crate) fn wire_link(&self) {
        if !enabled() {
            return;
        }
        let linked = self.ui.global::<ui::Linked>();
        linked.on_opened(|| crate::nexus::request_link_devices());
        linked.on_choose(|place| { crate::controller::with(|ctl| ctl.link_choose(place.as_str(), false)); });
        linked.on_pause(|place| { crate::controller::with(|ctl| ctl.link_choose(place.as_str(), true)); });
        linked.on_stop_steering(|| { crate::controller::with(Controller::link_let_go); });
        linked.on_play_here(|| {
            crate::controller::with(|ctl| ctl.link_turn(|device, turn| {
                let Some(nonce) = nonce() else { return vec![LiveEffect::Say(words::no_random(Here::Pc))] };
                device.play_here(nonce, turn)
            }));
        });
    }

    fn show_link(self: &Rc<Self>) {
        let Some(device) = &self.link.device else { return };
        let global = self.ui.global::<ui::Linked>();
        let now_ms = crate::nexus::link_now_ms();
        let (rows, selection, selected, view, steering_words) = {
            let device = device.borrow();
            let view = device.view(now_ms, &authorized);
            let steering_words = device.steering_words(view.as_ref(), now_ms, &authorized);
            (device.rows(now_ms, &authorized), device.steering().map(str::to_owned),
                device.selected_peer(), view, steering_words)
        };
        let roster = self.link.devices.borrow();
        let kinds = self.link.kinds.borrow();
        let detail = |id, name: &str| {
            let duplicates = roster.iter().filter(|row| row.name == name).count() > 1
                || rows.iter().filter(|row| row.name == name).count() > 1;
            let kind = kinds.get(&id).copied().or_else(|| roster.iter().find(|row| row.id == id).map(|row| row.kind));
            if duplicates { words::device_detail(kind.unwrap_or(DeviceKind::Pc), id) } else { String::new() }
        };
        // The core retains the last view through its grace period.
        // On the PC the player and queue immediately show the local controls.
        let steering = selected.is_some_and(|peer| authorized(peer, now_ms));
        let device_name = selection.as_ref().map(|selection| {
            let device = selected.or_else(|| view.as_ref().map(|view| view.peer));
            let duplicate = device.map(|peer| detail(peer.device.get(), selection))
                .unwrap_or_default();
            if duplicate.is_empty() { selection.clone() } else { format!("{selection} ({duplicate})") }
        });
        let mut list = Vec::with_capacity(rows.len() + roster.len());
        let mut keys = Vec::with_capacity(rows.len());
        for row in &rows {
            let key = row.peer.place.to_hex();
            keys.push((key.clone(), row.peer));
            list.push(ui::LinkedDevice {
                place: key.into(), name: row.name.as_str().into(),
                detail: detail(row.peer.device.get(), &row.name).into(),
                about: row.about.as_str().into(), ready: row.ready, playing: row.playing,
                update: row.update.as_str().into(), selected: steering && selected == Some(row.peer),
            });
        }
        list.extend(roster.iter().filter(|row| !row.this_one && !rows.iter().any(|live| live.peer.device.get() == row.id))
            .map(|row| ui::LinkedDevice {
                name: row.name.as_str().into(), detail: detail(row.id, &row.name).into(),
                about: words::NOT_HERE.into(), ..Default::default()
            }));
        drop(roster);
        drop(kinds);
        *self.link.rows.borrow_mut() = keys;
        if !global.get_devices().iter().eq(list.iter().cloned()) {
            global.set_devices(ModelRc::new(VecModel::from(list)));
        }
        let before = self.link.steering.replace(steering);
        let name = device_name.as_deref().unwrap_or_default();
        global.set_chosen_device(name.into());
        global.set_steering(if steering { name } else { "" }.into());
        let stale = steering && view.as_ref().is_none_or(|view| view.stale);
        global.set_stale(stale);
        global.set_awaiting_full(steering && view.is_none());
        global.set_play_here_waiting(steering_words.play_here.into());
        global.set_transport_waiting(steering_words.transport.into());
        global.set_steering_status(steering_words.status.into());
        global.set_can_set_volume(!steering || view.as_ref().is_some_and(|view| view.can_set_volume));
        if steering {
            self.show_link_player(view, now_ms, before);
        } else if before {
            self.bump_link_queue_revision();
            self.link.shown.borrow_mut().take();
            self.link.volume_before_mute.set(None);
            self.ui.global::<ui::Player>().set_queue_cursor(-1);
            self.show_local_player();
        }
    }

    fn show_link_player(self: &Rc<Self>, view: Option<RemoteView>, now_ms: u64, was_steering: bool) {
        let (track_changed, queue_changed) = {
            let mut shown = self.link.shown.borrow_mut();
            let previous = shown.as_ref().map(|view| (view.peer, view.against.queue_number));
            let next = view.as_ref().map(|view| (view.peer, view.against.queue_number));
            if !was_steering || previous != next {
                self.ui.global::<ui::Player>().set_queue_cursor(-1);
                self.link.volume_before_mute.set(None);
            }
            let (track_changed, queue_changed) = changed_link_rows(
                shown.as_ref().map(|view| &view.player.full), view.as_ref().map(|view| &view.player.full),
            );
            let old_view = shown.as_ref().map(|view| (view.peer, view.against.queue_number, view.against.at.generation, view.stale));
            let new_view = view.as_ref().map(|view| (view.peer, view.against.queue_number, view.against.at.generation, view.stale));
            if old_view != new_view || track_changed || queue_changed {
                self.bump_link_queue_revision();
            }
            *shown = view;
            (!was_steering || track_changed, !was_steering || queue_changed)
        };
        let shown = self.link.shown.borrow();
        let view = shown.as_ref().map(|view| &view.player);
        let player = self.ui.global::<ui::Player>();
        let playing = view.is_some_and(|view| view.playing);
        #[cfg(windows)]
        let confirmed_playing = shown.as_ref().is_some_and(|view| view.confirmed_playing);
        let position = view.map_or(0.0, |view| view.position(now_ms));
        let full = view.map(|view| &view.full);
        player.set_playing(playing);
        player.set_position(position as f32);
        player.set_buffering(false);
        player.set_reconnecting(false);
        player.set_stalled(false);
        player.set_format("".into());
        player.set_shuffle(full.is_some_and(|full| full.shuffle));
        player.set_repeat(full.map_or(0, |full| i32::from(full.repeat)));
        player.set_volume(full.map_or(0.0, |full| full.volume as f32));
        player.set_muted(false);
        if track_changed {
            let song = full.and_then(|full| full.now.as_ref()).map(song_of);
            player.set_has_track(song.is_some());
            player.set_track_id(song.as_ref().map_or("", |song| song.id.as_str()).into());
            player.set_track(song.as_ref().map_or_else(ui::Track::default, |song| self.link_track(song)));
            player.set_context(full.map_or("", |full| full.context.as_str()).into());
            player.set_duration(song.as_ref().map_or(0.0, |song| song.duration as f32));
            #[cfg(windows)]
            self.media_track(song.as_ref());
        }
        if queue_changed {
            let (rows, queued) = full.map_or_else(|| (Vec::new(), 0), |full| (
                full.queue.iter().map(|entry| self.link_track(&song_of(entry))).collect(),
                full.queue.iter().take_while(|entry| entry.queued).count(),
            ));
            self.show_queue(rows, queued);
        }
        drop(shown);
        if track_changed {
            self.sync_playing();
        }
        #[cfg(windows)]
        self.media_playing(confirmed_playing, position);
    }

    fn bump_link_queue_revision(&self) {
        let player = self.ui.global::<ui::Player>();
        player.set_queue_revision(player.get_queue_revision().wrapping_add(1));
    }

    fn link_track(&self, song: &Song) -> ui::Track {
        let mut track = self.track_row(song);
        track.unavailable = false;
        track
    }
}

#[derive(Clone, Copy)]
pub(crate) enum LinkChoice {
    Local(Option<Waiting>),
    Remote(LivePeer),
}

fn changed_link_rows(old: Option<&Full>, new: Option<&Full>) -> (bool, bool) {
    match (old, new) {
        (Some(old), Some(new)) => (old.now != new.now || old.context != new.context, old.queue != new.queue),
        (None, None) => (false, false),
        _ => (true, true),
    }
}

fn song_of(entry: &Entry) -> Song {
    Song {
        id: entry.id.clone(), title: entry.title.clone(), artist: entry.artist.clone(),
        album: entry.album.clone(), duration: entry.duration, queued: entry.queued,
        cover_art: entry.id.clone(), ..Default::default()
    }
}

#[derive(Clone, Copy)]
enum Find {
    Add,
    Adopt,
    Pull,
}

struct Player<'a> {
    ctl: &'a Rc<Controller>,
    songs: &'a Songs,
}

fn entry_of(song: &Song) -> Entry {
    Entry {
        id: song.id.clone(), title: song.title.clone(), artist: song.artist_label().to_owned(),
        album: song.album.clone(), duration: song.duration, queued: song.queued,
    }
}

impl LivePlayer for Player<'_> {
    fn catch_up(&mut self) -> bool {
        self.ctl.link_catch_up()
    }

    fn facts(&self) -> LiveFacts {
        self.ctl.link_facts()
    }

    fn brief(&self) -> Brief {
        let pb = self.ctl.playback.borrow();
        Brief {
            playing: pb.playing,
            title: pb.current().map_or_else(String::new, |song| song.title.clone()),
            artist: pb.current().map_or_else(String::new, |song| song.artist_label().to_owned()),
        }
    }

    fn full(&self) -> Full {
        let pb = self.ctl.playback.borrow();
        let coming = pb.order.iter().skip(pb.cursor + 1).filter_map(|&index| pb.queue.get(index)).map(entry_of);
        Full::fitted(
            pb.position, pb.current().map(entry_of), coming, pb.order.len().saturating_sub(pb.cursor + 1),
            &pb.context, pb.shuffle, pb.repeat, f64::from(if pb.muted { 0.0 } else { pb.volume }),
        )
    }

    fn handed(&self) -> Handed {
        let pb = self.ctl.playback.borrow();
        if pb.current().is_none_or(|song| !song.radio_url.is_empty()) {
            return Handed::default();
        }
        let ids: Vec<_> = pb.order.iter().skip(pb.cursor).filter_map(|&index| pb.queue.get(index))
            .filter(|song| song.radio_url.is_empty()).map(|song| song.id.clone()).collect();
        Handed::fitted(&ids, pb.queued_ahead(), pb.position, &pb.context)
    }

    fn has_song(&self) -> bool {
        self.ctl.playback.borrow().current().is_some()
    }

    fn entry_at(&self, at: usize) -> Option<String> {
        let pb = self.ctl.playback.borrow();
        let index = *pb.order.get(pb.cursor + 1 + at)?;
        pb.queue.get(index).map(|song| song.id.clone())
    }

    fn ahead(&self) -> Vec<String> {
        let pb = self.ctl.playback.borrow();
        pb.order.iter().skip(pb.cursor + 1).filter_map(|&index| pb.queue.get(index))
            .map(|song| song.id.clone()).collect()
    }

    fn to_come(&self) -> usize {
        let pb = self.ctl.playback.borrow();
        pb.order.len().saturating_sub(pb.cursor + 1)
    }

    fn carry_out(&mut self, command: &Command, ready: &Ready, who: Who) -> Carried {
        let ctl = self.ctl;
        let last = self.to_come().saturating_sub(1);
        let already = {
            let pb = ctl.playback.borrow();
            match (command, ready) {
                (Command::Play, _) => pb.playing,
                (Command::Pause | Command::Moved, _) => !pb.playing,
                (Command::Volume { to }, _) => !pb.muted && (pb.volume - *to as f32).abs() < 0.001,
                (Command::Shuffle { on }, _) => pb.shuffle == *on,
                (Command::Repeat { mode }, _) => pb.repeat == *mode,
                (Command::Clear { queued: true }, _) => pb.queued_ahead() == 0,
                (Command::Clear { queued: false }, _) => pb.order.len() <= pb.cursor + 1 + pb.queued_ahead(),
                (Command::Move { to, queued, .. }, Ready::Entry(from)) => !pb.moves_ahead(*from, (*to as usize).min(last), *queued),
                _ => false,
            }
        };
        if already {
            return Carried::AlreadySo;
        }
        let _choice = ctl.begin_player_action(who, true);
        match (command, ready) {
            (Command::Play, _) => ctl.set_playing_here(true),
            (Command::Pause | Command::Moved, _) => ctl.set_playing_here(false),
            (Command::Next, _) => ctl.next_track_here(),
            (Command::Previous, _) => ctl.previous_track_here(),
            (Command::Seek { to }, _) => ctl.seek_here(*to),
            (Command::Volume { to }, _) => ctl.set_volume_here(*to as f32),
            (Command::Jump { .. }, Ready::Entry(at)) => ctl.jump_to_upcoming_here(*at),
            (Command::Remove { .. }, Ready::Entry(at)) => ctl.remove_upcoming_here(*at),
            (Command::Move { to, queued, .. }, Ready::Entry(from)) => {
                ctl.move_upcoming_here(*from, (*to as usize).min(last), *queued);
            }
            (Command::Clear { queued }, _) => ctl.clear_upcoming_here(*queued),
            (Command::Shuffle { on }, _) => ctl.link_shuffle(*on),
            (Command::Repeat { mode }, _) => ctl.link_repeat(*mode),
            (Command::Add { next, .. }, Ready::Songs(ids)) => {
                let songs = ids.iter().filter_map(|id| self.songs.0.get(id).cloned()).collect();
                ctl.enqueue_here(songs, *next);
            }
            (Command::Adopt(adopt), Ready::Queue(songs, begin)) => {
                let songs: Vec<_> = songs.iter().filter_map(|(id, queued)| {
                    self.songs.0.get(id).map(|song| Song { queued: *queued, ..song.clone() })
                }).collect();
                let queued = songs.iter().skip(begin + 1).take_while(|song| song.queued).count();
                ctl.link_adopt(songs, *begin, queued, adopt.position, &adopt.context);
            }
            _ => {}
        }
        if ctl.ways.taken() { Carried::Changed } else { Carried::Refused }
    }
}

struct MarkAttempt {
    key: MarkKey,
    fence: Arc<AtomicBool>,
    stamp: String,
    place: PathBuf,
    installed: Option<InstalledMark>,
}

impl Controller {
    pub(crate) fn link_mark_pending(&self) -> bool {
        self.link.mark.borrow().as_ref().is_some_and(|mark| {
            mark.installed.is_none() && mark.fence.load(Ordering::Acquire)
        })
    }

    pub(crate) fn link_mark_stamp(&self) -> Option<String> {
        self.link.mark.borrow().as_ref().filter(|mark| mark.installed.is_some()).map(|mark| mark.stamp.clone())
    }

    pub(crate) fn link_handed_queue(&self) -> bool {
        enabled() && (self.link_mark_pending() || self.queue_owner.taken().as_deref() == Some(nexus_core::handover::HANDED))
    }

    pub(crate) fn link_clear_mark(&self) {
        if let Some(mark) = self.link.mark.borrow_mut().take() {
            mark.fence.store(false, Ordering::Release);
        }
    }

    fn write_link_mark(self: &Rc<Self>, request: MarkRequest) {
        let key = request.key();
        let current = self.link.device.as_ref().map(|device| device.borrow().player_version(self.queue_number.get()));
        let files = self.queue_files().zip(nonce());
        let Some((current, ((queue, place, _), stamp))) = current.filter(|current| *current == key.player).zip(files)
        else {
            return self.link_turn(|device, turn| device.mark_finished(request, MarkResult::Failed, turn));
        };
        // Put the ordinary queue and position ahead of the mark on the same Saver.
        // Until it answers, ordinary position checkpoints cannot replace this mark.
        self.link_clear_mark();
        self.save_queue();
        let shape = self.queue_saved.get();
        let previous = self.queue_owner.taken();
        let fence = Arc::new(AtomicBool::new(true));
        let stamp = stamp.to_hex();
        *self.link.mark.borrow_mut() = Some(MarkAttempt {
            key, fence: fence.clone(), stamp: stamp.clone(), place: place.clone(), installed: None,
        });
        self.fence_shared_queue_handoff();
        self.saver.transaction(move || {
            #[cfg(debug_assertions)]
            if let Some(ms) = std::env::var("NEXUS_TEST_W13_MARK_DELAY_MS").ok().and_then(|delay| delay.parse().ok()) {
                std::thread::sleep(std::time::Duration::from_millis(ms));
            }
            let live = || fence.load(Ordering::Acquire) && crate::nexus::link_line_is_live(key.line);
            let installed = keep_mark(&request, current, previous, &queue, &place, shape, &stamp, live);
            post(move |ctl| ctl.link_mark_finished(request, installed, place, stamp));
        });
    }

    fn link_mark_finished(
        self: &Rc<Self>, request: MarkRequest, installed: Option<InstalledMark>, place: PathBuf, stamp: String,
    ) {
        let key = request.key();
        let mut written = false;
        {
            let mut active = self.link.mark.borrow_mut();
            let ours = active.as_mut().filter(|mark| mark.key == key && mark.stamp == stamp);
            match (ours, installed) {
                (Some(mark), Some(installed)) if self.queue_number.get() == key.player.queue_number => {
                    // Install the owner before core's separate final authority checks.
                    self.queue_owner.taken_up(installed.owner().into());
                    written = mark.fence.load(Ordering::Acquire);
                    mark.installed = Some(installed);
                }
                (_, Some(installed)) => self.saver.transaction(move || undo_mark_file(&place, &stamp, key, &installed)),
                _ => {}
            }
        }
        self.link_turn(|device, turn| device.mark_finished(
            request, if written { MarkResult::Written } else { MarkResult::Failed }, turn,
        ));
    }

    fn undo_link_mark(&self, key: MarkKey) {
        let Some(mark) = self.link.mark.borrow_mut().take_if(|mark| mark.key == key) else { return };
        mark.fence.store(false, Ordering::Release);
        if let Some(installed) = mark.installed {
            if let Some(owner) = installed.compare_and_undo(key, self.queue_number.get(), Some(mark.key)) {
                if let Some(owner) = owner {
                    self.queue_owner.taken_up(owner.to_owned());
                } else {
                    self.queue_owner.claimed();
                }
            }
            self.saver.transaction(move || undo_mark_file(&mark.place, &mark.stamp, key, &installed));
        }
        self.resume_shared_queue_handoff();
    }
}

#[allow(clippy::too_many_arguments)]
fn keep_mark(
    request: &MarkRequest, current: PlayerVersion, previous: Option<String>, queue: &Path, place: &Path,
    shape: u64, stamp: &str, live: impl Fn() -> bool,
) -> Option<InstalledMark> {
    if !live() {
        return None;
    }
    let installed = request.install(current, previous)?;
    let saved = SavedQueue::load(queue)?;
    let kept_shape = config::queue_shape(&saved.songs, &saved.order, &saved.context, &saved.source, &saved.origins, &saved.source_list);
    let mut position = QueuePlace::load(place)?;
    if kept_shape != shape || position.shape != shape || position.sharing_generation != saved.sharing_generation {
        return None;
    }
    // Normal local checkpoints may have used a non-flushing write.
    std::fs::OpenOptions::new().write(true).open(queue).ok()?.sync_all().ok()?;
    if !live() {
        return None;
    }
    position.taken = Some(installed.owner().into());
    position.handed_mark = Some(stamp.to_owned());
    config::write_surely(place, &serde_json::to_vec(&position).ok()?).ok()?;
    Some(installed)
}

fn undo_mark_file(path: &Path, stamp: &str, key: MarkKey, installed: &InstalledMark) {
    let Some(mut position) = QueuePlace::load(path) else { return };
    if position.handed_mark.as_deref() != Some(stamp) {
        return;
    }
    let Some(owner) = installed.compare_and_undo(key, key.player.queue_number, Some(key)) else { return };
    position.taken = owner.map(str::to_owned);
    position.handed_mark = None;
    if let Ok(bytes) = serde_json::to_vec(&position) {
        let _ = config::write_surely(path, &bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_progress_keeps_track_and_queue_widgets_in_place() {
        let before = Full::fitted(0.0, None, std::iter::empty(), 0, "", false, 0, 0.9);
        let mut after = Full { position: 25.0, volume: 0.7, ..before.clone() };
        assert_eq!(changed_link_rows(Some(&before), Some(&after)), (false, false));
        after.queue.push(Entry::default());
        assert_eq!(changed_link_rows(Some(&before), Some(&after)), (false, true));
    }
}
