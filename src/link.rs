//! The Windows player adapter for the Nexus account line.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use slint::{Model, ModelRc, VecModel};

use nexus_core::link::{
    bind::MarkedPeer,
    command::Command,
    device::{AskId, Brief, Carried, LiveDevice, LiveEffect, LiveFacts, LivePeer, LivePlayer, LiveTurn, Ready},
    message::{Entry, Full, Handed, LiveAsk},
    moving::{MarkResult, MarkRequest},
    view::{Press, RemoteView},
    words::{self, Here},
};
use nexus_core::nexus::{
    account::DeviceKind,
    client::{DeviceRow, LineEffect, LineEvent},
    line::Nonce,
};
use nexus_core::requests::{AlbumRef, Library, SongRef};
use nexus_core::ways::{Owed, Who};

use crate::controller::{Controller, post};
use crate::subsonic::Song;
use crate::ui;

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| crate::nexus::steering_test() == Some(true) && crate::nexus::shared_state_test())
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
    note: RefCell<String>,
    devices: RefCell<Vec<DeviceRow>>,
    rows: RefCell<Vec<(String, LivePeer)>>,
    volume_before_mute: Cell<Option<f64>>,
    account: Cell<Option<u64>>,
}

impl Link {
    pub(crate) fn new() -> Self {
        Self {
            device: enabled().then(|| RefCell::new(LiveDevice::new(Here::Pc))),
            caught: Cell::new(0),
            shown: RefCell::default(),
            steering: Cell::new(false),
            note: RefCell::default(),
            devices: RefCell::default(),
            rows: RefCell::default(),
            volume_before_mute: Cell::new(None),
            account: Cell::new(None),
        }
    }

    pub(crate) fn counted(&self, owed: Owed) {
        if owed.count && let Some(device) = &self.device {
            // The only ordinary player advance inside a core turn is catch_up.
            // It enters Ways already counted. The core counts its return value.
            device.borrow_mut().counted(owed);
        }
    }
}

/// Called in the C12 reduction order, before an inbound message crosses to the
/// window. The player still checks C12's current roster at every application.
pub(crate) fn ingress(effect: LineEffect) {
    match effect {
        LineEffect::Ready { line, ready } => {
            post(move |ctl| ctl.link_turn(|device, turn| device.ready(line, ready, turn.now_ms)));
        }
        LineEffect::Places { line, places } => {
            post(move |ctl| ctl.link_turn(|device, turn| device.places(line, places, turn.now_ms)));
        }
        LineEffect::Cancel { line } => {
            post(move |ctl| ctl.link_turn(|device, turn| device.close(line, turn.now_ms)));
        }
        LineEffect::Dispatch { line, peer } => {
            let marked = MarkedPeer::at_ingress(line, peer);
            post(move |ctl| ctl.link_turn(|device, turn| device.receive(marked, turn)));
        }
        LineEffect::Delivery { line, reply } => {
            post(move |ctl| ctl.link_turn(|device, _| device.delivery(line, reply)));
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

    fn link_turn(self: &Rc<Self>, event: impl FnOnce(&mut LiveDevice, &mut LiveTurn<'_>) -> Vec<LiveEffect>) {
        if let Some(effects) = self.link_with(&Songs::default(), event) {
            self.link_effects(effects);
            self.show_link();
        }
    }

    pub(crate) fn link_tick(self: &Rc<Self>) {
        if !enabled() || !self.settings.borrow().link_devices {
            return;
        }
        self.link_account();
        self.link_turn(|device, turn| {
            let mut effects = device.poll(nonce(), turn);
            for (peer, want) in device.looks_due(turn.now_ms) {
                if let Some(effect) = nonce().and_then(|nonce| device.ask(peer, LiveAsk::Look(want), nonce, turn)) {
                    effects.push(effect);
                }
            }
            effects
        });
    }

    fn link_effects(self: &Rc<Self>, effects: Vec<LiveEffect>) {
        for effect in effects {
            match effect {
                LiveEffect::Send { line, peer } => crate::nexus::send_link(LineEvent::Peer { line, peer }),
                LiveEffect::Work { id, command: Command::Add { ids, .. } } => self.link_find(id, ids, Find::Add),
                LiveEffect::Work { id, command: Command::Adopt(adopt) } => self.link_find(id, adopt.songs, Find::Adopt),
                LiveEffect::Work { id, .. } => self.link_finish(id, Find::Add, Songs::default()),
                LiveEffect::LoadPull { id, queue } => self.link_find(id, queue.songs, Find::Pull),
                LiveEffect::WriteMark(request) => self.link_mark_unavailable(request),
                LiveEffect::PauseMarked(_) | LiveEffect::UndoMark(_) => {}
                LiveEffect::Say(words) => {
                    *self.link.note.borrow_mut() = words.clone();
                    self.toast(words);
                }
                LiveEffect::Answered { .. } | LiveEffect::NotDelivered(_) | LiveEffect::Unknown(_) => {}
            }
        }
    }

    fn link_mark_unavailable(self: &Rc<Self>, request: MarkRequest) {
        self.link_turn(|device, turn| device.mark_finished(request, MarkResult::Failed, turn));
    }

    fn link_finish(self: &Rc<Self>, id: AskId, purpose: Find, songs: Songs) {
        let effects = self.link_with(&songs, |device, turn| match purpose {
            Find::Add | Find::Adopt => device.finish(id, &songs, &[], turn),
            Find::Pull => device.finish_pull(id, &songs, turn),
        });
        if let Some(effects) = effects {
            self.link_effects(effects);
            self.show_link();
        }
    }

    fn link_find(self: &Rc<Self>, id: AskId, ids: Vec<String>, purpose: Find) {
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
            post(move |ctl| ctl.link_finish(id, purpose, Songs(found)));
        });
    }
}

impl Controller {
    pub(crate) fn link_steering(&self) -> bool {
        self.link.steering.get()
    }

    pub(crate) fn link_song(&self, row: i32) -> Option<Song> {
        let view = self.link.shown.borrow();
        let queue = &view.as_ref()?.player.full;
        let entry = if row < 0 { queue.now.as_ref()? } else { queue.queue.get(row as usize)? };
        Some(song_of(entry))
    }

    pub(crate) fn link_press(self: &Rc<Self>, press: Press) -> bool {
        // Programmatic local actions run with an explicit outer Ways origin.
        if !self.link_steering() || self.ways.whose().is_some() {
            return false;
        }
        let view = self.link.shown.borrow().clone();
        self.link_turn(|device, turn| nonce().map_or_else(
            || vec![LiveEffect::Say(words::no_random(Here::Pc))],
            |nonce| device.press(view.as_ref(), press, nonce, turn),
        ));
        true
    }

    pub(crate) fn link_mute(self: &Rc<Self>) -> bool {
        if !self.link_steering() {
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
        if !self.link_steering() || self.ways.whose().is_some() {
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
        if !self.link_steering() || self.ways.whose().is_some() {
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
        let Some(peer) = peer else { return };
        self.link_turn(|device, turn| {
            let Some(nonce) = nonce() else { return vec![LiveEffect::Say(words::no_random(Here::Pc))] };
            if pause {
                device.pause_row(peer, nonce, turn)
            } else {
                device.choose(peer, false, nonce, turn)
            }
        });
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
            self.link.note.borrow_mut().clear();
            self.link_let_go();
        }
        let global = self.ui.global::<ui::Linked>();
        let available = account.is_some_and(|(_, available)| available);
        global.set_available(available);
        global.set_on(available && self.settings.borrow().link_devices);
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
    }

    fn show_link(self: &Rc<Self>) {
        let Some(device) = &self.link.device else { return };
        let global = self.ui.global::<ui::Linked>();
        let now_ms = crate::nexus::link_now_ms();
        let (rows, selection, selected, view) = {
            let device = device.borrow();
            (
                device.rows(now_ms, &authorized), device.steering().map(str::to_owned),
                device.selected_peer(), device.view(now_ms, &authorized),
            )
        };
        let roster = self.link.devices.borrow();
        let name = |id, name: &str| {
            let duplicates = roster.iter().filter(|row| row.name == name).count() > 1
                || rows.iter().filter(|row| row.name == name).count() > 1;
            let kind = roster.iter().find(|row| row.id == id).map(|row| row.kind);
            if duplicates {
                let kind = if kind == Some(DeviceKind::Phone) { "Phone" } else { "PC" };
                format!("{name} ({kind} {id})")
            } else {
                name.to_owned()
            }
        };
        let device_name = selection.as_ref().map(|selection| {
            selected.or_else(|| view.as_ref().map(|view| view.peer))
                .map_or_else(|| selection.clone(), |peer| name(peer.device.get(), selection))
        });
        let mut list = Vec::with_capacity(rows.len() + roster.len());
        let mut keys = Vec::with_capacity(rows.len());
        for row in &rows {
            let key = row.peer.place.to_hex();
            keys.push((key.clone(), row.peer));
            list.push(ui::LinkedDevice {
                place: key.into(), name: name(row.peer.device.get(), &row.name).into(),
                about: row.about.as_str().into(), ready: row.ready, playing: row.playing,
                update: row.update.as_str().into(), selected: selected == Some(row.peer),
            });
        }
        list.extend(roster.iter().filter(|row| !row.this_one && !rows.iter().any(|live| live.peer.device.get() == row.id))
            .map(|row| ui::LinkedDevice {
                name: name(row.id, &row.name).into(), about: words::NOT_HERE.into(), ..Default::default()
            }));
        drop(roster);
        *self.link.rows.borrow_mut() = keys;
        if !global.get_devices().iter().eq(list.iter().cloned()) {
            global.set_devices(ModelRc::new(VecModel::from(list)));
        }
        let steering = selection.is_some();
        let before = self.link.steering.replace(steering);
        global.set_steering(device_name.unwrap_or_default().into());
        global.set_stale(steering && view.as_ref().is_none_or(|view| view.stale));
        global.set_can_set_volume(!steering || view.as_ref().is_some_and(|view| view.can_set_volume));
        global.set_note(self.link.note.borrow().as_str().into());
        if steering {
            self.show_link_player(view, now_ms, before);
        } else if before {
            self.link.shown.borrow_mut().take();
            self.link.volume_before_mute.set(None);
            self.ui.global::<ui::Player>().set_queue_cursor(-1);
            self.show_local_player();
        }
    }

    fn show_link_player(self: &Rc<Self>, view: Option<RemoteView>, now_ms: u64, was_steering: bool) {
        let changed = {
            let mut shown = self.link.shown.borrow_mut();
            let previous = shown.as_ref().map(|view| (view.peer, view.against.queue_number));
            let next = view.as_ref().map(|view| (view.peer, view.against.queue_number));
            if !was_steering || previous != next {
                self.ui.global::<ui::Player>().set_queue_cursor(-1);
                self.link.volume_before_mute.set(None);
            }
            let changed = !was_steering || shown.as_ref().map(|view| &view.player.full) != view.as_ref().map(|view| &view.player.full);
            *shown = view;
            changed
        };
        let shown = self.link.shown.borrow();
        let view = shown.as_ref().map(|view| &view.player);
        let player = self.ui.global::<ui::Player>();
        let playing = view.is_some_and(|view| view.playing);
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
        if changed {
            let song = full.and_then(|full| full.now.as_ref()).map(song_of);
            player.set_has_track(song.is_some());
            player.set_track_id(song.as_ref().map_or("", |song| song.id.as_str()).into());
            player.set_track(song.as_ref().map_or_else(ui::Track::default, |song| self.link_track(song)));
            player.set_context(full.map_or("", |full| full.context.as_str()).into());
            player.set_duration(song.as_ref().map_or(0.0, |song| song.duration as f32));
            let (rows, queued) = full.map_or_else(|| (Vec::new(), 0), |full| (
                full.queue.iter().map(|entry| self.link_track(&song_of(entry))).collect(),
                full.queue.iter().take_while(|entry| entry.queued).count(),
            ));
            self.show_queue(rows, queued);
            drop(shown);
            self.sync_playing();
            #[cfg(windows)]
            self.media_track(song.as_ref());
        }
        #[cfg(windows)]
        self.media_playing(playing, position);
    }

    fn link_track(&self, song: &Song) -> ui::Track {
        let mut track = self.track_row(song);
        track.unavailable = false;
        track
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
