//! Optional player facts are display evidence, outside command and judge state.

use super::*;

pub(super) const PLAYER_BITS: u64 = APPLIED_SONG | APPLIED_SOUND | APPLIED_LIST | APPLIED_MUTE;
pub(super) const LEGACY_BITS: u64 = APPLIED_VOLUME | APPLIED_STEPS;
const SOUND_NOTICE_MS: u64 = 1_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemotePlayerFacts {
    pub song: Option<String>,
    pub sound: Option<SoundSample>,
    pub list: Option<SourceList>,
    pub muted: Option<bool>,
    pub heard_ms: u64,
}

#[derive(Debug)]
struct Fact<T> {
    version: Against,
    serial: u64,
    value: Option<T>,
    heard_ms: u64,
}

impl<T> Fact<T> {
    fn accept(slot: &mut Option<Self>, version: Against, serial: u64, value: Option<T>, heard_ms: u64) -> bool {
        if slot.as_ref().is_some_and(|previous| {
            serial <= previous.serial || player_order(version) < player_order(previous.version)
        }) {
            return false;
        }
        *slot = Some(Self { version, serial, value, heard_ms });
        true
    }

    fn at(&self, version: Against, now_ms: u64) -> bool {
        player_order(self.version) == player_order(version) && now_ms.saturating_sub(self.heard_ms) < FRESH_MS
    }
}

#[derive(Debug, Default)]
pub(super) struct PlayerFacts {
    song: Option<Fact<String>>,
    sound: Option<Fact<SoundSample>>,
    list: Option<Fact<SourceList>>,
    muted: Option<Fact<bool>>,
    sent_sound: Option<SoundStatus>,
    last_sound_notice: Option<u64>,
}

impl Peer {
    pub(super) fn current_player_version(&self) -> Option<(u64, u64)> {
        self.latest_player_version().map(player_order)
    }

    pub(super) fn latest_player_version(&self) -> Option<Against> {
        self.last_state().map(|last| last.against).into_iter()
            .chain(self.display.as_ref().map(|display| display.against)).max_by_key(|&against| player_order(against))
    }

    pub(super) fn song_at(&self, version: Against, now_ms: u64) -> Option<&str> {
        self.state.as_ref().filter(|heard| player_order(heard.state.against) == player_order(version))
            .and_then(|heard| heard.state.full.as_ref().or_else(|| heard.view.as_ref()
                .filter(|view| player_order(view.against) == player_order(version)).map(|view| &view.player.full)))
            .and_then(|full| full.now.as_ref()).map(|entry| entry.id.as_str())
            .or_else(|| self.observed_song(version, now_ms))
    }

    pub(super) fn observed_song(&self, version: Against, now_ms: u64) -> Option<&str> {
        self.player_facts.song.as_ref().filter(|fact| fact.at(version, now_ms))?.value.as_deref()
    }

    pub(super) fn observed_player_facts(&self, version: Against, now_ms: u64) -> RemotePlayerFacts {
        let sound = self.player_facts.sound.as_ref().filter(|fact| fact.at(version, now_ms));
        RemotePlayerFacts {
            song: self.observed_song(version, now_ms).map(str::to_owned),
            sound: sound.and_then(|fact| fact.value),
            list: self.player_facts.list.as_ref().filter(|fact| fact.at(version, now_ms)).and_then(|fact| fact.value.clone()),
            muted: self.player_facts.muted.as_ref().filter(|fact| fact.at(version, now_ms)).and_then(|fact| fact.value),
            heard_ms: sound.map_or(now_ms, |fact| fact.heard_ms),
        }
    }

    pub(super) fn sound_about(&self, version: Against, now_ms: u64, title: &str) -> Option<String> {
        Some(self.observed_sound(version, now_ms)?.status.about(title))
    }

    pub(super) fn observed_sound(&self, version: Against, now_ms: u64) -> Option<SoundSample> {
        self.player_facts.sound.as_ref().filter(|fact| fact.at(version, now_ms))?.value
    }

    /// The sound last heard of, and when.
    pub(super) fn heard_sound(&self, version: Against, now_ms: u64) -> Option<(SoundSample, u64)> {
        let fact = self.player_facts.sound.as_ref().filter(|fact| fact.at(version, now_ms))?;
        fact.value.map(|sample| (sample, fact.heard_ms))
    }

    pub(super) fn sent_player_facts(&mut self, player: Option<&PlayerApplied>, now_ms: u64) {
        let Some(player) = player else { return };
        if let Some(sound) = player.sound {
            self.player_facts.sent_sound = sound;
        }
        if player.sound_notice {
            self.player_facts.last_sound_notice = Some(now_ms);
        }
    }

    fn sound_due(&self, sound: SoundStatus, now_ms: u64) -> bool {
        self.applied.serving & APPLIED_SOUND != 0
            && self.player_facts.sent_sound != Some(sound)
            && self.player_facts.last_sound_notice.is_none_or(|last| now_ms >= last.saturating_add(SOUND_NOTICE_MS))
    }
}

impl LiveDevice {
    /// Enable after the adapter can supply the current song ID and use it for art.
    pub fn enable_applied_song(&mut self) {
        self.player_bits |= APPLIED_SONG;
    }

    /// Enable after the adapter can supply and render actual output status.
    pub fn enable_applied_sound(&mut self) {
        self.player_bits |= APPLIED_SOUND;
    }

    pub fn enable_applied_list(&mut self) {
        self.player_bits |= APPLIED_LIST;
    }

    pub fn enable_applied_mute(&mut self) {
        self.player_bits |= APPLIED_MUTE;
    }

    pub(super) fn enabled_player_bits(&self) -> u64 {
        self.player_bits
    }

    pub(super) fn make_player_facts(&mut self, bits: u64, mask: Option<u64>, transition: Option<SoundSample>, turn: &LiveTurn<'_>) -> Option<PlayerApplied> {
        let bits = bits & PLAYER_BITS;
        if bits == 0 {
            return None;
        }
        let song = (bits & APPLIED_SONG != 0).then(|| turn.player.applied_song().filter(|id| id_ok(id)));
        let sound = (bits & APPLIED_SOUND != 0).then(|| transition.or_else(|| turn.player.applied_sound()));
        self.player_sample = self.player_sample.checked_add(1)?;
        Some(PlayerApplied {
            state_sample: self.player_sample, mask, song,
            list: (bits & APPLIED_LIST != 0 && transition.is_none())
                .then(|| turn.player.applied_list().filter(|list| list.valid())),
            muted: (bits & APPLIED_MUTE != 0 && transition.is_none()).then(|| turn.player.applied_muted()),
            sound: sound.map(|sample| sample.map(|sample| sample.status)),
            position_ms: sound.flatten().and_then(|sample| sample.position_ms),
            sound_notice: transition.is_some(),
        })
    }

    pub(super) fn serve_player_facts(&mut self, target: LivePeer, bits: u64, turn: &LiveTurn<'_>) -> Option<PlayerApplied> {
        if !self.authorized(target, turn) {
            return None;
        }
        let serving = self.peer(target)?.applied.serving;
        self.make_player_facts(serving & bits, None, None, turn)
    }

    /// Called on player turns after ordinary sends. The current sound replaces any queued
    /// transition. A Full, result or ordinary notice already sent with it satisfies the update.
    /// Pass the places still waiting for an ordinary notice of this state so that notice can
    /// carry the transition on its own.
    pub fn publish_sound(&mut self, nonce: impl FnMut() -> Option<Nonce>, ordinary_pending: &[LivePeer], turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        let mut nonce = nonce;
        if self.enabled_player_bits() & APPLIED_SOUND == 0 {
            return Vec::new();
        }
        if !self.session.as_ref().is_some_and(|session| session.peers.iter().any(|(place, peer)|
            peer.applied.serving & APPLIED_SOUND != 0 && (turn.authorized)(LivePeer {
                line: session.line, place: *place, device: peer.device,
            }, turn.now_ms)
        )) {
            return Vec::new();
        }
        self.catch_up(turn);
        let Some(sound) = turn.player.applied_sound() else { return Vec::new() };
        let Some(session) = &self.session else { return Vec::new() };
        let targets: Vec<_> = session.peers.iter().filter_map(|(place, peer)| {
            peer.sound_due(sound.status, turn.now_ms).then_some(LivePeer {
                line: session.line, place: *place, device: peer.device,
            })
        }).collect();
        targets.into_iter().filter_map(|target| {
            if ordinary_pending.contains(&target) || !self.authorized(target, turn) {
                return None;
            }
            let serving = self.peer(target)?.applied.serving;
            let mut state = self.state(Want::Brief, turn);
            state.player_applied = Some(self.make_player_facts(serving, None, Some(sound), turn)?);
            let packet = send(target, nonce()?, PeerKind::State, None, state.payload()?);
            self.peer_mut(target)?.sent_player_facts(state.player_applied.as_ref(), turn.now_ms);
            Some(packet)
        }).collect()
    }

    /// Render only facts for the currently displayed player version at an authorized place.
    pub fn remote_player_facts(&self, id: LivePeer, version: Against, now_ms: u64,
        authorized: &dyn Fn(LivePeer, u64) -> bool) -> RemotePlayerFacts
    {
        if !authorized(id, now_ms) {
            return RemotePlayerFacts::default();
        }
        self.peer(id).filter(|peer| peer.current_player_version().is_none_or(|current| player_order(version) >= current))
            .map_or_else(RemotePlayerFacts::default, |peer| peer.observed_player_facts(version, now_ms))
    }

    pub(super) fn observe_player_facts(&mut self, id: LivePeer, state: &LiveState, accept_mute: bool, turn: &LiveTurn<'_>) {
        if state.speaks != self.speaks() || !self.authorized(id, turn) {
            return;
        }
        let Some(extra) = &state.player_applied else { return };
        let selected = self.selected_peer() == Some(id);
        let Some(peer) = self.peer_mut(id) else { return };
        let version = state.against;
        let oldest = peer.current_player_version();
        if oldest.is_some_and(|latest| player_order(version) < latest) {
            return;
        }
        let serial = extra.state_sample;
        if !extra.sound_notice {
            if peer.applied.confirmed_bit(APPLIED_LIST) && let Some(list) = &extra.list {
                Fact::accept(&mut peer.player_facts.list, version, serial, list.clone(), turn.now_ms);
            }
            if selected && accept_mute && peer.applied.confirmed_bit(APPLIED_MUTE) && let Some(muted) = extra.muted {
                Fact::accept(&mut peer.player_facts.muted, version, serial, muted, turn.now_ms);
            }
        }
        if peer.applied.confirmed_bit(APPLIED_SONG) && let Some(song) = &extra.song {
            Fact::accept(&mut peer.player_facts.song, version, serial, song.clone(), turn.now_ms);
        }
        if peer.applied.confirmed_bit(APPLIED_SOUND) && let Some(sound) = extra.sound {
            let sample = sound.map(|status| SoundSample { status, position_ms: extra.position_ms });
            let accepted = Fact::accept(&mut peer.player_facts.sound, version, serial, sample, turn.now_ms);
            if accepted && extra.sound_notice && sample.is_some()
                && oldest.is_none_or(|prior| player_order(version) > prior)
            {
                // Display the newer song without treating the transition as command evidence.
                peer.remember_display(id, state, turn.now_ms, state.speaks, true);
            }
        }
    }
}
