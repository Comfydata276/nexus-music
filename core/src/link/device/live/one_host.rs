//! One-host mode of the live device (design D2, 4.4 to 4.9; slice C22). Steer mode never
//! reaches anything here: every entry point checks the mode, and [`LiveDevice::new`] is today's
//! device, speaking 2.
//!
//! In one-host mode the device's "selection" is not chosen by a tap: it is the host that the
//! rule shows ([`Shown::There`] or [`Shown::Held`]), so the follower's view, looks and presses
//! are today's machinery pointed at the host. What the apps read is [`HostView`].

use super::*;
use crate::link::host::{Asked, Authority, ClaimHold, Heard, Judging, LatestClaim, Mode, NO_ANSWER_MS, Notice, Pressed, Reply, Route, Rule as HostRule, Shown, State, Stop};

/// The line client's claim record for the stopping rule, read at
/// the player's turn under the same account lock as the line.
pub fn nexus_latest_claim(client: &crate::nexus::client::Client) -> impl Fn(LineId, Act, ClaimHold) -> Option<u64> + '_ {
    move |line, act, hold| client.line_claim_for_stop(line, act, hold)
}

impl DisplayState {
    fn matches_full(&self, view: &RemoteView, observed_song: Option<&str>) -> bool {
        self.summary.peer == view.peer && self.against == view.against
            && view.player.full.now.as_ref().map_or_else(
                || observed_song.is_none() && self.summary.title.is_empty() && self.summary.artist.is_empty(),
                |song| observed_song.is_none_or(|id| song.id == id)
                    && song.title == self.summary.title && song.artist == self.summary.artist,
            )
    }
}

/// The one-host side of a live device.
#[derive(Debug)]
pub(super) struct HostSide {
    /// Made with the device; named at the first Ready.
    pub(super) rule: Option<HostRule>,
    seed: u64,
    minted: u64,
    /// What a follower's press came to, when it did not get through (4.6), keyed to that press.
    /// (Cells: the paths that give a press up read the device, they do not change it.)
    pub(super) trouble: std::cell::RefCell<Option<PressNotice>>,
    /// The person's newest press that starts music, sent towards a host: only its resolution
    /// is shown for a start.
    pub(super) newest_press: std::cell::Cell<Option<Nonce>>,
    /// The person's newest press of any kind: a press that does not start music has its words
    /// shown only if it is the newest and no start's words are showing.
    pub(super) newest_any: std::cell::Cell<Option<Nonce>>,
    /// The newest start, and the words with a tapped song that stood as it was pressed: a plain
    /// Play keeps that song in its own offer.
    kept_tap: std::cell::RefCell<Option<(Nonce, PressNotice)>>,
    /// The names of devices last seen, for the words while a host is held or gone (Part 3).
    pub(super) names: BTreeMap<DeviceId, String>,
    /// A move taken here (a take, or an `adopt` carried out) that has not sounded yet, the
    /// device it came from, and when it gives up (4.7, "a taker's sound within 20 s").
    pub(super) arriving: Option<(Act, Option<DeviceId>, u64)>,
    /// The player has been handed the give-up of that move (sent once; LATER 5).
    pub(super) arriving_stop_sent: bool,
    /// A move from here to a row, under way: the row's device, the press, and until when the
    /// row shows it as moving.
    pub(super) moving_to: std::cell::Cell<Option<(DeviceId, Nonce, u64)>>,
    /// `host_turn` has handed the player the stop for this activation.
    pub(super) stop_sent: std::cell::Cell<Option<Act>>,
    /// A declined stop is tried again from this time.
    pub(super) stop_retry_at: std::cell::Cell<Option<u64>>,
    /// The line client's status, as the app last handed it (C25: "linking switched off").
    pub(super) line_status: Option<crate::nexus::client::LineStatus>,
    /// PH1: the press of a take of left music (nobody the host) under way: it loads only while
    /// that music is still left here.
    pub(super) left_take: Option<Nonce>,
}

/// A stop the player declined is tried again this long after.
pub const STOP_RETRY_MS: u64 = 1_000;

/// The offer taken (4.6): the deliberate start made here, and what to play. None: this
/// device's own player, where nothing is known of the host's queue.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OfferTaken {
    pub act: Act,
    pub play: Option<OfferPlay>,
}

/// The line under the controls, for one press (Part 3 of the second round: keyed to the press,
/// so a late answer or another request cannot overwrite it).
#[derive(Debug, Clone)]
pub(super) struct PressNotice {
    press: Nonce,
    notice: Notice,
    words: Option<String>,
    /// What was tapped, for the offer to play it here; none for a plain Play.
    tapped: Option<Tapped>,
    /// When the words were first seen on a poll: they go fifteen seconds later.
    since_ms: Option<u64>,
}

/// Words under the controls, and their offer, go this long after they appeared (the lead's
/// ruling of 1 Dec, W20 walk 3).
pub const TROUBLE_MS: u64 = 15_000;

/// What the offer plays here, starting at `index`: what was tapped, or for a plain Play the song
/// the screen shows, and what comes after it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OfferPlay {
    pub songs: Vec<String>,
    pub index: usize,
    pub queued: usize,
    pub position: f64,
    pub context: String,
    /// The list was asked for (its Play button), not a song of it: where the one at `index` can't
    /// play here, another begins ([`OfferPlay::begun_where`]).
    pub any_start: bool,
}

impl OfferPlay {
    /// This, begun with another of its songs, chosen as for a list that comes from another device
    /// ([`Adopt::begun_where`]). `None`: it begins as it says, or, with none that can play here,
    /// not at all.
    pub fn begun_where(&self, can_play: impl Fn(&str) -> bool) -> Option<OfferPlay> {
        crate::link::command::begins_instead(self.any_start, &self.songs, self.index, can_play)
            .map(|index| OfferPlay { index, queued: 0, position: 0.0, ..self.clone() })
    }
}

/// A press's command as the fence sees it.
fn asked(command: &Command, from: DeviceId) -> Asked {
    match command {
        Command::Start => Asked::Start,
        Command::Adopt(_) | Command::AdoptPaused(_) => Asked::Adopt { from },
        _ => Asked::Other,
    }
}

/// A row of the list of devices (3.1).
#[derive(Debug, Clone, serde::Serialize)]
pub struct HostRow {
    pub peer: LivePeer,
    pub name: String,
    pub about: String,
    /// Tapping it moves the music there (or starts it there, with nobody the host).
    pub tappable: bool,
    /// A move to it is under way: a spinner until the sound has moved (3.1).
    pub moving: bool,
    /// The update words, for a device on another version.
    pub update: String,
}

/// What the apps read in one-host mode: one place, so neither app decides anything itself.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HostView {
    pub judging: Judging,
    pub shown: Shown,
    /// The host's name, when another device is the host (shown or held).
    pub host_name: Option<String>,
    /// The device line: "Playing on …" when another device is the host; else empty.
    pub line: String,
    /// The transport and the device line are dimmed and not pressable (the host is away, or
    /// this device's own line is down).
    pub dim: bool,
    /// The top of the list: "Playing on" with the host's row, or "Nothing is playing" and the
    /// line under it.
    pub playing_on: Option<HostRow>,
    pub nothing_playing: String,
    pub plays_here: String,
    /// "Play on": this device first is the app's own row; these are the others.
    pub play_on: Vec<HostRow>,
    /// "Not here just now": seen, not reachable, never tappable.
    pub not_here: Vec<HostRow>,
    /// The line under the controls for a press that did not get through, and its action.
    pub trouble: String,
    pub offer: String,
    /// What taking the offer plays here ([`OfferPlay`]); none is this device's own player,
    /// where nothing is known of the host's queue.
    pub offer_play: Option<OfferPlay>,
    /// The muted line in Settings, when the server does not judge.
    pub settings: String,
    /// The host's player as last seen (song, place, queue), to show behind the controls: kept
    /// while the view is held, after the host's place has left the roster (W20 walk 2).
    pub host_player: Option<RemoteView>,
    pub press_waiting: PressWaiting,
    /// PH1: nobody is the host and this is the device whose music was left here (its host
    /// closed and started again, quit or signed out): its row is `playing_on`, and "This
    /// phone" / "This computer" takes its queue as a take from a paused host does. None
    /// otherwise.
    pub left: Option<LeftMusic>,
}

/// PH1: music left here, as the apps draw it at the top of the list.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LeftMusic {
    pub peer: LivePeer,
    pub title: String,
    pub artist: String,
}

/// A fixed mixing function: a new number from the run's random seed for each activation.
fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

impl LiveDevice {
    /// One-host mode, speaking 3 (5.5, 5.6): the app's one switch chooses this constructor.
    /// `seed` is random for this run of the app; each activation is made from it.
    pub fn one_host(here: Here, seed: u64) -> Self {
        let mut device = Self::new(here);
        device.mode = Mode::OneHost;
        device.host = Some(HostSide { rule: Some(HostRule::unnamed()), seed, minted: 0, trouble: Default::default(), newest_press: Default::default(), newest_any: Default::default(), kept_tap: Default::default(), names: BTreeMap::new(), arriving: None, arriving_stop_sent: false, moving_to: Default::default(), stop_sent: Default::default(), stop_retry_at: Default::default(), line_status: None, left_take: None });
        device
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub(super) fn speaks(&self) -> u64 {
        self.mode.speaks()
    }

    pub(super) fn one_host_mode(&self) -> bool {
        self.mode == Mode::OneHost
    }

    /// The rule, once the line has said who this device is.
    pub fn host_rule(&self) -> Option<&HostRule> {
        self.host.as_ref()?.rule.as_ref()
    }

    fn host_rule_mut(&mut self) -> Option<&mut HostRule> {
        self.host.as_mut()?.rule.as_mut()
    }

    /// A new activation number, never zero.
    fn mint(&mut self) -> Option<Act> {
        let side = self.host.as_mut()?;
        loop {
            side.minted = side.minted.wrapping_add(1);
            if let Some(act) = Act::new(mix(side.seed ^ mix(side.minted))) {
                return Some(act);
            }
        }
    }

    pub(super) fn host_ready(&mut self, line: LineId, me: DeviceId, now_ms: u64) {
        if let Some(rule) = self.host_rule_mut() {
            rule.named(me);
            rule.heard(Heard::Ready(line), now_ms);
        }
        self.sync_selection();
    }

    pub(super) fn host_closed(&mut self, line: LineId, now_ms: u64) {
        if let Some(rule) = self.host_rule_mut() {
            rule.heard(Heard::Closed(line), now_ms);
        }
        self.sync_selection();
    }

    /// What the line hands up (C21): words with the claim record, the record between words,
    /// and "unsupported". Ready and the close come through [`LiveDevice::ready`] and
    /// [`LiveDevice::close`].
    pub fn host_heard(&mut self, heard: Heard, now_ms: u64) {
        if let Some(rule) = self.host_rule_mut() {
            rule.heard(heard, now_ms);
        }
        self.sync_selection();
    }

    /// The state to hand the line now, if it changed (4.2). Hand it over every time.
    pub fn host_report(&mut self, now_ms: u64) -> Option<State> {
        self.host_rule_mut()?.report(now_ms)
    }

    /// The state to hand the line just before closing it on purpose.
    pub fn host_leaving(&self) -> Option<State> {
        Some(self.host_rule()?.leaving())
    }

    /// A person's act here that starts sound or different music (4.1): a press, a tapped song,
    /// the offer taken (`deliberate`), Play in the car. `started_ms` is the press, on the clock
    /// that counts through sleep. The activation is for the writer's fence.
    ///
    /// Made while the player is sounding (as core last heard), the new activation is sounding
    /// from the start, and is reported so (round 3, MUST 2): the app tells core
    /// `host_sounding(false)` if the player stopped sounding for it.
    pub fn activated(&mut self, deliberate: bool, paused: bool, started_ms: u64) -> Option<Act> {
        let act = self.mint()?;
        let sounding = self.host_rule()?.state().sounding;
        let rule = self.host_rule_mut()?;
        rule.activate(act, started_ms, deliberate, paused);
        if sounding && !paused {
            rule.sounding(true);
        }
        self.host_clear_trouble();
        // Its own start: this device is shown from now (C26).
        self.sync_selection();
        Some(act)
    }

    /// An activation core made while the player's facts say it is sounding its queue is
    /// sounding from the start (round 3, MUST 2: a Jump with no gap in sound).
    pub(super) fn sounding_if_player_is(&mut self, facts: LiveFacts) {
        if facts.playing && facts.sounding_queue == Some(facts.queue_number)
            && let Some(rule) = self.host_rule_mut()
        {
            rule.sounding(true);
        }
    }

    /// The player confirms sound, or has lost it.
    pub fn host_sounding(&mut self, sounding: bool) {
        let act = self.host_rule().and_then(|rule| rule.act());
        if let Some(rule) = self.host_rule_mut() {
            rule.sounding(sounding);
        }
        // A move that reached sound has arrived.
        if sounding && let Some(side) = self.host.as_mut() && side.arriving.is_some_and(|(arriving, ..)| Some(arriving) == act) {
            side.arriving = None;
        }
        self.sync_selection();
    }

    /// The line client's status (`LineEffect::Show`), handed on by the app: a server with
    /// device linking switched off (`LineStatus::Unsupported`) is said in Settings (C25, X6
    /// fault 6).
    pub fn host_line_status(&mut self, status: crate::nexus::client::LineStatus) {
        if let Some(side) = self.host.as_mut() {
            side.line_status = Some(status);
            // PH1: linking switched off (here, or at the server): the music left here is
            // forgotten.
            if matches!(status, crate::nexus::client::LineStatus::Unsupported | crate::nexus::client::LineStatus::Disabled)
                && let Some(rule) = side.rule.as_mut()
            {
                rule.forget_left();
            }
        }
    }

    /// The app closes its line on purpose (quit, sign-out): the state to hand the line, saying
    /// `leaving`; the line writes it, bounded, then closes. Safe to call twice.
    pub fn host_leave(&mut self) -> Option<State> {
        Some(self.host_rule_mut()?.leave())
    }

    /// The person took the offer (4.6): a deliberate start here, the words go, and what to
    /// play ([`OfferPlay`]). None when no offer is shown.
    pub fn host_take_offer(&mut self, now_ms: u64) -> Option<OfferTaken> {
        let side = self.host.as_ref()?;
        if !side.rule.as_ref().is_some_and(|rule| rule.offer()) {
            return None;
        }
        // Besides the start the words are about, the one still out, and those waiting behind it,
        // which go unsent as this device starts.
        let (host, press) = side.trouble.borrow().as_ref().map(|shown| (shown.notice.host, shown.press))?;
        let peer = self.session.as_ref().and_then(|session| session.peers.values().find(|peer| peer.device == host));
        let out = peer.and_then(|peer| peer.outgoing.as_ref()).filter(|sent| sent.starts).map(|sent| sent.id.nonce);
        let waiting = peer.into_iter().flat_map(|peer| &peer.pressed).filter(|press| press.action.starts()).map(|press| press.nonce);
        self.press_outcomes.offer_taken = out.into_iter().chain(waiting).chain([press]).collect();
        let shown = side.trouble.borrow().clone()?;
        // (Before the start: this device is shown from then, and the host's queue let go.)
        let play = self.offer_play(&shown);
        let act = self.activated(true, false, now_ms)?;
        Some(OfferTaken { act, play })
    }

    /// What the offer of `shown` plays here: a list of the library as it was tapped, else the
    /// host's queue as it is on the screen.
    fn offer_play(&self, shown: &PressNotice) -> Option<OfferPlay> {
        let adopt = match &shown.tapped {
            Some(Tapped::List(adopt)) => adopt.clone(),
            Some(Tapped::Queued { at, id }) => self.kept_queue(shown.notice.host, Some((*at, id)))?,
            None => self.kept_queue(shown.notice.host, None)?,
        };
        Some(OfferPlay { songs: adopt.songs, index: adopt.index, queued: adopt.queued, position: adopt.position, context: adopt.context, any_start: adopt.any_start })
    }

    /// `host`'s queue as last heard here, which is what the screen shows: from the song playing
    /// there and the place last heard in it, or from the start of the song tapped (`from`: its
    /// place among those to come, and its ID). Songs queued by hand stay next, after the song it
    /// starts with, as they do when that song is tapped on the host itself (L28s). It ends where a
    /// Full does: 200 songs to come, or fewer. A song tapped that the kept queue no longer has is
    /// played alone, never another one in its place. None: nothing was heard of the queue, or
    /// nothing is in it.
    fn kept_queue(&self, host: DeviceId, from: Option<(u64, &String)>) -> Option<Adopt> {
        let kept = self.selection.as_ref().filter(|selection| selection.device == host)
            .and_then(|selection| selection.last_view.as_ref()).map(|view| &view.player.full);
        let alone = |id: &String| Adopt::fitted(std::slice::from_ref(id), 0, 0, 0.0, "").map(|(adopt, _)| adopt);
        let Some(kept) = kept else { return from.and_then(|(_, id)| alone(id)) };
        let now = kept.now.as_slice();
        let songs: Vec<_> = now.iter().chain(&kept.queue).collect();
        let (start, position) = match from {
            None if now.is_empty() => return None,
            None => (0, kept.position),
            Some((at, id)) => {
                let shown = usize::try_from(at).ok().and_then(|at| at.checked_add(now.len()))
                    .filter(|at| songs.get(*at).is_some_and(|song| song.id == *id));
                match shown.or_else(|| songs.iter().position(|song| song.id == *id)) {
                    Some(start) => (start, 0.0),
                    None => return alone(id),
                }
            }
        };
        let by_hand = now.len()..now.len() + kept.queue.iter().take_while(|song| song.queued).count();
        let after = (start + 1).max(by_hand.end)..songs.len();
        let next: Vec<usize> = by_hand.filter(|at| *at != start).collect();
        let queued = next.len();
        let ids: Vec<String> = std::iter::once(start).chain(next).chain(after).map(|at| songs[at].id.clone()).collect();
        Adopt::fitted(&ids, 0, queued, position, &kept.context).map(|(adopt, _)| adopt)
    }

    /// The stopping rule, asked without acting (4.4): the activation the word has stopped.
    ///
    /// The stop returned is handed to the player: from now its activation is not claimed, and
    /// `host_stopped(act, true)` commits it whatever arrives meanwhile (round 3, MUST 1). Asked
    /// again before it finishes, it gives the same stop.
    pub fn host_stop_due(&self, latest_claim: LatestClaim<'_>) -> Option<Stop> {
        let rule = self.host_rule()?;
        if let Some(stop) = rule.stopping() {
            return Some(stop);
        }
        let stop = rule.due(latest_claim)?;
        rule.hand_stop(stop);
        Some(stop)
    }

    /// The app says whether its player has stopped the activation `host_stop_due` named (the
    /// lead's ask of 1 Dec, review MUST 3): only then is the stop committed (retired,
    /// reported); otherwise it stays due for the next turn.
    pub fn host_stopped(&mut self, act: Act, stopped: bool, latest_claim: LatestClaim<'_>) -> Option<(Stop, Vec<LiveEffect>)> {
        if !stopped {
            // Declined: the claim resumes; the stop is handed again on a later turn.
            self.host_rule_mut()?.stop_declined(act);
            self.sync_selection();
            return None;
        }
        // A stop not handed through `host_stop_due` is handed now, if it is due.
        if self.host_rule()?.stopping().is_none() {
            self.host_stop_due(latest_claim)?;
        }
        let stop = self.host_rule_mut()?.stop_finished(act)?;
        self.sync_selection();
        let said = stop.lost.then(|| self.say_moved_elsewhere());
        Some((stop, said.into_iter().collect()))
    }

    /// One-host mode, on the poll: a move taken here that has not sounded by its deadline
    /// gives up: the player's intent ends, the activation is cleared and reported, and the
    /// device says so.
    pub(super) fn host_move_deadline(&mut self, turn: &mut LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        let Some((act, from, until)) = self.host.as_ref().and_then(|side| side.arriving) else { return };
        if turn.now_ms < until {
            return;
        }
        if self.host_rule().and_then(|rule| rule.act()) != Some(act) {
            if let Some(side) = self.host.as_mut() {
                side.arriving = None;
            }
            return;
        }
        // As with a stop: given up only once the player has stopped. The give-up is handed to
        // the player once; a declined one is tried again after a short wait, and one the player
        // is still finishing is looked at again then, never at the past deadline (LATER 5).
        let sent = self.host.as_ref().is_some_and(|side| side.arriving_stop_sent);
        if !sent {
            let carried = turn.player.carry_out(&Command::Moved, &Ready::Nothing, Who::Nobody);
            if carried == Carried::Changed {
                self.rule.moved();
            }
            if let Some(side) = self.host.as_mut() {
                side.arriving_stop_sent = carried != Carried::Refused;
            }
        }
        if turn.player.facts().playing {
            let again = turn.now_ms.saturating_add(STOP_RETRY_MS);
            if let Some(side) = self.host.as_mut() {
                side.arriving = Some((act, from, again));
            }
            return;
        }
        if let Some(side) = self.host.as_mut() {
            side.arriving = None;
            side.arriving_stop_sent = false;
        }
        if let Some(rule) = self.host_rule_mut() {
            rule.ended();
        }
        self.sync_selection();
        let name = from.and_then(|device| self.host.as_ref().and_then(|side| side.names.get(&device).cloned())).unwrap_or_default();
        out.push(self.say_move(words::did_not_start_here(&name, self.here), from, &name, Some(crate::link::notice::Reason::here("did-not-start"))));
    }

    /// When the move under way here must have sounded.
    pub(super) fn host_arriving_deadline(&self) -> Option<u64> {
        self.host.as_ref()?.arriving.map(|(_, _, until)| until)
    }

    /// The person paused here.
    pub fn host_paused(&mut self) {
        if let Some(rule) = self.host_rule_mut() {
            rule.paused();
        }
        self.sync_selection();
    }

    /// The player has nothing now.
    pub fn host_ended(&mut self) {
        if let Some(rule) = self.host_rule_mut() {
            rule.ended();
        }
        self.sync_selection();
    }

    /// The car connected, or disconnected (4.9).
    pub fn host_car(&mut self, connected: bool, now_ms: u64) {
        if let Some(rule) = self.host_rule_mut() {
            rule.car(connected, now_ms);
        }
        self.sync_selection();
    }

    pub fn host_tick(&mut self, now_ms: u64) {
        if let Some(rule) = self.host_rule_mut() {
            rule.tick(now_ms);
        }
        self.sync_selection();
    }

    pub fn host_deadline(&self) -> Option<u64> {
        let retry = self.host.as_ref()?.stop_retry_at.get();
        [self.host_rule()?.next_deadline(), retry].into_iter().flatten().min()
    }

    /// The player's turn (4.4): if the word has stopped the activation playing now, its
    /// intent to play ends here, as nobody's choice, and the stop is returned: the app fences
    /// its saved-queue writer for that activation, and only then writes "handed on" to disk.
    /// `latest_claim` is the line client's record ([`nexus_latest_claim`]), read now. A
    /// deliberate start pressed here that lost (a stale take) says "Playback has moved to
    /// another device." (4.7); a start the word had named the host, or one carried out for
    /// another device, says nothing when it is stopped (C56).
    /// The stop is committed (retired, reported) only once the player's intent has ended; a
    /// stop the player declines stays due and is tried again on the next turn (review MUST 3).
    ///
    /// The stop is handed to the player once; while the player finishes it (an asynchronous
    /// stop) it is not sent again, and a declined stop is tried again after `STOP_RETRY_MS`
    /// (round 3, LATER 5).
    pub fn host_turn(&mut self, turn: &mut LiveTurn<'_>, latest_claim: LatestClaim<'_>) -> Option<(Stop, Vec<LiveEffect>)> {
        if self.host.as_ref()?.stop_retry_at.get().is_some_and(|at| turn.now_ms < at) {
            return None;
        }
        let due = self.host_stop_due(latest_claim)?;
        // Stopped: the host the word names is shown from now (C26).
        self.sync_selection();
        let side = self.host.as_ref()?;
        if side.stop_sent.get() != Some(due.act) {
            side.stop_sent.set(Some(due.act));
            let carried = turn.player.carry_out(&Command::Moved, &Ready::Nothing, Who::Nobody);
            if carried == Carried::Changed {
                self.rule.moved();
            }
            if carried == Carried::Refused {
                if let Some(side) = self.host.as_ref() {
                    side.stop_sent.set(None);
                    side.stop_retry_at.set(Some(turn.now_ms.saturating_add(STOP_RETRY_MS)));
                }
                return self.host_stopped(due.act, false, latest_claim);
            }
        }
        if turn.player.facts().playing {
            // Still stopping: finished on a later turn.
            return None;
        }
        if let Some(side) = self.host.as_ref() {
            side.stop_sent.set(None);
            side.stop_retry_at.set(None);
        }
        self.host_stopped(due.act, true, latest_claim)
    }

    /// The writer's fence: this activation was stopped by the word.
    pub fn host_retired(&self, act: Act) -> bool {
        self.host_rule().is_some_and(|rule| rule.retired(act))
    }

    /// In one-host mode the selection is the host the rule shows: never set by a tap.
    pub(super) fn sync_selection(&mut self) {
        // A move to a row has arrived once the word names that row's device the host.
        if let (Some(side), Some(rule)) = (self.host.as_ref(), self.host.as_ref().and_then(|side| side.rule.as_ref()))
            && let Authority::Host { device, .. } = rule.authority()
            && side.moving_to.get().is_some_and(|(moving, ..)| moving == device)
        {
            side.moving_to.set(None);
        }
        let seen: Vec<(DeviceId, String)> = self.session.iter()
            .flat_map(|session| session.peers.values().map(|peer| (peer.device, peer.name.clone()))).collect();
        if let Some(side) = self.host.as_mut() {
            side.names.extend(seen);
        }
        let Some(rule) = self.host_rule() else { return };
        let wanted = match rule.shown() {
            Shown::There { device, .. } | Shown::Held { device } => Some(device),
            Shown::Nobody | Shown::Here => None,
        };
        // F16: a bounded take waiting for the old host ends with words for what became of it
        // (refused, with them, on the next poll: nothing can be said from here).
        let end = match rule.shown() {
            Shown::Here => TakeEnd::HostHere,
            Shown::There { .. } | Shown::Held { .. } => TakeEnd::Elsewhere,
            Shown::Nobody => TakeEnd::NoHost,
        };
        let found = wanted.and_then(|device| {
            let session = self.session.as_ref()?;
            let peer = session.peers.values().find(|peer| peer.device == device)?;
            Some((session.line, device, peer.name.clone(), peer.state.as_ref().and_then(|heard| heard.view.clone())))
        });
        // The host shown has changed: its words under the controls go (W20 walk 3).
        if self.selection.as_ref().map(|selection| selection.device) != wanted
            && let Some(side) = self.host.as_ref()
        {
            *side.trouble.borrow_mut() = None;
        }
        // The host shown has changed: what waited for the old one is not sent to it; a start
        // among it is resolved under its own press (found by the harness, seed 754).
        if let Some(old) = self.selection.as_ref().map(|selection| selection.device).filter(|old| wanted != Some(*old))
            && let Some(session) = &mut self.session
            && let Some((&place, peer)) = session.peers.iter_mut().find(|(_, peer)| peer.device == old)
        {
            let target = LivePeer { line: session.line, place, device: old };
            Self::drop_waiting_for(peer, None, Reply::Refused, &mut self.press_outcomes, target, PressRefusalReason::SelectionChanged, end);
            self.resolve_dropped();
        }
        match found {
            Some((line, device, name, _)) if self.selection.as_ref().is_some_and(|selection| selection.device == device) => {
                if let Some(selection) = self.selection.as_mut() {
                    selection.line = line;
                    selection.name = name;
                    selection.lost_ms = None;
                }
            }
            Some((line, device, name, last_view)) => {
                self.selection = Some(Selection { line, device, name, lost_ms: None, last_view });
                // Refresh when the selected host changes, using the same spacing and
                // command guards as a refresh owed after an answer.
                if let Some(peer) = self.selected_peer().and_then(|peer| self.peer_mut(peer)) {
                    peer.look_owed.get_or_insert(LookOwed::Selection);
                }
            }
            // Held, and the host has gone from the roster: its name and last player view are
            // kept for the held time (Part 3), as a view to show, not a peer to press.
            None if wanted.is_some_and(|device| self.selection.as_ref().is_some_and(|selection| selection.device == device)) => {}
            None => self.selection = None,
        }
        // PH1: a take of left music waits only while that music is still left here; ended as
        // a take waiting for a host is when the music goes elsewhere. Only that take: any other
        // ends as it always did.
        let left = self.host_rule().and_then(HostRule::left_by);
        let left_end = self.host_rule().map(Self::left_take_end);
        let left_take = self.host.as_ref().and_then(|side| side.left_take);
        let selected = self.selected_peer();
        if let (Some(end), Some(take), Some(session)) = (left_end, left_take, self.session.as_mut()) {
            let line = session.line;
            for (place, peer) in &mut session.peers {
                let target = LivePeer { line, place: *place, device: peer.device };
                if Some(target) != selected && Some(peer.device) != left {
                    peer.end_take(target, take, end, &mut self.press_outcomes);
                }
            }
        }
        self.release_unselected();
    }

    /// The fence at admission and at the final apply (4.5). `Ok` in steer mode.
    pub(super) fn host_admit(&self, command: &Command, from: DeviceId) -> Result<(), Why> {
        if !self.one_host_mode() {
            return Ok(());
        }
        match self.host_rule() {
            Some(rule) => rule.admits(asked(command, from)).map_err(|_| Why::NotHost),
            None => Err(Why::NotHost),
        }
    }

    /// The command as the app's lookup and player see it: `play_this` is loaded and played as
    /// `adopt` is, and `start` is a Play. A paused `adopt` stays itself: the player holds it.
    pub(super) fn for_the_player(command: &Command) -> Command {
        match command {
            Command::PlayThis(adopt) => Command::Adopt(adopt.clone()),
            Command::Start => Command::Play,
            other => other.clone(),
        }
    }

    /// The command as the app's lookup sees it (the songs to find are an `adopt`'s).
    pub(super) fn for_the_lookup(command: &Command) -> Command {
        match command {
            Command::PlayThis(adopt) | Command::AdoptPaused(adopt) => Command::Adopt(adopt.clone()),
            other => Self::for_the_player(other),
        }
    }

    /// A command carried out here that starts sound or different music makes an activation,
    /// timed from when this device began to carry it out (4.5).
    ///
    /// Any other admitted command that takes the player from paused to playing (a Jump to a
    /// song) is a start too; Next, Previous and a seek are not, nor is the player's own advance
    /// (review MUST 4).
    pub(super) fn carried_activation(&mut self, command: &Command, was_playing: bool, now_playing: bool, admitted_ms: u64, from: DeviceId, now_ms: u64) {
        let (deliberate, paused) = match command {
            Command::Play if !was_playing => (false, false),
            Command::PlayThis(_) => (false, false),
            Command::Start if !was_playing => (true, false),
            Command::Adopt(_) => (true, false),
            Command::AdoptPaused(_) => (true, true),
            // A Jump to a song is the person choosing different music (4.1), playing, paused or
            // stalled before (found by the harness, seed 2852; put to the lead).
            Command::Jump { .. } if now_playing => (false, false),
            Command::Next | Command::Previous | Command::Seek { .. } => return,
            _ if !was_playing && now_playing => (false, false),
            _ => return,
        };
        if let Some(act) = self.mint()
            && let Some(rule) = self.host_rule_mut()
        {
            // Carried out for another device: if it loses, nobody here asked (C56).
            rule.activate_carried(act, admitted_ms, deliberate, paused);
            // A press for the host may be an old one, read on waking (L28). A move is not: it
            // is made while the word names the giver, whose words go on coming.
            if !matches!(command, Command::Adopt(_) | Command::AdoptPaused(_)) {
                rule.gives_way();
            }
            // An `adopt` carried out is a move taken here: it must sound by its deadline.
            if matches!(command, Command::Adopt(_)) && let Some(side) = self.host.as_mut() {
                // The sound is due 20 s after the loading began.
                side.arriving = Some((act, Some(from), now_ms.saturating_add(START_MS)));
                side.arriving_stop_sent = false;
            }
        }
        self.sync_selection();
    }

    /// A take ("This phone") loaded here: a deliberate start, its age from the press (4.7). Its
    /// twenty seconds to sound run from the load, as a give's do (LATER 4); the load itself
    /// comes within the thirty seconds of the whole move from the press (`finish_pull`).
    pub(super) fn took(&mut self, paused: bool, pressed_ms: u64, from: DeviceId, loaded_ms: u64) {
        if let Some(act) = self.mint()
            && let Some(rule) = self.host_rule_mut()
        {
            rule.activate(act, pressed_ms, true, paused);
            if !paused && let Some(side) = self.host.as_mut() {
                side.arriving = Some((act, Some(from), loaded_ms.saturating_add(START_MS)));
                side.arriving_stop_sent = false;
            }
        }
        self.sync_selection();
    }

    /// What a follower's press sent to the host came to (4.6), for the line under the
    /// controls. `starts`: Play, or a tapped song or list. Steer mode: nothing.
    /// Only the person's newest press is resolved on screen; a resolution that is not a
    /// trouble removes the words only if they were this press's.
    pub(super) fn resolved_press(&self, press: Nonce, host: DeviceId, reply: Reply, starts: bool, tapped: Option<Tapped>) {
        let Some(side) = self.host.as_ref() else { return };
        // "Isn't answering" is said once for a press: at five seconds, or when the press's own
        // time limit ends, whichever comes first (C36). Its words then end after TROUBLE_MS.
        if reply == Reply::NoAnswer && self.press_outcomes.told_no_answer(press) {
            return;
        }
        if reply != Reply::Done && side.moving_to.get().is_some_and(|(_, moving, _)| moving == press) {
            side.moving_to.set(None);
        }
        // Its offer was taken: neither the words nor the offer come back.
        if reply != Reply::Done && self.press_outcomes.offer_taken.contains(&press) {
            return;
        }
        // Any later press of the person's that succeeds clears older words (W20 walk 3).
        if reply == Reply::Done && side.newest_any.get() == Some(press) {
            let mut trouble = side.trouble.borrow_mut();
            if trouble.as_ref().is_some_and(|shown| shown.press != press) {
                *trouble = None;
            }
        }
        // A start that did not get through, on a device whose own take is under way, or (a plain
        // Play or Jump) on a device that is now the host and sounding: the words would name a
        // host it has replaced and the offer would duplicate its music (LATER 7). Nothing is
        // said. A tapped song keeps its words and its offer (it is different music), and so
        // does a host holding paused music (the offer is the person's way to play).
        let duplicate = !matches!(tapped, Some(Tapped::List(_)))
            && side.rule.as_ref().is_some_and(|rule| rule.shown() == Shown::Here && rule.state().sounding);
        if starts && reply != Reply::Done && (duplicate || self.take_under_way()) {
            return;
        }
        let newest = if starts { side.newest_press.get() } else { side.newest_any.get() };
        if newest != Some(press) {
            return;
        }
        if !starts && side.trouble.borrow().as_ref().is_some_and(|shown| shown.press != press) {
            return;
        }
        match side.rule.as_ref().and_then(|rule| rule.resolve(host, reply, starts)) {
            Some(notice) => {
                // Told: only where the words are actually set (review MUST 2).
                if reply == Reply::NoAnswer {
                    self.press_outcomes.tell_no_answer(press);
                }
                *side.trouble.borrow_mut() = Some(PressNotice { press, notice, words: None, tapped, since_ms: None });
                self.offer_kept_tap(press);
            }
            None => {
                let mut trouble = side.trouble.borrow_mut();
                if trouble.as_ref().is_some_and(|shown| shown.press == press) {
                    *trouble = None;
                }
            }
        }
    }

    /// A start that could not even be queued for the host (no host reachable, a view of
    /// another device): resolved under its own press at once.
    pub(super) fn unsendable(&self, press: Nonce, reply: Reply, starts: bool, tapped: Option<Tapped>) {
        if !starts || !self.one_host_mode() {
            return;
        }
        let host = self.host_rule().and_then(|rule| match rule.authority() {
            Authority::Host { device, .. } => Some(device),
            _ => None,
        }).or_else(|| self.selection.as_ref().map(|selection| selection.device));
        if let Some(host) = host {
            self.note_press(press, true);
            self.resolved_press(press, host, reply, true, tapped);
        }
    }

    /// A paused host that says it cannot be started from elsewhere: the words and the offer at
    /// once, and nothing is sent (3.1).
    pub(super) fn host_cannot_start(&self, target: LivePeer, press: Nonce, tapped: Option<Tapped>, now_ms: u64) -> bool {
        let (Some(side), Some(rule)) = (self.host.as_ref(), self.host_rule()) else { return false };
        let Some(heard) = self.peer(target).and_then(|peer| peer.state.as_ref()).filter(|heard| heard.fresh(now_ms)) else { return false };
        let Some(notice) = rule.before_start(target.device, heard.state.can_start.unwrap_or(true), heard.state.playing) else { return false };
        side.newest_press.set(Some(press));
        let words = self.peer(target).filter(|_| self.here == Here::Pc).map(|peer| {
            if peer.kind == DeviceKind::Phone {
                words::phone_play_refused(&peer.name)
            } else {
                format!("{} can't be started from here. Open Nexus Music there and try again.", peer.name)
            }
        });
        // A song named here goes first; a plain Play keeps the one already offered in place of
        // this host.
        let kept = side.trouble.borrow().as_ref().filter(|shown| shown.notice.host == notice.host).and_then(|shown| shown.tapped.clone());
        *side.trouble.borrow_mut() = Some(PressNotice { press, notice, words, tapped: tapped.or(kept), since_ms: None });
        true
    }

    /// This device is taking the music from the host: its press waits, its queue is asked for,
    /// or it is loading.
    pub fn take_under_way(&self) -> bool {
        self.pull.is_some() || self.session.as_ref().is_some_and(|session| session.peers.values().any(|peer|
            peer.look.as_ref().is_some_and(|sent| matches!(sent.purpose, Purpose::Pull { .. }))
                || peer.pressed.iter().any(|press| matches!(press.action, PressAction::PlayHere { .. }))))
    }

    /// Use the correlated refusal in place of the generic words, keeping the same offer.
    pub(super) fn explain_host_refusal(&self, nonce: Nonce, words: &str) -> bool {
        let Some(side) = &self.host else { return false };
        let mut trouble = side.trouble.borrow_mut();
        let Some(shown) = trouble.as_mut().filter(|shown| shown.press == nonce) else { return false };
        shown.words = Some(words.to_owned());
        true
    }

    /// A press towards the host was made: it is the newest.
    pub(super) fn note_press(&self, press: Nonce, starts: bool) {
        if let Some(side) = self.host.as_ref() {
            side.newest_any.set(Some(press));
            if starts {
                let standing = side.trouble.borrow().clone().filter(|shown| shown.tapped.is_some());
                *side.kept_tap.borrow_mut() = standing.map(|shown| (press, shown));
                side.newest_press.set(Some(press));
            }
        }
    }

    /// A song tapped for `target` while words and their offer stand for it is what the offer
    /// plays from now: the person wants the one tapped last. (Its own words come only when it
    /// is five seconds old.) A press that names no song leaves the offer as it is.
    pub(super) fn offer_last_tapped(&self, target: LivePeer) {
        let tapped = self.peer(target).and_then(|peer| peer.pressed.back()).and_then(|press| press.action.tapped());
        if tapped.is_some() && let Some(side) = self.host.as_ref()
            && let Some(shown) = side.trouble.borrow_mut().as_mut().filter(|shown| shown.notice.host == target.device)
        {
            shown.tapped = tapped;
        }
    }

    /// The words are now `press`'s own. If it names no song (a plain Play), its offer keeps the
    /// one tapped before it: the one offered as it was pressed, or a tap still waiting or out,
    /// which has had no words. The person pressed Play because that song did not start.
    fn offer_kept_tap(&self, press: Nonce) {
        let Some(side) = self.host.as_ref() else { return };
        let mut trouble = side.trouble.borrow_mut();
        let Some(shown) = trouble.as_mut().filter(|shown| shown.press == press && shown.tapped.is_none()) else { return };
        let host = shown.notice.host;
        let kept = side.kept_tap.borrow().as_ref().filter(|(kept, before)| *kept == press && before.notice.host == host)
            .and_then(|(_, before)| before.tapped.clone());
        shown.tapped = kept.or_else(|| {
            let peer = self.session.as_ref()?.peers.values().find(|peer| peer.device == host)?;
            peer.pressed.iter().rev().find_map(|earlier| earlier.action.tapped())
                .or_else(|| peer.outgoing.as_ref().and_then(|sent| sent.tapped.clone()))
        });
    }

    /// Starts dropped unsent are resolved under their own press (review MUST 5).
    pub(super) fn resolve_dropped(&mut self) {
        let Some(session) = self.session.as_mut() else { return };
        let dropped: Vec<_> = session.peers.values_mut()
            .flat_map(|peer| { let device = peer.device; peer.unresolved.drain(..).map(move |(n, r, t)| (device, n, r, t)) })
            .collect();
        for (device, nonce, reply, tapped) in dropped {
            self.resolved_press(nonce, device, reply, true, tapped);
        }
    }

    /// The press the words under the controls belong to, if any.
    pub fn host_trouble_press(&self) -> Option<Nonce> {
        self.host.as_ref()?.trouble.borrow().as_ref().map(|shown| shown.press)
    }

    /// The person took the offer, or the words were seen: they go.
    pub fn host_clear_trouble(&self) {
        if let Some(side) = self.host.as_ref() {
            *side.trouble.borrow_mut() = None;
        }
    }

    /// "Isn't answering" is still to be said for this press: its words are not showing and
    /// it has not been said for it (once a press, C36).
    pub(super) fn no_answer_due(&self, press: Nonce) -> bool {
        let Some(side) = self.host.as_ref() else { return false };
        // Only the newest start's words are ever shown; an older press is never due.
        side.newest_press.get() == Some(press)
            && !self.press_outcomes.told_no_answer(press)
            && side.trouble.borrow().as_ref().is_none_or(|shown| shown.press != press)
    }

    /// The five seconds of "isn't answering" (4.6): when the next one is due.
    pub(super) fn host_answer_deadline(&self) -> Option<u64> {
        let session = self.session.as_ref().filter(|_| self.one_host_mode())?;
        let sent = session.peers.values()
            .filter_map(|peer| peer.outgoing.as_ref())
            .filter(|sent| sent.starts && self.no_answer_due(sent.id.nonce))
            .map(|sent| sent.pressed_ms.saturating_add(NO_ANSWER_MS));
        let waiting = session.peers.values()
            .flat_map(|peer| peer.pressed.iter())
            .filter(|press| press.action.starts() && self.no_answer_due(press.nonce))
            .map(|press| press.pressed_ms.saturating_add(NO_ANSWER_MS));
        let words = self.host.as_ref().and_then(|side| side.trouble.borrow().as_ref().and_then(|shown| shown.since_ms))
            .map(|since| since.saturating_add(TROUBLE_MS));
        // While a take is under way nothing would be said (LATER 7): no deadline, rather than
        // one left in the past; the take's own deadlines wake the device.
        let quiet = self.take_under_way();
        sent.chain(waiting).filter(|_| !quiet).chain(words).min()
    }

    /// One-host mode, on the poll: a press that starts music, sent to the host and not
    /// answered in five seconds, says the host isn't answering; the press stays out until its
    /// time limit, and a late answer replaces the words (4.6).
    pub(super) fn host_poll(&self, now_ms: u64) {
        // Words under the controls go fifteen seconds after they appeared.
        if let Some(side) = self.host.as_ref() {
            let mut trouble = side.trouble.borrow_mut();
            match trouble.as_mut().map(|shown| *shown.since_ms.get_or_insert(now_ms)) {
                Some(since) if now_ms >= since.saturating_add(TROUBLE_MS) => *trouble = None,
                _ => {}
            }
        }
        let Some(session) = self.session.as_ref().filter(|_| self.one_host_mode()) else { return };
        for peer in session.peers.values() {
            // Five seconds from the press (LATER 6), sent or still waiting behind a busy host.
            if let Some(sent) = peer.outgoing.as_ref().filter(|sent| sent.starts && now_ms >= sent.pressed_ms.saturating_add(NO_ANSWER_MS))
                && self.no_answer_due(sent.id.nonce)
            {
                self.resolved_press(sent.id.nonce, sent.id.peer.device, Reply::NoAnswer, true, sent.tapped.clone());
            }
            // A Play that waits for the host's Full (`is_guarded_transport`) is one of them.
            for press in peer.pressed.iter().filter(|press| press.action.starts()
                && now_ms >= press.pressed_ms.saturating_add(NO_ANSWER_MS)) {
                if self.no_answer_due(press.nonce) {
                    self.resolved_press(press.nonce, peer.device, Reply::NoAnswer, true, press.action.tapped());
                }
            }
        }
    }

    /// The final apply in one-host mode: the player carries the command out; one that starts
    /// sound or different music makes an activation here; the answer is `done` (4.5).
    pub(super) fn finish_one_host(&mut self, work: Work, carrying: crate::link::rule::Carrying, facts: LiveFacts,
        library: &dyn Library, found: &[String], turn: &mut LiveTurn<'_>) -> Vec<LiveEffect>
    {
        let mut out = Vec::new();
        let id = work.id;
        let Some(ready) = prepare(&work.command, library, found, turn.player) else {
            self.rule.carried(carrying, false, None);
            // An empty player has nothing a `start` could play: its own answer (Part 3).
            let why = if work.command == Command::Start && !turn.player.has_song() { Why::Empty } else { Why::Cannot };
            self.reply(id, LiveAnswer::Refused(why), &mut out);
            return out;
        };
        if !self.still_pending(id, turn) {
            self.rule.carried(carrying, false, None);
            return out;
        }
        // A start at a paused player that may not be started from elsewhere (4.8) is refused,
        // whatever else it accepts.
        let starts_paused = !facts.playing && matches!(work.command, Command::Play | Command::PlayThis(_) | Command::Start | Command::Jump { .. });
        if starts_paused && !turn.player.can_start() {
            self.rule.carried(carrying, false, None);
            self.reply(id, LiveAnswer::Refused(Why::Cannot), &mut out);
            return out;
        }
        let loads = matches!(work.command, Command::Adopt(_) | Command::AdoptPaused(_) | Command::PlayThis(_));
        let carried = turn.player.carry_out(&Self::for_the_player(&work.command), &ready, work.command.chosen_by());
        let changed = if loads { turn.player.facts().queue_number != facts.queue_number } else { carried == Carried::Changed };
        self.rule.carried(carrying, changed, None);
        if changed {
            let now_playing = turn.player.facts().playing;
            self.carried_activation(&work.command, facts.playing, now_playing, work.admitted_ms, id.peer.device, turn.now_ms);
            self.sounding_if_player_is(turn.player.facts());
        }
        let answer = match (carried, ready) {
            _ if loads && !changed => LiveAnswer::Refused(Why::Cannot),
            (Carried::Changed, Ready::Songs(songs)) => LiveAnswer::Added(songs.len()),
            (Carried::Changed, _) => LiveAnswer::Done,
            (Carried::AlreadySo, _) => LiveAnswer::AlreadySo,
            (Carried::Refused, _) => LiveAnswer::Refused(Why::Cannot),
        };
        self.reply_with_state(id, answer, turn, &mut out);
        out
    }

    /// A tap on another device's row in the list (3.1, 4.7), stage A: with nobody the host,
    /// `start` there; with this device the host, give it the music (`adopt`, paused if it is).
    pub fn pick(&mut self, target: LivePeer, nonce: Nonce, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        if let Some(rule) = self.host_rule() {
            match rule.authority() {
                Authority::Nobody => return self.send_move(target, Command::Start, nonce, turn),
                Authority::Host { device, .. } if Some(device) == rule.me() => return self.one_host_give(target, nonce, turn),
                _ => {}
            }
        }
        self.refuse_press(Some(target), nonce, PressRefusalReason::RouteUnavailable);
        Vec::new()
    }

    /// The one-host give (4.7): `adopt` with this device's queue, `paused` if it is paused. No
    /// mark and no pause here: the judge's word, having seen the taker's claim, ends this
    /// device's sound.
    pub(super) fn one_host_give(&mut self, target: LivePeer, nonce: Nonce, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        if !self.host_rule().is_some_and(|rule| rule.may_give()) {
            self.refuse_press(Some(target), nonce, PressRefusalReason::RouteUnavailable);
            return Vec::new();
        }
        self.catch_up(turn);
        let facts = turn.player.facts();
        let handed = turn.player.handed();
        let name = self.peer(target).map(|peer| peer.name.clone()).unwrap_or_default();
        let Some((adopt, _)) = Adopt::fitted(&handed.songs, 0, handed.queued, handed.position, &handed.context) else {
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::InvalidInput, true);
            return vec![self.say_move(words::cannot_play_there(&name), Some(target.device), &name, Some(crate::link::notice::Reason::here("not-sendable")))];
        };
        let command = if facts.playing { Command::Adopt(adopt) } else { Command::AdoptPaused(adopt) };
        self.send_move(target, command, nonce, turn)
    }

    fn send_move(&mut self, target: LivePeer, command: Command, nonce: Nonce, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        let Some(name) = self.peer(target).map(|peer| peer.name.clone()) else {
            self.refuse_press(Some(target), nonce, PressRefusalReason::SelectionChanged);
            return Vec::new();
        };
        if !self.authorized(target, turn) {
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::SelectionChanged, true);
            return vec![self.say_move(words::gone(&name, self.here), Some(target.device), &name, Some(crate::link::notice::Reason::server("device-gone")))];
        }
        if let Some(theirs) = self.peer(target).and_then(|peer| peer.state.as_ref()).map(|heard| heard.state.speaks)
            && theirs != self.speaks()
        {
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::IncompatiblePeer, true);
            return vec![self.say_move(words::update_to_control(&name, theirs, self.here, true), Some(target.device), &name, Some(crate::link::notice::Reason::here("needs-update")))];
        }
        let Some(against) = self.peer(target).and_then(|peer| peer.state.as_ref()).map(|heard| heard.state.against) else {
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::ViewUnavailable, true);
            return vec![LiveEffect::Say(words::LOOKING_FOR_IT.into())];
        };
        let giving = matches!(command, Command::Adopt(_) | Command::AdoptPaused(_));
        let say = giving.then(|| LiveEffect::Say(words::moving(&name)));
        match self.stage(target, LiveAsk::Do { command, against }, nonce, Purpose::Command(name.clone()), turn) {
            Ok((_, send)) => {
                // This device's own music, given away: the stop the words then bring is its own
                // move, not a race lost (C62).
                if giving && let Some(rule) = self.host_rule_mut() {
                    rule.gave();
                }
                // The row shows a move under way until the word names it, the move is refused
                // or lost, or its time runs out (3.1).
                if let Some(side) = self.host.as_ref() {
                    side.moving_to.set(Some((target.device, nonce, turn.now_ms.saturating_add(MOVE_MS))));
                }
                send.into_iter().chain(say).collect()
            }
            Err(reason) => {
                self.record_press_refusal(Some(target), nonce, reason, true);
                self.wait_for_control(target, &name, turn)
            }
        }
    }

    /// What the apps read (3.1, 3.2): shown, the device line, the dim flag, the three groups
    /// of the list, the line for a press that did not get through, and the Settings line.
    pub fn host_view(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<HostView> {
        let rule = self.host_rule()?;
        let shown = rule.shown();
        // A device sounding its own start shows itself, as the host does (C26).
        let host = match rule.authority() {
            Authority::Host { device, .. } if Some(device) != rule.me() && shown != Shown::Here => Some(device),
            _ => None,
        };
        let name_of = |device: DeviceId| self.session.as_ref()
            .and_then(|session| session.peers.values().find(|peer| peer.device == device))
            .map(|peer| peer.name.clone())
            .or_else(|| self.host.as_ref().and_then(|side| side.names.get(&device).cloned()));
        let shown_host = match shown {
            Shown::There { device, .. } | Shown::Held { device } => Some(device),
            _ => None,
        };
        let host_name = shown_host.and_then(name_of);
        let may_pick = rule.may_pick();
        // PH1: music left here is offered as the host's is, at the top of the list.
        let left = self.left_heard(now_ms, authorized)
            .map(|(peer, state)| LeftMusic { peer, title: state.title.clone(), artist: state.artist.clone() });
        let nobody = matches!(rule.authority(), Authority::Nobody | Authority::Unknown) && shown != Shown::Here && left.is_none();
        let mut playing_on = None;
        let mut play_on = Vec::new();
        let mut not_here = Vec::new();
        // A server that does not judge: each device plays by itself, and no rows are offered.
        if let Some(session) = self.session.as_ref().filter(|_| rule.judging() != Judging::No) {
            for (place, peer) in &session.peers {
                let id = LivePeer { line: session.line, place: *place, device: peer.device };
                let live = authorized(id, now_ms);
                let fresh = peer.state.as_ref().filter(|heard| live && heard.fresh(now_ms));
                let same = fresh.is_some_and(|heard| heard.state.speaks == self.speaks());
                let update = fresh.filter(|_| !same)
                    .map_or_else(String::new, |heard| words::update_to_control(&peer.name, heard.state.speaks, self.here, false));
                let sound_about = peer.display.as_ref().filter(|display|
                    live && host == Some(peer.device) && fresh.is_none_or(|heard| !heard.state.busy
                        && player_order(display.against) >= player_order(heard.state.against)))
                    .and_then(|display| peer.sound_about(display.against, now_ms, &display.summary.title));
                let waiting = self.press_waiting(id, now_ms, authorized);
                let about = if waiting.show_words { waiting.words().to_owned() } else { sound_about.unwrap_or_else(|| fresh.map_or_else(String::new,
                    |heard| words::live_about(&heard.state, now_ms.saturating_sub(heard.since_ms) / 1_000))) };
                let moving = self.host.as_ref().and_then(|side| side.moving_to.get())
                    .is_some_and(|(device, _, until)| device == peer.device && now_ms < until);
                let row = HostRow { peer: id, name: peer.device_name.clone(), about, tappable: false, moving, update };
                if host == Some(peer.device) {
                    playing_on = Some(row);
                } else if left.as_ref().is_some_and(|left| left.peer == id) {
                    playing_on = Some(HostRow { tappable: may_pick && same, ..row });
                } else if live {
                    play_on.push(HostRow { tappable: may_pick && same, ..row });
                } else {
                    not_here.push(row);
                }
            }
        }
        let trouble = self.host.as_ref().and_then(|side| side.trouble.borrow().clone());
        // The offer's visibility is asked of the newest word now (it appears when a lease lapses).
        let (trouble_words, offer, offer_play) = match trouble {
            Some(shown) => {
                let name = name_of(shown.notice.host).unwrap_or_default();
                let offer = if rule.offer() { words::play_on_this(self.here).to_string() } else { String::new() };
                let play = self.offer_play(&shown);
                (shown.words.unwrap_or_else(|| words::trouble(shown.notice.trouble, &name)), offer, play)
            }
            None => (String::new(), String::new(), None),
        };
        let mut host_player = shown_host.and_then(|_| self.view(now_ms, authorized));
        if let Some(view) = host_player.as_mut().filter(|view| !view.stale)
            && let Some((peer, display)) = self.host_display(now_ms, authorized)
            && display.matches_full(view, peer.observed_song(display.against, now_ms))
            && display.summary.playing != view.confirmed_playing
        {
            // The Brief can paint sound without replacing the Full's seekable song or
            // becoming the command state. Start the clock at the change in sound.
            let at = display.since_ms.max(view.player.heard_ms);
            view.player.full.position = view.player.position(at);
            view.player.heard_ms = at;
            view.confirmed_playing = display.summary.playing;
            view.player.playing = display.summary.playing;
        }
        let press_waiting = self.selected_peer().filter(|peer| matches!(shown, Shown::There { device, .. } if device == peer.device))
            .map_or_else(PressWaiting::default, |peer| self.press_waiting(peer, now_ms, authorized));
        Some(HostView {
            judging: rule.judging(),
            shown,
            line: host_name.as_deref().map(words::playing_on).unwrap_or_default(),
            host_name,
            dim: matches!(shown, Shown::Held { .. }),
            nothing_playing: if nobody { words::NOTHING_PLAYING.into() } else { String::new() },
            plays_here: if nobody { words::music_you_start_plays(self.here) } else { String::new() },
            playing_on,
            play_on,
            not_here,
            trouble: trouble_words,
            offer,
            offer_play,
            // Settings' muted line (3.1): linking switched off at the server, or a server that
            // does not judge.
            settings: if self.host.as_ref().is_some_and(|side| side.line_status == Some(crate::nexus::client::LineStatus::Unsupported)) {
                words::SERVER_LINKING_OFF.into()
            } else if rule.judging() == Judging::No {
                words::SERVER_DOES_NOT_JUDGE.into()
            } else {
                String::new()
            },
            host_player,
            press_waiting,
            left,
        })
    }

    /// PH1: the music a take here would take while nobody is the host: the device whose music
    /// was left here (`Rule::left_by`), live, heard lately with a queue it is not playing,
    /// speaking as this device does. A restored device that is empty, playing, busy or gone
    /// offers nothing.
    pub(super) fn left_music(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<LivePeer> {
        self.left_heard(now_ms, authorized).map(|(peer, _)| peer)
    }

    fn left_heard(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<(LivePeer, &LiveState)> {
        let rule = self.host_rule().filter(|rule| rule.judging() != Judging::No)?;
        let device = rule.left_by()?;
        let session = self.session.as_ref()?;
        let (place, peer) = session.peers.iter().find(|(_, peer)| peer.device == device)?;
        let id = LivePeer { line: session.line, place: *place, device };
        let heard = peer.state.as_ref().filter(|heard| authorized(id, now_ms) && heard.fresh(now_ms))?;
        let state = &heard.state;
        (state.speaks == self.speaks() && !state.busy && !state.playing && state.intends != Some(true)
            && state.steering.is_empty() && !state.title.trim().is_empty())
            .then_some((id, state))
    }

    /// The device "This phone" / "This computer" would take the music from now: the host
    /// another device is (cases a, b, d), or the device whose music was left here (PH1).
    pub fn may_take_here(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<DeviceId> {
        self.host_rule()?.may_take_from().or_else(|| self.left_music(now_ms, authorized).map(|peer| peer.device))
    }

    /// PH1: whether a take of left music may still load: the music it was pressed for is still
    /// left here, or its device has become the host (a take from a host, as case a). Else the
    /// end to say, as a take waiting for a host that changed says it.
    pub(super) fn left_take_lost(&self, nonce: Nonce, from: DeviceId) -> Option<TakeEnd> {
        let side = self.host.as_ref()?;
        let rule = side.rule.as_ref()?;
        if side.left_take != Some(nonce) || rule.left_by() == Some(from) || rule.may_take_from() == Some(from) {
            return None;
        }
        Some(Self::left_take_end(rule))
    }

    fn left_take_end(rule: &HostRule) -> TakeEnd {
        match rule.shown() {
            Shown::There { .. } | Shown::Held { .. } => TakeEnd::Elsewhere,
            Shown::Here => TakeEnd::HostHere,
            // Started here meanwhile (not yet named): the take is replaced by that.
            Shown::Nobody if rule.state().claims() || rule.state().sounding => TakeEnd::HostHere,
            Shown::Nobody => TakeEnd::NoHost,
        }
    }

    fn host_display(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<(&Peer, &DisplayState)> {
        let Shown::There { device, .. } = self.host_rule()?.shown() else { return None };
        let selected = self.selected_peer().filter(|peer| peer.device == device && authorized(*peer, now_ms))?;
        let peer = self.peer(selected)?;
        Some((peer, peer.display.as_ref()?))
    }

    /// The named, reachable host's display state while its Full view is catching up.
    /// Sound alone can be painted on matching Full details without changing the command state.
    pub fn host_summary(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<SteeringSummary> {
        let (peer, display) = self.host_display(now_ms, authorized)?;
        let full_covers = self.fresh_selected(now_ms, authorized).is_some_and(|heard| {
            heard.view.as_ref().is_some_and(|view| match state_order(heard.state.against).cmp(&state_order(display.against)) {
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Equal => display.matches_full(view, peer.observed_song(display.against, now_ms)),
                std::cmp::Ordering::Less => false,
            })
        });
        (!full_covers).then(|| SteeringSummary {
            playing: display.summary.playing && now_ms.saturating_sub(display.since_ms) < FRESH_MS,
            entry: peer.observed_song(display.against, now_ms).map(str::to_owned),
            ..display.summary.clone()
        })
    }

    /// Where a press here goes, in one-host mode; None in steer mode.
    pub fn host_route(&self, pressed: Pressed) -> Option<Route> {
        Some(self.host_rule()?.route(pressed))
    }
}
