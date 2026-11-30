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
    device::{AskId, Brief, Carried, HostRow, LiveDevice, LiveEffect, LiveFacts, LivePeer, LivePlayer, LiveTurn, Ready},
    host::{Heard, Pressed, Route, Rule as HostRule, Shown},
    message::{Entry, Full, Handed, LiveAnswer, LiveAsk, Want},
    news::News,
    moving::{InstalledMark, MarkKey, MarkResult, MarkRequest, PlayerVersion, START_MS},
    rule::Waiting,
    view::{Press, RemoteView},
    words::{self, Here},
};
use nexus_core::nexus::{
    account::{DeviceId, DeviceKind},
    client::{DeviceRow, HostLineEffect, LineEffect, LineEvent},
    line::{Act, Nonce, PlaceList},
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

/// The one switch (design D2, 5.6): one-host linking, off unless a build says otherwise.
///
/// A value compiled in (`NEXUS_MUSIC_ONE_HOST=1` or `0` when the app is built) decides alone:
/// `scripts/package-windows` always compiles one (`0`, or `1` with `--one-host`), so no
/// environment a packaged app is started from can turn it on. Only a build made for walking
/// (`--features one-host-walk`) with nothing compiled in reads `NEXUS_MUSIC_ONE_HOST=1` when
/// it runs.
pub(crate) fn one_host() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| enabled() && switched_on(
        option_env!("NEXUS_MUSIC_ONE_HOST"), cfg!(feature = "one-host-walk"),
        std::env::var(ONE_HOST_SWITCH).ok().as_deref(),
    ))
}

const ONE_HOST_SWITCH: &str = "NEXUS_MUSIC_ONE_HOST";

fn switched_on(built: Option<&str>, walking: bool, run: Option<&str>) -> bool {
    match built {
        Some(built) => built == "1",
        None => walking && run == Some("1"),
    }
}

fn seed() -> u64 {
    let mut bytes = [0; 8];
    if getrandom::fill(&mut bytes).is_err() {
        // Activations need only differ between runs; the clock does that.
        return crate::nexus::link_now_ms() ^ u64::from(std::process::id()).rotate_left(32);
    }
    u64::from_le_bytes(bytes)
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
    pub(crate) host: HostDrive,
}

impl Link {
    pub(crate) fn new() -> Self {
        Self {
            device: enabled().then(|| RefCell::new(if one_host() {
                LiveDevice::one_host(Here::Pc, seed())
            } else {
                LiveDevice::new(Here::Pc)
            })),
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
            host: HostDrive::default(),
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
                ctl.link_host_step();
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
            post(move |ctl| {
                ctl.link_turn(|device, _| device.close(line, at_ms));
                ctl.link_host_step();
            });
        }
        // One-host mode: the server's words, in socket order, then the player's turn at once.
        LineEffect::Host(effect) => {
            let at_ms = crate::nexus::link_now_ms();
            post(move |ctl| ctl.link_host_heard(effect, at_ms));
        }
        LineEffect::Dispatch { line, peer } => {
            let marked = MarkedPeer::at_ingress(line, peer);
            post(move |ctl| {
                ctl.link_apply(|device, turn| device.receive(marked, turn));
                ctl.link_host_step();
            });
        }
        LineEffect::Delivery { line, reply } => {
            post(move |ctl| {
                ctl.link_apply(|device, _| device.delivery(line, reply));
                if one_host() {
                    ctl.show_link();
                }
            });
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
        if one_host() {
            self.link_host_control();
        }
        self.link_host_step();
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
                LiveEffect::Answered { id, answer } => self.link_host_answered(id.nonce, matches!(
                    answer, Some(LiveAnswer::Done | LiveAnswer::AlreadySo | LiveAnswer::Added(_)),
                )),
                LiveEffect::NotDelivered(id) | LiveEffect::Unknown(id) => self.link_host_answered(id.nonce, false),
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
        self.link_host_step();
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
        if one_host() {
            return self.link_host_press(press);
        }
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
        if one_host() && self.link_host_goes(Pressed::Transport) == Goes::Nowhere {
            return true;
        }
        if self.link_controls_remote() {
            self.link_press_view(Some(&view), Press::Remove(offset));
        } else {
            self.toast(words::STEERING_VIEW_CHANGED);
        }
        true
    }

    pub(crate) fn link_choice(&self) -> LinkChoice {
        // One-host mode: where the songs go is decided when they are played, by what is shown then.
        if one_host() {
            return LinkChoice::Local(None);
        }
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
        self.link_host_step();
    }

    fn remember_link_kinds(&self, places: &PlaceList) {
        *self.link.kinds.borrow_mut() = places.as_slice().iter().map(|place| (place.device.get(), place.kind)).collect();
    }

    pub(crate) fn link_mute(self: &Rc<Self>) -> bool {
        // One-host mode: mute is a transport press (held: it does nothing).
        if one_host() && self.link_host_goes(Pressed::Transport) != Goes::Host {
            return self.link_host_goes(Pressed::Transport) == Goes::Nowhere;
        }
        if !one_host() && !self.link_route_press() {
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
        if one_host() {
            return self.link_host_add(songs, next);
        }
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
        if one_host() {
            return self.link_host_play(songs, start, context);
        }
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
        if one_host() {
            // A row under "Play on": the music moves there (or starts there, with nobody the
            // host); "This computer": the music is taken here; the offer: a start here.
            linked.on_pick(|place| { crate::controller::with(|ctl| ctl.link_choose(place.as_str(), false)); });
            linked.on_pick_here(|| {
                crate::controller::with(|ctl| ctl.link_turn(|device, turn| {
                    let Some(nonce) = nonce() else { return vec![LiveEffect::Say(words::no_random(Here::Pc))] };
                    device.play_here(nonce, turn)
                }));
            });
            linked.on_take_offer(|| { crate::controller::with(Controller::link_host_take_offer); });
        }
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
        // Copies: the one-host view below reads the link while these are in use.
        let roster = self.link.devices.borrow().clone();
        let kinds = self.link.kinds.borrow().clone();
        let detail = |id: u64, name: &str| {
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
        let host_view = one_host().then(|| self.show_host(device, now_ms, &roster, &kinds, &detail)).flatten();
        if let Some(host_keys) = host_view {
            // One-host mode: the steering properties stay empty; the new screens read the host.
            *self.link.rows.borrow_mut() = host_keys;
            list.clear();
        } else {
            *self.link.rows.borrow_mut() = keys;
        }
        if !global.get_devices().iter().eq(list.iter().cloned()) {
            global.set_devices(ModelRc::new(VecModel::from(list)));
        }
        let before = self.link.steering.replace(steering);
        if one_host() {
            global.set_chosen_device("".into());
            global.set_steering("".into());
            global.set_stale(false);
            global.set_awaiting_full(false);
            global.set_play_here_waiting("".into());
            global.set_transport_waiting("".into());
            global.set_steering_status("".into());
            global.set_can_set_volume(!steering || view.as_ref().is_some_and(|view| view.can_set_volume));
            return self.show_link_rest(view, now_ms, steering, before);
        }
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
        self.show_link_rest(view, now_ms, steering, before);
    }

    fn show_link_rest(self: &Rc<Self>, view: Option<RemoteView>, now_ms: u64, steering: bool, before: bool) {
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

    /// One-host mode: `Linked` filled from core's `HostView` (design 3.2; W21's shape). The
    /// app decides nothing here; it adds only the duplicate detail and the device's icon.
    /// Returns the rows a pick may name.
    fn show_host(
        &self, device: &RefCell<LiveDevice>, now_ms: u64, roster: &[DeviceRow], kinds: &HashMap<u64, DeviceKind>,
        detail: &dyn Fn(u64, &str) -> String,
    ) -> Option<Vec<(String, LivePeer)>> {
        let global = self.ui.global::<ui::Linked>();
        let device = device.borrow();
        let view = device.host_view(now_ms, &authorized);
        let taking = device.play_here_pending();
        // "This computer" takes the music only when core would send the take (4.7): another
        // device is the host by the word, and it is reachable on the line now.
        let may_take = device.host_rule().and_then(HostRule::may_take_from).is_some()
            && device.selected_peer().is_some_and(|peer| authorized(peer, now_ms));
        drop(device);
        global.set_one_host(true);
        let mut keys = Vec::new();
        let phone = |id: u64| {
            kinds.get(&id).copied().or_else(|| roster.iter().find(|row| row.id == id).map(|row| row.kind)) == Some(DeviceKind::Phone)
        };
        let mut row = |row: &HostRow| {
            let place = row.peer.place.to_hex();
            keys.push((place.clone(), row.peer));
            let extra = detail(row.peer.device.get(), &row.name);
            ui::HostDevice {
                place: place.into(),
                name: if extra.is_empty() { row.name.clone() } else { format!("{} ({extra})", row.name) }.into(),
                about: row.about.as_str().into(), phone: phone(row.peer.device.get()), tappable: row.tappable,
                moving: false, update: row.update.as_str().into(),
            }
        };
        let Some(view) = view else {
            // No line has said who this computer is yet: nobody is the host.
            global.set_host_name("".into());
            global.set_host_here(false);
            global.set_device_line("".into());
            global.set_dimmed(false);
            global.set_playing_on(ui::HostDevice::default());
            global.set_nothing_playing(words::NOTHING_PLAYING.into());
            global.set_plays_here(words::music_you_start_plays(Here::Pc).into());
            global.set_here_tappable(false);
            global.set_here_moving(false);
            global.set_play_on(ModelRc::default());
            global.set_not_here(ModelRc::default());
            global.set_trouble("".into());
            global.set_offer("".into());
            global.set_settings_line("".into());
            return Some(keys);
        };
        let playing_on = view.playing_on.as_ref().map(&mut row).unwrap_or_default();
        let play_on: Vec<_> = view.play_on.iter().map(&mut row).collect();
        let mut not_here: Vec<_> = view.not_here.iter().map(&mut row).map(|row| ui::HostDevice { tappable: false, ..row }).collect();
        // Devices of the account seen but not on the line now, as Connect lists them today.
        let live: HashSet<u64> = view.playing_on.iter().chain(&view.play_on).chain(&view.not_here)
            .map(|row| row.peer.device.get()).collect();
        not_here.extend(roster.iter().filter(|row| !row.this_one && !live.contains(&row.id)).map(|row| {
            let extra = detail(row.id, &row.name);
            ui::HostDevice {
                name: if extra.is_empty() { row.name.clone() } else { format!("{} ({extra})", row.name) }.into(),
                phone: row.kind == DeviceKind::Phone, ..Default::default()
            }
        }));
        global.set_host_name(view.host_name.as_deref().unwrap_or_default().into());
        global.set_host_here(matches!(view.shown, Shown::Here));
        global.set_device_line(view.line.as_str().into());
        global.set_dimmed(view.dim);
        global.set_playing_on(playing_on);
        global.set_nothing_playing(view.nothing_playing.as_str().into());
        global.set_plays_here(view.plays_here.as_str().into());
        // "This computer" takes the music from another device that is the host (4.7).
        global.set_here_tappable(may_take);
        global.set_here_moving(taking);
        if !global.get_play_on().iter().eq(play_on.iter().cloned()) {
            global.set_play_on(ModelRc::new(VecModel::from(play_on)));
        }
        if !global.get_not_here().iter().eq(not_here.iter().cloned()) {
            global.set_not_here(ModelRc::new(VecModel::from(not_here)));
        }
        global.set_trouble(view.trouble.as_str().into());
        global.set_offer(view.offer.as_str().into());
        global.set_settings_line(view.settings.as_str().into());
        let summary = format!(
            "shown {:?} judging {:?} line {:?} dim {} playing-on {:?} play-on {:?} not-here {} trouble {:?} offer {:?} settings {:?}",
            view.shown, view.judging, view.line, view.dim, view.playing_on.as_ref().map(|row| &row.name),
            view.play_on.iter().map(|row| (&row.name, row.tappable)).collect::<Vec<_>>(), view.not_here.len(),
            view.trouble, view.offer, view.settings,
        );
        if self.link.host.shown.replace(summary.clone()) != summary {
            crate::nexus::trace(format_args!("one-host: view {summary}"));
        }
        Some(keys)
    }

    /// Debug builds: `NEXUS_TEST_W20_CONTROL=<file>` holds lines the walks write in place of
    /// clicks on screens this build may not have: `take`, `pick <name>`, `offer`.
    fn link_host_control(self: &Rc<Self>) {
        if !cfg!(debug_assertions) {
            return;
        }
        let Some(path) = std::env::var_os("NEXUS_TEST_W20_CONTROL") else { return };
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let _ = std::fs::remove_file(&path);
        for line in text.lines() {
            crate::nexus::trace(format_args!("one-host: control {line}"));
            match line.split_once(' ').unwrap_or((line, "")) {
                ("take", _) => self.link_turn(|device, turn| nonce().map(|nonce| device.play_here(nonce, turn)).unwrap_or_default()),
                ("offer", _) => self.link_host_take_offer(),
                ("save", _) => self.save_shared_queue(),
                ("pick", name) => {
                    let now_ms = crate::nexus::link_now_ms();
                    let place = self.link.device.as_ref()
                        .and_then(|device| device.borrow().host_view(now_ms, &authorized))
                        .and_then(|view| view.play_on.iter().find(|row| row.name == name).map(|row| row.peer.place.to_hex()));
                    if let Some(place) = place {
                        self.show_link();
                        self.link_choose(&place, false);
                    }
                }
                _ => {}
            }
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
            (Command::Adopt(adopt) | Command::AdoptPaused(adopt), Ready::Queue(songs, begin)) => {
                let songs: Vec<_> = songs.iter().filter_map(|(id, queued)| {
                    self.songs.0.get(id).map(|song| Song { queued: *queued, ..song.clone() })
                }).collect();
                let queued = songs.iter().skip(begin + 1).take_while(|song| song.queued).count();
                // A paused move is loaded and held, paused (one-host mode, 4.7).
                let play = matches!(command, Command::Adopt(_));
                ctl.link_adopt(songs, *begin, queued, adopt.position, &adopt.context, play);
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
        enabled() && (self.link_mark_pending() || self.link_host_fenced()
            || self.queue_owner.taken().as_deref() == Some(nexus_core::handover::HANDED))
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

    fn seen(playing: bool, queue: u64, act: Option<u64>) -> Seen {
        Seen { playing, queue, has: true, act: act.and_then(Act::new) }
    }

    #[test]
    fn the_one_host_switch_is_off_unless_set() {
        // A packaged build compiles "0": the environment it is started from changes nothing.
        assert!(!switched_on(Some("0"), false, Some("1")));
        assert!(!switched_on(Some("0"), true, Some("1")));
        // The owner's opt-in package compiles "1".
        assert!(switched_on(Some("1"), false, None));
        assert!(switched_on(Some("1"), false, Some("0")));
        // Nothing compiled in: only a walking build reads the variable, and only "1".
        assert!(!switched_on(None, false, Some("1")));
        assert!(switched_on(None, true, Some("1")));
        assert!(!switched_on(None, true, Some("on")));
        assert!(!switched_on(None, true, None));
        assert!(!switched_on(Some("true"), false, None));
    }

    fn press(n: u8) -> Nonce {
        Nonce::from_bytes([n; 16])
    }

    fn songs(id: &str) -> Offered {
        Offered::Songs { songs: vec![Song { id: id.into(), ..Default::default() }], start: 0, context: String::new() }
    }

    #[test]
    fn a_refused_stop_is_retried_only_for_the_activation_the_word_stopped() {
        // The player refused the stop: it still plays the stopped one, so try again.
        assert_eq!(stop_step(true, None), StopStep::Retry);
        // The person started B meanwhile: B is not stopped by A's word.
        assert_eq!(stop_step(true, Act::new(9)), StopStep::Replaced);
        assert_eq!(stop_step(false, None), StopStep::Confirmed);
    }

    #[test]
    fn the_offer_replays_the_press_it_belongs_to() {
        // Song A is tapped and its answer is delayed; song B is tapped meanwhile; A is refused.
        let mut offers = Offers::default();
        offers.sent(press(1), 1_000, songs("a"));
        offers.sent(press(2), 1_500, songs("b"));
        offers.ended(press(1), false);
        assert_eq!(offers.take(2_000), songs("a"));
        // Once only: B is done, and a later plain Play does not stand in for A.
        offers.ended(press(2), true);
        offers.sent(press(3), 2_100, Offered::Play);
        assert_eq!(offers.take(2_200), Offered::Play);
        // No answer at all: the offer is the oldest press still out.
        let mut offers = Offers::default();
        offers.sent(press(4), 5_000, songs("c"));
        offers.sent(press(5), 5_100, Offered::Play);
        assert_eq!(offers.take(10_000), songs("c"));
        // Presses older than core's own limit are not offered.
        let mut offers = Offers::default();
        offers.sent(press(6), 0, songs("d"));
        assert_eq!(offers.take(OFFER_KEPT_MS + 1), Offered::Play);
    }

    #[test]
    fn a_press_routed_to_the_host_never_plays_here() {
        let host = DeviceId::new(2).unwrap();
        // To the host: consumed even when the host has just gone from the line (core says so).
        assert_eq!(goes(Some(Route::Host(host))), Goes::Host);
        // Held: nothing, here or there (play, next, seek, shuffle, repeat, mute, volume, queue).
        assert_eq!(goes(Some(Route::Disabled)), Goes::Nowhere);
        assert_eq!(goes(Some(Route::Here)), Goes::Here);
        assert_eq!(goes(None), Goes::Here);
    }

    #[test]
    fn a_press_here_that_starts_sound_or_new_music_is_an_activation() {
        // Play from paused, and a tapped list while playing (a new queue).
        assert_eq!(observed(seen(false, 1, None), seen(true, 1, None), Some(5), false, 50).activate, Some(5));
        assert_eq!(observed(seen(true, 1, Some(7)), seen(true, 2, Some(7)), Some(9), true, 50).activate, Some(9));
        // Next, a seek or a jump while playing keeps the queue: not an activation.
        assert_eq!(observed(seen(true, 1, Some(7)), seen(true, 1, Some(7)), Some(9), true, 50).activate, None);
        // A pause, or something the app did by itself, is not one either.
        assert_eq!(observed(seen(true, 1, Some(7)), seen(false, 1, Some(7)), Some(9), false, 50).activate, None);
        assert_eq!(observed(seen(false, 1, None), seen(true, 1, None), None, false, 50).activate, None);
    }

    #[test]
    fn a_start_core_made_is_not_made_again_and_a_held_move_is_not_a_pause() {
        // A command carried out here (core minted 8): no second activation.
        let carried = observed(seen(false, 1, Some(7)), seen(true, 2, Some(8)), Some(3), false, 50);
        assert_eq!((carried.activate, carried.core_made), (None, true));
        // A paused move loaded over a playing player holds; it is not "paused here".
        let held = observed(seen(true, 1, Some(7)), seen(false, 2, Some(8)), None, false, 50);
        assert!(!held.paused && held.core_made);
        assert!(observed(seen(true, 1, Some(7)), seen(false, 1, Some(7)), None, false, 50).paused);
    }

    #[test]
    fn sound_with_no_activation_is_judged_from_when_it_was_noticed() {
        assert_eq!(observed(seen(true, 1, None), seen(true, 1, None), None, true, 50).activate, Some(50));
        assert_eq!(observed(seen(true, 1, None), seen(true, 1, None), None, false, 50).activate, None);
        assert_eq!(observed(seen(true, 1, Some(7)), seen(true, 1, Some(7)), None, true, 50).activate, None);
    }

    #[test]
    fn a_start_before_the_first_ready_keeps_its_own_press_time() {
        // A at 100 and then B at 900 replace each other before any Ready: B's time is kept.
        let kept = kept_start(Some((100, false)), false);
        let mut seen_b = observed(seen(true, 1, None), seen(true, 2, None), Some(900), false, kept.unwrap().0);
        assert_eq!(seen_b.activate, Some(900));
        assert_eq!(kept_start(seen_b.activate.take().map(|ms| (ms, true)), false), Some((900, true)));
        // Once core makes the activation, nothing is kept.
        assert_eq!(kept_start(Some((900, true)), true), None);
        // With no turn before, a press already playing is a start.
        let first = observed(Seen { playing: false, act: None, ..seen(true, 1, None) }, seen(true, 1, None), Some(40), false, 50);
        assert_eq!(first.activate, Some(40));
    }

    #[test]
    fn sounding_needs_output_moving_since_the_player_meant_to_play() {
        // Paused, then Play again: the place left from before the pause is not sound.
        let (sounding, kept) = fresh_output(None, true, [7, 0], Some(Some((7, 12.0))), 1_000);
        assert!(!sounding);
        // Still the same place a moment later (no output reaches the device): still not.
        let (sounding, kept) = fresh_output(kept, true, [7, 0], Some(Some((7, 12.0))), 1_250);
        assert!(!sounding);
        // The output moves on: sound.
        let (sounding, kept) = fresh_output(kept, true, [7, 0], Some(Some((7, 12.2))), 1_500);
        assert!(sounding);
        // A sample that could not be read is no evidence either way.
        let (sounding, kept) = fresh_output(kept, true, [7, 0], None, 1_550);
        assert!(sounding);
        // It stops moving (an underrun, the device gone): not sounding after FRESH_MS.
        let (sounding, kept) = fresh_output(kept, true, [7, 0], Some(Some((7, 12.2))), 2_000);
        assert!(sounding);
        let (sounding, _) = fresh_output(kept, true, [7, 0], Some(Some((7, 12.2))), 2_200);
        assert!(!sounding);
        // Another track's output, or none, is not this track sounding; nor anything while paused.
        assert!(!fresh_output(kept, true, [8, 0], Some(Some((7, 13.0))), 2_300).0);
        assert!(!fresh_output(kept, false, [7, 0], Some(Some((7, 13.0))), 2_300).0);
    }

    #[test]
    fn sounding_is_output_advancing_while_meant_to_play() {
        assert!(observed(seen(true, 1, Some(7)), seen(true, 1, Some(7)), None, true, 50).sounding);
        // Buffering, a stall, or output that has not caught up with a pause.
        assert!(!observed(seen(true, 1, Some(7)), seen(true, 1, Some(7)), None, false, 50).sounding);
        assert!(!observed(seen(true, 1, Some(7)), seen(false, 1, Some(7)), None, true, 50).sounding);
        let emptied = observed(seen(true, 1, Some(7)), Seen { has: false, ..seen(false, 2, Some(7)) }, None, false, 50);
        assert!(emptied.ended);
    }

    #[test]
    fn remote_progress_keeps_track_and_queue_widgets_in_place() {
        let before = Full::fitted(0.0, None, std::iter::empty(), 0, "", false, 0, 0.9);
        let mut after = Full { position: 25.0, volume: 0.7, ..before.clone() };
        assert_eq!(changed_link_rows(Some(&before), Some(&after)), (false, false));
        after.queue.push(Entry::default());
        assert_eq!(changed_link_rows(Some(&before), Some(&after)), (false, true));
    }
}

/// One-host mode's side of the player (design D2, 4.1 to 4.8; slice W20): what the player
/// did since the last turn, the stop that core ruled and the fence it leaves.
#[derive(Default)]
pub(crate) struct HostDrive {
    /// The player as the last turn left it.
    seen: Cell<Option<Seen>>,
    /// A person's press here on what plays, since the last turn: when it was made.
    pressed: Cell<Option<u64>>,
    /// The next start here is the person's choice of this computer (the offer taken).
    deliberate: Cell<bool>,
    /// A stop the player did not carry out: it is tried again on the next turn.
    stopping: Cell<Option<Act>>,
    /// The saved-queue writers' fence, in memory: the activation stopped by the word. The flag
    /// is the same fence for the writers' worker threads.
    fence: Cell<Option<Act>>,
    fenced: Arc<AtomicBool>,
    /// The retired state core owes the line, held back while the stop is not yet carried out:
    /// until then the server's picture stays what the player really does.
    held_report: Cell<Option<nexus_core::nexus::client::LineReport>>,
    /// A take or a give carried out here, and when it gives up if it never sounds.
    taking: Cell<Option<(Act, u64)>>,
    /// A press here that started the player before core could make its activation: its
    /// time, and whether it was the person's choice of this computer.
    unjudged: Cell<Option<(u64, bool)>>,
    /// The output as last sampled, for "sounding" (fresh output only).
    output: Cell<Option<Output>>,
    /// The presses sent to the host that would start music, and the one the offer is for.
    offers: RefCell<Offers>,
    /// The next press acts here, whatever is shown (the offer taken).
    here_once: Cell<bool>,
    stepping: Cell<bool>,
    /// The view last traced, for the walks' log.
    shown: RefCell<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Seen {
    playing: bool,
    queue: u64,
    has: bool,
    act: Option<Act>,
}

/// Where a press goes in one-host mode (4.6), from core's route: only `Here` (or an apply
/// made inside the app, which has no route) may use the player here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Goes {
    Here,
    Host,
    Nowhere,
}

fn goes(route: Option<Route>) -> Goes {
    match route {
        None | Some(Route::Here) => Goes::Here,
        Some(Route::Host(_)) => Goes::Host,
        Some(Route::Disabled) => Goes::Nowhere,
    }
}

/// What one player's turn tells core (one-host mode), from what the player did since the
/// last turn (4.1, 4.2).
#[derive(Debug, Default, PartialEq, Eq)]
struct Observed {
    /// A person's press here started sound or different music: a new activation, from then.
    activate: Option<u64>,
    /// Core made an activation itself since (a command carried out here, a take).
    core_made: bool,
    /// Audible output is advancing (buffering and a stall are not sounding).
    sounding: bool,
    /// The intent to play ended.
    paused: bool,
    /// The player has nothing now.
    ended: bool,
}

fn observed(seen: Seen, now: Seen, pressed: Option<u64>, sounding: bool, at_ms: u64) -> Observed {
    let core_made = now.act.is_some() && now.act != seen.act;
    let started = now.playing && (!seen.playing || now.queue != seen.queue);
    // Sound with no activation (a start by a way core does not see, or one made before the
    // line said who this computer is) is judged from when it was noticed.
    let unjudged = now.playing && sounding && now.act.is_none();
    Observed {
        activate: pressed.filter(|_| started && !core_made).or(unjudged.then_some(at_ms)),
        core_made,
        sounding: now.playing && sounding,
        // A paused move loaded here holds: it was not paused.
        paused: seen.playing && !now.playing && !core_made,
        ended: seen.has && !now.has,
    }
}

/// A start core could not take yet (no line has said who this computer is): the latest
/// start's own press time and choice are kept for it, never an earlier one's.
fn kept_start(start: Option<(u64, bool)>, made: bool) -> Option<(u64, bool)> {
    if made { None } else { start }
}

/// How long output may stand still and still count as sounding: a few output callbacks,
/// well under the player's own 1.5 s stall spinner, which stays as it is.
const FRESH_MS: u64 = 600;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Output {
    token: u64,
    at: f64,
    /// When the output last moved on for this token, since the player meant to play.
    moved_ms: Option<u64>,
}

/// Sounding (4.1) is audible output advancing for the track the player means, seen move
/// since it last meant to play: a place left over from before a pause is not sound. A sample
/// that could not be read keeps the last answer.
fn fresh_output(last: Option<Output>, playing: bool, tokens: [u64; 2], sample: Option<Option<(u64, f64)>>, now_ms: u64)
    -> (bool, Option<Output>)
{
    if !playing {
        return (false, None);
    }
    let next = match sample {
        None => last,
        Some(Some((token, at))) if token != 0 && tokens.contains(&token) => Some(match last {
            Some(last) if last.token == token && at > last.at => Output { token, at, moved_ms: Some(now_ms) },
            Some(last) if last.token == token => Output { at, ..last },
            _ => Output { token, at, moved_ms: None },
        }),
        Some(_) => None,
    };
    let sounding = next.and_then(|output| output.moved_ms).is_some_and(|moved| now_ms.saturating_sub(moved) <= FRESH_MS);
    (sounding, next)
}

/// A stop the word ordered, on a later player turn (the lead's ruling 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopStep {
    /// The player has stopped.
    Confirmed,
    /// It still plays the stopped activation: stop it again.
    Retry,
    /// A newer start here replaced it: that start is not stopped.
    Replaced,
}

/// `current` is core's activation now: none while only the stopped one is in the player.
fn stop_step(playing: bool, current: Option<Act>) -> StopStep {
    match (current, playing) {
        (Some(_), _) => StopStep::Replaced,
        (None, true) => StopStep::Retry,
        (None, false) => StopStep::Confirmed,
    }
}

/// How long a press sent to the host is kept for the offer: core's own limit for it.
const OFFER_KEPT_MS: u64 = nexus_core::link::moving::MOVE_MS;

/// The presses sent to the host that would start music, each under its own number (4.6), and
/// the one whose refusal, loss or silence the offer now stands for.
#[derive(Default)]
struct Offers {
    sent: VecDeque<(Nonce, u64, Offered)>,
    troubled: Option<Offered>,
}

impl Offers {
    fn sent(&mut self, nonce: Nonce, at_ms: u64, offered: Offered) {
        self.sent.retain(|(_, sent_ms, _)| at_ms.saturating_sub(*sent_ms) < OFFER_KEPT_MS);
        self.sent.push_back((nonce, at_ms, offered));
    }

    /// The press under this number was answered: done (no offer), or refused, not delivered or
    /// lost (the offer is for it).
    fn ended(&mut self, nonce: Nonce, done: bool) {
        let Some(index) = self.sent.iter().position(|(sent, _, _)| *sent == nonce) else { return };
        let (_, _, offered) = self.sent.remove(index).unwrap();
        if !done {
            self.troubled = Some(offered);
        }
    }

    /// What the offer plays, once: the press it stands for, else (no answer yet, 4.6's five
    /// seconds) the oldest press still out, which is the one the host is silent on; else this
    /// computer's own player.
    fn take(&mut self, now_ms: u64) -> Offered {
        if let Some(offered) = self.troubled.take() {
            return offered;
        }
        self.sent.retain(|(_, sent_ms, _)| now_ms.saturating_sub(*sent_ms) < OFFER_KEPT_MS);
        self.sent.pop_front().map_or(Offered::Play, |(_, _, offered)| offered)
    }
}

/// What "Play on this computer" plays: what was tapped, or this computer's own player.
#[derive(Clone, Debug, PartialEq)]
enum Offered {
    Songs { songs: Vec<Song>, start: usize, context: String },
    Play,
}

impl Controller {
    /// A way into the player was taken (`ways`): a person's press here on what plays is
    /// noted for the player's next turn, and ends a fence left by a stop.
    pub(crate) fn link_host_pressed(&self, press: crate::ways::PlayerPress, claim: bool) {
        if !one_host() || press.origin != Who::Here || press.kind != crate::ways::What::Playing {
            return;
        }
        if self.link.host.pressed.get().is_none() {
            self.link.host.pressed.set(Some(crate::nexus::link_now_ms()));
        }
        if claim {
            self.link_host_fence(None);
        }
    }

    fn link_host_route(&self, pressed: Pressed) -> Option<Route> {
        if self.ways.whose().is_some() || self.link.host.here_once.get() {
            return None;
        }
        self.link.device.as_ref()?.borrow().host_route(pressed)
    }

    /// Where a press here goes in one-host mode, by core's route alone.
    fn link_host_goes(&self, pressed: Pressed) -> Goes {
        goes(self.link_host_route(pressed))
    }

    /// A transport press or queue edit in one-host mode (4.6): here, to the host, or nothing at
    /// all while the view is held. A press core routes to the host never plays here, whatever
    /// becomes of it on the way: core says why it did not go.
    fn link_host_press(self: &Rc<Self>, press: Press) -> bool {
        match self.link_host_goes(Pressed::Transport) {
            Goes::Here => false,
            Goes::Nowhere => true,
            Goes::Host => {
                let host_playing = self.link.shown.borrow().as_ref().is_some_and(|view| view.player.playing);
                let starts = matches!(press, Press::Play(true)) || (matches!(press, Press::Toggle) && !host_playing);
                let view = self.link.shown.borrow().clone();
                self.link_host_send(starts.then_some(Offered::Play), |device, nonce, turn| {
                    Some(device.press_on_player(view.as_ref(), press, nonce, turn))
                });
                true
            }
        }
    }

    /// A tapped song, album or list in one-host mode: `play_this` to the host, or a start here
    /// (with nobody the host, this computer the host, or a held view).
    fn link_host_play(self: &Rc<Self>, songs: &[Song], start: usize, context: &str) -> bool {
        if self.link_host_goes(Pressed::Song) != Goes::Host {
            return false;
        }
        let ids: Vec<_> = songs.iter().map(|song| {
            if song.radio_url.is_empty() { song.id.clone() } else { String::new() }
        }).collect();
        let offered = Offered::Songs { songs: songs.to_vec(), start, context: context.to_owned() };
        self.link_host_send(Some(offered), |device, nonce, turn| device.play(&ids, start, context, nonce, turn));
        true
    }

    /// Sends a press to the host under a number of its own; one that would start music is kept
    /// under that number for the offer, should it not get through.
    fn link_host_send(
        self: &Rc<Self>, offered: Option<Offered>,
        send: impl FnOnce(&mut LiveDevice, Nonce, &mut LiveTurn<'_>) -> Option<Vec<LiveEffect>>,
    ) {
        let Some(nonce) = nonce() else {
            return self.link_turn(|_, _| vec![LiveEffect::Say(words::no_random(Here::Pc))]);
        };
        let mut gone = false;
        self.link_turn(|device, turn| match send(device, nonce, turn) {
            Some(effects) => {
                // Only words back: it was refused here and never sent.
                gone = !effects.is_empty() && effects.iter().all(|effect| matches!(effect, LiveEffect::Say(_)));
                effects
            }
            None => {
                gone = true;
                vec![LiveEffect::Say(words::NOT_HERE.into())]
            }
        });
        if let Some(offered) = offered.filter(|_| !gone) {
            self.link.host.offers.borrow_mut().sent(nonce, crate::nexus::link_now_ms(), offered);
        }
    }

    /// How a press sent to the host ended, for the offer (4.6).
    fn link_host_answered(&self, nonce: Nonce, done: bool) {
        if one_host() {
            self.link.host.offers.borrow_mut().ended(nonce, done);
        }
    }

    /// Songs queued in one-host mode: on the host, here, or nowhere while the view is held.
    fn link_host_add(self: &Rc<Self>, songs: &[Song], next: bool) -> bool {
        match self.link_host_goes(Pressed::Transport) {
            Goes::Here => false,
            Goes::Nowhere => true,
            Goes::Host => {
                let ids: Vec<_> = songs.iter().filter(|song| song.radio_url.is_empty()).map(|song| song.id.clone()).collect();
                self.link_turn(|device, turn| match nonce() {
                    None => vec![LiveEffect::Say(words::no_random(Here::Pc))],
                    Some(nonce) => device.add(&ids, next, nonce, turn).unwrap_or_else(|| vec![LiveEffect::Say(words::NOT_HERE.into())]),
                });
                true
            }
        }
    }

    /// One-host mode: the device the quiet row's queue was last played on (W21's
    /// `elsewhere-device`); empty reads "another device".
    pub(crate) fn link_show_elsewhere_device(&self, device: DeviceId) {
        if one_host() {
            // The account's list of devices, else the line's own rows.
            let name = self.link.devices.borrow().iter().find(|row| row.id == device.get()).map(|row| row.name.clone())
                .or_else(|| {
                    let view = self.link.device.as_ref()?.borrow().host_view(crate::nexus::link_now_ms(), &authorized)?;
                    view.playing_on.iter().chain(&view.play_on).chain(&view.not_here)
                        .find(|row| row.peer.device == device).map(|row| row.name.clone())
                });
            self.ui.global::<ui::Player>().set_elsewhere_device(name.unwrap_or_default().into());
        }
    }

    /// "Play on this computer" (4.6): a deliberate start here of what was pressed, or of this
    /// computer's own player for a plain Play.
    pub(crate) fn link_host_take_offer(self: &Rc<Self>) {
        if !one_host() {
            return;
        }
        // Only the offer showing now, once: a click that arrives after it went does nothing.
        let now_ms = crate::nexus::link_now_ms();
        let showing = self.link.device.as_ref()
            .and_then(|device| device.borrow().host_view(now_ms, &authorized))
            .is_some_and(|view| !view.offer.is_empty());
        if !showing {
            return;
        }
        if let Some(device) = &self.link.device {
            device.borrow().host_clear_trouble();
        }
        let offered = self.link.host.offers.borrow_mut().take(now_ms);
        if matches!(offered, Offered::Play) && self.playback.borrow().current().is_none() {
            // A plain Play with nothing in this computer's player: nothing is started.
            self.toast_note(words::nothing_to_play_on("this computer"));
            self.show_link();
            return;
        }
        self.link.host.deliberate.set(true);
        self.link.host.here_once.set(true);
        match offered {
            Offered::Songs { songs, start, context } => self.play_songs(songs, start, &context, false),
            Offered::Play => self.set_playing_here(true),
        }
        self.link.host.here_once.set(false);
        self.link_host_step();
        // A start that did not happen leaves no choice behind for a later one.
        self.link.host.deliberate.set(false);
    }

    /// The saved-queue writer may not save or resume: this computer's activation was
    /// stopped by the word and nothing newer was pressed here (the lead's ruling, 2).
    pub(crate) fn link_host_fenced(&self) -> bool {
        one_host() && self.link.host.fence.get().is_some()
    }

    /// The fence for a queue writer's own thread, checked at its last moment before sending.
    pub(crate) fn link_host_fence_flag(&self) -> Arc<AtomicBool> {
        self.link.host.fenced.clone()
    }

    fn link_host_fence(&self, act: Option<Act>) {
        self.link.host.fence.set(act);
        self.link.host.fenced.store(act.is_some(), Ordering::Release);
    }

    /// A queue writer that would run now is stopped by the fence (traced for the walks).
    pub(crate) fn link_host_fenced_save(&self, which: &str) -> bool {
        let fenced = self.link_host_fenced();
        if fenced {
            crate::nexus::trace(format_args!("one-host: saved queue fenced ({which})"));
        }
        fenced
    }

    fn link_host_heard(self: &Rc<Self>, effect: HostLineEffect, at_ms: u64) {
        if let Some(heard) = Heard::from_line(effect) {
            if let Some(device) = &self.link.device {
                device.borrow_mut().host_heard(heard, at_ms);
            }
            self.link_host_step();
        }
    }

    /// The player's turn in one-host mode: what the player did is told to core, the stop
    /// core rules is carried out at once, and core's state goes to the line.
    pub(crate) fn link_host_step(self: &Rc<Self>) {
        if !one_host() || self.link.host.stepping.replace(true) {
            return;
        }
        let busy = self.link.device.as_ref().is_none_or(|device| device.try_borrow_mut().is_err());
        if !busy {
            let effects = self.link_with(&Songs::default(), |device, turn| {
                let mut out = Vec::new();
                self.host_observe(device, turn, &mut out);
                device.host_tick(turn.now_ms);
                self.host_stop(device, turn, &mut out);
                (out, device.host_report(turn.now_ms))
            });
            if let Some((effects, report)) = effects {
                let host = &self.link.host;
                let report = if host.stopping.get().is_some() {
                    // Retired, but the player has not stopped yet: not said until it has.
                    if report.is_some() {
                        host.held_report.set(report);
                    }
                    None
                } else {
                    report.or_else(|| host.held_report.take())
                };
                if let Some(report) = report {
                    host.held_report.set(None);
                    crate::nexus::trace(format_args!("one-host: report {report:?}"));
                    crate::nexus::link_host_report(report);
                }
                self.link_effects(effects);
            }
        }
        self.link.host.stepping.set(false);
        if !busy {
            self.show_link();
        }
    }

    /// What the player did since the last turn (4.1, 4.2): a person's start here is a new
    /// activation; sound confirmed, lost or recovered; a pause; an empty player. Starts by a
    /// command from another device and takes are core's own.
    fn host_observe(&self, device: &mut LiveDevice, turn: &mut LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        let host = &self.link.host;
        let facts = turn.player.facts();
        let now = Seen {
            playing: facts.playing, queue: facts.queue_number, has: turn.player.has_song(),
            act: device.host_rule().and_then(HostRule::act),
        };
        let mut deliberate = host.deliberate.take();
        // With no turn before, the player is taken as having been quiet: a press already
        // under way is a start.
        let seen = host.seen.get().unwrap_or(Seen { playing: false, act: None, ..now });
        let pressed = host.pressed.take();
        let (playing, tokens, sample) = self.link_output();
        let (sounding, output) = fresh_output(host.output.get(), playing, tokens, sample, turn.now_ms);
        host.output.set(output);
        // While a stop is still being carried out, its sound is not a new start.
        let kept = host.unjudged.get();
        let at_ms = kept.map_or(turn.now_ms, |(ms, _)| ms);
        let what = observed(seen, now, pressed, sounding && host.stopping.get().is_none(), at_ms);
        if let Some(pressed_ms) = what.activate {
            if pressed.is_none() && let Some((_, kept_deliberate)) = kept {
                deliberate = kept_deliberate;
            }
            let made = device.activated(deliberate, false, pressed_ms);
            if let Some(act) = made {
                crate::nexus::trace(format_args!("one-host: activated {} deliberate {deliberate} here", act.get()));
            }
            host.unjudged.set(kept_start(Some((pressed_ms, deliberate)), made.is_some()));
        } else if !facts.playing {
            host.unjudged.set(None);
        }
        let state = device.host_rule().map(HostRule::state);
        // A newer activation here (a press, a command carried out, a take) ends the fence.
        if let Some(act) = state.and_then(|state| state.act)
            && host.fence.get().is_some_and(|fenced| fenced != act && !device.host_retired(act))
        {
            self.link_host_fence(None);
        }
        if what.core_made && let Some(state) = state.filter(|state| state.deliberate && !state.holding && !state.sounding) {
            // A take or a give that never sounds gives up at the sound deadline (4.7).
            host.taking.set(state.act.map(|act| (act, turn.now_ms.saturating_add(START_MS))));
        }
        device.host_sounding(what.sounding);
        if what.paused {
            device.host_paused();
        }
        if what.ended {
            device.host_ended();
        }
        let act = state.and_then(|state| state.act);
        if let Some((taken, by)) = host.taking.get() {
            if act != Some(taken) || what.sounding {
                host.taking.set(None);
            } else if turn.now_ms >= by {
                host.taking.set(None);
                turn.player.carry_out(&Command::Pause, &Ready::Nothing, Who::Nobody);
                device.host_ended();
                crate::nexus::trace(format_args!("one-host: gave up {} unsounded", taken.get()));
                if let Some(name) = device.host_view(turn.now_ms, &authorized).and_then(|view| view.host_name) {
                    out.push(LiveEffect::Say(words::did_not_start_here(&name, Here::Pc)));
                }
            }
        }
        let facts = turn.player.facts();
        host.seen.set(Some(Seen {
            playing: facts.playing, queue: facts.queue_number, has: turn.player.has_song(),
            act: device.host_rule().and_then(HostRule::act),
        }));
    }

    /// The stopping rule on the player's turn (4.4) and the lead's ruling on retiring: the
    /// audio stops at once; the writer is fenced in memory in the same turn; "handed on" is
    /// written to disk afterwards, and the audio never waits for it.
    fn host_stop(self: &Rc<Self>, device: &mut LiveDevice, turn: &mut LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        let host = &self.link.host;
        if let Some(act) = host.stopping.get() {
            // Only the activation the word stopped: a newer start here has replaced it.
            let current = device.host_rule().and_then(HostRule::act);
            match stop_step(turn.player.facts().playing, current) {
                StopStep::Retry => {
                    turn.player.carry_out(&Command::Moved, &Ready::Nothing, Who::Nobody);
                    if !turn.player.facts().playing {
                        self.host_stopped(act);
                    }
                }
                StopStep::Confirmed => self.host_stopped(act),
                StopStep::Replaced => {
                    host.stopping.set(None);
                    host.held_report.set(None);
                }
            }
        }
        let latest_claim = |line, act| crate::nexus::link_latest_claim(line, act);
        // The fence goes up before the stop's own pause can reach any queue writer.
        let Some(due) = device.host_rule().and_then(|rule| rule.due(&latest_claim)) else { return };
        let before = host.fence.get();
        self.link_host_fence(Some(due.act));
        self.fence_shared_queue_handoff();
        let Some((stop, effects)) = device.host_turn(turn, &latest_claim) else {
            self.link_host_fence(before);
            return;
        };
        out.extend(effects);
        self.link_host_fence(Some(stop.act));
        host.taking.set(None);
        let stopped = !turn.player.facts().playing;
        if let Some(seen) = host.seen.get() {
            host.seen.set(Some(Seen { playing: turn.player.facts().playing, act: None, ..seen }));
        }
        crate::nexus::trace(format_args!(
            "one-host: stopped {} holding {} deliberate {} player stopped {stopped}", stop.act.get(), stop.holding, stop.deliberate,
        ));
        host.stopping.set(Some(stop.act));
        if stopped {
            self.host_stopped(stop.act);
        }
    }

    /// The player has carried the stop out: the retired state may be said, and "handed on"
    /// is written afterwards.
    fn host_stopped(self: &Rc<Self>, act: Act) {
        self.link.host.stopping.set(None);
        crate::nexus::trace(format_args!("one-host: stop of {} carried out", act.get()));
        post(move |ctl| ctl.link_host_handed_on(act));
    }

    /// "Handed on", written to disk after the stop (the lead's ruling, 3). A newer press here
    /// came first: nothing is written. A failed write leaves the fence in memory for the run.
    fn link_host_handed_on(&self, act: Act) {
        if self.link.host.fence.get() != Some(act) {
            return;
        }
        self.queue_owner.taken_up(nexus_core::handover::HANDED.into());
        if cfg!(debug_assertions) && std::env::var_os("NEXUS_TEST_W20_HANDED_FAILS").is_some() {
            crate::nexus::trace(format_args!("one-host: handed on {} not written (test)", act.get()));
            return;
        }
        // Only the mark, in the place file already on disk for this account's queue, behind
        // every earlier write and ahead of any later one on the same writer.
        let Some((_, place, _)) = self.queue_files() else { return };
        self.saver.transaction(move || {
            let written = (|| {
                let mut kept = QueuePlace::load(&place)?;
                kept.taken = Some(nexus_core::handover::HANDED.into());
                config::write_surely(&place, &serde_json::to_vec(&kept).ok()?).ok()
            })().is_some();
            crate::nexus::trace(format_args!(
                "one-host: handed on {} {}", act.get(), if written { "written" } else { "not written" },
            ));
        });
    }
}
