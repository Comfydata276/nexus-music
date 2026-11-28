//! The Windows player adapter for the Nexus account line.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use nexus_core::link::{
    bind::MarkedPeer,
    command::Command,
    device::{AskId, Brief, Carried, LiveDevice, LiveEffect, LiveFacts, LivePeer, LivePlayer, LiveTurn, Ready},
    message::{Entry, Full, Handed, LiveAsk},
    moving::{MarkResult, MarkRequest},
    words::{self, Here},
};
use nexus_core::nexus::{
    client::{LineEffect, LineEvent},
    line::Nonce,
};
use nexus_core::requests::{AlbumRef, Library, SongRef};
use nexus_core::ways::{Owed, Who};

use crate::controller::{Controller, post};
use crate::subsonic::Song;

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
}

impl Link {
    pub(crate) fn new() -> Self {
        Self {
            device: enabled().then(|| RefCell::new(LiveDevice::new(Here::Pc))),
            caught: Cell::new(0),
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
        }
    }

    pub(crate) fn link_tick(self: &Rc<Self>) {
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
                LiveEffect::Say(words) => self.toast(words),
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
