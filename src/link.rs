//! The Windows player adapter for the Nexus account line.

use std::cell::{BorrowError, BorrowMutError, Cell, Ref, RefCell, RefMut};
use std::collections::{HashMap, HashSet, VecDeque, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}};

use slint::{ComponentHandle, Model, ModelRc, VecModel};

use nexus_core::link::{
    bind::MarkedPeer,
    command::{Command, SourceList},
    device::{known, AskId, Brief, Carried, HostRow, HostView, LiveDevice, OfferPlay, LiveEffect, LiveFacts, PressFailure, PressRefusalReason, PressResult, RemotePlayerFacts, LivePeer, LivePlayer, LiveTurn, Ready, SteeringFullDelay, SteeringSummary, SummaryOverFull, KeptFull, WindowClock},
    host::{Asked, Heard, Pressed, Route, Rule as HostRule, Shown},
    message::{Against, Entry, Full, Handed, LiveAsk, SoundSample, Want, Why},
    news::News,
    moving::{InstalledMark, MarkKey, MarkResult, MarkRequest, PlayerVersion},
    rule::Waiting,
    steer::Outcome,
    view::{Press, RemoteView},
    words::{self, Here},
};
use nexus_core::nexus::{
    jam::{host::{Seat, ends::Event as JamEvent}, joined::aims::Control},
    account::{DeviceId, DeviceKind},
    client::{ConnectReason, ConnectShows, DeviceRow, HostLineEffect, LineEffect, LineEvent},
    line::{Act, Nonce, PlaceList},
};
use nexus_core::holdings::{AlbumRef, Library, SongRef};
use nexus_core::ways::{Owed, Who};

use crate::config::{self, QueuePlace, SavedQueue};
use crate::controller::{Controller, post};
use crate::subsonic::Song;
use crate::ui;

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| crate::nexus::live_line_enabled())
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

struct LinkDevice {
    core: RefCell<LiveDevice>,
    outcomes: RefCell<Vec<LiveEffect>>,
    follows: bool,
}

impl LinkDevice {
    fn new(device: LiveDevice) -> Self {
        let follows = device.host_rule().is_some();
        Self { core: RefCell::new(device), outcomes: RefCell::default(), follows }
    }

    fn advance_host_view(&self, now_ms: u64) {
        let expired = self.core.borrow().host_rule().and_then(HostRule::held_view_deadline)
            .is_some_and(|at| now_ms >= at);
        if expired {
            self.borrow_mut().host_tick(now_ms);
        }
    }

    fn borrow(&self) -> Ref<'_, LiveDevice> {
        self.core.borrow()
    }

    fn try_borrow(&self) -> Result<Ref<'_, LiveDevice>, BorrowError> {
        self.core.try_borrow()
    }

    fn borrow_mut(&self) -> LinkDeviceTurn<'_> {
        self.try_borrow_mut().expect("the link device is already borrowed")
    }

    fn try_borrow_mut(&self) -> Result<LinkDeviceTurn<'_>, BorrowMutError> {
        // Both modes keep core's press outcomes: one-host shows them as press notices, and in
        // either mode they tell the bar's clock what came of a seek (`link_effects`).
        self.core.try_borrow_mut().map(|core| LinkDeviceTurn(core, Some(&self.outcomes)))
    }
}

/// Drain every mutable access, including a judge's word with no regular effects.
struct LinkDeviceTurn<'a>(RefMut<'a, LiveDevice>, Option<&'a RefCell<Vec<LiveEffect>>>);

impl Deref for LinkDeviceTurn<'_> {
    type Target = LiveDevice;

    fn deref(&self) -> &LiveDevice {
        &self.0
    }
}

impl DerefMut for LinkDeviceTurn<'_> {
    fn deref_mut(&mut self) -> &mut LiveDevice {
        &mut self.0
    }
}

impl Drop for LinkDeviceTurn<'_> {
    fn drop(&mut self) {
        let outcomes = self.0.take_press_outcomes();
        debug_assert!(!outcomes.iter().any(|effect| matches!(effect, LiveEffect::PressOutcomesLost)),
            "the Windows device access lost press outcomes");
        if let Some(sink) = self.1 {
            sink.borrow_mut().extend(outcomes);
        }
    }
}

pub(crate) struct Link {
    device: Option<LinkDevice>,
    pub(crate) caught: Cell<u64>,
    shown: RefCell<Option<RemoteView>>,
    shown_summary: RefCell<Option<SteeringSummary>>,
    /// C58: the bound on a Full kept painted under a summary, and what was judged at the last
    /// paint; the bar's clock in that window; and the song painted then, when it is known by
    /// its id (for a like).
    kept_full: RefCell<KeptFull>,
    kept_over: Cell<SummaryOverFull>,
    window_clock: RefCell<WindowClock>,
    window_song: RefCell<Option<Song>>,
    shown_play_projection: Cell<bool>,
    tray_playing: Cell<Option<bool>>,
    shown_list: RefCell<Option<(LivePeer, Against, SourceList)>>,
    /// The song the followed host is on, as the player bar shows it (MARK): its row is marked
    /// on the page of the list the host names.
    shown_song: RefCell<Option<String>>,
    /// B6: the last song of a playlist or flow read for its heart while its device was followed,
    /// and the picture the music server names for it (`pictured`).
    read_cover: RefCell<Option<(String, String)>>,
    steering: Cell<bool>,
    devices: RefCell<Vec<DeviceRow>>,
    rows: RefCell<Vec<(String, LivePeer)>>,
    kinds: RefCell<HashMap<u64, DeviceKind>>,
    queue_menu: RefCell<Option<RemoteView>>,
    volume_before_mute: Cell<Option<f64>>,
    slider_press: Cell<Option<(LivePeer, Nonce)>>,
    account: Cell<Option<u64>>,
    mark: RefCell<Option<MarkAttempt>>,
    lookup: Cell<bool>,
    music_ask: MusicAsk,
    applying_continue: Cell<bool>,
    /// What is being carried out is a `start`: this PC tapped in another device's list, with
    /// nobody playing.
    starting: Cell<bool>,
    news: RefCell<News>,
    telling: RefCell<VecDeque<LivePeer>>,
    pub(crate) host: HostDrive,
    /// The link outcome toast showing is a refusal kept until read (F16 closing round, S2).
    pub(crate) toast_kept: Cell<bool>,
    /// A plain link notice that came while "Queue cleared · Undo" showed: shown when that toast
    /// ends (C56 K4). A kept one waits in `kept` and comes back by `link_reshow_kept`.
    after_undo: RefCell<Option<String>>,
    /// F16 second closing round (M2, M4): the press notice kept until read and what waits
    /// behind it; core's `KeptNotice` decides, this app shows.
    kept: RefCell<KeptNotice>,
    /// A press has read the kept notice in this turn of the event loop: the other paths the
    /// same press takes do not read again (which would take what it showed next unread).
    press_read: Cell<bool>,
    look_timer: slint::Timer,
    look_wake: Cell<Option<u64>>,
    host_view_timer: slint::Timer,
    host_view_wake: Cell<Option<u64>>,
    host_presses: RefCell<HostPresses>,
    /// PH1, the double press: when Connect's rows last traded places.
    connect_settle: RefCell<ConnectSettle>,
    /// The signed-in account's last refusals, as lines for Diagnostics' linking part (C36),
    /// newest last; read from and written to that account's own file (`refusals_path`).
    refusals: RefCell<VecDeque<String>>,
    /// The file the refusals above belong to: the signed-in account's. None signed out.
    refusals_file: RefCell<Option<std::path::PathBuf>>,
    /// C37 R5: the serial of the line refusal last recorded.
    line_refusal_seen: Cell<Option<nexus_core::nexus::client::LineRefusal>>,
    pub(crate) like_outbox: RefCell<nexus_core::likes::LikeOutbox>,
    like_timer: slint::Timer,
    pub(crate) playlist_outbox: RefCell<nexus_core::own_lists::PlaylistOutbox>,
    playlist_timer: slint::Timer,
}

/// C37 R5: a refusal of the line's opening, as a line of the refusals record: when, the
/// status, and what answered. No address and no body.
fn line_refusal_line(at: &str, refusal: nexus_core::nexus::client::LineRefusal) -> String {
    let who = if refusal.from_server {
        "the Nexus server's own refusal"
    } else {
        "not the Nexus server's own answer (a proxy's or a front's page)"
    };
    format!("{at} linking connection refused: status {}; {who}", refusal.status)
}

/// Offline mode switched on while steering another device (W28, M3): with the one-host switch
/// off, the device is let go of, as "Stop steering" does, so that coming back online starts
/// with nothing steered. One-host mode has no steering to drop (the host is the music's).
fn offline_lets_go(shows: ConnectShows, one_host: bool, steering: bool) -> bool {
    shows == ConnectShows::Reason(ConnectReason::Offline) && !one_host && steering
}

/// How many refusals are kept for each account (C36 review M3).
const REFUSALS_KEPT: usize = 20;

/// The account's refusals file (C36 review M3): beside the settings, named for the account as
/// its other files are, so another account's are never read.
fn refusals_path(settings: &Path, backend: &str, account: u64) -> std::path::PathBuf {
    settings.with_file_name(format!("link-refusals-{}.txt", config::person_folder(backend, account)))
}

/// The last `REFUSALS_KEPT` lines of a refusals file; one line each, as written.
fn read_refusals(bytes: &[u8]) -> VecDeque<String> {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(REFUSALS_KEPT)..].iter().map(|line| (*line).to_owned()).collect()
}

fn write_refusals(lines: &VecDeque<String>) -> Vec<u8> {
    lines.iter().flat_map(|line| [line.as_str(), "\n"]).collect::<String>().into_bytes()
}

// A notice's life (kept until read, what waits behind it) is core's (`nexus_core::link::notice`);
// every notice is shown as the toast, never in Connect (C56).
use nexus_core::link::notice::{KeptNotice, Said};

impl Link {
    pub(crate) fn new() -> Self {
        Self {
            device: enabled().then(|| {
                let mut device = if one_host() {
                    LiveDevice::one_host(Here::Pc, seed())
                } else {
                    let mut device = LiveDevice::new(Here::Pc);
                    device.enable_volume_steps();
                    device
                };
                device.enable_applied_song();
                device.enable_applied_sound();
                device.enable_applied_list();
                device.enable_applied_mute();
                LinkDevice::new(device)
            }),
            caught: Cell::new(0),
            shown: RefCell::default(),
            shown_summary: RefCell::default(),
            kept_full: RefCell::default(),
            kept_over: Cell::new(SummaryOverFull::Not),
            window_clock: RefCell::default(),
            window_song: RefCell::default(),
            shown_play_projection: Cell::new(false),
            tray_playing: Cell::new(None),
            shown_list: RefCell::default(),
            shown_song: RefCell::default(),
            read_cover: RefCell::default(),
            steering: Cell::new(false),
            devices: RefCell::default(),
            rows: RefCell::default(),
            kinds: RefCell::default(),
            queue_menu: RefCell::default(),
            volume_before_mute: Cell::new(None),
            slider_press: Cell::new(None),
            account: Cell::new(None),
            mark: RefCell::default(),
            lookup: Cell::new(false),
            music_ask: MusicAsk::default(),
            applying_continue: Cell::new(false),
            starting: Cell::new(false),
            news: RefCell::default(),
            telling: RefCell::default(),
            host: HostDrive::default(),
            toast_kept: Cell::new(false),
            after_undo: RefCell::new(None),
            kept: RefCell::default(),
            press_read: Cell::new(false),
            look_timer: slint::Timer::default(),
            look_wake: Cell::new(None),
            host_view_timer: slint::Timer::default(),
            host_view_wake: Cell::new(None),
            host_presses: RefCell::default(),
            connect_settle: RefCell::default(),
            refusals: RefCell::default(),
            refusals_file: RefCell::default(),
            line_refusal_seen: Cell::new(None),
            like_outbox: RefCell::default(),
            like_timer: slint::Timer::default(),
            playlist_outbox: RefCell::default(),
            playlist_timer: slint::Timer::default(),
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
                ctl.link_clear_likes();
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
                ctl.link_clear_likes();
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
                ctl.link_receive(marked);
                ctl.link_host_step();
            });
        }
        LineEffect::Delivery { line, reply } => {
            post(move |ctl| {
                ctl.link_apply(|device, turn| device.delivery_on_turn(line, reply, turn));
                if one_host() {
                    ctl.show_link();
                }
            });
        }
        _ => {}
    }
}

/// How often the player tick runs `link_tick`.
const LINK_TICK_MS: u64 = 250;

/// The looks core says are due now, asked.
fn due_looks(device: &mut LiveDevice, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
    device.looks_due(turn.now_ms).into_iter()
        .filter_map(|(peer, want)| nonce().and_then(|nonce| device.ask(peer, LiveAsk::Look(want), nonce, turn)))
        .collect()
}

fn drive_steer_looks(device: &mut LiveDevice, turn: &mut LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
    // An ingress event and the timer can meet at a deadline. Poll before replacing
    // that timer so an expired read cannot keep its slot until the next player tick.
    if device.next_deadline_ms().is_some_and(|at| at <= turn.now_ms) {
        out.extend(device.poll(nonce(), turn));
    }
    out.extend(due_looks(device, turn));
}

fn authorized(peer: LivePeer, now_ms: u64) -> bool {
    #[cfg(test)]
    if let Some(on_line) = TEST_LINE_PEER.get() {
        return peer == on_line;
    }
    crate::nexus::link_has_peer(peer, now_ms)
}

#[cfg(test)]
thread_local! {
    /// Tests: the one device taken to be on the line, in place of the sign-in's line.
    static TEST_LINE_PEER: Cell<Option<LivePeer>> = const { Cell::new(None) };
    /// How many presses were made into commands for another device, and how many commands were
    /// sent (a look at one is none).
    static TEST_SENT: Cell<usize> = const { Cell::new(0) };
    /// The last command that was sent, as it was written.
    static TEST_LAST_ASK: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// How many presses of a list's Play button were made into one for another device.
    static TEST_LISTS: Cell<usize> = const { Cell::new(0) };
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
        let now_ms = crate::nexus::link_now_ms();
        let mut player = Player { ctl: self, songs, now_ms };
        let mut turn = LiveTurn { now_ms, authorized: &authorized, player: &mut player };
        Some(event(&mut device, &mut turn))
    }

    /// Paint an answer or a state notice on the window turn that receives it. A state
    /// notice's paint does not change when one-host mode can send its next Full look.
    fn link_receive(self: &Rc<Self>, marked: MarkedPeer) {
        let wake = Cell::new(None);
        let paced = Cell::new(None);
        let steer = !one_host();
        let notice = marked.carries_state_notice();
        let ordinary_notice = marked.carries_ordinary_state_notice();
        let Some(effects) = self.link_with(&Songs::default(), |device, turn| {
            let mut out = device.receive(marked, turn);
            if (steer && ordinary_notice) || out.iter().any(|effect| matches!(effect, LiveEffect::Answered { .. })) {
                if steer {
                    drive_steer_looks(device, turn, &mut out);
                } else {
                    out.extend(due_looks(device, turn));
                }
                wake.set(device.next_deadline_ms().filter(|due| *due > turn.now_ms)
                    .map(|due| if steer { due } else { due - turn.now_ms }));
            }
            if !steer {
                paced.set(device.next_paced_ask_ms(turn.now_ms).filter(|due| *due > turn.now_ms));
            }
            out
        }) else { return };
        if steer && (ordinary_notice || effects.iter().any(|effect| matches!(effect, LiveEffect::Answered { .. }))) {
            self.link_arm_look_wake(wake.get());
        }
        if !steer {
            self.link_arm_look_wake(paced.get());
        }
        let answered = effects.iter().any(|effect| matches!(effect, LiveEffect::Answered { .. }));
        self.link_effects(effects);
        if answered || notice {
            self.show_link();
        }
        // A look core owes sooner than the next player tick (W31: the steered device was still
        // loading when it answered) is sent on time, not up to a tick late. This one-shot must
        // only ever be armed (or, if anyone adds it, re-armed) for a deadline in the future that
        // the look can meet: core gives no owed time while the look cannot go (W31 review,
        // MUST 1 and LATER 6), and a past deadline kept as the next wake would spin or hide
        // every later one.
        if !steer && let Some(ms) = wake.get().filter(|ms| *ms < LINK_TICK_MS) {
            let this = Rc::downgrade(self);
            slint::Timer::single_shot(std::time::Duration::from_millis(ms.max(1)), move || {
                if let Some(this) = this.upgrade() {
                    this.link_turn(due_looks);
                }
            });
        }
    }

    fn link_arm_look_wake(self: &Rc<Self>, at: Option<u64>) {
        if self.link.look_wake.replace(at) == at {
            return;
        }
        self.link.look_timer.stop();
        if let Some(at) = at {
            let delay = at.saturating_sub(crate::nexus::link_now_ms()).max(1);
            let weak = Rc::downgrade(self);
            self.link.look_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(delay), move || {
                if let Some(this) = weak.upgrade() {
                    this.link.look_wake.set(None);
                    this.link_account();
                    this.link_turn(|device, turn| {
                        if !one_host() {
                            return Vec::new();
                        }
                        let mut effects = device.poll(nonce(), turn);
                        effects.extend(due_looks(device, turn));
                        effects
                    });
                }
            });
        }
    }

    fn link_apply(self: &Rc<Self>, event: impl FnOnce(&mut LiveDevice, &mut LiveTurn<'_>) -> Vec<LiveEffect>) {
        let steer = !one_host();
        let mut wake = None;
        if let Some(effects) = self.link_with(&Songs::default(), |device, turn| {
            let mut effects = event(device, turn);
            if steer {
                drive_steer_looks(device, turn, &mut effects);
                wake = device.next_deadline_ms().filter(|at| *at > turn.now_ms);
            } else {
                wake = device.next_paced_ask_ms(turn.now_ms).filter(|at| *at > turn.now_ms);
            }
            effects
        }) {
            self.link_arm_look_wake(wake);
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
            turn.player.applied_sound();
            let mut effects = device.poll(nonce(), turn);
            let looks = due_looks(device, turn);
            let can_publish = looks.is_empty() && effects.is_empty();
            effects.extend(looks);
            let (ordinary, pending) = self.link_news(device, turn, can_publish);
            effects.extend(ordinary);
            effects.extend(device.publish_sound(nonce, &pending, turn));
            effects
        });
        if one_host() {
            self.link_host_control();
        }
        self.link_host_step();
        if self.link.like_outbox.borrow().next_ms(0).is_some() {
            self.link_flush_likes();
        }
        if self.link.playlist_outbox.borrow().next_ms(0).is_some() {
            self.link_flush_playlists();
        }
        if self.like_hint_has_owed() {
            self.drain_like_inbox();
        }
    }

    pub(crate) fn link_clear_likes(&self) {
        self.link.like_outbox.borrow_mut().clear();
        self.link.like_timer.stop();
        self.link.playlist_outbox.borrow_mut().clear();
        self.link.playlist_timer.stop();
        self.like_hint_line_lost();
    }

    pub(crate) fn link_like_settled(self: &Rc<Self>, id: &str) {
        if !enabled() || self.is_offline() || self.link.device.is_none() { return; }
        let now = crate::nexus::link_now_ms();
        self.link.like_outbox.borrow_mut().note(id, now);
        self.link_arm_like_flush(now);
    }

    fn link_arm_like_flush(&self, now: u64) {
        let Some(at) = self.link.like_outbox.borrow().next_ms(now) else { return self.link.like_timer.stop() };
        let wait = std::time::Duration::from_millis(at.saturating_sub(now).max(1));
        self.link.like_timer.start(slint::TimerMode::SingleShot, wait, || { crate::controller::with(|ctl| ctl.link_flush_likes()); });
    }

    pub(crate) fn link_flush_likes(self: &Rc<Self>) {
        if self.is_offline() { return self.link_clear_likes(); }
        let now = crate::nexus::link_now_ms();
        let effects = self.link_with(&Songs::default(), |device, turn| {
            let peers = device.rows(turn.now_ms, &authorized);
            let Some(hint) = self.link.like_outbox.borrow_mut().take(turn.now_ms, peers.len()) else { return Vec::new() };
            peers.into_iter().filter_map(|row| device.send_like_hint(row.peer, nonce()?, &hint, turn)).collect()
        }).unwrap_or_default();
        if !effects.is_empty() { self.link_effects(effects); }
        self.link_arm_like_flush(now);
    }

    pub(crate) fn link_playlist_settled(self: &Rc<Self>, id: Option<&str>) {
        if !enabled() || self.is_offline() || self.link.device.is_none() { return; }
        if id.is_some_and(|id| self.page.borrow().playlist.as_ref().is_some_and(|p| p.id == id && !nexus_core::playlists::page_may_be_kept(&p.comment))) { return; }
        let now = crate::nexus::link_now_ms();
        self.link.playlist_outbox.borrow_mut().note(id, now);
        self.link_arm_playlist_flush(now);
    }
    fn link_arm_playlist_flush(&self, now: u64) {
        let Some(at) = self.link.playlist_outbox.borrow().next_ms(now) else { return self.link.playlist_timer.stop() };
        self.link.playlist_timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(at.saturating_sub(now).max(1)), || { crate::controller::with(|ctl| ctl.link_flush_playlists()); });
    }
    pub(crate) fn link_flush_playlists(self: &Rc<Self>) {
        if self.is_offline() { return self.link_clear_likes(); }
        let now = crate::nexus::link_now_ms();
        let effects = self.link_with(&Songs::default(), |device, turn| {
            let peers = device.rows(turn.now_ms, &authorized);
            let Some(hint) = self.link.playlist_outbox.borrow_mut().take(turn.now_ms, peers.len()) else { return Vec::new() };
            peers.into_iter().filter_map(|row| device.send_playlist_hint(row.peer, nonce()?, &hint, turn)).collect()
        }).unwrap_or_default();
        if !effects.is_empty() { self.link_effects(effects); }
        self.link_arm_playlist_flush(now);
    }

    fn link_news(&self, device: &mut LiveDevice, turn: &mut LiveTurn<'_>, can_publish: bool)
        -> (Option<LiveEffect>, Vec<LivePeer>)
    {
        let facts = turn.player.facts();
        let sounding = facts.sounding_queue == Some(facts.queue_number);
        // A start's confirmed audio is the news for that player generation.
        // While silence blocks ordinary news, a dedicated notice can carry its status.
        if facts.playing && !sounding {
            return (None, Vec::new());
        }
        let mut telling = self.link.telling.borrow_mut();
        if telling.is_empty() {
            let brief = turn.player.brief();
            let mut hash = DefaultHasher::new();
            (device.rule().generation(), facts.queue_number, device.rule().busy(turn.now_ms),
                sounding, facts.can_set_volume, brief.title, brief.artist, device.steering()).hash(&mut hash);
            let peers = device.rows(turn.now_ms, &authorized);
            let mut news = self.link.news.borrow_mut();
            let print = hash.finish();
            if can_publish && news.due(print, peers.len(), turn.now_ms) {
                telling.extend(peers.into_iter().map(|row| row.peer));
            } else if news.pending(print, peers.len()) {
                return (None, peers.into_iter().map(|row| row.peer).collect());
            }
        }
        // Space out a roster-wide update. Each notice can cause a fresh look
        // and a reply, even if this device has nothing else to send.
        let ordinary = if can_publish {
            telling.pop_front().and_then(|peer| device.publish(peer, nonce()?, Want::Brief, turn))
        } else {
            None
        };
        (ordinary, telling.iter().copied().collect())
    }

    fn link_effects(self: &Rc<Self>, effects: Vec<LiveEffect>) {
        self.link_clock_settled(&effects);
        if !one_host() && let Some(device) = &self.link.device {
            // Steer mode shows no press notice from these; what came of a seek still ends its
            // place on the clock (refused before it was sent, or dropped with the device).
            let outcomes = std::mem::take(&mut *device.outcomes.borrow_mut());
            self.link_clock_settled(&outcomes);
        }
        if one_host() {
            self.link.host_presses.borrow_mut().receipts(&effects);
            self.link_show_press_outcomes();
        }
        for effect in effects {
            match effect {
                LiveEffect::Send { line, peer, until_ms } => {
                    #[cfg(test)]
                    if peer.kind == nexus_core::nexus::line::PeerKind::Ask && !String::from_utf8_lossy(peer.payload.bytes()).contains(r#""t":"look""#) {
                        TEST_SENT.set(TEST_SENT.get() + 1);
                        TEST_LAST_ASK.set(String::from_utf8_lossy(peer.payload.bytes()).into_owned());
                    }
                    crate::nexus::send_link(LineEvent::Peer { line, peer, until_ms });
                }
                LiveEffect::Work { id, command: Command::Add { ids, .. } } => self.link_find(id, ids, Find::Add),
                LiveEffect::Work { id, command: Command::Adopt(mut adopt) } => {
                    // (The song to start with is looked for first.)
                    let first = adopt.index.min(adopt.songs.len());
                    adopt.songs.rotate_left(first);
                    self.link_find(id, adopt.songs, if adopt.any_start { Find::List } else { Find::Adopt });
                }
                LiveEffect::Work { id, command: Command::Jump { id: song, .. } } => self.link_jump(id, &song),
                LiveEffect::Work { id, .. } => self.link_finish(id, Find::Add, Songs::default()),
                LiveEffect::LoadPull { id, queue } => self.link_find(id, queue.songs, Find::Pull),
                LiveEffect::ContinueSaved(id) => self.shared_queue_continued(id.nonce, true),
                LiveEffect::Continued(id) => self.shared_queue_continued(id.nonce, false),
                LiveEffect::WriteMark(request) => self.write_link_mark(request),
                LiveEffect::PauseMarked(key) => self.link_turn(|device, turn| device.pause_marked(key, turn)),
                LiveEffect::UndoMark(key) => self.undo_link_mark(key),
                LiveEffect::Say(words) => {
                    // What core recorded with these words: its kind, its device, a refusal's
                    // reason (C36). The words shown are the same.
                    let said = self.link.device.as_ref().and_then(|device| device.try_borrow_mut().ok().map(|mut device| device.said(&words)))
                        .unwrap_or_else(|| Said::plain(&words));
                    self.note_refusal(&said);
                    if one_host() || said.reason.is_some() {
                        self.link_press_notice(&said);
                    } else if let Some(show) = self.link.kept.borrow_mut().arrive(&said, crate::nexus::link_now_ms()) {
                        // (F16 M4: a notice kept until read is not replaced by this; it waits.)
                        // A toast, never a line in Connect (C56); never over a queue Undo (K4).
                        if self.queue_undo_showing() {
                            self.link.after_undo.replace(Some(show.words));
                        } else {
                            self.toast_note(show.words);
                        }
                    }
                }
                LiveEffect::PressNotice(said) => {
                    self.note_refusal(&said);
                    if !said.in_host_view {
                        self.link_press_notice(&said);
                    }
                }
                LiveEffect::ScopedRefusal(refusal) => {
                    // Shown, and kept, only under the account it was said for (F16 M5).
                    if link_generation() == Some(refusal.account_generation) {
                        if let Some((scope, _)) = crate::nexus::link_account() {
                            let path = refusals_path(&self.paths.settings, &scope.backend.to_hex(), scope.account.get());
                            if self.link.refusals_file.borrow().as_ref() == Some(&path) {
                                self.note_refusal(&refusal.said);
                            }
                        }
                        self.link_press_notice(&refusal.said);
                    }
                }
                LiveEffect::LikeHint { hint, .. } => self.like_hint_received(hint),
                LiveEffect::PlaylistHint { hint, .. } => self.playlist_hint_received(hint),
                LiveEffect::Answered { .. } | LiveEffect::VolumeApplied { .. } | LiveEffect::NotDelivered(_) | LiveEffect::Unknown(_)
                | LiveEffect::PressRefused { .. } | LiveEffect::PressRoutedHere { .. } | LiveEffect::PressOutcomesLost => {}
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
            Find::Add | Find::Adopt | Find::List => {
                // (Core hands a `start` on as a Play. With nobody the host it lets nothing else by.)
                self.link.starting.set(device.host_rule().is_some_and(|rule| rule.admits(Asked::Start).is_ok()));
                device.finish(id, &songs, &[], turn)
            }
            Find::Pull => device.finish_pull(id, &songs, turn),
        });
        self.link.applying_continue.set(false);
        self.link.starting.set(false);
        if let Some(effects) = effects {
            self.link_effects(effects);
        }
        self.link_host_step();
    }

    /// Asks the music server whether it is there, for [`LOOK_UP_FOR`] at most. As "Play on this
    /// computer" is offered, as music is taken here or sent here by another device, as a row of the
    /// queue here is pressed there, and after a press refused because the server is away: the next
    /// one works once it is back. (Not in Offline mode, nor with a sign-in not yet proven, whose
    /// proof takes longer.)
    ///
    /// Its answer, and a failure, are noted as the app's other looks note them. No answer in that
    /// time is neither: a slow server is there. What a press here has waiting is refused, and
    /// nothing else; an ordinary look, with the limits those have, finds out how it is.
    pub(crate) fn link_ask_music(self: &Rc<Self>) {
        let Some(client) = self.client().filter(crate::subsonic::Client::proven) else {
            return self.link.music_ask.no_answer.set(false);
        };
        if self.settings.borrow().offline || self.link.music_ask.out.replace(true) {
            return;
        }
        self.api_pool.spawn(move || {
            let asked_at = std::time::Instant::now();
            let answer = client.ping_within(LOOK_UP_FOR);
            // (By the time it took: a limit that ends the reading of an answer has another error.)
            let ran_out = answer.is_err() && asked_at.elapsed() + TIMER_SLACK >= LOOK_UP_FOR;
            post(move |ctl| {
                ctl.link.music_ask.out.set(false);
                let asked = ctl.client().is_some_and(|current| current.is(&client)) && !ctl.settings.borrow().offline;
                let no_answer = asked && ran_out;
                ctl.link.music_ask.no_answer.set(no_answer);
                if no_answer {
                    if Arc::strong_count(&ctl.server_checks.borrow()) == 1 {
                        ctl.check_server();
                    }
                } else if asked {
                    match answer {
                        Ok(()) if ctl.unreachable.get() => {
                            ctl.set_unreachable(false);
                            ctl.came_online();
                        }
                        Ok(()) => {}
                        Err(error) => {
                            // (Noted once: a press while it is known to be away finds nothing new.)
                            if !ctl.unreachable.get() {
                                crate::diagnostics::music_connection_failed(&error);
                            }
                            ctl.lost_touch(&error);
                        }
                    }
                }
                for then in ctl.link.music_ask.waits.take() {
                    ctl.link_once_asked(then);
                }
            });
        });
    }

    /// `then`, once the music server has answered `link_ask_music`: at once when nothing is out,
    /// and when it is already known to be away. Where the last question had no answer in time,
    /// `then` finds that said (`link_no_answer`): every press that comes here has asked anew.
    pub(crate) fn link_once_asked(self: &Rc<Self>, then: impl FnOnce(&Rc<Self>) + 'static) {
        if self.link.music_ask.out.get() && !self.is_offline() {
            self.link.music_ask.waits.borrow_mut().push(Box::new(then));
        } else {
            self.link.music_ask.refusing.set(self.link.music_ask.no_answer.get());
            then(self);
            self.link.music_ask.refusing.set(false);
        }
    }

    /// What is being started waited for the music server, which gave no answer in time: a song
    /// that isn't here is not started for a press here.
    pub(crate) fn link_no_answer(&self) -> bool {
        self.link.music_ask.refusing.get()
    }

    /// A row of the queue here, pressed on another device. Where its song isn't here, the music
    /// server is asked before the row is taken, as for a list from there (`link_find`): core keeps
    /// the command open meanwhile, and drops it if the player here has moved on by then. With no
    /// answer in time the row is taken: the server may only be slow.
    fn link_jump(self: &Rc<Self>, id: AskId, song: &str) {
        let row = self.playback.borrow().queue.iter().find(|queued| queued.id == song).cloned();
        if self.is_offline() || row.is_none_or(|row| self.plays_offline(&row)) {
            return self.link_finish(id, Find::Add, Songs::default());
        }
        // (It waits where a look-up does: one at a time.)
        if self.link.lookup.replace(true) {
            return self.link_apply(|device, turn| device.lookup_busy(id, turn));
        }
        self.link_ask_music();
        self.link_once_asked(move |ctl| {
            ctl.link.lookup.set(false);
            ctl.link_finish(id, Find::Add, Songs::default());
        });
    }

    fn link_find(self: &Rc<Self>, id: AskId, ids: Vec<String>, purpose: Find) {
        if self.link.lookup.replace(true) {
            return self.link_apply(|device, turn| device.lookup_busy(id, turn));
        }
        let index = crate::search::current();
        // A list from another device, whose starting song isn't known to be here: the music server
        // is asked beside the look-up, not after it (the other device waits 5 s for both). Not
        // where it is known to be away: the refusal asks then.
        if matches!(purpose, Find::Adopt | Find::List) && !self.is_offline()
            && let Some(first) = ids.first()
            && index.as_ref().and_then(|index| index.song(first)).is_none_or(|song| !self.plays_offline(song))
        {
            self.link_ask_music();
        }
        let client = self.client();
        #[cfg(test)]
        let on_line = TEST_LINE_PEER.get();
        self.api_pool.spawn(move || {
            #[cfg(test)]
            TEST_LINE_PEER.set(on_line);
            let found = found_songs(index.as_ref(), client, &ids, !matches!(purpose, Find::Add), || authorized(id.peer, crate::nexus::link_now_ms()));
            post(move |ctl| {
                // Music taken here, by a press here or on another device: it starts once the server
                // has said whether it is there, unless its song is here.
                // (Of a list that was asked for, the first song known here is the one to begin.)
                let first = match purpose {
                    Find::Add => None,
                    Find::Adopt | Find::Pull => ids.first().and_then(|id| found.get(id)),
                    Find::List => ids.iter().find_map(|id| found.get(id)),
                };
                let needs_it = first.is_some_and(|song| !ctl.plays_offline(song));
                let finish = move |ctl: &Rc<Controller>| {
                    ctl.link.lookup.set(false);
                    ctl.link_finish(id, purpose, Songs(found));
                };
                if needs_it { ctl.link_once_asked(finish) } else { finish(ctl) }
            });
        });
    }
}

/// What a press for a player is, where the player is a Jam's. The own queue's rows are not its.
fn guest_control(press: &Press) -> Control<'static> {
    match *press {
        Press::Toggle => Control::Toggle,
        Press::Play(on) => Control::Play(on),
        Press::Next => Control::Next,
        Press::Previous => Control::Previous,
        Press::Seek(to) => Control::Seek { to_ms: (to.max(0.0) * 1_000.0) as u64 },
        Press::Shuffle => Control::Shuffle,
        Press::Repeat => Control::Repeat,
        Press::Volume(_) | Press::Remove(_) | Press::Jump(_) | Press::Move(..) | Press::Clear(_) => Control::NotInAJam,
    }
}

impl Controller {
    pub(crate) fn link_steering(&self) -> bool {
        self.link.steering.get()
    }

    /// Following another device, for the tests of what the player bar shows then.
    #[cfg(test)]
    pub(crate) fn set_link_steering(&self, on: bool) {
        self.link.steering.set(on);
    }

    pub(crate) fn link_controls_remote(&self) -> bool {
        self.link.device.as_ref()
            .and_then(|device| device.borrow().selected_peer())
            .is_some_and(|peer| authorized(peer, crate::nexus::link_now_ms()))
    }

    pub(crate) fn routes_clear_to_host(&self) -> bool {
        if one_host() {
            self.link_host_goes(Pressed::Transport) == Goes::Host
        } else {
            self.link_controls_remote()
        }
    }

    pub(crate) fn link_queue_view(&self) -> Option<(LivePeer, bool)> {
        let device = self.link.device.as_ref()?.borrow();
        let now = crate::nexus::link_now_ms();
        let view = if one_host() {
            device.host_view(now, &authorized)?.host_player
        } else {
            device.view(now, &authorized)
        }?;
        Some((view.peer, view.stale))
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

    /// The song `id` on the bar of a followed device was read for its heart, and the music server
    /// names `cover` as its picture (B6). Another device's song is known here by its id, and its
    /// picture is asked for by that: the server has one for a song of the library, and none for
    /// a song that only a playlist or a flow has. Such a song gets the picture named here, on
    /// the bar now and each time the bar is drawn again.
    pub(crate) fn link_song_read(self: &Rc<Self>, id: &str, cover: &str) {
        let of_a_list = id.starts_with("flow-song:") || id.starts_with("shared-song:");
        let player = self.ui.global::<ui::Player>();
        if !self.link_steering() || !of_a_list || cover.is_empty() || player.get_track_id() != id {
            return;
        }
        self.link.read_cover.replace(Some((id.to_string(), cover.to_string())));
        let mut track = player.get_track();
        if track.cover == cover {
            return;
        }
        track.cover = cover.into();
        player.set_track(track);
        // (Windows' own media panel: only with a song known, for none stops it.)
        #[cfg(windows)]
        if let Some(song) = self.link_song(-1).filter(|song| song.id == id) {
            self.media_track(Some(&self.pictured(song)));
        }
    }

    /// The picture of a followed device's song `id`: the one its reading named (B6), else its
    /// own id.
    fn picture_of(&self, id: &str) -> String {
        self.link.read_cover.borrow().as_ref().filter(|(read, _)| read == id)
            .map_or_else(|| id.to_string(), |(_, cover)| cover.clone())
    }

    fn pictured(&self, mut song: Song) -> Song {
        song.cover_art = self.picture_of(&song.id);
        song
    }

    /// The window (C58): this PC steers or follows a player whose summary is ahead of the Full
    /// painted.
    pub(crate) fn link_window(&self) -> bool {
        self.link_steering() && self.link.shown_summary.borrow().is_some()
    }

    pub(crate) fn link_song(&self, row: i32) -> Option<Song> {
        if self.link.shown_summary.borrow().is_some() {
            // C58 V2: in the window only the song painted, and only when it is known by its id
            // (a like is a deed on a song id; it needs no Full). The rows take no press.
            return if row < 0 { self.link.window_song.borrow().clone() } else { None };
        }
        let view = self.link.shown.borrow();
        let queue = &view.as_ref()?.player.full;
        let entry = if row < 0 { queue.now.as_ref()? } else { queue.queue.get(row as usize)? };
        Some(song_of(entry))
    }

    pub(crate) fn link_press(self: &Rc<Self>, press: Press) -> bool {
        self.link_press_from(press, false)
    }

    pub(crate) fn link_slider_volume(self: &Rc<Self>, volume: f32) -> bool {
        self.link_press_from(Press::Volume(f64::from(volume)), true)
    }

    fn link_press_from(self: &Rc<Self>, press: Press, slider: bool) -> bool {
        if self.guest_takes(guest_control(&press)) {
            return true;
        }
        if one_host() {
            return self.link_host_press(press, slider);
        }
        // Programmatic local actions run with an explicit outer Ways origin.
        if !self.link_route_press() {
            return false;
        }
        let view = self.link.shown.borrow().clone();
        self.link_press_view_from(view.as_ref(), press, slider);
        true
    }

    fn link_press_view(self: &Rc<Self>, view: Option<&RemoteView>, press: Press) {
        self.link_press_view_from(view, press, false);
    }

    fn link_press_view_from(self: &Rc<Self>, view: Option<&RemoteView>, press: Press, slider: bool) {
        #[cfg(test)]
        TEST_SENT.set(TEST_SENT.get() + 1);
        // A seek pressed here: the bar's clock stands at the place asked for, for that seek
        // only; any other press lets it go (core's `WindowClock`).
        let remember_slider = |device: &LiveDevice, nonce, now_ms| {
            let mut clock = self.link.window_clock.borrow_mut();
            if let Press::Seek(to) = press { clock.seek_asked(to, nonce, now_ms) } else { clock.pressed() }
            if slider {
                self.link.slider_press.set(device.selected_peer().map(|peer| (peer, nonce)));
            }
        };
        let linked = self.ui.global::<ui::Linked>();
        let press = match press {
            Press::Toggle if linked.get_applied_sound_known() || self.link.shown_play_projection.get() =>
                Press::Play(!self.ui.global::<ui::Player>().get_playing()),
            press => press,
        };
        if one_host() {
            let aim = self.link.shown_summary.borrow().as_ref().map(SteeringSummary::aim);
            return self.link_user_host_press(host_press_name(press), |device, turn, nonce| {
                remember_slider(device, nonce, turn.now_ms);
                if matches!(press, Press::Next | Press::Play(_) | Press::Toggle) || aim.is_some() && press == Press::Previous {
                    let mut effects = device.press_on_host_player(view, aim.as_ref(), press, nonce, turn);
                    effects.extend(due_looks(device, turn));
                    effects
                } else {
                    device.press_on_player(view, press, nonce, turn)
                }
            });
        }
        let aim = self.link.shown_summary.borrow().as_ref().map(SteeringSummary::aim);
        self.link_turn(|device, turn| {
            nonce().map_or_else(
                || vec![LiveEffect::Say(words::no_random(Here::Pc))],
                |nonce| {
                    remember_slider(device, nonce, turn.now_ms);
                    if let Some(aim) = aim.as_ref().filter(|_| matches!(press, Press::Next | Press::Previous | Press::Play(_) | Press::Toggle)) {
                        device.press_on_summary(aim, press, nonce, turn)
                    } else {
                        device.press_on_player(view, press, nonce, turn)
                    }
                },
            )
        });
    }

    pub(crate) fn link_queue_menu(&self, opened: bool) {
        *self.link.queue_menu.borrow_mut() = if opened { self.link.shown.borrow().clone() } else { None };
    }

    pub(crate) fn link_remove_from_menu(self: &Rc<Self>, offset: usize) -> bool {
        if self.guest_takes(Control::NotInAJam) {
            return true;
        }
        let Some(view) = self.link.queue_menu.borrow_mut().take() else { return false };
        let goes = one_host().then(|| self.link_host_goes(Pressed::Transport));
        match menu_remove(goes, self.link_controls_remote()) {
            MenuRemove::ToCore => self.link_press_view(Some(&view), Press::Remove(offset)),
            MenuRemove::Toast => self.toast(words::STEERING_VIEW_CHANGED),
            MenuRemove::Nothing if one_host() => self.link_host_blocked("Remove from queue"),
            MenuRemove::Nothing => {}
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

    /// Mute or unmute the player steered or followed, in one-host and steer mode alike. Judged
    /// on the newest state, as a volume change is (C58 V2): its level now is the newest target
    /// or the level it applied, not the Full's, so it is carried out in the window too.
    pub(crate) fn link_mute(self: &Rc<Self>) -> bool {
        if self.guest_takes(Control::NotInAJam) {
            return true;
        }
        if one_host() {
            match self.link_host_goes(Pressed::Transport) {
                Goes::Here => return false,
                Goes::Nowhere => {
                    self.link_host_blocked("Mute");
                    return true;
                }
                Goes::Host => {}
            }
        } else if !self.link_route_press() {
            return false;
        }
        let now_ms = crate::nexus::link_now_ms();
        let volume = self.link.device.as_ref().and_then(|device| device.borrow().volume_key_base(now_ms, &authorized))
            .or_else(|| self.link.shown.borrow().as_ref().filter(|view| !view.stale).map(|view| view.player.full.volume));
        let Some(volume) = volume else {
            if one_host() {
                self.say_host_press("Mute wasn’t sent. The host’s player details were unavailable.".into());
            }
            return true;
        };
        let new = if volume > 0.0 {
            self.link.volume_before_mute.set(Some(volume));
            0.0
        } else {
            self.link.volume_before_mute.take().unwrap_or(0.5)
        };
        if one_host() {
            self.link.host.sent_to_host();
        }
        self.link_press_view(None, Press::Volume(new));
        true
    }

    /// A local control, or the command evidence for a host-relative control.
    /// The inner None means the press was refused and explained.
    fn link_host_details(self: &Rc<Self>, name: &str) -> Option<Option<RemoteView>> {
        match self.link_host_goes(Pressed::Transport) {
            Goes::Here => None,
            Goes::Nowhere => {
                self.link_host_blocked(name);
                Some(None)
            }
            Goes::Host => {
                let view = self.link.shown.borrow().clone().filter(|view| !view.stale
                    && self.link.device.as_ref().and_then(|device| device.borrow().selected_peer()) == Some(view.peer));
                if view.is_none() {
                    self.say_host_press(format!("{name} wasn’t sent. The host’s player details were unavailable."));
                }
                Some(view)
            }
        }
    }

    pub(crate) fn link_host_seek_by(self: &Rc<Self>, seconds: f64) -> bool {
        let Some(view) = self.link_host_details("Seek") else { return false };
        if let Some(view) = view {
            let duration = view.player.full.now.as_ref().map_or(0.0, |track| f64::from(track.duration as f32));
            if duration > 0.0 {
                let position = f64::from(view.player.position(crate::nexus::link_now_ms()) as f32);
                self.link_press_view(Some(&view), Press::Seek((position + seconds).clamp(0.0, (duration - 1.0).max(0.0))));
            } else {
                self.say_host_press("Seek wasn’t sent. The host reported no seekable track.".into());
            }
        }
        true
    }

    pub(crate) fn host_local_seek_unavailable(self: &Rc<Self>) {
        self.say_host_press("Seek wasn’t applied. This computer has no seekable track.".into());
    }

    pub(crate) fn link_change_volume(self: &Rc<Self>, delta: f32) -> bool {
        if self.guest_takes(Control::NotInAJam) {
            return true;
        }
        if one_host() {
            match self.link_host_goes(Pressed::Transport) {
                Goes::Here => return false,
                Goes::Nowhere => {
                    self.link_host_blocked("Volume change");
                    return true;
                }
                Goes::Host => {}
            }
        } else if !self.link_route_press() {
            return false;
        }
        let base = self.link.device.as_ref().and_then(|device|
            device.borrow().volume_key_base(crate::nexus::link_now_ms(), &authorized));
        let base = base.or_else(|| (!one_host()).then(|| f64::from(self.ui.global::<ui::Player>().get_volume())));
        if let Some(base) = base {
            self.link_press_view(None, Press::Volume(f64::from((base as f32 + delta).clamp(0.0, 1.0))));
        } else if one_host() {
            self.say_host_press("Volume change wasn’t sent. The host’s player details were unavailable.".into());
        }
        true
    }

    pub(crate) fn link_add(self: &Rc<Self>, songs: &[Song], next: bool) -> bool {
        if self.guest_adds(songs, next) {
            return true;
        }
        if one_host() {
            return self.link_host_add(songs, next);
        }
        // A press here, wherever it goes: a seek's place no longer stands.
        self.link_clock_pressed();
        if !self.link_route_press() {
            return false;
        }
        #[cfg(test)]
        TEST_SENT.set(TEST_SENT.get() + 1);
        let ids: Vec<_> = songs.iter().map(|song| song.id.clone()).collect();
        self.link_turn(|device, turn| nonce().map_or_else(
            || vec![LiveEffect::Say(words::no_random(Here::Pc))],
            |nonce| device.add(&ids, next, nonce, turn).unwrap_or_default(),
        ));
        true
    }

    pub(crate) fn link_play(self: &Rc<Self>, songs: &[Song], start: usize, context: &str, list: Option<SourceList>) -> bool {
        if one_host() {
            return self.link_host_play(songs, start, context, list);
        }
        // A press here, wherever it goes: a seek's place no longer stands.
        self.link_clock_pressed();
        if !self.link_route_press() {
            return false;
        }
        let ids: Vec<_> = songs.iter().map(|song| song.id.clone()).collect();
        self.link_turn(|device, turn| nonce().map_or_else(
            || vec![LiveEffect::Say(words::no_random(Here::Pc))],
            |nonce| device.play_from(&ids, start, context, list, nonce, turn).unwrap_or_default(),
        ));
        true
    }

    /// The same for a list's Play button: the list was asked for, not a song of it.
    pub(crate) fn link_play_list(self: &Rc<Self>, songs: &[Song], start: usize, context: &str, list: Option<SourceList>) -> bool {
        #[cfg(test)]
        TEST_LISTS.set(TEST_LISTS.get() + 1);
        if one_host() {
            return self.link_host_play_list(songs, start, context, list);
        }
        self.link_play(songs, start, context, list)
    }

    /// A refusal core said (C36): one line in the trace, and kept for Diagnostics' linking
    /// part (on this PC only). Who decided it and its cause; the device by the name Connect
    /// shows; nothing else.
    /// The trace line is written only in walking (debug) builds; the record the owner can send
    /// is the account's refusals file, shown in Diagnostics (review M3).
    fn note_refusal(&self, said: &Said) {
        let Some(line) = said.refusal_line() else { return };
        crate::nexus::trace(format_args!("linking: {line}"));
        let at = crate::local_time::now().format("%Y-%m-%d %H:%M:%S");
        self.keep_refusal(format!("{at} {line}"));
    }

    /// One line into the account's refusals record, and its file: whole or not at all, off the
    /// window's thread.
    fn keep_refusal(&self, line: String) {
        let mut refusals = self.link.refusals.borrow_mut();
        if refusals.len() == REFUSALS_KEPT {
            refusals.pop_front();
        }
        refusals.push_back(line);
        if let Some(path) = self.link.refusals_file.borrow().clone() {
            let bytes = write_refusals(&refusals);
            self.saver.write(path, move || Some(bytes));
        }
    }

    /// C37 R5: a new refusal of the line's opening (one that will not change by itself) goes
    /// into the same record, seen on the link tick (the time is when it was seen, within a tick).
    fn note_line_refusal(&self) {
        let Some(refusal) = crate::nexus::line_refusal() else { return };
        // Only into the record of the account it was made under (never the next one's).
        let own = refusals_path(&self.paths.settings, &refusal.scope.backend.to_hex(), refusal.scope.account.get());
        if self.link.refusals_file.borrow().as_ref() != Some(&own) {
            return;
        }
        if self.link.line_refusal_seen.replace(Some(refusal)).is_some_and(|seen| {
            seen.serial == refusal.serial && seen.scope.same_session(refusal.scope)
        }) {
            return;
        }
        let at = crate::local_time::now().format("%Y-%m-%d %H:%M:%S").to_string();
        self.keep_refusal(line_refusal_line(&at, refusal));
    }

    /// The signed-in account's refusals file, read when it is not the one held (a sign-in, a
    /// change of account, a sign-out): its own refusals are shown, another's never.
    fn load_refusals(&self, scope: Option<nexus_core::nexus::client::AppScope>) {
        let file = scope.map(|scope| refusals_path(&self.paths.settings, &scope.backend.to_hex(), scope.account.get()));
        if *self.link.refusals_file.borrow() == file {
            return;
        }
        let lines = file.as_ref().and_then(|path| std::fs::read(path).ok()).map(|bytes| read_refusals(&bytes)).unwrap_or_default();
        *self.link.refusals.borrow_mut() = lines;
        *self.link.refusals_file.borrow_mut() = file;
    }

    /// Steer mode's "Play here": the music is taken to this PC.
    fn link_play_here(self: &Rc<Self>) {
        self.clear_host_press_notice();
        self.link_ask_music();
        self.link_clock_pressed();
        self.link_turn(|device, turn| {
            let Some(nonce) = nonce() else { return vec![LiveEffect::Say(words::no_random(Here::Pc))] };
            device.play_here(nonce, turn)
        });
    }

    fn link_choose(self: &Rc<Self>, key: &str, pause: bool) {
        let in_a_jam = self.in_a_jam();
        // Another device chosen: what was said of the last choice is past.
        self.clear_host_press_notice();
        let peer = self.link.rows.borrow().iter().find(|(place, _)| key == place).map(|(_, peer)| *peer);
        let Some(peer) = peer else {
            if one_host() {
                return self.say_host_press(format!("{PLAY_THERE} wasn’t sent. That device is no longer listed."));
            }
            return self.toast_note(words::STEERING_VIEW_CHANGED);
        };
        if one_host() {
            let name = self.link.devices.borrow().iter().find(|row| row.id == peer.device.get()).map(|row| row.name.clone());
            let chosen = key.to_owned();
            if self.jam_asks_to_move(&name.unwrap_or_default(), move |ctl| {
                // The choice ends it here, and the device may not be there any more.
                crate::jam::happened(JamEvent::OtherDevice);
                ctl.link_choose(&chosen, pause);
            }) {
                return;
            }
            self.link_host_route(Pressed::Transport);
            return self.link_user_host_press(PLAY_THERE, |device, turn, nonce| device.choose(peer, in_a_jam, nonce, turn));
        }
        self.link_clock_pressed();
        self.link_turn(|device, turn| {
            let Some(nonce) = nonce() else { return vec![LiveEffect::Say(words::no_random(Here::Pc))] };
            if pause {
                device.pause_row(peer, nonce, turn)
            } else {
                device.choose(peer, in_a_jam, nonce, turn)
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
        self.clear_host_press_notice();
        if !one_host() {
            self.link_turn(|device, _| {
                device.let_go();
                Vec::new()
            });
        } else if let Some(device) = &self.link.device {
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
        self.jam_account(generation);
        self.guest_account(generation);
        if self.link.account.replace(generation) != generation {
            // One account's stop never fences another's saves (round-2 review LATER 4).
            let fenced = self.link.host.fence.get().is_some();
            self.link.host.account_changed();
            if fenced {
                post(|ctl| ctl.resume_shared_queue_if_running());
            }
            self.link.devices.borrow_mut().clear();
            let linked = self.ui.global::<ui::Linked>();
            linked.set_play_on(ModelRc::default());
            linked.set_not_here(ModelRc::default());
            linked.set_devices(ModelRc::default());
            self.playback.borrow_mut().link_source = None;
            self.link.host_presses.borrow_mut().pending.clear();
            // (Nothing said under one account, kept or waiting, is shown under the next.)
            self.link.kept.borrow_mut().clear();
            self.link.after_undo.take();
            self.hide_press_notice();
            self.link_clear_likes();
            self.link_let_go();
        }
        // Another account's refusals go with it (review M1): this account's are read. Followed
        // by the account itself, not the generation: the generation moves before the session is
        // published (the C36 walk). The scope core gives here is the account itself.
        self.load_refusals(account.map(|(scope, _)| scope));
        self.note_line_refusal();
        let global = self.ui.global::<ui::Linked>();
        let capability = account.and_then(|(_, capability)| capability);
        let available = capability == Some(true);
        global.set_available(available);
        global.set_on(available);
        // Connect stays, and says why when it can't link (W28): core's answer.
        let shows = self.link_connect_reason();
        // The choice itself, line or not: Offline cuts the line before this runs, and the peer
        // is gone from it then, while the choice is kept and comes back with the line (W29).
        let steering = self.link.device.as_ref().is_some_and(|device| device.borrow().steering().is_some());
        if offline_lets_go(shows, one_host(), steering) {
            self.link_let_go();
        }
        if !available {
            // Connect stays open to say why; with nobody signed in, or a different server at the
            // address, there is no Connect.
            if shows == ConnectShows::Hidden {
                global.set_open(false);
            }
            self.link_let_go();
        }
    }

    /// Connect's reason alone, as core says it (W28): drawn on any change of what core knows,
    /// a flip of its `checking` among them. Lets go of nothing and drops no notice.
    pub(crate) fn link_connect_reason(&self) -> ConnectShows {
        if !enabled() {
            return ConnectShows::Hidden;
        }
        let shows = crate::nexus::connect_shows(self.settings.borrow().offline);
        let reason = match shows {
            ConnectShows::Reason(reason) => Some(reason),
            _ => None,
        };
        let global = self.ui.global::<ui::Linked>();
        global.set_unlinked(reason.map_or("", ConnectReason::words).into());
        global.set_unlinked_offline(reason == Some(ConnectReason::Offline));
        shows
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
        // (Connect shows no notices: every one is the toast, open or closed, C56.)
        linked.on_opened(crate::nexus::request_link_devices);
        linked.on_choose(|place| { crate::controller::with(|ctl| ctl.link_choose(place.as_str(), false)); });
        linked.on_pause(|place| { crate::controller::with(|ctl| ctl.link_choose(place.as_str(), true)); });
        linked.on_stop_steering(|| { crate::controller::with(Controller::link_let_go); });
        // Connect in Offline mode: the offline chip's "Turn off offline mode", the same path as
        // the Settings switch.
        linked.on_offline_off(|| { crate::controller::with(|ctl| ctl.switch_offline(false)); });
        linked.on_play_here(|| { crate::controller::with(Controller::link_play_here); });
        if one_host() {
            // A row under "Play on": the music moves there (or starts there, with nobody the
            // host); "This computer": the music is taken here; the offer: a start here.
            linked.on_pick(|place| { crate::controller::with(|ctl| ctl.link_connect_pick(place.as_str())); });
            linked.on_pick_here(|| { crate::controller::with(Controller::link_connect_pick_here); });
            linked.on_pick_away(|name| { crate::controller::with(|ctl| ctl.link_pick_away(name.as_str())); });
            linked.on_take_offer(|| { crate::controller::with(Controller::link_host_take_offer); });
        }
    }

    pub(crate) fn link_pick_away(&self, name: &str) {
        self.toast(words::open_first(name));
    }

    fn show_link(self: &Rc<Self>) {
        let Some(device) = &self.link.device else { return };
        let now_ms = crate::nexus::link_now_ms();
        if one_host() {
            device.advance_host_view(now_ms);
            self.link_show_press_outcomes();
        }
        let hold = !self.settings.borrow().offline && self.link.account.get().is_some_and(crate::nexus::hold_connect_rows);
        self.paint_link(now_ms, one_host(), &authorized, hold);
        // C58 (V4): a repaint when the Full kept under a summary reaches its bound, so the
        // rows that look live stop being painted then even if nothing else arrives.
        let deadline = host_view_deadline(&device.borrow(), now_ms).into_iter()
            .chain(self.link.kept_full.borrow().deadline_ms(now_ms)).min();
        self.link_arm_host_view(deadline, now_ms);
        if one_host() {
            let (shown, seat) = device.borrow().host_rule().map(|rule| (rule.shown(), Seat::of(rule))).unzip();
            self.jam_seat(seat.unwrap_or_default());
            self.link_host_shown(shown, now_ms);
        }
    }

    /// The host shown (one-host): a kept notice said while another device was shown is
    /// overtaken when a different one is shown (C56 K3); what waited is shown.
    fn link_host_shown(self: &Rc<Self>, shown: Option<Shown>, now_ms: u64) {
        let host = match shown {
            Some(Shown::There { device, .. } | Shown::Held { device }) => Some(device),
            _ => None,
        };
        let ended = self.link.kept.borrow_mut().host_shown(host, now_ms);
        if let Some(next) = ended {
            crate::nexus::trace(format_args!("linking: kept notice overtaken (another host shown)"));
            self.hide_press_notice();
            if let Some(next) = next {
                self.show_press_notice(&next);
            }
        }
    }

    fn paint_link(self: &Rc<Self>, now_ms: u64, following_mode: bool, authorized: &dyn Fn(LivePeer, u64) -> bool, hold: bool) {
        let Some(device) = &self.link.device else { return };
        let global = self.ui.global::<ui::Linked>();
        global.set_rows_held(hold);
        let (rows, selection, selected, view, summary, steering_words, measured_volume, fresh_volume) = {
            let device = device.borrow();
            let pending_slider = self.link.slider_press.get()
                .and_then(|(peer, nonce)| device.pending_absolute_volume(peer, nonce, now_ms, authorized));
            if pending_slider.is_none() {
                self.link.slider_press.set(None);
            }
            global.set_slider_target(pending_slider.unwrap_or(-1.0) as f32);
            let view = device.view(now_ms, authorized);
            let (summary, steering_words) = device.steering_presentation(view.as_ref(), now_ms, authorized);
            (device.rows(now_ms, authorized), device.steering().map(str::to_owned),
                device.selected_peer(), view, summary, steering_words, device.steering_volume(now_ms, authorized),
                device.fresh_can_set_volume(now_ms, authorized))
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
        let host_view = if following_mode { device.borrow().host_view(now_ms, authorized) } else { None };
        let (view, summary, steering) = if following_mode {
            let host = host_view.as_ref();
            let player = host.and_then(|view| view.host_player.clone());
            let current = device.borrow().host_summary(now_ms, authorized);
            let retained = self.link.shown_summary.borrow();
            let prior = retained.as_ref().filter(|item| self.link.account.get() == Some(item.peer.line.account_generation));
            let shown = host.map(|view| view.shown);
            let fresh_full = player.as_ref().is_some_and(|view| Some(view.peer) == selected && !view.stale);
            let summary = followed_summary(shown, current, prior, fresh_full);
            let following = host.is_some_and(|view| matches!(view.shown, Shown::There { .. } | Shown::Held { .. }));
            (player, summary, following)
        } else {
            let steering = selected.is_some_and(|peer| authorized(peer, now_ms));
            (view, summary, steering)
        };
        // C58: what of the Full stays painted under a summary, judged once a paint, within its
        // bound in time (core's `KeptFull`).
        let kept = self.link.kept_full.borrow_mut().judge(summary.as_ref().filter(|_| steering), view.as_ref(), now_ms);
        let facts = if steering && !host_view.as_ref().is_some_and(|host| host.dim) {
            let painted = summary.as_ref().map(|summary| (summary.peer, summary.against))
                .or_else(|| view.as_ref().filter(|view| !view.stale).map(|view| (view.peer, view.against)));
            painted.filter(|(peer, _)| Some(*peer) == selected)
                .map_or_else(RemotePlayerFacts::default, |(peer, version)|
                    device.borrow().remote_player_facts(peer, version, now_ms, authorized))
        } else {
            RemotePlayerFacts::default()
        };
        let press_waiting = if following_mode {
            host_view.as_ref().map_or_else(Default::default, |host| host.press_waiting)
        } else {
            steering_words.press_waiting
        };
        self.link.shown_play_projection.set(steering && press_waiting.playing.is_some());
        let ordinary_sound = facts.sound.and_then(|sound| sound.status.words()).unwrap_or_default();
        let sound_words = if press_waiting.show_words { press_waiting.words() } else { ordinary_sound };
        global.set_remote_sound(sound_words.into());
        global.set_ordinary_remote_sound(ordinary_sound.into());
        global.set_press_waiting(press_waiting.show_words);
        global.set_applied_sound_known(facts.sound.is_some());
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
        if following_mode {
            let taking = device.borrow().take_under_way();
            let host_keys = self.show_host(host_view.as_ref(), summary.as_ref(), taking, &roster, &kinds, &detail);
            *self.link.rows.borrow_mut() = host_keys;
            list.clear();
        } else {
            *self.link.rows.borrow_mut() = keys;
        }
        // A retained row is for display alone. Never route a press through a stale place.
        if hold {
            self.link.rows.borrow_mut().clear();
        } else if !global.get_devices().iter().eq(list.iter().cloned()) {
            global.set_devices(ModelRc::new(VecModel::from(list)));
        }
        let before = self.link.steering.replace(steering);
        if before != steering {
            self.discard_queue_undo();
        }
        if following_mode {
            global.set_chosen_device("".into());
            global.set_steering("".into());
            global.set_stale(false);
            global.set_following_host(steering);
            global.set_awaiting_full(steering && summary.is_none() && view.as_ref().is_none_or(|view| view.stale));
            global.set_partial(summary.is_some());
            self.link_offer_drawn();
            let waiting = device.borrow().play_here_pending();
            global.set_play_here_waiting(if waiting { "Waiting for the host’s queue.".into() } else { "".into() });
            global.set_transport_waiting("".into());
            global.set_steering_status("".into());
            global.set_can_set_volume(!steering || volume_painted(view.as_ref(), summary.is_some(), kept, fresh_volume));
            if !sound_words.is_empty() && let Some(name) = host_view.as_ref().and_then(|host| host.host_name.as_deref()) {
                global.set_device_line(format!("{name} · {sound_words}").into());
                global.set_device_status(sound_words.into());
            }
            self.show_link_rest(view, summary, kept, None, facts, now_ms, steering, before);
            if steering && let Some(playing) = press_waiting.playing { self.show_playing(playing); }
            self.sync_mini_link();
            return;
        }
        let name = device_name.as_deref().unwrap_or_default();
        global.set_chosen_device(name.into());
        global.set_steering(if steering { name } else { "" }.into());
        let stale = steering && summary.is_none() && view.as_ref().is_none_or(|view| view.stale);
        global.set_stale(stale);
        global.set_awaiting_full(steering && summary.is_none() && view.is_none());
        global.set_partial(summary.is_some());
        let summary_words = if press_waiting.show_words {
            press_waiting.words().into()
        } else {
            match (summary.as_ref(), facts.sound) {
                (Some(summary), Some(sound)) => sound.status.about(&summary.title),
                (Some(summary), None) => summary.about(),
                (None, _) => sound_words.into(),
            }
        };
        global.set_steering_summary(summary_words.into());
        global.set_play_here_waiting(steering_words.play_here.into());
        global.set_transport_waiting(steering_words.transport.into());
        global.set_steering_status(steering_words.status.into());
        global.set_can_set_volume(!steering || measured_volume.map_or_else(
            || volume_painted(view.as_ref(), summary.is_some(), kept, fresh_volume),
            |(_, can_set)| can_set,
        ));
        self.show_link_rest(view, summary, kept, measured_volume.map(|(level, _)| level), facts, now_ms, steering, before);
        if steering && let Some(playing) = press_waiting.playing { self.show_playing(playing); }
        self.sync_mini_link();
    }

    /// The song the followed host is on, if one is shown (see `shown_song`).
    pub(crate) fn link_host_song(&self) -> Option<String> {
        self.link.shown_song.borrow().clone().filter(|id| !id.is_empty())
    }

    pub(crate) fn link_source_key(&self) -> Option<String> {
        let shown = self.link.shown_list.borrow();
        let (peer, version, list) = shown.as_ref()?;
        let device = self.link.device.as_ref()?.try_borrow().ok()?;
        if device.selected_peer() != Some(*peer) {
            return None;
        }
        let known = device.remote_player_facts(*peer, *version, crate::nexus::link_now_ms(), &authorized);
        (known.list.as_ref() == Some(list)).then(|| list.route_key())
    }

    /// A page or card's transport follows the exact list it painted, including its peer.
    pub(crate) fn link_controls_list(self: &Rc<Self>, key: &str, playing: bool) -> bool {
        if !self.link_steering() || self.in_a_jam() {
            return false;
        }
        let shown = self.link.shown_list.borrow();
        let controls = controls_shown_list(shown.as_ref(), key, || {
            let source_key = self.link_source_key()?;
            let peer = self.link.shown_summary.borrow().as_ref().map(|summary| summary.peer)
                .or_else(|| self.link.shown.borrow().as_ref().map(|view| view.peer))?;
            Some((peer, source_key))
        });
        drop(shown);
        if controls {
            self.set_playing(playing);
        }
        controls
    }

    #[allow(clippy::too_many_arguments)]
    fn show_link_rest(self: &Rc<Self>, view: Option<RemoteView>, summary: Option<SteeringSummary>, kept: SummaryOverFull, volume: Option<f64>, facts: RemotePlayerFacts, now_ms: u64, steering: bool, before: bool) {
        if steering {
            self.show_link_player(view, summary, kept, volume, facts, now_ms, before);
        } else if before {
            // No device followed now: nothing pressed on the last one stands.
            *self.link.window_clock.borrow_mut() = WindowClock::default();
            self.link.tray_playing.set(None);
            self.bump_link_queue_revision();
            self.link.shown.borrow_mut().take();
            self.link.shown_summary.borrow_mut().take();
            self.link.shown_list.borrow_mut().take();
            self.link.shown_song.borrow_mut().take();
            self.link.read_cover.borrow_mut().take();
            self.ui.global::<ui::Linked>().set_pending_seek_duration(0.0);
            self.show_window_flags(false, true, true, false);
            self.link.kept_over.set(SummaryOverFull::Not);
            self.link.window_song.borrow_mut().take();
            self.link.volume_before_mute.set(None);
            self.ui.global::<ui::Player>().set_queue_cursor(-1);
            self.show_local_player();
        }
    }

    /// Paint the one-host Connect view. Use the same current Brief as the bar when
    /// the host's Full is still catching up. Returns the rows a pick may name.
    fn show_host(
        &self, view: Option<&HostView>, summary: Option<&SteeringSummary>, taking: bool,
        roster: &[DeviceRow], kinds: &HashMap<u64, DeviceKind>, detail: &dyn Fn(u64, &str) -> String,
    ) -> Vec<(String, LivePeer)> {
        let global = self.ui.global::<ui::Linked>();
        global.set_one_host(true);
        let mut keys = Vec::new();
        let phone = |id: u64| {
            kinds.get(&id).copied().or_else(|| roster.iter().find(|row| row.id == id).map(|row| row.kind)) == Some(DeviceKind::Phone)
        };
        let mut row = |row: &HostRow| {
            keys.push((row.peer.place.to_hex(), row.peer));
            host_device(row, &detail(row.peer.device.get(), &row.name), phone(row.peer.device.get()))
        };
        let Some(view) = view else {
            // No line has said who this computer is yet: nobody is the host.
            global.set_host_name("".into());
            global.set_host_here(false);
            global.set_device_line("".into());
            global.set_device_status("".into());
            global.set_dimmed(false);
            global.set_held_reason("".into());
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
            self.link.connect_settle.borrow_mut().painted(Vec::new(), crate::nexus::link_now_ms());
            return keys;
        };
        let mut playing_on = view.playing_on.as_ref().map(&mut row).unwrap_or_else(|| ui::HostDevice {
            name: view.host_name.as_deref().unwrap_or_default().into(), ..Default::default()
        });
        let reported = summary.map(|brief| (brief.playing, (brief.title.as_str(), brief.artist.as_str())))
            .or_else(|| view.host_player.as_ref().filter(|full| !full.stale)
                .map(|full| (
                    full.confirmed_playing,
                    full.player.full.now.as_ref().map_or(("", ""), |song| (song.title.as_str(), song.artist.as_str())),
                )))
            // PH1: music left here (nobody the host) shows its paused song as a host's does.
            .or_else(|| view.left.as_ref().map(|left| (false, (left.title.as_str(), left.artist.as_str()))));
        let (playing, song) = reported.map_or((false, None), |(playing, song)| (playing, Some(song)));
        playing_on.about = host_row_about(true, view.dim, view.press_waiting.show_words, playing, song).into();
        let at_top = |id| matches!(view.shown, Shown::There { device, .. } | Shown::Held { device } if device.get() == id);
        let play_on: Vec<_> = view.play_on.iter().filter(|row| !at_top(row.peer.device.get())).map(&mut row).collect();
        let mut not_here: Vec<_> = view.not_here.iter().filter(|row| !at_top(row.peer.device.get()))
            .map(&mut row).map(|row| ui::HostDevice { tappable: false, ..row }).collect();
        // Devices of the account seen but not on the line now, as Connect lists them today.
        let live: HashSet<u64> = view.playing_on.iter().chain(&view.play_on).chain(&view.not_here)
            .map(|row| row.peer.device.get()).collect();
        not_here.extend(roster.iter().filter(|row| !row.this_one && !at_top(row.id) && !live.contains(&row.id)).map(|row| {
            let extra = detail(row.id, &row.name);
            ui::HostDevice {
                name: if extra.is_empty() { row.name.clone() } else { format!("{} ({extra})", row.name) }.into(),
                phone: row.kind == DeviceKind::Phone, ..Default::default()
            }
        }));
        // Allow a click while following a remembered host. The handler either issues a
        // take or explains immediately why it couldn't, using the live rule at the press.
        let lines = host_lines(view, taking);
        global.set_host_name(lines.host_name.into());
        global.set_host_here(lines.host_here);
        global.set_device_line(lines.device_line.into());
        global.set_device_status("".into());
        global.set_dimmed(lines.dimmed);
        global.set_held_reason(if lines.dimmed { held_words(self.is_offline()).into() } else { "".into() });
        global.set_playing_on(playing_on);
        global.set_nothing_playing(lines.nothing_playing.into());
        global.set_plays_here(lines.plays_here.into());
        global.set_here_tappable(lines.here_tappable);
        global.set_here_moving(lines.here_moving);
        // PH1, the double press: the rows in their order (None: this computer), the top row
        // first, then "This computer" under "Play on" when it is not the host, then the others.
        let mut order = Vec::new();
        if lines.host_here {
            order.push(None);
        } else {
            order.extend(view.playing_on.as_ref().map(|row| Some(row.peer.device.get())));
            order.push(None);
        }
        order.extend(view.play_on.iter().filter(|row| !at_top(row.peer.device.get())).map(|row| Some(row.peer.device.get())));
        self.link.connect_settle.borrow_mut().painted(order, crate::nexus::link_now_ms());
        if !global.get_rows_held() && let Some(model) = rows_in_place(&global.get_play_on(), play_on) {
            global.set_play_on(model);
        }
        if !global.get_rows_held() && let Some(model) = rows_in_place(&global.get_not_here(), not_here) {
            global.set_not_here(model);
        }
        global.set_trouble(lines.trouble.into());
        global.set_offer(lines.offer.into());
        global.set_settings_line(lines.settings.into());
        let summary = format!(
            "shown {:?} judging {:?} line {:?} dim {} playing-on {:?} play-on {:?} not-here {} trouble {:?} offer {:?} settings {:?}",
            view.shown, view.judging, view.line, view.dim, view.playing_on.as_ref().map(|row| &row.name),
            view.play_on.iter().map(|row| (&row.name, row.tappable)).collect::<Vec<_>>(), view.not_here.len(),
            view.trouble, view.offer, view.settings,
        );
        if self.link.host.shown.replace(summary.clone()) != summary {
            crate::nexus::trace(format_args!("one-host: view {summary}"));
        }
        keys
    }

    /// Debug builds: `NEXUS_TEST_W20_CONTROL=<file>` holds lines the walks write in place of
    /// clicks on screens this build may not have: `take`, `pick <name>`, `offer`, and for C34's
    /// walk `minimise`, `hide` and `restore`.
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
                ("take", _) => self.link_host_pick_here(),
                ("offer", _) => self.link_host_take_offer(),
                ("save", _) => self.save_shared_queue(),
                // C34's walk: the window minimised, closed to the tray, or brought back.
                ("minimise", _) => {
                    self.ui.window().set_minimized(true);
                    crate::nexus::trace(format_args!("one-host: control minimised, visible to Requests {}", self.requests_window_visible()));
                }
                ("hide", _) => {
                    let _ = self.ui.hide();
                    crate::nexus::trace(format_args!("one-host: control hidden, visible to Requests {}", self.requests_window_visible()));
                }
                ("restore", _) => {
                    self.show_window();
                    crate::nexus::trace(format_args!("one-host: control restored, visible to Requests {}", self.requests_window_visible()));
                }
                // The media key's Play (`media_play`, Windows only): routed, else played here.
                ("media-play", _) => {
                    if !self.link_press(Press::Play(true)) {
                        self.set_playing_here(true);
                    }
                }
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

    /// The window's flags (C58): a Full kept painted under a summary; the song shown known
    /// (its clocks and seek value drawn); its like known by id (the heart); the rows of a
    /// queue the player has left (their heading blank).
    fn show_window_flags(&self, painted_full: bool, song_shown: bool, like_known: bool, old_queue: bool) {
        let linked = self.ui.global::<ui::Linked>();
        linked.set_painted_full(painted_full);
        linked.set_song_shown(song_shown);
        linked.set_like_known(like_known);
        linked.set_old_queue(old_queue);
    }

    #[allow(clippy::too_many_arguments)]
    fn show_link_player(self: &Rc<Self>, view: Option<RemoteView>, summary: Option<SteeringSummary>, kept: SummaryOverFull, volume: Option<f64>, facts: RemotePlayerFacts, now_ms: u64, was_steering: bool) {
        let (track_changed, queue_changed) = {
            let mut shown = self.link.shown.borrow_mut();
            let previous = shown.as_ref().map(|view| (view.peer, view.against.queue_number));
            let next = view.as_ref().map(|view| (view.peer, view.against.queue_number));
            if !was_steering || previous != next {
                self.ui.global::<ui::Player>().set_queue_cursor(-1);
                self.link.volume_before_mute.set(None);
            }
            // Another device painted (or none): nothing pressed on the last one stands here.
            let painted_peer = |view: Option<&RemoteView>, summary: Option<&SteeringSummary>|
                view.map(|view| view.peer).or_else(|| summary.map(|summary| summary.peer));
            if !was_steering || painted_peer(shown.as_ref(), self.link.shown_summary.borrow().as_ref())
                != painted_peer(view.as_ref(), summary.as_ref()) {
                *self.link.window_clock.borrow_mut() = WindowClock::default();
            }
            let old_summary = self.link.shown_summary.replace(summary.clone());
            // C58: under a summary of the same player, the last Full stays painted (its rows
            // above all) until the next Full.
            let old_full = painted_full(shown.as_ref(), old_summary.is_some(), self.link.kept_over.replace(kept));
            let new_full = painted_full(view.as_ref(), summary.is_some(), kept);
            let (track_changed, queue_changed) = changed_link_rows(old_full, new_full);
            let words_only = summary.is_some() && matches!(kept, SummaryOverFull::Not | SummaryOverFull::Moved { row: None });
            let cover_changed = words_only
                && self.ui.global::<ui::Player>().get_track().cover.as_str() != self.picture_of(facts.song.as_deref().unwrap_or_default());
            let track_changed = track_changed || cover_changed || summary_track(old_summary.as_ref()) != summary_track(summary.as_ref());
            let old_view = shown.as_ref().map(|view| (view.peer, view.against.queue_number, view.against.at.generation, view.stale));
            let new_view = view.as_ref().map(|view| (view.peer, view.against.queue_number, view.against.at.generation, view.stale));
            let view_changed = old_view != new_view || track_changed || queue_changed;
            if view_changed {
                self.bump_link_queue_revision();
            }
            let linked = self.ui.global::<ui::Linked>();
            let old_seek = shown.as_ref().filter(|_| old_summary.is_none() || linked.get_pending_seek_duration() > 0.0)
                .and_then(|view| view.player.full.now.as_ref());
            let new_seek = seek_entry(view.as_ref(), summary.as_ref(), facts.song.as_deref());
            // Keep an existing drag through a same-song update, including the brief interval
            // before the Full. Only the existing RemoteView goes to core as command evidence.
            if !was_steering || previous != next || old_seek.map(|entry| &entry.id) != new_seek.map(|entry| &entry.id) {
                self.invalidate_seek_gesture();
            }
            linked.set_pending_seek_duration(if summary.is_some() { new_seek.map_or(0.0, |entry| entry.duration as f32) } else { 0.0 });
            *shown = view;
            (!was_steering || track_changed, !was_steering || queue_changed)
        };
        let shown = self.link.shown.borrow();
        let shown_source = facts.list.clone().and_then(|list| {
            let (peer, version) = summary.as_ref().map(|summary| (summary.peer, summary.against))
                .or_else(|| shown.as_ref().map(|view| (view.peer, view.against)))?;
            Some((peer, version, list))
        });
        let list_changed = *self.link.shown_list.borrow() != shown_source;
        if list_changed {
            self.link.shown_list.replace(shown_source);
        }
        let kept = if summary.is_some() { kept } else { SummaryOverFull::Not };
        let in_window = kept != SummaryOverFull::Not;
        // The song painted in the window: the Full's own, or the row it moved to.
        let window_entry = match kept {
            SummaryOverFull::SameEntry => shown.as_ref().and_then(|view| view.player.full.now.as_ref()),
            SummaryOverFull::Moved { row: Some(row) } => shown.as_ref().and_then(|view| view.player.full.queue.get(row)),
            _ => None,
        };
        let song_shown = summary.is_none() || window_entry.is_some();
        let like_known = summary.is_none() || window_entry.is_some() && summary.as_ref().is_some_and(|summary| summary.entry.is_some());
        let old_queue = kept == (SummaryOverFull::Moved { row: None }) && summary.as_ref().zip(shown.as_ref())
            .is_some_and(|(summary, view)| summary.against.queue_number != view.against.queue_number);
        self.show_window_flags(in_window, song_shown, like_known, old_queue);
        let view = shown.as_ref().filter(|_| summary.is_none() || in_window).map(|view| &view.player);
        let full = view.map(|view| &view.full);
        let library = (track_changed || queue_changed || (in_window && like_known))
            .then(crate::search::current)
            .flatten();
        let lookup = library.as_deref().map(|index| {
            let mut ids: Vec<&str> = Vec::new();
            if in_window && like_known && let Some(entry) = window_entry {
                ids.push(entry.id.as_str());
            }
            if track_changed {
                if let Some(entry) = match kept {
                    SummaryOverFull::Moved { row } => row.and_then(|row| full.and_then(|full| full.queue.get(row))),
                    _ => full.and_then(|full| full.now.as_ref()),
                } {
                    ids.push(entry.id.as_str());
                }
                if let Some(id) = facts.song.as_deref() {
                    ids.push(id);
                }
            }
            if queue_changed && let Some(full) = full {
                ids.extend(full.queue.iter().map(|entry| entry.id.as_str()));
            }
            LibraryLookup::for_ids(index, ids)
        });
        *self.link.window_song.borrow_mut() = window_entry
            .filter(|_| in_window && like_known)
            .map(|entry| song_of_with(entry, lookup.as_ref()));
        let player = self.ui.global::<ui::Player>();
        let legacy_playing = summary.as_ref().map_or_else(|| view.is_some_and(|view| view.playing), |summary| summary.playing);
        let playing = facts.sound.map_or(legacy_playing, |sample| sample.status.play_wanted(legacy_playing));
        #[cfg(windows)]
        let confirmed_playing = facts.sound.map_or_else(|| summary.as_ref().map_or_else(
            || shown.as_ref().is_some_and(|view| view.confirmed_playing), |summary| summary.playing,
        ), |sound| sound.status == nexus_core::link::message::SoundStatus::Playing);
        if let Some(against) = summary.as_ref().map(|summary| summary.against).or_else(|| shown.as_ref().map(|view| view.against)) {
            self.link.window_clock.borrow_mut().painted(against, facts.sound, facts.heard_ms);
        }
        let position = match (&summary, view) {
            // The window: core's clock, from what was drawn, never the Full's stored place.
            (Some(summary), Some(_)) => {
                let duration = window_entry.map_or(0.0, |entry| f64::from(entry.duration));
                self.link.window_clock.borrow().shown(kept, summary, facts.sound, facts.heard_ms, duration, now_ms).position
            }
            (Some(_), None) => 0.0,
            (None, None) => 0.0,
            (None, Some(view)) => {
                facts.sound.map_or_else(|| view.position(now_ms), |sound| nexus_core::link::sound::position(
                    sound, view.position(facts.heard_ms),
                    view.full.now.as_ref().map_or(0.0, |entry| f64::from(entry.duration)),
                    facts.heard_ms, now_ms,
                ))
            }
        };
        let prev_position = f64::from(player.get_position());
        self.link.window_clock.borrow_mut().drew(position, now_ms);
        self.link.tray_playing.set(Some(playing));
        self.show_playing(playing);
        player.set_position(position as f32);
        player.set_buffering(false);
        player.set_reconnecting(false);
        player.set_stalled(false);
        player.set_format("".into());
        player.set_shuffle(full.is_some_and(|full| full.shuffle));
        player.set_repeat(full.map_or(0, |full| i32::from(full.repeat)));
        player.set_volume(volume.unwrap_or_else(|| full.map_or(0.0, |full| full.volume)) as f32);
        player.set_muted(facts.muted.unwrap_or(false));
        let prev_lyrics_song = if was_steering {
            self.link_host_song()
        } else {
            let id = player.get_track_id();
            (!id.is_empty()).then(|| id.to_string())
        };
        if track_changed {
            let song = match kept {
                SummaryOverFull::Moved { row } => row.and_then(|row| full.and_then(|full| full.queue.get(row))).map(|entry| song_of_with(entry, lookup.as_ref())),
                _ => full.and_then(|full| full.now.as_ref()).map(|entry| song_of_with(entry, lookup.as_ref())),
            }.map(|song| self.pictured(song));
            let track = match &summary {
                Some(_) if song.is_some() => song.as_ref().map_or_else(ui::Track::default, |song| self.link_track(song)),
                Some(summary) => self.summary_track(summary, facts.song.as_deref(), lookup.as_ref()),
                None => song.as_ref().map_or_else(ui::Track::default, |song| self.link_track(song)),
            };
            player.set_has_track(song.is_some() || summary.as_ref().is_some_and(|summary| !summary.title.is_empty()));
            player.set_track_id(song.as_ref().map_or("", |song| song.id.as_str()).into());
            *self.link.shown_song.borrow_mut() = song.as_ref().map(|song| song.id.clone())
                .or_else(|| summary.as_ref().and(facts.song.clone()));
            player.set_track(track);
            player.set_context(full.map_or("", |full| full.context.as_str()).into());
            player.set_duration(song.as_ref().map_or(0.0, |song| song.duration as f32));
            #[cfg(windows)]
            self.media_track(song.as_ref());
        } else if summary.is_some() && !in_window && facts.song.is_some() {
            let mut shown_song = self.link.shown_song.borrow_mut();
            if shown_song.as_ref() != facts.song.as_ref() {
                *shown_song = facts.song.clone();
            }
        }
        let lyrics_song_changed = prev_lyrics_song != self.link_host_song();
        let repeat_wrapped = remote_repeat_one_wrapped(
            was_steering,
            !lyrics_song_changed,
            full.map_or(0, |full| full.repeat),
            playing,
            full.and_then(|full| full.now.as_ref()).map_or(0.0, |entry| f64::from(entry.duration)),
            prev_position,
            position,
        );
        if queue_changed {
            let (rows, queued) = full.map_or_else(|| (Vec::new(), 0), |full| (
                full.queue.iter().map(|entry| self.link_track(&song_of_with(entry, lookup.as_ref()))).collect(),
                full.queue.iter().take_while(|entry| entry.queued).count(),
            ));
            let songs = full.map_or_else(Vec::new, |full| crate::playback::song_numbers(
                full.now.iter().chain(&full.queue).map(|entry| entry.id.as_str())));
            self.show_queue(songs, rows, queued);
        }
        drop(shown);
        if lyrics_song_changed || repeat_wrapped {
            self.reset_lyrics_scroll();
        }
        if (track_changed || lyrics_song_changed)
            && matches!(self.current_route(), Some(crate::controller::Route::Lyrics | crate::controller::Route::NowPlaying))
        {
            self.load_lyrics();
        }
        if !lyrics_song_changed {
            self.follow_lyrics(position);
        }
        if track_changed || list_changed {
            self.sync_playing();
        }
        self.sync_tray();
        // A followed song's heart: Liked songs is read for it if need be (B1), and the song
        // itself at once (C65).
        if track_changed {
            self.hearts_look();
            self.bar_heart_soon();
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

    fn summary_track(
        &self,
        summary: &SteeringSummary,
        song_id: Option<&str>,
        lookup: Option<&LibraryLookup<'_>>,
    ) -> ui::Track {
        let mut track = ui::Track {
            title: summary.title.as_str().into(),
            artist: summary.artist.as_str().into(),
            cover: self.picture_of(song_id.unwrap_or_default()).into(),
            ..Default::default()
        };
        if let Some(id) = song_id.filter(|id| !id.is_empty())
            && let Some(found) = lookup.and_then(|lookup| lookup.song(id))
        {
            let (artist, parts) = crate::artists::for_song(found);
            track.artist = artist.into();
            track.artists = crate::artists::to_ui_parts(&parts);
            track.artist_id = found.artist_link().into();
            if found.id == id {
                track.album = found.album.as_str().into();
                track.album_id = found.album_id.as_str().into();
            }
        }
        track
    }

    /// Re-paints the followed device's track and queue rows once this PC's copy of the library
    /// loads or updates, so artist links appear without waiting for the phone to change songs.
    pub(crate) fn refresh_link_tracks(&self) {
        if !self.link_steering() || self.in_a_jam() {
            return;
        }
        let Some(index) = crate::search::current() else { return };
        let index = index.as_ref();
        let (track, queue) = {
            let shown = self.link.shown.borrow();
            let summary = self.link.shown_summary.borrow().clone();
            if shown.is_none() && summary.is_none() {
                return;
            }
            let kept = self.link.kept_over.get();
            let in_window = summary.is_some() && kept != SummaryOverFull::Not;
            let view = shown.as_ref().filter(|_| summary.is_none() || in_window).map(|view| &view.player);
            let full = view.map(|view| &view.full);
            let shown_id = self.link.shown_song.borrow().clone();
            let mut window_song = self.link.window_song.borrow_mut();
            let lookup = {
                let mut ids: Vec<&str> = Vec::new();
                if let Some(entry) = window_song.as_ref() {
                    ids.push(entry.id.as_str());
                }
                if let Some(id) = shown_id.as_deref() {
                    ids.push(id);
                }
                if let Some(full) = full {
                    if let Some(entry) = full.now.as_ref() {
                        ids.push(entry.id.as_str());
                    }
                    ids.extend(full.queue.iter().map(|entry| entry.id.as_str()));
                }
                LibraryLookup::for_ids(index, ids)
            };
            if let Some(song) = window_song.as_mut()
                && let Some(found) = lookup.song(&song.id)
            {
                apply_library_credits(song, found);
            }
            drop(window_song);
            let song = match kept {
                SummaryOverFull::Moved { row } if summary.is_some() => {
                    row.and_then(|row| full.and_then(|full| full.queue.get(row)))
                        .map(|entry| song_of_with(entry, Some(&lookup)))
                }
                _ => full.and_then(|full| full.now.as_ref()).map(|entry| song_of_with(entry, Some(&lookup))),
            }
            .map(|song| self.pictured(song));
            let track = match &summary {
                Some(_) if song.is_some() => song.as_ref().map_or_else(ui::Track::default, |song| self.link_track(song)),
                Some(summary) => self.summary_track(summary, shown_id.as_deref(), Some(&lookup)),
                None => song.as_ref().map_or_else(ui::Track::default, |song| self.link_track(song)),
            };
            let queue = full.map(|full| {
                let rows: Vec<ui::Track> = full.queue.iter().map(|entry| self.link_track(&song_of_with(entry, Some(&lookup)))).collect();
                let queued = full.queue.iter().take_while(|entry| entry.queued).count();
                let songs = crate::playback::song_numbers(
                    full.now.iter().chain(&full.queue).map(|entry| entry.id.as_str()),
                );
                (songs, rows, queued)
            });
            (track, queue)
        };
        let player = self.ui.global::<ui::Player>();
        if player.get_has_track() {
            player.set_track(track);
        }
        if let Some((songs, rows, queued)) = queue {
            self.show_queue(songs, rows, queued);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum LinkChoice {
    Local(Option<Waiting>),
    Remote(LivePeer),
}

/// The one-host device list's second line for a row (C74): only the host carries a song
/// line, in one format whichever device it is (`Title — Artist`, or `Paused · Title — Artist`).
fn host_row_about(
    is_host: bool, dimmed: bool, waiting: bool, playing: bool, song: Option<(&str, &str)>,
) -> String {
    if !is_host || dimmed {
        return String::new();
    }
    if waiting {
        return words::WAITING_FOR_DEVICE.into();
    }
    let Some((title, artist)) = song.filter(|(title, _)| !title.is_empty()) else {
        return String::new();
    };
    let track = if artist.is_empty() { title.to_owned() } else { format!("{title} — {artist}") };
    if playing { track } else { format!("Paused · {track}") }
}

/// One of core's rows as W21's screens draw it: the duplicate detail and the icon are the
/// app's; non-host rows carry no song line (C74).
fn host_device(row: &HostRow, extra: &str, phone: bool) -> ui::HostDevice {
    ui::HostDevice {
        place: row.peer.place.to_hex().into(),
        name: if extra.is_empty() { row.name.clone() } else { format!("{} ({extra})", row.name) }.into(),
        about: host_row_about(false, false, false, false, None).into(), phone, tappable: row.tappable,
        moving: row.moving, update: row.update.as_str().into(),
    }
}

/// `Linked`'s single values from core's view. `taking` is the take already in hand.
#[derive(Debug, PartialEq)]
struct HostLines {
    host_name: String,
    host_here: bool,
    device_line: String,
    dimmed: bool,
    nothing_playing: String,
    plays_here: String,
    here_tappable: bool,
    here_moving: bool,
    trouble: String,
    offer: String,
    settings: String,
}

fn host_lines(view: &HostView, taking: bool) -> HostLines {
    HostLines {
        host_name: view.host_name.clone().unwrap_or_default(),
        host_here: matches!(view.shown, Shown::Here),
        device_line: view.line.clone(),
        dimmed: view.dim,
        nothing_playing: view.nothing_playing.clone(),
        plays_here: view.plays_here.clone(),
        // A host to take from, or music left here to take (PH1).
        here_tappable: view.host_name.is_some() || view.left.is_some(),
        here_moving: taking,
        trouble: view.trouble.clone(),
        offer: view.offer.clone(),
        settings: view.settings.clone(),
    }
}

thread_local! {
    /// The line client's status as it last said (`LineEffect::Show`), for Diagnostics.
    static LINE_STATUS: std::cell::Cell<Option<nexus_core::nexus::client::LineStatus>> = const { std::cell::Cell::new(None) };
}

/// Core's own name for one of its states ("ready", "waiting"), as it writes it.
fn core_word(value: impl serde::Serialize) -> Option<String> {
    serde_json::to_value(value).ok()?.as_str().map(str::to_owned)
}

impl Controller {
    /// What Diagnostics says of linking (W25): how this build links, the line's state as
    /// core last gave it, and whether the server judges; then the signed-in account's last
    /// refusals (C36), each with its time, who decided, a fixed cause word, and the other
    /// device's name as the notice showed it (escaped). No account, address or secret.
    pub(crate) fn link_diagnostics(&self) -> String {
        let line = LINE_STATUS.get().and_then(core_word).unwrap_or_else(|| "off".into());
        if one_host() {
            let judging = self.link.device.as_ref()
                .and_then(|device| device.try_borrow().ok()?.host_rule().map(|rule| rule.judging()))
                .and_then(core_word)
                .unwrap_or_else(|| "not yet known".into());
            format!("Linking: one host. Line: {line}. Server judges: {judging}.{}", self.refusals_text())
        } else {
            format!("Linking: steering (one-host not built in). Line: {line}. Server judges: not asked.{}{}",
                self.refusals_text(), self.steering_full_times_text())
        }
    }

    fn steering_full_times_text(&self) -> String {
        let Some(device) = self.link.device.as_ref().and_then(|device| device.try_borrow().ok()) else { return String::new() };
        let generation = crate::nexus::link_account().map(|(scope, _)| scope.generation);
        if device.selected_peer().map(|id| id.line.account_generation) != generation {
            return String::new();
        }
        let Some((name, times)) = device.steering_full_delays() else { return String::new() };
        report_full_times(name, times)
    }

    /// The last refusals, one a line, for Diagnostics' linking part (C36).
    fn refusals_text(&self) -> String {
        let held = crate::nexus::line_clock_held_back();
        let held = if held == 0 { String::new() } else { format!("\nLine clock held back on a wake left due: {held} times (a fault: please send Diagnostics)") };
        let refusals = self.link.refusals.borrow();
        if refusals.is_empty() {
            return held;
        }
        let lines: String = refusals.iter().map(|line| format!("\n  {line}")).collect();
        format!("{held}\nLast refusals (moves, and the linking connection), newest last:{lines}")
    }
}

/// The line client's status (`LineEffect::Show`) as core's one-host device hears it: Settings'
/// muted line says when the server has linking switched off (C25; X6 fault 6).
fn host_status(device: &mut LiveDevice, status: nexus_core::nexus::client::LineStatus) {
    device.host_line_status(status);
}

/// What the queue menu's Remove does with a remote view open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuRemove {
    /// Core takes the press (and says why, if it cannot go).
    ToCore,
    /// Steer mode's words for a peer that has gone.
    Toast,
    /// A held view: nothing.
    Nothing,
}

/// `goes`: one-host mode's route (None in steer mode); `reachable`: the steered peer is on the line.
fn menu_remove(goes: Option<Goes>, reachable: bool) -> MenuRemove {
    match goes {
        Some(Goes::Nowhere) => MenuRemove::Nothing,
        Some(Goes::Host) => MenuRemove::ToCore,
        _ if reachable => MenuRemove::ToCore,
        _ => MenuRemove::Toast,
    }
}

/// Connect's rows changed in place when there are as many as before, so the row holding the
/// keyboard stays (W21); a new model only when the count changes. `Some`: set this model.
fn rows_in_place(current: &ModelRc<ui::HostDevice>, rows: Vec<ui::HostDevice>) -> Option<ModelRc<ui::HostDevice>> {
    let same_shape = current.row_count() == rows.len()
        && current.as_any().downcast_ref::<VecModel<ui::HostDevice>>().is_some();
    if !same_shape {
        return Some(ModelRc::new(VecModel::from(rows)));
    }
    for (index, row) in rows.into_iter().enumerate() {
        if current.row_data(index).as_ref() != Some(&row) {
            current.set_row_data(index, row);
        }
    }
    None
}

/// The Full whose rows, modes and context are painted: the view's own with no summary, and
/// still the view's under a summary of the same player within the window's bound (`kept`,
/// core's `KeptFull`), until the next Full (C58).
fn painted_full(view: Option<&RemoteView>, summary: bool, kept: SummaryOverFull) -> Option<&Full> {
    view.filter(|_| !summary || kept != SummaryOverFull::Not).map(|view| &view.player.full)
}

/// The volume control is drawn with the painted Full: still the last one under a summary of
/// the same player (C58), so it does not vanish, nor the bar's buttons move, for that moment.
/// Under a summary, whether it can be set is the newest state's word (`fresh`): core marks the
/// kept Full stale and judges a volume press on that state, not on the Full.
fn volume_painted(view: Option<&RemoteView>, summary: bool, kept: SummaryOverFull, fresh: Option<bool>) -> bool {
    painted_full(view, summary, kept).is_some()
        && if summary { fresh.unwrap_or(false) } else { view.is_some_and(|view| view.can_set_volume) }
}

fn changed_link_rows(old: Option<&Full>, new: Option<&Full>) -> (bool, bool) {
    match (old, new) {
        (Some(old), Some(new)) => (old.now != new.now || old.context != new.context, old.queue != new.queue),
        (None, None) => (false, false),
        _ => (true, true),
    }
}

fn seek_entry<'a>(view: Option<&'a RemoteView>, summary: Option<&SteeringSummary>, song: Option<&str>) -> Option<&'a Entry> {
    let view = view?;
    let entry = view.player.full.now.as_ref()?;
    if let Some(summary) = summary
        && (view.peer != summary.peer || view.against.queue_number != summary.against.queue_number
            || song.map_or_else(|| entry.title != summary.title || entry.artist != summary.artist, |song| entry.id != song))
    {
        return None;
    }
    // A Brief from an older peer can rule a different song out by its title and artist.
    // It cannot start a gesture or change the Full's identity, generation or queue.
    Some(entry)
}

fn summary_track(summary: Option<&SteeringSummary>) -> Option<(&str, &str)> {
    summary.map(|summary| (summary.title.as_str(), summary.artist.as_str()))
}

/// Whether a followed host on Repeat One wrapped the same song from near its end back to its
/// start, so untimed lyrics return to the top as in local playback (O10 L2).
fn remote_repeat_one_wrapped(
    was_steering: bool,
    same_song: bool,
    repeat: u8,
    playing: bool,
    duration: f64,
    prev_position: f64,
    position: f64,
) -> bool {
    was_steering
        && same_song
        && repeat == 2
        && playing
        && duration > 0.0
        && prev_position >= (duration - 12.0).max(duration * 0.75)
        && position <= (duration * 0.25).min(8.0)
        && position < prev_position
}

fn report_full_times(name: &str, times: &VecDeque<SteeringFullDelay>) -> String {
    if times.is_empty() {
        return String::new();
    }
    let mut ordered: Vec<_> = times.iter().filter_map(|delay| match delay {
        SteeringFullDelay::Completed(ms) => Some(*ms),
        SteeringFullDelay::OverMinute => None,
    }).collect();
    ordered.sort_unstable();
    let median = if ordered.is_empty() {
        "no completed waits".into()
    } else {
        let middle = (ordered[(ordered.len() - 1) / 2] as f64 + ordered[ordered.len() / 2] as f64) / 2.0;
        format!("{middle} ms (completed waits)")
    };
    let worst = if ordered.len() < times.len() {
        "over a minute".into()
    } else {
        format!("{} ms", ordered[ordered.len() - 1])
    };
    let entries = times.iter().map(|delay| match delay {
        SteeringFullDelay::Completed(ms) => format!("{ms} ms"),
        SteeringFullDelay::OverMinute => "over a minute".into(),
    }).collect::<Vec<_>>().join(", ");
    let name = name.replace(char::is_control, " ");
    format!("\n{name}: time from a command’s answer to the Full that completed the player view.\n  Last {} (oldest first): {entries}. Median: {median}. Worst: {worst}.", times.len())
}

/// One-pass lookup over this PC's copy of the library (by exact id and by recording id) for a
/// known set of song ids, matching `Index::song`'s tie-breaking without walking the library once
/// per queue row.
struct LibraryLookup<'a> {
    by_id: HashMap<&'a str, &'a Song>,
    by_recording: HashMap<std::borrow::Cow<'a, str>, &'a Song>,
}

impl<'a> LibraryLookup<'a> {
    fn for_ids<'b>(index: &'a crate::search::Index, ids: impl IntoIterator<Item = &'b str>) -> Self {
        let mut wanted_ids: HashSet<&'b str> = HashSet::new();
        let mut wanted_recordings: HashSet<std::borrow::Cow<'b, str>> = HashSet::new();
        for id in ids {
            if !id.is_empty() {
                wanted_ids.insert(id);
                wanted_recordings.insert(crate::ids::recording(id));
            }
        }
        if wanted_ids.is_empty() {
            return Self { by_id: HashMap::new(), by_recording: HashMap::new() };
        }
        let mut by_id: HashMap<&'a str, &'a Song> = HashMap::with_capacity(wanted_ids.len());
        let mut by_recording: HashMap<std::borrow::Cow<'a, str>, &'a Song> = HashMap::with_capacity(wanted_recordings.len());
        for song in &index.library.songs {
            if wanted_ids.contains(song.id.as_str()) {
                by_id.entry(song.id.as_str()).or_insert(song);
            }
            let recording = crate::ids::recording(&song.id);
            if wanted_recordings.contains(&*recording) {
                match by_recording.entry(recording) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(song);
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        let replace = {
                            let key: &str = slot.key();
                            let kept = *slot.get();
                            (song.id.as_str() != key, song.id.as_str()) < (kept.id.as_str() != key, kept.id.as_str())
                        };
                        if replace {
                            slot.insert(song);
                        }
                    }
                }
            }
        }
        Self { by_id, by_recording }
    }

    fn song(&self, id: &str) -> Option<&'a Song> {
        if id.is_empty() {
            return None;
        }
        self.by_id.get(id).copied().or_else(|| {
            let recording = crate::ids::recording(id);
            self.by_recording.get(&*recording).copied()
        })
    }
}

fn apply_library_credits(song: &mut Song, found: &Song) {
    song.artist_id = found.artist_id.clone();
    song.display_artist = found.display_artist.clone();
    song.artists = found.artists.clone();
    song.album_artists = found.album_artists.clone();
    if !found.artist.is_empty() {
        song.artist = found.artist.clone();
    }
    if song.id == found.id {
        song.album_id = found.album_id.clone();
        if song.album.is_empty() {
            song.album = found.album.clone();
        }
    }
    if song.size == 0 {
        song.size = found.size;
    }
}

fn song_of(entry: &Entry) -> Song {
    let mut song = Song {
        id: entry.id.clone(), title: entry.title.clone(), artist: entry.artist.clone(),
        album: entry.album.clone(), duration: entry.duration, queued: entry.queued,
        cover_art: entry.id.clone(), ..Default::default()
    };
    if !entry.id.is_empty()
        && let Some(index) = crate::search::current()
        && let Some(found) = index.song(&entry.id)
    {
        apply_library_credits(&mut song, found);
    }
    song
}

fn song_of_with(entry: &Entry, lookup: Option<&LibraryLookup<'_>>) -> Song {
    let mut song = Song {
        id: entry.id.clone(), title: entry.title.clone(), artist: entry.artist.clone(),
        album: entry.album.clone(), duration: entry.duration, queued: entry.queued,
        cover_art: entry.id.clone(), ..Default::default()
    };
    if let Some(found) = lookup.and_then(|lookup| lookup.song(&entry.id)) {
        apply_library_credits(&mut song, found);
    }
    song
}

/// The most songs of a list sent here (or taken by "Play here") that are asked of the music
/// server one by one, where this PC's copy of the library lacks them: the one to start with,
/// those after it, then those before it. With more missing, the list plays without the rest.
const MOST_LOOKED_UP: usize = 100;
/// How long all of those may take together. The device pressed on says "<PC> isn't answering" 5 s
/// after its press (core's `NO_ANSWER_MS`), and the press and its answer each travel by the Nexus
/// server, from mobile data too: they have the other 2 s. (Core itself gives "Play here" 10 s, and
/// a press from another device 30 s.) What was found by then counts.
const LOOK_UP_FOR: std::time::Duration = std::time::Duration::from_secs(3);

/// How much before a limit a timer may end the wait for it.
const TIMER_SLACK: std::time::Duration = std::time::Duration::from_millis(100);

/// These songs, from this PC's copy of the library and, for those it lacks (new on the server, or no
/// copy yet), from the music server, one by one, for as long as they are `wanted`.
///
/// A whole list is not a few songs picked to add: `MOST_LOOKED_UP`, `LOOK_UP_FOR`. Its first is the
/// one to start with: if that can't be had, nothing is to start, and the rest are not asked for.
fn found_songs(index: Option<&Arc<crate::search::Index>>, client: Option<crate::subsonic::Client>, ids: &[String], whole_list: bool, wanted: impl Fn() -> bool) -> HashMap<String, Song> {
    let unique: HashSet<_> = ids.iter().map(String::as_str).collect();
    let mut found: HashMap<String, Song> = index.into_iter()
        .flat_map(|index| index.library.songs.iter())
        .filter(|song| unique.contains(song.id.as_str()))
        .map(|song| (song.id.clone(), song.clone())).collect();
    // An id that has changed its form since is the same recording, kept under the id asked for:
    // the other device knows the song by that.
    if let Some(index) = index {
        for id in unique.iter().filter(|id| !found.contains_key(**id)).copied().collect::<Vec<_>>() {
            if crate::ids::ok(id) && let Some(song) = index.song(id) {
                found.insert(id.to_owned(), Song { id: id.to_owned(), ..song.clone() });
            }
        }
    }
    let mut seen = HashSet::new();
    let mut missing: Vec<&str> = ids.iter().map(String::as_str).filter(|key| !found.contains_key(*key) && seen.insert(*key)).collect();
    if whole_list { missing.truncate(MOST_LOOKED_UP); }
    // (A whole list doesn't wait for the sign-in to be proven, which can take 20 s in the
    // first moments after start-up: it goes with what the copy has.)
    if let Some(client) = client.filter(|client| !whole_list || client.proven()) {
        let until = std::time::Instant::now() + LOOK_UP_FOR;
        for key in missing {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if !wanted() || (whole_list && left.is_zero()) {
                break;
            }
            let song = if whole_list { client.song_within(key, left) } else { client.song(key) };
            if let Ok(song) = song
                && crate::ids::same(&song.id, key)
            {
                found.insert(key.to_owned(), Song { id: key.to_owned(), ..song });
            } else if whole_list && ids.first().is_some_and(|first| first == key) {
                break;
            }
        }
    }
    found
}

#[derive(Clone, Copy)]
enum Find {
    Add,
    Adopt,
    /// An `Adopt` whose list was asked for, not a song of it (`any_start`).
    List,
    Pull,
}

struct Player<'a> {
    ctl: &'a Rc<Controller>,
    songs: &'a Songs,
    now_ms: u64,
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

    fn applied_song(&self) -> Option<String> {
        self.ctl.playback.borrow().current().map(|song| song.id.clone())
    }

    fn applied_sound(&self) -> Option<SoundSample> {
        self.ctl.link_sound(self.now_ms)
    }

    fn full(&self) -> Full {
        let pb = self.ctl.playback.borrow();
        let coming = pb.order.iter().skip(pb.cursor + 1).filter_map(|&index| pb.queue.get(index)).map(entry_of);
        Full::fitted(
            pb.position, pb.current().map(entry_of), coming, pb.order.len().saturating_sub(pb.cursor + 1),
            &pb.context, pb.shuffle, pb.repeat, f64::from(if pb.muted { 0.0 } else { pb.volume }),
        )
    }

    fn queue_revision(&self) -> Option<u64> {
        Some(self.ctl.playback.borrow().queue_revision)
    }

    fn applied_list(&self) -> Option<SourceList> {
        let player = self.ctl.playback.borrow();
        player.current()?;
        player.link_source.clone().or_else(|| SourceList::from_route_key(&player.source))
    }

    fn applied_muted(&self) -> Option<bool> {
        Some(self.ctl.playback.borrow().muted)
    }

    fn applied_volume(&self) -> Option<f64> {
        let player = self.ctl.playback.borrow();
        Some(f64::from(if player.muted { 0.0 } else { player.volume }))
    }

    fn apply_volume_step(&mut self, count: i8) -> Carried {
        let saved_level = self.ctl.playback.borrow().volume;
        // The local Volume wheel uses the saved level and the normal setter in either direction.
        let to = (f64::from(saved_level) + f64::from(count) * 0.05).clamp(0.0, 1.0);
        self.carry_out(&Command::Volume { to }, &Ready::Nothing, Who::Elsewhere)
    }

    fn handed(&self) -> Handed {
        let pb = self.ctl.playback.borrow();
        if pb.current().is_none() {
            return Handed::default();
        }
        let ids: Vec<_> = pb.order.iter().skip(pb.cursor).filter_map(|&index| pb.queue.get(index))
            .map(|song| song.id.clone()).collect();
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
        if matches!(command, Command::Moved) && stop_refused_for_walks() {
            return Carried::Refused;
        }
        // Play on a list, pressed elsewhere: where the song it names can't play here now, the next
        // one that can begins, else the first that can, as for this PC's own Play button. With
        // none that can it is refused below, for the song it names.
        let begun = match command {
            Command::Adopt(adopt) => adopt.begun_where(|id| self.songs.0.get(id).is_some_and(|song| !ctl.cant_play_offline(song))),
            _ => None,
        }.map(|adopt| {
            let (songs, begin) = known(self.songs, &adopt.songs, adopt.index, adopt.queued);
            (Command::Adopt(adopt), Ready::Queue(songs, begin))
        });
        let (command, ready) = begun.as_ref().map_or((command, ready), |(command, ready)| (command, ready));
        // A list from elsewhere otherwise starts with the song it names or not at all: core leaves
        // out what this PC doesn't have, and would start with a neighbour.
        if let Command::Adopt(adopt) | Command::AdoptPaused(adopt) = command
            && adopt.songs.get(adopt.index).is_none_or(|id| !self.songs.0.contains_key(id))
        {
            return Carried::Refused;
        }
        // One that is to play, and can't: with no server the song it starts with isn't here. As a
        // song pressed here: said on this PC, nothing is touched, and nothing waits to start later.
        if let Command::Adopt(adopt) = command
            && adopt.songs.get(adopt.index).and_then(|id| self.songs.0.get(id)).is_some_and(|song| ctl.cant_play_offline(song))
        {
            ctl.not_while_offline();
            ctl.link_ask_music();
            return Carried::Refused;
        }
        // Nor one taken by a press here that waited for a music server that gave no answer: it goes
        // on elsewhere. (The words are core's.) One sent here by another device starts: the server
        // may only be slow.
        if let Command::Adopt(adopt) = command && who == Who::Here && ctl.link_no_answer()
            && adopt.songs.get(adopt.index).and_then(|id| self.songs.0.get(id)).is_some_and(|song| !ctl.plays_offline(song))
        {
            return Carried::Refused;
        }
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
            // (Paused, but for something heard by itself: that goes, and the music stays paused.)
            if matches!(command, Command::Pause | Command::Moved) {
                ctl.set_playing_here(false);
            }
            return Carried::AlreadySo;
        }
        let _choice = ctl.begin_player_action(who, true);
        match (command, ready) {
            (Command::Play, _) => {
                if ctl.link.starting.get() {
                    ctl.queue_from_elsewhere();
                }
                ctl.set_playing_here(true);
            }
            (Command::Pause | Command::Moved, _) => ctl.set_playing_here(false),
            (Command::Next, _) => ctl.next_track_here(),
            (Command::Previous, _) => ctl.previous_track_here(),
            (Command::Seek { to }, _) => ctl.seek_here(*to),
            (Command::Volume { to }, _) => ctl.set_volume_here(*to as f32),
            // As the press here: with no server a song that isn't here can't play. Said on this
            // PC, nothing moves, and the other device is told that it couldn't be done.
            (Command::Jump { .. }, Ready::Entry(at)) => if ctl.upcoming_refused_offline(*at) {
                ctl.link_ask_music();
            } else {
                ctl.jump_to_upcoming_here(*at);
            },
            (Command::Remove { .. }, Ready::Entry(at)) => ctl.remove_upcoming_here(*at),
            (Command::Move { to, queued, .. }, Ready::Entry(from)) => {
                ctl.move_upcoming_here(*from, (*to as usize).min(last), *queued);
            }
            (Command::Clear { queued }, _) => ctl.clear_upcoming_here(*queued, false, false),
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
                let list = adopt.list.as_ref().filter(|list| remote_source_known(list, &songs, *begin, &ctl.playlists.borrow())).cloned();
                ctl.link_adopt(songs, *begin, queued, adopt.position, &adopt.context, play, list);
            }
            _ => {}
        }
        if ctl.ways.taken() { Carried::Changed } else { Carried::Refused }
    }
}

fn controls_shown_list(shown: Option<&(LivePeer, Against, SourceList)>, key: &str,
    current: impl FnOnce() -> Option<(LivePeer, String)>,
) -> bool {
    shown.is_some_and(|(peer, _, list)| list.route_key() == key
        && current().is_some_and(|(current_peer, current_key)| current_peer == *peer && current_key == key))
}

fn remote_source_known(list: &SourceList, songs: &[Song], start: usize, playlists: &[nexus_core::model::Playlist]) -> bool {
    match list {
        SourceList::Album { id } => songs.get(start).is_some_and(|song| song.album_id == *id),
        SourceList::Playlist { id } => playlists.iter().any(|playlist| playlist.id == *id),
        SourceList::ArtistSongs { id } => songs.get(start).is_some_and(|song| song.artist_id == *id
            || song.artists.iter().chain(&song.album_artists).any(|credit| credit.id == *id)),
        SourceList::Songs | SourceList::Downloads | SourceList::Liked => true,
    }
}

/// Debug builds: `NEXUS_TEST_W20_STOP_REFUSALS=<n>` makes the player decline its first `n`
/// stops, so that a walk can see a stop still under way when something else arrives.
fn stop_refused_for_walks() -> bool {
    use std::sync::atomic::AtomicU32;
    static LEFT: OnceLock<AtomicU32> = OnceLock::new();
    if !cfg!(debug_assertions) {
        return false;
    }
    let left = LEFT.get_or_init(|| AtomicU32::new(
        std::env::var("NEXUS_TEST_W20_STOP_REFUSALS").ok().and_then(|n| n.parse().ok()).unwrap_or(0),
    ));
    let refused = left.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).is_ok();
    if refused {
        crate::nexus::trace(format_args!("one-host: stop declined (test)"));
    }
    refused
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

/// As if another device had said it.
#[cfg(test)]
pub(crate) fn told(ctl: &Rc<Controller>, command: &Command) -> Carried {
    Player { ctl, songs: &Songs(HashMap::new()), now_ms: 0 }.carry_out(command, &Ready::Nothing, Who::Elsewhere)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c48_a_matching_list_press_falls_through_if_the_source_or_peer_is_gone() {
        use nexus_core::nexus::{client::LineId, line::PlaceId};
        let peer = LivePeer {
            line: LineId { account_generation: 1, line_generation: 1 },
            device: DeviceId::new(2).unwrap(), place: PlaceId::from_bytes([2; 16]),
        };
        let against = Against { at: nexus_core::link::message::At { generation: 1, minute: 1 }, queue_number: 1 };
        let list = SourceList::Playlist { id: "evening".into() };
        let key = list.route_key();
        let shown = (peer, against, list);
        let other = LivePeer { place: PlaceId::from_bytes([3; 16]), ..peer };
        assert!(!controls_shown_list(Some(&shown), &key, || None));
        assert!(!controls_shown_list(Some(&shown), &key, || Some((other, key.clone()))));
        assert!(controls_shown_list(Some(&shown), &key, || Some((peer, key.clone()))));
    }

    #[test]
    fn c48_a_pause_without_list_facts_falls_through_to_transport() {
        let key = SourceList::Songs.route_key();
        assert!(!controls_shown_list(None, &key, || panic!("there is no painted list")));
    }

    #[test]
    fn c48_directory_sources_are_checked_against_the_target_library() {
        use nexus_core::model::Playlist;
        let song = Song { album_id: "ours".into(), ..Default::default() };
        let songs = [song];
        let playlists = [Playlist { id: "here".into(), ..Default::default() }];
        assert!(remote_source_known(&SourceList::Album { id: "ours".into() }, &songs, 0, &playlists));
        assert!(!remote_source_known(&SourceList::Album { id: "other".into() }, &songs, 0, &playlists));
        assert!(remote_source_known(&SourceList::Playlist { id: "here".into() }, &songs, 0, &playlists));
        assert!(!remote_source_known(&SourceList::Playlist { id: "away".into() }, &songs, 0, &playlists));
    }

    /// MARK-L: Liked songs is always this account's; an artist's "All songs" is known when the
    /// song to start with is credited to that artist.
    #[test]
    fn markl_liked_and_an_artists_songs_are_checked_against_the_starting_song() {
        use nexus_core::model::Credit;
        let credit = |id: &str| Credit { id: id.into(), name: String::new(), music_brainz_id: String::new() };
        let songs = [
            Song { artist_id: "marrow".into(), ..Default::default() },
            Song { artist_id: "lead".into(), artists: vec![credit("lead"), credit("guest")], ..Default::default() },
            Song { artist_id: "lead".into(), album_artists: vec![credit("various")], ..Default::default() },
        ];
        let known = |key: &str, start| SourceList::from_route_key(key)
            .is_some_and(|list| remote_source_known(&list, &songs, start, &[]));
        assert!(known("liked", 0));
        assert!(known("artist-songs:marrow", 0));
        assert!(known("artist-songs:guest", 1), "a guest credit");
        assert!(known("artist-songs:various", 2), "the album's artist");
        assert!(!known("artist-songs:other", 0));
        assert!(!known("artist-songs:marrow", 3), "no song to start with");
    }

    #[test]
    fn s39_closing_a_replaced_seek_settles_silently_but_a_refusal_still_speaks() {
        let mut presses = HostPresses::default();
        let replaced = Nonce::from_bytes([4; 16]);
        let refused = Nonce::from_bytes([5; 16]);
        for nonce in [replaced, refused] {
            presses.pending.insert(nonce, ("Seek", Some("Pocket".into())));
        }
        let outcome = |nonce, reason| LiveEffect::PressRefused { peer: None, line: None, nonce, reason, announced: false };
        let said = presses.settle(vec![
            outcome(replaced, PressRefusalReason::Superseded),
            outcome(refused, PressRefusalReason::SelectionChanged),
        ]);
        assert_eq!(said, ["Seek wasn’t sent to Pocket. The host or its connection changed. Check Connect and try again."]);
        assert!(presses.pending.is_empty());
    }

    #[test]
    fn host_press_presentation_retires_quiet_drops_and_keeps_the_newer_title() {
        use nexus_core::nexus::{client::LineId, line::PlaceId};
        let target = LivePeer {
            line: LineId { account_generation: 1, line_generation: 1 },
            device: DeviceId::new(2).unwrap(), place: PlaceId::from_bytes([2; 16]),
        };
        let nonce = Nonce::from_bytes([4; 16]);
        let outcome = || LiveEffect::PressRefused {
            peer: Some(target), line: Some(target.line), nonce,
            reason: PressRefusalReason::SelectionChanged, announced: false,
        };
        let mut presses = HostPresses::default();
        presses.pending.insert(nonce, ("Next", None));
        assert_eq!(presses.settle(vec![outcome(), outcome()]), ["Next wasn’t sent. The host or its connection changed. Check Connect and try again."]);
        assert!(presses.pending.is_empty());

        let against = nexus_core::link::message::Against {
            at: nexus_core::link::message::At { generation: 1, minute: 1 }, queue_number: 1,
        };
        let old = SteeringSummary { peer: target, against, title: "New song".into(), artist: "Atlas".into(), playing: true, entry: None };
        let showing = Some(Shown::There { device: target.device, car: false });
        let retained = followed_summary(showing, None, Some(&old), false).unwrap();
        assert_eq!(retained.title, "New song");
        assert!(!retained.playing);
        assert!(followed_summary(showing, None, Some(&old), true).is_none());
        assert!(followed_summary(Some(Shown::Nobody), None, Some(&old), false).is_none());
    }

    #[test]
    fn a_windows_press_at_the_held_view_deadline_routes_locally_before_the_next_tick() {
        use nexus_core::nexus::{account::Name, client::LineId, line, proto::Speaks};
        let device = LinkDevice::new(LiveDevice::one_host(Here::Pc, 7));
        let line = LineId { account_generation: 1, line_generation: 1 };
        let me = line::Place {
            place: line::PlaceId::from_bytes([1; 16]), device: DeviceId::new(1).unwrap(),
            name: Name::new("This computer").unwrap(), kind: DeviceKind::Pc, speaks: Speaks::new(1, 1).unwrap(),
        };
        let host = DeviceId::new(2).unwrap();
        device.borrow_mut().ready(line, line::Ready {
            place: me.place, places: PlaceList::new(vec![me.clone()]).unwrap(),
            revisions: line::Revisions { record: 0, queue: 0, recent: 0 },
        }, 10);
        device.borrow_mut().host_heard(Heard::Word { line, word: line::Word {
            n: 1, device: Some(host), act: Act::new(1), away: false, car: false, seen: 0,
        } }, 11);
        device.borrow_mut().close(line, 37);
        let replacement = LineId { line_generation: 2, ..line };
        device.borrow_mut().ready(replacement, line::Ready {
            place: me.place, places: PlaceList::new(vec![me]).unwrap(),
            revisions: line::Revisions { record: 0, queue: 0, recent: 0 },
        }, 100);
        device.borrow_mut().close(replacement, 250);
        let deadline = 37 + nexus_core::link::host::HELD_MS;
        device.advance_host_view(deadline - 1);
        assert_eq!(device.borrow().host_route(Pressed::Transport), Some(Route::Disabled));
        device.advance_host_view(deadline);
        assert_eq!(device.borrow().host_route(Pressed::Transport), Some(Route::Here));
    }

    #[test]
    fn c42_r3_a_direct_windows_let_go_drains_before_painting() {
        use nexus_core::nexus::{account::Name, client::LineId, line, proto::Speaks};

        struct NoPlayerWork;
        impl LivePlayer for NoPlayerWork {
            fn catch_up(&mut self) -> bool { unreachable!() }
            fn facts(&self) -> LiveFacts { unreachable!() }
            fn brief(&self) -> Brief { unreachable!() }
            fn full(&self) -> Full { unreachable!() }
            fn handed(&self) -> nexus_core::link::message::Handed { unreachable!() }
            fn has_song(&self) -> bool { unreachable!() }
            fn entry_at(&self, _: usize) -> Option<String> { unreachable!() }
            fn ahead(&self) -> Vec<String> { unreachable!() }
            fn to_come(&self) -> usize { unreachable!() }
            fn carry_out(&mut self, _: &Command, _: &Ready, _: Who) -> Carried { unreachable!() }
        }

        let device = LinkDevice::new(LiveDevice::one_host(Here::Pc, 7));
        let line = LineId { account_generation: 1, line_generation: 1 };
        let place = |id: u8, name: &str, kind| line::Place {
            place: line::PlaceId::from_bytes([id; 16]),
            device: DeviceId::new(u64::from(id)).unwrap(),
            name: Name::new(name).unwrap(),
            speaks: Speaks::new(1, 1).unwrap(),
            kind,
        };
        let own = place(1, "This PC", DeviceKind::Pc);
        let host = place(2, "Host", DeviceKind::Phone);
        let rival = place(3, "Rival", DeviceKind::Pc);
        device.borrow_mut().ready(line, line::Ready {
            place: own.place,
            places: PlaceList::new(vec![own, host.clone(), rival.clone()]).unwrap(),
            revisions: line::Revisions { record: 0, queue: 0, recent: 0 },
        }, 10);
        device.borrow_mut().host_heard(Heard::Word { line, word: line::Word {
            n: 1, device: Some(host.device), act: Act::new(1), away: false, car: false, seen: 0,
        } }, 11);
        let selected = LivePeer { line, place: host.place, device: host.device };
        assert_eq!(device.borrow().selected_peer(), Some(selected));

        let turn = LiveTurn { now_ms: 12, authorized: &|peer, _| peer == selected, player: &mut NoPlayerWork };
        let key = Nonce::from_bytes([1; 16]);
        assert!(device.borrow_mut().press(None, Press::Volume(0.4), key, &turn).is_empty());
        assert!(device.borrow_mut().take_press_outcomes().is_empty());
        device.borrow_mut().let_go();
        assert_eq!(device.borrow().selected_peer(), Some(selected));
        assert!(device.borrow_mut().take_press_outcomes().is_empty(), "let_go left an outcome before painting");
        device.outcomes.borrow_mut().clear();
        let next = Nonce::from_bytes([2; 16]);
        let mut turn = turn;
        assert!(device.borrow_mut().press_on_player(None, Press::Next, next, &mut turn).is_empty());
        device.borrow_mut().host_heard(Heard::Word { line, word: line::Word {
            n: 2, device: Some(rival.device), act: Act::new(2), away: false, car: false, seen: 0,
        } }, 13);
        let mut presses = HostPresses::default();
        presses.pending.insert(next, ("Next", None));
        assert_eq!(presses.settle(std::mem::take(&mut *device.outcomes.borrow_mut())),
            ["Next wasn’t sent. The host or its connection changed. Check Connect and try again."]);
    }

    /// C37 R5: the line's refusal in the record: the status and what answered, nothing else.
    #[test]
    fn a_line_refusal_is_one_line_with_its_status_and_who_answered() {
        use nexus_core::nexus::client::{AppScope, LineRefusal};
        use crate::app_nexus_calls::{AccountId, BackendId, SessionId};
        let scope = AppScope {
            generation: 1, backend: BackendId::from_bytes([7; 16]), account: AccountId::new(4).unwrap(),
            session: SessionId::new(9).unwrap(), restore: 1, life: 1,
        };
        let ours = line_refusal_line("2026-12-02 19:00:00", LineRefusal { serial: 1, status: 403, from_server: true, scope });
        assert_eq!(ours, "2026-12-02 19:00:00 linking connection refused: status 403; the Nexus server's own refusal");
        let front = line_refusal_line("2026-12-02 19:00:01", LineRefusal { serial: 2, status: 403, from_server: false, scope });
        assert!(front.ends_with("status 403; not the Nexus server's own answer (a proxy's or a front's page)"));
        assert!(!front.contains('\n') && !front.contains("http"));
    }

    /// C36 review M3: each account has its own refusals file; it keeps the last twenty, one
    /// line each, and reads back what it wrote.
    #[test]
    fn refusals_are_kept_per_account_the_last_twenty() {
        let settings = Path::new("/profile/settings.json");
        let mine = refusals_path(settings, "00ff", 7);
        assert_ne!(mine, refusals_path(settings, "00ff", 8), "another account");
        assert_ne!(mine, refusals_path(settings, "0aff", 7), "another server");
        assert_eq!(mine.parent(), settings.parent());
        let lines: VecDeque<String> = (0..25).map(|n| format!("2026-12-02 17:{n:02}:00 refused: \"Pocket\"; decided by the other device; cause busy")).collect();
        let back = read_refusals(&write_refusals(&lines));
        assert_eq!(back.len(), REFUSALS_KEPT);
        assert_eq!(back.front().unwrap(), &lines[5]);
        assert_eq!(back.back().unwrap(), &lines[24]);
        assert!(read_refusals(b"").is_empty());
    }

    /// C56: Connect draws no message of its own, in either form (steering's panel, one-host's
    /// panel; wide beside the page or lying over it, the same component): every notice is the
    /// toast. Every text Connect draws is one of these: its heading, its rows, and the standing
    /// states (why linking can't work is `UnlinkedView`'s, kept as it was). A new text in either
    /// panel, a note at its foot among them, fails here until it is looked at.
    #[test]
    fn c56_connect_draws_no_message_line() {
        let chrome = include_str!("../ui/chrome.slint");
        let panel = |name: &str| {
            let from = chrome.find(&format!("export component {name} inherits")).unwrap();
            let rest = &chrome[from + 1..];
            &chrome[from..from + 1 + rest.find("\ncomponent ").into_iter().chain(rest.find("\nexport component ")).min().unwrap()]
        };
        // Every `text:` in the panel, also one inside a one-line `Text { text: …; }` (K6).
        let texts = |body: &str| body.match_indices("text:").filter(|(at, _)| !body[..*at].ends_with('-'))
            .map(|(at, _)| body[at..at + body[at..].find(';').unwrap() + 1].lines().next().unwrap().to_owned()).collect::<Vec<_>>();
        let steer = [
            "text: \"Connect\";", "text: \"Signed in as \" + Settings.nexus-signed-in-as;", "text: \"This PC\";",
            "text: \"Steering \" + Linked.chosen-device",
            "text: Linked.play-here-waiting == \"\" ? \"Play here\" : Linked.play-here-waiting;", "text: \"Stop steering\";",
            "text: device.name;", "text: device.about;", "text: device.detail;", "text: device.update;",
            "text: \"No other device is linked yet.\";",
        ];
        assert_eq!(texts(panel("ConnectPanel")), steer, "steering's Connect");
        let host = [
            "text: \"Connect\";", "text: \"Signed in as \" + Settings.nexus-signed-in-as;", "text: Linked.held-reason;",
            "text: Linked.nothing-playing;", "text: Linked.plays-here;", "text: \"Play on\";",
            "text: \"No other device is here just now.\";", "text: \"Not here just now\";",
        ];
        assert_eq!(texts(panel("HostConnectPanel")), host, "one-host Connect");
        for slint in [chrome, include_str!("../ui/types.slint"), include_str!("../ui/app.slint")] {
            assert!(!slint.contains("Linked.note") && !slint.contains("note-kept"), "no note for Connect to draw");
        }
        let linked = include_str!("../ui/types.slint");
        let linked = &linked[linked.find("export global Linked {").unwrap()..];
        let linked = &linked[..linked.find("\n}").unwrap()];
        // No message property in the Linked global at all (K6): nothing a sub-component could
        // draw at Connect's foot unseen by the lists above.
        let properties = linked.lines().map(str::trim)
            .filter_map(|line| line.split_once("property <").and_then(|(_, rest)| rest.split_once("> ")))
            .map(|(_, name)| name.trim_end_matches(';').split([':', ' ', ';']).next().unwrap().to_owned()).collect::<Vec<_>>();
        assert!(properties.len() > 40 && properties.iter().any(|name| name == "held-reason"), "{properties:?}");
        for name in &properties {
            assert!(!["note", "notice", "message", "kept", "outcome", "toast", "said", "refus"].iter().any(|word| name.contains(word)),
                "the Linked global holds no notice: {name}");
        }
        // The glue shows every press notice as the toast, Connect open or closed.
        let glue = include_str!("link.rs");
        let show = &glue[glue.rfind("fn show_press_notice(self: &Rc<Self>").unwrap()..];
        let show = &show[..show.find("\n    }\n").unwrap()];
        assert!(show.contains("self.toast_link_outcome(&said.words, said.kept_until_read());") && !show.contains("get_open"), "{show}");
    }

    /// W28, M3: Offline switched on while steering lets go of the device (steer mode only).
    #[test]
    fn offline_switched_on_while_steering_lets_go_of_the_device() {
        let offline = ConnectShows::Reason(ConnectReason::Offline);
        assert!(offline_lets_go(offline, false, true));
        assert!(!offline_lets_go(offline, false, false), "nothing steered");
        assert!(!offline_lets_go(offline, true, true), "one-host: no steering to drop");
        for other in [ConnectShows::Hidden, ConnectShows::Linking, ConnectShows::Reason(ConnectReason::CantReach),
            ConnectShows::Reason(ConnectReason::Connecting), ConnectShows::Reason(ConnectReason::TooOld)] {
            assert!(!offline_lets_go(other, false, true), "{other:?}");
        }
    }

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

    fn core_row(name: &str, device: u64, moving: bool) -> HostRow {
        let line = nexus_core::nexus::client::LineId { account_generation: 1, line_generation: 1 };
        let peer = LivePeer { line, place: nexus_core::nexus::line::PlaceId::from_bytes([device as u8; 16]), device: DeviceId::new(device).unwrap() };
        HostRow { peer, name: name.into(), about: "Playing Side A".into(), tappable: !moving, moving, update: String::new() }
    }

    fn view(shown: Shown, line: &str, dim: bool) -> HostView {
        HostView {
            judging: nexus_core::link::host::Judging::Yes, shown, host_name: Some("Study PC".into()), line: line.into(), dim,
            playing_on: Some(core_row("Study PC", 2, false)), nothing_playing: String::new(), plays_here: String::new(),
            play_on: vec![core_row("Tablet", 3, true)], not_here: Vec::new(), trouble: "Study PC isn't answering.".into(),
            offer: "Play on this computer".into(), offer_play: None, settings: String::new(), host_player: None, press_waiting: Default::default(),
            left: None,
        }
    }

    /// PH1: nobody is the host and core offers the phone's restored queue: "This computer" can
    /// be clicked to take it; nothing else on the screen changes (no host, no device line).
    #[test]
    fn this_computer_takes_music_left_here() {
        let phone = core_row("Pixel", 2, false);
        let mut left = view(Shown::Nobody, "", false);
        left.host_name = None;
        left.trouble = String::new();
        left.offer = String::new();
        left.left = Some(nexus_core::link::device::LeftMusic { peer: phone.peer, title: "Glass Harbour".into(), artist: "Wren".into() });
        let lines = host_lines(&left, false);
        assert!(lines.here_tappable);
        assert_eq!((lines.host_name.as_str(), lines.host_here, lines.device_line.as_str()), ("", false, ""));
        // Nobody the host and nothing left: as today, "This computer" has nothing to take.
        left.left = None;
        assert!(!host_lines(&left, false).here_tappable);
    }

    #[test]
    fn the_screens_show_the_held_view_and_why_play_cannot_go() {
        let host = DeviceId::new(2).unwrap();
        let there = host_lines(&view(Shown::There { device: host, car: false }, "Playing on Study PC", false), false);
        assert_eq!((there.host_name.as_str(), there.host_here, there.device_line.as_str(), there.dimmed), ("Study PC", false, "Playing on Study PC", false));
        assert_eq!((there.trouble.as_str(), there.offer.as_str(), there.here_tappable), ("Study PC isn't answering.", "Play on this computer", true));
        // The held row can explain the refusal while the host cannot be reached.
        let held = host_lines(&view(Shown::Held { device: host }, "Playing on Study PC", true), false);
        assert!(held.dimmed && held.here_tappable);
        assert_eq!(held_words(false), "Waiting for the host connection.");
        assert!(host_lines(&view(Shown::Here, "", false), false).host_here);
        // A row: core's tappable and moving, the app's duplicate detail and icon.
        let tablet = host_device(&core_row("Tablet", 3, true), "Tablet · 03", true);
        assert_eq!(tablet.name.as_str(), "Tablet (Tablet · 03)");
        assert!(tablet.moving && !tablet.tappable && tablet.phone);
    }

    fn row(name: &str, moving: bool) -> ui::HostDevice {
        ui::HostDevice { name: name.into(), moving, tappable: true, ..Default::default() }
    }

    #[test]
    fn settings_say_when_the_server_has_linking_switched_off() {
        let mut device = LiveDevice::one_host(Here::Pc, 7);
        host_status(&mut device, nexus_core::nexus::client::LineStatus::Unsupported);
        let view = device.host_view(0, &|_, _| false).expect("a one-host view");
        let lines = host_lines(&view, false);
        assert_eq!(lines.settings, words::SERVER_LINKING_OFF);
    }

    #[test]
    fn the_queue_menu_s_remove_goes_where_core_routes_it() {
        // One-host mode, routed to the host: core takes it even when the host has just left the
        // line (core's words), never the steer toast.
        assert_eq!(menu_remove(Some(Goes::Host), false), MenuRemove::ToCore);
        assert_eq!(menu_remove(Some(Goes::Host), true), MenuRemove::ToCore);
        assert_eq!(menu_remove(Some(Goes::Nowhere), true), MenuRemove::Nothing);
        // Steer mode as before.
        assert_eq!(menu_remove(None, true), MenuRemove::ToCore);
        assert_eq!(menu_remove(None, false), MenuRemove::Toast);
    }

    #[test]
    fn connect_rows_change_in_place_while_their_count_holds() {
        let model = ModelRc::new(VecModel::from(vec![row("B", false), row("C", false)]));
        let before = model.clone();
        // One row's state changes: the same model, that row set in place.
        assert!(rows_in_place(&model, vec![row("B", true), row("C", false)]).is_none());
        assert!(before.row_data(0).unwrap().moving);
        // A row comes or goes: a new model.
        let grown = rows_in_place(&model, vec![row("B", true), row("C", false), row("D", false)]).unwrap();
        assert_eq!(grown.row_count(), 3);
        // A model that is not ours (the default) is replaced, not written into.
        assert!(rows_in_place(&ModelRc::default(), Vec::new()).is_some());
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
    fn a_gapless_change_to_the_next_song_stays_sounding() {
        // Track 7 sounding, 8 preloaded; the output runs on into 8: still sounding, no gap.
        let (_, kept) = fresh_output(None, true, [7, 8], Some(Some((7, 59.0))), 1_000);
        let (sounding, kept) = fresh_output(kept, true, [7, 8], Some(Some((7, 59.8))), 1_250);
        assert!(sounding);
        let (sounding, kept) = fresh_output(kept, true, [7, 8], Some(Some((8, 0.1))), 1_400);
        assert!(sounding, "the song change itself is not a quiet moment");
        // The player has made 8 current; the output moves on in it.
        let (sounding, kept) = fresh_output(kept, true, [8, 0], Some(Some((8, 0.3))), 1_650);
        assert!(sounding);
        // A repeat-one wrap (same track, back to its start) keeps sounding as it moves on.
        let (sounding, kept) = fresh_output(kept, true, [8, 0], Some(Some((8, 0.0))), 1_700);
        assert!(sounding);
        let (sounding, kept) = fresh_output(kept, true, [8, 0], Some(Some((8, 0.2))), 1_900);
        assert!(sounding);
        // A seek clears what was waiting: no output for a moment is not carried over.
        let (_, cleared) = fresh_output(kept, true, [9, 0], Some(None), 2_000);
        assert!(!fresh_output(cleared, true, [9, 0], Some(Some((9, 30.0))), 2_100).0);
        // A change after output had stopped moving (stale) does not become sound.
        let (_, stale) = fresh_output(None, true, [7, 8], Some(Some((7, 10.0))), 0);
        assert!(!fresh_output(stale, true, [7, 8], Some(Some((8, 0.1))), 5_000).0);
        // The last song ending is quiet (the player no longer means to play).
        assert!(!fresh_output(kept, false, [8, 0], Some(Some((8, 0.4))), 2_000).0);
    }

    #[test]
    fn quit_waits_only_on_a_live_line() {
        assert!(leave_waits(true, true));
        // Still opening (no Ready) or down: nothing to say it on, no wait.
        assert!(!leave_waits(true, false));
        assert!(!leave_waits(false, false));
    }

    #[test]
    fn another_account_is_not_fenced_by_this_one_s_stop() {
        let host = HostDrive::default();
        host.fence.set(Act::new(5));
        host.fence_committed.set(true);
        host.offer_start.set(Act::new(6));
        host.account_changed();
        assert_eq!(host.fence.get(), None);
        assert!(!host.fence_committed.get());
        assert_eq!(host.offer_start.get(), None);
    }

    #[test]
    fn a_press_sent_to_the_host_cancels_an_offer_still_loading() {
        let host = HostDrive::default();
        host.offer_start.set(Act::new(6));
        host.sent_to_host();
        assert_eq!(host.offer_start.get(), None);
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

    struct WindowTestPlatform;

    impl slint::platform::Platform for WindowTestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::platform::PlatformError> {
            use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
    }

    fn with_player_window(run: impl FnOnce(&Rc<Controller>)) {
        // (What its controller posts must not reach a test holding the window's loop.)
        let _apart = crate::controller::test_loop::apart();
        slint::platform::set_platform(Box::new(WindowTestPlatform)).unwrap();
        let dir = std::env::temp_dir().join(format!("nexus-player-window-{}", fastrand::u64(..)));
        let paths = config::Paths::in_dir(&dir);
        let ui = ui::MainWindow::new().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1143.0, 746.0));
        ui.show().unwrap();
        ui.global::<ui::App>().set_signed_in(true);
        let mut ctl = Controller::assemble(ui, paths);
        ctl.link.device = Some(LinkDevice::new(LiveDevice::one_host(Here::Pc, 1)));
        let ctl = Rc::new(ctl);
        run(&ctl);
        drop(ctl);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn discarding_a_player_in_either_account_reset_order_follows_the_new_host() {
        use nexus_core::nexus::{account::Name, client::LineId, line, proto::Speaks};

        with_player_window(|ctl| {
            let place = |id, name| line::Place {
                place: line::PlaceId::from_bytes([id; 16]),
                device: DeviceId::new(u64::from(id)).unwrap(),
                name: Name::new(name).unwrap(),
                kind: DeviceKind::Pc,
                speaks: Speaks::new(1, 1).unwrap(),
            };
            let own = place(1, "Cove");
            let rival = place(2, "Fern");
            let ready = || line::Ready {
                place: own.place,
                places: PlaceList::new(vec![own.clone(), rival.clone()]).unwrap(),
                revisions: line::Revisions { record: 0, queue: 0, recent: 0 },
            };
            let device = ctl.link.device.as_ref().unwrap();
            for (generation, reset_first) in [(1, true), (3, false)] {
                let old = LineId { account_generation: generation, line_generation: 1 };
                let next = LineId { account_generation: generation + 1, line_generation: 1 };
                ctl.replace_queue_at(vec![Song { id: "one".into(), duration: 240, ..Song::default() }], 0, 0.0, 0, "");
                ctl.playback.borrow_mut().playing = true;
                let act = {
                    let mut live = device.borrow_mut();
                    live.ready(old, ready(), 1);
                    let act = live.activated(false, false, 2).unwrap();
                    live.host_sounding(true);
                    live.host_heard(Heard::Word { line: old, word: line::Word {
                        n: 1, device: Some(own.device), act: Some(act), away: false, car: false, seen: 1,
                    } }, 3);
                    live.close(old, 4);
                    act
                };
                ctl.link.host.seen.set(Some(Seen { has: true, playing: true, queue: 1, act: Some(act) }));
                // The reset takes away the sample that would identify the transition to empty.
                // Forced sign-out and a server change have no intentional leave report.
                if reset_first {
                    ctl.link.host.account_changed();
                    assert!(ctl.link.host.seen.get().is_none());
                }
                ctl.stop_playback();
                if !reset_first {
                    ctl.link.host.account_changed();
                }
                let mut live = device.borrow_mut();
                live.ready(next, ready(), 5);
                live.host_heard(Heard::Word { line: next, word: line::Word {
                    n: 2, device: Some(rival.device), act: Act::new(2), away: false, car: false, seen: 0,
                } }, 6);
                assert_eq!(live.host_rule().unwrap().shown(), Shown::There { device: rival.device, car: false }, "account reset first: {reset_first}");
                assert_eq!(live.selected_peer(), Some(LivePeer { line: next, place: rival.place, device: rival.device }));
            }
        });
    }

    struct C50Window<'a> {
        ctl: &'a Rc<Controller>,
        device: &'a LinkDevice,
        following: bool,
        peer: LivePeer,
        own: nexus_core::nexus::line::Place,
        host: nexus_core::nexus::line::Place,
    }

    impl<'a> C50Window<'a> {
        fn new(ctl: &'a Rc<Controller>, following: bool) -> Self {
            Self::named(ctl, following, "Pocket")
        }

        fn named(ctl: &'a Rc<Controller>, following: bool, host_name: &str) -> Self {
            use nexus_core::nexus::{account::Name, client::LineId, line, proto::Speaks};
            ctl.ui.global::<ui::Linked>().set_one_host(following);
            let core = if following { LiveDevice::one_host(Here::Pc, 5) } else { LiveDevice::new(Here::Pc) };
            let device = ctl.link.device.as_ref().unwrap();
            device.core.replace(core);
            let line = LineId { account_generation: 1, line_generation: 1 };
            let place = |id: u8, name, kind| line::Place {
                place: line::PlaceId::from_bytes([id; 16]), device: DeviceId::new(u64::from(id)).unwrap(),
                name: Name::new(name).unwrap(), kind, speaks: Speaks::new(1, 1).unwrap(),
            };
            let own = place(1, "This PC", DeviceKind::Pc);
            let host = place(2, host_name, DeviceKind::Phone);
            let peer = LivePeer { line, place: host.place, device: host.device };
            device.borrow_mut().ready(line, line::Ready {
                place: own.place, places: PlaceList::new(vec![own.clone(), host.clone()]).unwrap(),
                revisions: line::Revisions { record: 0, queue: 0, recent: 0 },
            }, 100);
            let rig = Self { ctl, device, following, peer, own, host };
            if following {
                device.borrow_mut().host_heard(Heard::Word { line, word: line::Word {
                    n: 1, device: Some(rig.host.device), act: Act::new(1), away: false, car: false, seen: 0,
                } }, 100);
                rig.deliver(line::ToPeer { to: rig.own.place, nonce: Nonce::from_bytes([1;16]), kind: line::PeerKind::State,
                    number: None, payload: line::Payload::read(rig.state(4, true).to_string().as_bytes()).unwrap(),
                }, 100);
            } else {
                assert!(rig.turn(100, |device, turn| device.steer(peer, turn)));
                rig.read(Want::Brief, 1, 100);
            }
            rig.paint(100);
            rig
        }

        fn state(&self, generation: u64, playing: bool) -> serde_json::Value {
            serde_json::json!({
                "speaks": self.device.borrow().speaks_now(), "at":[generation, 0], "queue_number":1,
                "can_set_volume":true, "busy":false, "playing":playing, "title":"North Arcade",
                "artist":"Pine Atlas", "steering":"", "can_start":true, "intends":playing,
                // One-host mode: a press for the phone says until when it is good, by this.
                "clock":100,
            })
        }

        fn turn<T>(&self, now_ms: u64, f: impl FnOnce(&mut LiveDevice, &LiveTurn<'_>) -> T) -> T {
            let songs = Songs::default();
            let mut player = Player { ctl: self.ctl, songs: &songs, now_ms };
            let allow = |known, _| known == self.peer;
            let turn = LiveTurn { now_ms, authorized: &allow, player: &mut player };
            f(&mut self.device.borrow_mut(), &turn)
        }

        fn deliver(&self, reply: nexus_core::nexus::line::ToPeer, now_ms: u64) {
            let songs = Songs::default();
            let mut player = Player { ctl: self.ctl, songs: &songs, now_ms };
            let allow = |known, _| known == self.peer;
            let mut turn = LiveTurn { now_ms, authorized: &allow, player: &mut player };
            self.device.borrow_mut().receive(MarkedPeer::at_ingress(self.peer.line, reply.forward(&self.host)), &mut turn);
        }

        fn reply(&self, ask: nexus_core::nexus::line::ToPeer, body: serde_json::Value, now_ms: u64) {
            use nexus_core::nexus::line;
            self.deliver(line::ToPeer { to: self.own.place, nonce: ask.nonce, kind: line::PeerKind::Answer,
                number: ask.number, payload: line::Payload::read(body.to_string().as_bytes()).unwrap(),
            }, now_ms);
        }

        fn read(&self, want: Want, key: u8, at: u64) {
            let look = self.turn(at, |device, turn| device.ask(self.peer, LiveAsk::Look(want), Nonce::from_bytes([key;16]), turn)).unwrap();
            let LiveEffect::Send { peer: ask, .. } = look else { unreachable!() };
            let mut state = self.state(4, true);
            if want == Want::Full {
                state["full"] = serde_json::json!({
                    "now":{"id":"hill","title":"North Arcade","artist":"Pine Atlas","duration":230},
                    "position":12, "queue":[], "more":0, "context":"Evening", "shuffle":false, "repeat":0, "volume":0.75
                });
            }
            self.reply(ask, state, at);
        }

        fn pause(&self, at: u64) -> nexus_core::nexus::line::ToPeer {
            let aim = self.ctl.link.shown_summary.borrow().as_ref().unwrap().aim();
            self.turn(at, |device, turn| device.press_on_summary(&aim, Press::Play(false), Nonce::from_bytes([2;16]), turn))
                .into_iter().find_map(|effect| match effect {
                    LiveEffect::Send { peer, .. } => Some(peer),
                    _ => None,
                }).unwrap()
        }

        fn answer_pause(&self, ask: nexus_core::nexus::line::ToPeer, at: u64) {
            let answer = if self.following { "done" } else { "changed" };
            self.reply(ask, serde_json::json!({(answer): true, "state": self.state(5, false)}), at);
            self.paint(at);
        }

        fn paint(&self, at: u64) {
            self.ctl.paint_link(at, self.following, &|known, _| known == self.peer, false);
        }
    }

    /// PH1: the PC followed the phone; the phone's app was started again with its queue
    /// restored (the server names nobody; its state is paused with a song). Connect's top row
    /// is the phone with that song, "This computer" can be clicked, and the row can be clicked.
    fn ph1_left_rig(ctl: &Rc<Controller>) -> C50Window<'_> {
        use nexus_core::nexus::line;
        let rig = C50Window::named(ctl, true, "Pocket");
        TEST_LINE_PEER.set(Some(rig.peer));
        let now = crate::nexus::link_now_ms();
        rig.device.borrow_mut().host_heard(Heard::Word { line: rig.peer.line, word: line::Word {
            n: 2, device: None, act: None, away: false, car: false, seen: 0,
        } }, now);
        // The PC's routine look at the phone, answered paused with its restored song.
        let look = rig.turn(now, |device, turn| device.ask(rig.peer, LiveAsk::Look(Want::Brief), Nonce::from_bytes([9; 16]), turn)).unwrap();
        let LiveEffect::Send { peer: ask, .. } = look else { unreachable!() };
        rig.reply(ask, rig.state(5, false), now);
        rig.paint(now);
        let linked = ctl.ui.global::<ui::Linked>();
        assert!(linked.get_host_name().is_empty() && !linked.get_host_here());
        assert_eq!(linked.get_playing_on().name.as_str(), "Pocket");
        assert_eq!(linked.get_playing_on().about.as_str(), "Paused · North Arcade — Pine Atlas");
        assert!(linked.get_playing_on().tappable, "the phone can still be started there");
        assert!(linked.get_here_tappable(), "\"This computer\" takes it");
        rig
    }

    #[test]
    fn ph1_this_computer_clicked_takes_the_music_left_here() {
        with_player_window(|ctl| {
            let _rig = ph1_left_rig(ctl);
            let device = ctl.link.device.as_ref().unwrap();
            assert!(!device.borrow().take_under_way());
            ctl.link_host_pick_here();
            assert!(device.borrow().take_under_way(), "the take is under way");
            assert!(ctl.link.host_presses.borrow().pending.values().any(|(name, _)| *name == PLAY_HERE));
            TEST_LINE_PEER.set(None);
        });
    }

    #[test]
    fn ph1_the_left_row_clicked_starts_it_there_as_before() {
        with_player_window(|ctl| {
            let rig = ph1_left_rig(ctl);
            // The row's click (`Linked.pick(place)`) finds the phone, and core starts it there as
            // a "Play on" row's click does (core: `ph1_the_left_device_can_still_be_started_there`).
            let place = rig.peer.place.to_hex();
            assert_eq!(ctl.ui.global::<ui::Linked>().get_playing_on().place.as_str(), place);
            assert!(ctl.link.rows.borrow().iter().any(|(key, peer)| *key == place && *peer == rig.peer), "the top row is clickable");
            // Pressed: core asks the phone to start there, and the row shows the move under way.
            assert!(ph1_row_pressed(ctl, &place), "the press reaches core");
            let view = rig.device.borrow().host_view(crate::nexus::link_now_ms(), &authorized).unwrap();
            assert!(view.playing_on.as_ref().is_some_and(|row| row.peer == rig.peer && row.moving)
                || view.play_on.iter().any(|row| row.peer == rig.peer && row.moving), "the start there is under way");
            TEST_LINE_PEER.set(None);
        });
    }

    /// PH1, the double press: the takes asked for by "This computer" (Play here).
    fn ph1_takes(ctl: &Rc<Controller>) -> usize {
        ctl.link.host_presses.borrow().pending.values().filter(|(name, _)| *name == PLAY_HERE).count()
    }

    /// PH1, the double press: the take is done, the word names this PC, and Connect's rows
    /// trade places: "This computer" at the top, the phone under "Play on" where the pointer is.
    fn ph1_taken_here(rig: &C50Window<'_>, n: u64) {
        use nexus_core::nexus::line;
        let now = crate::nexus::link_now_ms();
        rig.device.borrow_mut().host_heard(Heard::Word { line: rig.peer.line, word: line::Word {
            n, device: Some(rig.own.device), act: Act::new(7), away: false, car: false, seen: 0,
        } }, now);
        rig.paint(now);
        let linked = rig.ctl.ui.global::<ui::Linked>();
        assert!(linked.get_host_here(), "this computer is the host");
        assert!(!rig.device.borrow().take_under_way(), "the take is over: only the moment holds the next press");
        let place = rig.peer.place.to_hex();
        assert!(rig.ctl.link.rows.borrow().iter().any(|(key, _)| *key == place), "the phone's row can be pressed");
    }

    /// PH1, the double press: as if the rows had moved two seconds ago.
    fn ph1_two_seconds_on(ctl: &Rc<Controller>) {
        let mut settle = ctl.link.connect_settle.borrow_mut();
        settle.moved_at = settle.moved_at.map(|at| at.saturating_sub(2_000));
    }

    /// PH1, the double press: a press on the phone's row reached core (and was answered: with
    /// no queue here to give, in words), or did nothing at all.
    fn ph1_row_pressed(ctl: &Rc<Controller>, place: &str) -> bool {
        ctl.link.press_read.set(false);
        ctl.link_connect_pick(place);
        ctl.link.press_read.get()
    }

    /// PH1 (the lead's ruling, 01:02 Sat): case (d), the phone the host and paused. "This
    /// computer" pressed twice quickly takes once; the second press, while the take is under
    /// way, does nothing. Then the rows trade places: a press on the phone's row in that moment
    /// does nothing (the music stays here); two seconds on, a deliberate press works as today.
    #[test]
    fn ph1_this_computer_pressed_twice_takes_once_from_a_paused_host() {
        with_player_window(|ctl| {
            use nexus_core::nexus::line;
            let rig = C50Window::named(ctl, true, "Pocket");
            TEST_LINE_PEER.set(Some(rig.peer));
            let now = crate::nexus::link_now_ms();
            rig.deliver(line::ToPeer { to: rig.own.place, nonce: Nonce::from_bytes([3; 16]), kind: line::PeerKind::State,
                number: None, payload: line::Payload::read(rig.state(5, false).to_string().as_bytes()).unwrap(),
            }, now);
            rig.paint(now);
            let device = ctl.link.device.as_ref().unwrap();
            ctl.link_connect_pick_here();
            assert!(device.borrow().take_under_way(), "the first press takes");
            assert_eq!(ph1_takes(ctl), 1);
            ctl.link.press_read.set(false);
            ctl.link_connect_pick_here();
            assert_eq!(ph1_takes(ctl), 1, "the second press asks for nothing");
            assert!(!ctl.link.press_read.get(), "the second press does nothing at all");
            ph1_taken_here(&rig, 3);
            let place = rig.peer.place.to_hex();
            assert!(!ph1_row_pressed(ctl, &place), "a press on the row that moved under the pointer does nothing");
            ph1_two_seconds_on(ctl);
            assert!(ph1_row_pressed(ctl, &place), "a deliberate press later works as today");
            TEST_LINE_PEER.set(None);
        });
    }

    /// PH1 (the lead's ruling, 01:02 Sat): music left here (the mirror of (c)), the same.
    #[test]
    fn ph1_a_double_press_on_music_left_here_takes_once_and_keeps_it() {
        with_player_window(|ctl| {
            let rig = ph1_left_rig(ctl);
            let device = ctl.link.device.as_ref().unwrap();
            ctl.link_connect_pick_here();
            assert!(device.borrow().take_under_way(), "the first press takes");
            assert_eq!(ph1_takes(ctl), 1);
            ctl.link.press_read.set(false);
            ctl.link_connect_pick_here();
            assert_eq!(ph1_takes(ctl), 1, "the second press asks for nothing");
            assert!(!ctl.link.press_read.get(), "the second press does nothing at all");
            ph1_taken_here(&rig, 3);
            let place = rig.peer.place.to_hex();
            assert!(!ph1_row_pressed(ctl, &place), "a press on the row that moved under the pointer does nothing");
            ph1_two_seconds_on(ctl);
            assert!(ph1_row_pressed(ctl, &place), "a deliberate press later works as today");
            TEST_LINE_PEER.set(None);
        });
    }

    /// PH1, the double press: the rows moved and nothing is under way: only the moment counts.
    #[test]
    fn ph1_connect_presses_wait_only_a_moment_after_the_rows_move() {
        let mut settle = ConnectSettle::default();
        // The first paint is not a move.
        settle.painted(vec![Some(2), Some(0)], 1_000);
        assert!(!settle.waits(1_000, false));
        // The same rows again: no move.
        settle.painted(vec![Some(2), Some(0)], 2_000);
        assert!(!settle.waits(2_000, false));
        // The rows trade places: presses wait for the moment, and no longer.
        settle.painted(vec![Some(0), Some(2)], 3_000);
        assert!(settle.waits(3_000, false) && settle.waits(3_000 + CONNECT_SETTLE_MS - 1, false));
        assert!(!settle.waits(3_000 + CONNECT_SETTLE_MS, false));
        assert!(!settle.waits(5_000, false), "two seconds on, a press works");
        // A take or a hand-over under way: presses wait, whenever the rows last moved.
        assert!(settle.waits(5_000, true));
        // A clock gone back never holds presses.
        assert!(!settle.waits(2_500, false));
    }

    #[test]
    fn c93_connect_keeps_the_list_but_no_live_targets_during_a_short_line_loss() {
        with_player_window(|ctl| {
            let rig = C50Window::new(ctl, true);
            let linked = ctl.ui.global::<ui::Linked>();
            let line = rig.peer.line;
            rig.device.borrow_mut().host_heard(Heard::Word { line, word: nexus_core::nexus::line::Word {
                n: 2, device: None, act: None, away: false, car: false, seen: 0,
            } }, 110);
            ctl.link.devices.borrow_mut().push(DeviceRow {
                id: 2, name: "Pocket".into(), kind: DeviceKind::Phone, this_one: false, session: Some(2),
                seen: String::new(), can_force_out: false, working: false,
            });
            rig.paint(111);
            let before = linked.get_play_on().iter().collect::<Vec<_>>();
            assert_eq!(before.len(), 1);
            assert_eq!(before[0].name, "Pocket");
            rig.device.borrow_mut().close(line, 120);
            // Core still says Linking during the short loss. No peer is authorised.
            ctl.paint_link(121, true, &|_, _| false, true);
            assert!(linked.get_rows_held());
            assert_eq!(linked.get_play_on().iter().collect::<Vec<_>>(), before);
            assert_eq!(linked.get_not_here().row_count(), 0);
            assert!(ctl.link.rows.borrow().is_empty());
            // Once the reason is known, the old rows no longer stand behind it.
            ctl.paint_link(3121, true, &|_, _| false, false);
            assert!(!linked.get_rows_held());
            assert_eq!(linked.get_play_on().row_count(), 0);
            assert_eq!(linked.get_not_here().row_count(), 1);
        });
    }

    /// F16 second closing round (M2, M3, M4) on Windows: a kept press notice stays until read
    /// (a toast with "OK" and no timer, Connect open or closed: C56, Connect shows no notice
    /// and opening or closing it reads nothing), what arrives meanwhile waits and is shown
    /// after, an app toast does not lose it, and a line closing while a take waits arms no wake
    /// at or before now.
    #[test]
    fn f16_a_kept_notice_stays_until_read_and_nothing_is_dropped() {
        with_player_window(|ctl| {
            let rig = C50Window::new(ctl, true);
            let linked = ctl.ui.global::<ui::Linked>();
            let toast = ctl.ui.global::<ui::Toast>();
            let mut kept = Said::plain("Pocket can't be reached, so nothing was moved.");
            kept.reason = Some(nexus_core::link::notice::Reason::here("not-live"));
            kept.about = Some(rig.host.device);
            let plain = Said::plain("Next wasn't delivered.");
            linked.set_open(false);
            ctl.link_press_notice(&kept);
            assert!(toast.get_visible() && ctl.link_toast_kept());
            assert_eq!((toast.get_text().as_str(), toast.get_action().as_str()), (kept.words.as_str(), "OK"));
            ctl.link_press_notice(&plain);
            assert_eq!(toast.get_text().as_str(), kept.words, "a plain notice waits");
            ctl.toast("Saved");
            assert_eq!(toast.get_text().as_str(), "Saved");
            toast.set_visible(false);       // (the app toast's own time ran out)
            ctl.link_reshow_kept();
            assert!(ctl.link_toast_kept() && toast.get_text().as_str() == kept.words, "the app toast did not lose it");
            // C56: Connect opened and closed again reads nothing; the toast stays, with OK.
            linked.set_open(true);
            assert!(ctl.link_toast_kept() && toast.get_text().as_str() == kept.words, "still the toast with Connect open");
            ctl.link_press_notice(&plain);
            assert_eq!(toast.get_text().as_str(), kept.words, "with Connect open, a plain notice waits too");
            linked.set_open(false);
            assert!(ctl.link_toast_kept() && toast.get_text().as_str() == kept.words, "Connect closed is not reading it");
            ctl.link_toast_read();
            assert!(toast.get_visible() && toast.get_text().as_str() == format!("{} {}", plain.words, plain.words),
                "OK read it: what waited is shown now, as one ({})", toast.get_text());
            assert!(!ctl.link_toast_kept() && toast.get_action().is_empty());
            // K1: long ones that waited: each word shown, with OK, before it can be read away;
            // what does not fit in one comes up at the next OK.
            let (long, pocket_long) = c56_longest(rig.host.name.as_str());
            ctl.link_press_notice(&kept);
            for waits in [&long, &pocket_long, &plain] {
                ctl.link_press_notice(waits);
                assert_eq!(toast.get_text().as_str(), kept.words, "waits");
            }
            ctl.link_toast_read();
            assert_eq!((toast.get_text().as_str(), toast.get_action().as_str()), (long.words.as_str(), "OK"), "the long one, whole, kept");
            ctl.link_toast_read();
            assert_eq!(toast.get_text().as_str(), format!("{} {}", pocket_long.words, plain.words), "then the rest, in order");
            assert!(ctl.link_toast_kept());
            ctl.link_toast_read();
            assert!(!toast.get_visible() && ctl.link.kept.borrow().kept().is_none());

            // The line closes while a take waits: no wake is armed at or before now.
            let take = Nonce::from_bytes([7; 16]);
            let songs = Songs::default();
            let mut player = Player { ctl, songs: &songs, now_ms: 200 };
            let allow = |known, _| known == rig.peer;
            let mut turn = LiveTurn { now_ms: 200, authorized: &allow, player: &mut player };
            let mut effects = rig.device.borrow_mut().play_here_with_bounded_wait(take, &mut turn);
            effects.extend(rig.device.borrow_mut().close(rig.peer.line, 300));
            assert!(rig.device.borrow().bounded_take_deadline().is_none());
            // M5: the close's notice is scoped; signed in to that account, it is shown and kept.
            TEST_GENERATION.with(|generation| generation.set(Some(rig.peer.line.account_generation)));
            ctl.link_effects(effects);
            assert_eq!(toast.get_text().as_str(), words::cannot_be_reached_to_move("Pocket"));
            assert!(ctl.link_toast_kept());
            // Another account's notice (a late close of the last account's line) is never shown
            // or kept.
            let mut foreign = kept.clone();
            foreign.words = "Study PC can't be reached, so nothing was moved.".into();
            ctl.link_effects(vec![LiveEffect::ScopedRefusal(nexus_core::link::device::ScopedRefusal {
                account_generation: rig.peer.line.account_generation + 1, said: foreign,
            })]);
            assert_eq!(toast.get_text().as_str(), words::cannot_be_reached_to_move("Pocket"));
            // M6: this computer's player starts: the kept take's end goes.
            ctl.link_plays_here();
            assert!(!toast.get_visible() && ctl.link.kept.borrow().kept().is_none());
            // M6: the take offer is a press: it reads a kept take's end.
            let mut take_end = kept.clone();
            take_end.take_end = true;
            ctl.link_press_notice(&take_end);
            assert!(ctl.link_toast_kept());
            ctl.link_host_take_offer();
            assert!(ctl.link.kept.borrow().kept().is_none() && !toast.get_visible());
            TEST_GENERATION.with(|generation| generation.set(None));
            // (On the device's own clock: the app's is real time.) One wake, after the close:
            // the held view's end. At it, nothing is owed at or before then again.
            let wake = host_view_deadline(&rig.device.borrow(), 300);
            assert!(wake.is_none_or(|at| at > 300), "{wake:?}");
            if let Some(at) = wake {
                rig.device.advance_host_view(at);
                let again = host_view_deadline(&rig.device.borrow(), at);
                assert!(again.is_none_or(|next| next > at), "{again:?} at {at}");
            }
        });
    }

    /// F16 fourth closing round (M7), the reader's sequence: the phone not live, "This computer"
    /// pressed, "Pocket can't be reached, so nothing was moved." kept; the phone comes back and
    /// moves the music onto this computer: its player starts (`host_observe` posts
    /// `link_plays_here`) and the message goes.
    #[test]
    fn f16_a_take_refused_at_the_press_goes_when_this_computer_plays() {
        with_player_window(|ctl| {
            let rig = C50Window::new(ctl, true);
            let toast = ctl.ui.global::<ui::Toast>();
            ctl.ui.global::<ui::Linked>().set_open(false);
            let songs = Songs::default();
            let mut player = Player { ctl, songs: &songs, now_ms: 200 };
            let mut turn = LiveTurn { now_ms: 200, authorized: &|_, _| false, player: &mut player };
            let effects = rig.device.borrow_mut().play_here_with_bounded_wait(Nonce::from_bytes([9; 16]), &mut turn);
            ctl.link_effects(effects);
            assert_eq!(toast.get_text().as_str(), words::cannot_be_reached_to_move("Pocket"));
            assert!(ctl.link_toast_kept());
            ctl.link_plays_here();
            assert!(!toast.get_visible() && ctl.link.kept.borrow().kept().is_none(), "the message stayed while this computer plays");
        });
    }

    #[test]
    fn c50_closing_waiting_cue_observes_the_full_grace_period() {
        with_player_window(|ctl| {
            for following in [true, false] {
                let linked = ctl.ui.global::<ui::Linked>();
                let fast = C50Window::new(ctl, following);
                let ask = fast.pause(101);
                fast.paint(400);
                assert!(!ctl.ui.global::<ui::Player>().get_playing(), "projection is immediate");
                assert_ne!(linked.get_remote_sound(), words::WAITING_FOR_DEVICE);
                fast.answer_pause(ask, 400);
                fast.paint(402);
                assert_ne!(linked.get_remote_sound(), words::WAITING_FOR_DEVICE);

                let slow = C50Window::new(ctl, following);
                let ask = slow.pause(101);
                slow.paint(401);
                assert_eq!(linked.get_remote_sound(), words::WAITING_FOR_DEVICE);
                let row = if following { linked.get_playing_on().about } else { linked.get_steering_summary() };
                assert_eq!(row, words::WAITING_FOR_DEVICE);
                slow.answer_pause(ask, 404);
                assert_ne!(linked.get_remote_sound(), words::WAITING_FOR_DEVICE);
            }
        });
    }

    #[test]
    fn c50_closing_the_slider_does_not_raise_waiting_words() {
        with_player_window(|ctl| {
            for following in [true, false] {
                let rig = C50Window::new(ctl, following);
                rig.read(Want::Full, 3, 120);
                rig.paint(120);
                for (key, volume, at) in [(10, 0.65, 121), (11, 0.55, 251), (12, 0.45, 380)] {
                    let nonce = Nonce::from_bytes([key;16]);
                    ctl.link.slider_press.set(Some((rig.peer, nonce)));
                    let view = ctl.link.shown.borrow().clone();
                    rig.turn(at, |device, turn| device.press_on_player(view.as_ref(), Press::Volume(volume), nonce, turn));
                    rig.paint(at);
                }
                rig.paint(800);
                let linked = ctl.ui.global::<ui::Linked>();
                assert!((linked.get_slider_target() - 0.45).abs() < 0.001);
                assert_ne!(linked.get_remote_sound(), words::WAITING_FOR_DEVICE);
                assert_ne!(linked.get_steering_status(), words::WAITING_FOR_DEVICE);
                let row = if following { linked.get_playing_on().about } else { linked.get_steering_summary() };
                assert_ne!(row, words::WAITING_FOR_DEVICE);
            }
        });
    }

    #[test]
    fn c50_closing_the_sound_line_does_not_move_the_player() {
        with_player_window(|ctl| {
            for following in [true, false] {
                for (width, height) in [(820, 560), (1143, 746)] {
                    ctl.ui.window().set_size(slint::PhysicalSize::new(width, height));
                    let rig = C50Window::new(ctl, following);
                    let ask = rig.pause(101);
                    rig.paint(400);
                    let before = ctl.ui.window().take_snapshot().unwrap();
                    rig.paint(401);
                    let waiting = ctl.ui.window().take_snapshot().unwrap();
                    rig.answer_pause(ask, 402);
                    let answered = ctl.ui.window().take_snapshot().unwrap();
                    // Measure the white title's top and height, and compare the
                    // centre controls and seek rail pixel for pixel.
                    let title_rows = |image: &slint::SharedPixelBuffer<slint::Rgba8Pixel>| {
                        (height - 93..height - 37).filter(|&y| (78..135).any(|x| {
                            let p = image.as_slice()[(y * width + x) as usize];
                            p.r > 175 && p.g > 175 && p.b > 175
                        })).collect::<Vec<_>>()
                    };
                    let title = title_rows(&before);
                    assert!(!title.is_empty());
                    assert_eq!(title_rows(&waiting), title);
                    assert_eq!(title_rows(&answered), title);
                    let first = *title.first().unwrap();
                    let height_px = title.iter().enumerate().take_while(|&(offset, y)| *y == first + offset as u32).count();
                    for y in height - 93..height - 23 {
                        let start = (y * width + width / 2 - 105) as usize;
                        let end = start + 210;
                        assert_eq!(&before.as_slice()[start..end], &waiting.as_slice()[start..end], "controls at y={y}");
                        assert_eq!(&before.as_slice()[start..end], &answered.as_slice()[start..end], "controls at y={y}");
                    }
                    let bar_bottom = height - if following { 22 } else { 0 };
                    let bar_height = |image: &slint::SharedPixelBuffer<slint::Rgba8Pixel>| {
                        let pixel = |y| image.as_slice()[(y * width + width * 3 / 4) as usize];
                        let backdrop = pixel(bar_bottom - 1);
                        let panel_bottom = (height - 150..bar_bottom).rev()
                            .find(|&y| pixel(y) != backdrop).unwrap() + 1;
                        bar_bottom - panel_bottom
                    };
                    assert_eq!([bar_height(&before), bar_height(&waiting), bar_height(&answered)], [84; 3]);
                    let mode = if following { "host" } else { "steer" };
                    eprintln!("{mode} {width}x{height}: bar 84px, title y={first} and {height_px}px high throughout");
                    if let Some(folder) = std::env::var_os("NEXUS_C50_CAPTURES") {
                        for (label, image) in [("before", before), ("waiting", waiting), ("answered", answered)] {
                            assert_eq!((image.width(), image.height()), (width, height));
                            let path = PathBuf::from(&folder).join(format!("{mode}-{width}x{height}-{label}.png"));
                            image::save_buffer(path, image.as_bytes(), width, height, image::ColorType::Rgba8).unwrap();
                        }
                    }
                }
            }
        });
    }

    /// C56: every notice is the toast with Connect open, at the owner's window sizes (820x560:
    /// Connect lies over the page; 1143x746: beside it), and Connect has no line at its foot.
    /// The toast stays clear of the panel. Pictures with NEXUS_C56_CAPTURES set.
    /// The longest link sentence with the longest name the server allows (128 bytes, made up),
    /// and with `short`; both with a reason, about no device (so neither replaces another).
    fn c56_longest(short: &str) -> (Said, Said) {
        let long_name = "Wren's Long Room Speaker by the Window over the Garden, the Second One from the Left of the Door, Bought Last Spring at the Mark";
        assert!(long_name.len() <= nexus_core::nexus::account::NAME_MAX_BYTES && long_name.len() > 120);
        let said = |name: &str| {
            let mut said = Said::plain(&format!("The player on {name} changed before the request could be carried out. \
                Check what\u{2019}s playing there and try again. Nothing was done."));
            said.reason = Some(nexus_core::link::notice::Reason::device(nexus_core::link::message::Why::Changed));
            said
        };
        (said(long_name), said(short))
    }

    #[test]
    fn c56_notices_are_the_toast_with_connect_open() {
        with_player_window(|ctl| {
            let rig = C50Window::new(ctl, true);
            let linked = ctl.ui.global::<ui::Linked>();
            let toast = ctl.ui.global::<ui::Toast>();
            let mut kept = Said::plain("Pocket can't be reached, so nothing was moved.");
            kept.reason = Some(nexus_core::link::notice::Reason::here("not-live"));
            let (longest, longest_pocket) = c56_longest(rig.host.name.as_str());
            // K1: the longest kept toast there can be: the longest sentence and the 128-byte
            // name with a short refusal joined behind it, within core's measure.
            let mut joined = longest.clone();
            joined.words = format!("{} Study PC was busy, so nothing was moved.", longest.words);
            assert!(joined.words.chars().count() <= nexus_core::link::notice::JOINED_AT_MOST_CHARS);
            let cases = [("plain", Said::plain(words::MOVED_ELSEWHERE)), ("kept", kept), ("longest-pocket", longest_pocket),
                ("longest-name", longest), ("longest-joined", joined)];
            for (width, height) in [(820, 560), (1143, 746)] {
                ctl.ui.window().set_size(slint::PhysicalSize::new(width, height));
                linked.set_open(true);
                rig.paint(200);
                for (label, said) in &cases {
                    ctl.link_kept_read();
                    ctl.hide_press_notice();
                    ctl.link.kept.borrow_mut().clear();
                    ctl.link_press_notice(said);
                    assert!(linked.get_open(), "Connect stays open");
                    assert!(toast.get_visible() && toast.get_link_outcome(), "{label}: the toast, with Connect open");
                    assert_eq!(toast.get_text().as_str(), said.words, "{label}: the same words");
                    assert_eq!(toast.get_action().as_str(), if said.reason.is_some() { "OK" } else { "" }, "{label}");
                    let image = ctl.ui.window().take_snapshot().unwrap();
                    if let Some(folder) = std::env::var_os("NEXUS_C56_CAPTURES") {
                        let path = PathBuf::from(&folder).join(format!("c56-{width}x{height}-{label}.png"));
                        image::save_buffer(path, image.as_bytes(), width, height, image::ColorType::Rgba8).unwrap();
                    }
                    // K1: a kept toast is never cut: its words take every line they need. The
                    // toast is the near-white block above the player bar: as tall as its words.
                    // (The toast's lowest row: a run of 150 near-white pixels, which words never
                    // make; 8 px above it, inside its bottom padding, where its left edge is; then
                    // up that edge, where no word is, to 8 px short of its top.)
                    if said.reason.is_some() {
                        let pixels = image.as_slice();
                        let white = |x: u32, y: u32| {
                            let p = pixels[(y * width + x) as usize];
                            p.r > 225 && p.g > 225 && p.b > 225
                        };
                        let run_start = |y: u32| (0..width).try_fold(0, |run, x| {
                            let run = if white(x, y) { run + 1 } else { 0 };
                            if run >= 150 { Err(x + 1 - run) } else { Ok(run) }
                        }).err();
                        let bottom = (0..height - 100).rev().find(|&y| run_start(y).is_some()).expect("the toast") - 8;
                        let edge = run_start(bottom).expect("the toast's bottom padding") + 2;
                        let rows = (0..=bottom).rev().take_while(|&y| white(edge, y)).count();
                        // Over 240 characters takes four lines or more at either size (about 72
                        // px measured so); cut at three it would be about 56.
                        let least = if said.words.chars().count() > 240 { 66 } else { 20 };
                        assert!(rows >= least, "{label} at {width}x{height}: the toast is {rows} px, under {least}");
                    }
                }
            }
        });
    }

    /// C56 K4: a link notice never takes a queue Undo away: while "Queue cleared · Undo" shows,
    /// a notice that comes waits behind it; Undo still restores the queue; then it is shown (a
    /// kept one, kept).
    #[test]
    fn c56_a_link_notice_waits_behind_queue_undo() {
        with_player_window(|ctl| {
            let toast = ctl.ui.global::<ui::Toast>();
            let song = |id: &str| crate::subsonic::Song { id: id.into(), ..Default::default() };
            // The queue cleared as "Clear" does (what is to come goes, "Queue cleared · Undo").
            let clear = |ids: &[&str]| {
                let songs: Vec<_> = ids.iter().map(|id| song(id)).collect();
                let before = nexus_core::queue::Lineup { songs: songs.clone(), origins: vec![None; ids.len()], order: (0..ids.len()).collect(), cursor: 0 };
                {
                    let mut pb = ctl.playback.borrow_mut();
                    pb.queue = songs;
                    pb.origins = vec![None; ids.len()];
                    pb.order = vec![0];
                    pb.cursor = 0;
                }
                ctl.offer_queue_undo(before);
            };
            for kept in [false, true] {
                clear(&["a", "b", "c"]);
                assert_eq!(ctl.playback.borrow().order.len(), 1, "cleared");
                assert!(ctl.queue_undo_showing() && toast.get_text().as_str() == "Queue cleared");
                let mut said = Said::plain(if kept { "Pocket can't be reached, so nothing was moved." } else { "Playing on Pocket." });
                if kept {
                    said.reason = Some(nexus_core::link::notice::Reason::here("not-live"));
                }
                ctl.link_press_notice(&said);       // (2 s later, as far as the toast knows)
                assert!(ctl.queue_undo_showing(), "{kept}: Undo is still there");
                assert_eq!((toast.get_text().as_str(), toast.get_action().as_str()), ("Queue cleared", "Undo"));
                ctl.undo_last();
                assert_eq!(ctl.playback.borrow().order.len(), 3, "{kept}: Undo restored the queue");
                assert!(toast.get_visible() && toast.get_link_outcome() && toast.get_text().as_str() == said.words, "{kept}: then the notice");
                assert_eq!(ctl.link_toast_kept(), kept);
                if kept {
                    ctl.link_toast_read();
                }
                ctl.hide_press_notice();
            }
            // The toast's own time ran out instead: the notice comes then.
            clear(&["a", "b"]);
            ctl.link_press_notice(&Said::plain("Playing on Pocket."));
            assert_eq!(toast.get_text().as_str(), "Queue cleared");
            ctl.discard_queue_undo();
            assert_eq!(toast.get_text().as_str(), "Playing on Pocket.", "shown when the Undo toast ended");
        });
    }

    #[test]
    fn c50_second_long_steer_text_wraps_and_the_cue_keeps_its_space() {
        with_player_window(|ctl| {
            ctl.ui.window().set_size(slint::PhysicalSize::new(820, 560));
            let rig = C50Window::named(ctl, false, "Hallway Speaker");
            let ask = rig.pause(101);
            rig.paint(400);
            let ordinary = ctl.ui.window().take_snapshot().unwrap();
            rig.paint(401);
            let waiting = ctl.ui.window().take_snapshot().unwrap();
            rig.answer_pause(ask, 402);
            let answered = ctl.ui.window().take_snapshot().unwrap();

            let title_top = |image: &slint::SharedPixelBuffer<slint::Rgba8Pixel>| {
                (478..517).find(|&y| (78..135).any(|x| {
                    let p = image.as_slice()[y * 820 + x];
                    p.r > 175 && p.g > 175 && p.b > 175
                })).unwrap()
            };
            let top = title_top(&ordinary);
            let lines = |image: &slint::SharedPixelBuffer<slint::Rgba8Pixel>| {
                let rows: Vec<_> = (top + 31..560).filter(|&y| (78..184).any(|x| {
                    image.as_slice()[y * 820 + x] != image.as_slice()[y * 820 + 74]
                })).collect();
                rows.iter().enumerate().filter(|&(i, &y)| i == 0 || rows[i - 1] + 1 != y).count()
            };
            if let Some(folder) = std::env::var_os("NEXUS_C50_CAPTURES") {
                for (name, image) in [("steer-820x560-wrapped", &ordinary), ("steer-820x560-waiting-over-wrap", &waiting)] {
                    let path = PathBuf::from(&folder).join(format!("{name}.png"));
                    image::save_buffer(path, image.as_bytes(), 820, 560, image::ColorType::Rgba8).unwrap();
                }
            }
            assert_eq!(lines(&ordinary), 2);
            assert_eq!(lines(&waiting), 1);
            assert_eq!(lines(&answered), 2);
            assert_eq!([title_top(&waiting), title_top(&answered)], [top, top]);
            assert_eq!(ordinary.as_bytes(), answered.as_bytes());
            eprintln!("steer 820x560: two ordinary lines, one waiting line, title y={top} throughout");

        });
    }

    #[test]
    fn c50_closing_ten_paints_during_a_projection_do_not_update_the_tray() {
        with_player_window(|ctl| {
            for following in [true, false] {
                let rig = C50Window::new(ctl, following);
                let ask = rig.pause(101);
                rig.paint(101);
                let count = ctl.tray_updates.get();
                for now in 102..112 {
                    rig.paint(now);
                }
                assert_eq!(ctl.tray_updates.get(), count);
                rig.answer_pause(ask, 112);
                assert_eq!(ctl.tray_updates.get(), count + 1);
            }
        });
    }

    struct SeekWindow<'a> {
        ctl: &'a Rc<Controller>,
        seeks: Rc<RefCell<Vec<f32>>>,
    }

    impl<'a> SeekWindow<'a> {
        fn new(ctl: &'a Rc<Controller>) -> Self {
            let seeks = Rc::new(RefCell::new(Vec::new()));
            let observed = seeks.clone();
            ctl.ui.global::<ui::Player>().on_seek(move |seconds| observed.borrow_mut().push(seconds));
            Self { ctl, seeks }
        }

        fn pointer(&self, down: bool) {
            use slint::platform::{PointerEventButton, WindowEvent};
            slint::platform::update_timers_and_animations();
            // Midpoint of the main bar's seek rail, in window coordinates at 1143 x 746.
            let position = slint::LogicalPosition::new(570.0, 724.0);
            let button = PointerEventButton::Left;
            self.ctl.ui.window().dispatch_event(if down {
                WindowEvent::PointerPressed { position, button }
            } else {
                WindowEvent::PointerReleased { position, button }
            });
        }

        fn expect_one_seek(&self, step: &str) {
            let seeks = std::mem::take(&mut *self.seeks.borrow_mut());
            assert_eq!(seeks.len(), 1, "{step}: expected a midpoint seek, got {seeks:?}");
            assert!((115.0..125.0).contains(&seeks[0]), "seeked to {}", seeks[0]);
        }

        fn paint_remote(&self, id: &str, generation: u64, was_steering: bool) {
            use nexus_core::{link::{message::At, view::View}, nexus::{client::LineId, line::PlaceId}};
            let view = RemoteView {
                peer: LivePeer {
                    line: LineId { account_generation: 1, line_generation: 1 },
                    device: DeviceId::new(2).unwrap(),
                    place: PlaceId::from_bytes([2; 16]),
                },
                against: Against { at: At { generation, minute: 0 }, queue_number: 1 },
                can_set_volume: true, stale: false, confirmed_playing: generation < 3, pending: false,
                player: View {
                    full: Full {
                        now: Some(Entry { id: id.into(), title: id.into(), duration: 240, ..Entry::default() }),
                        ..Full::default()
                    },
                    playing: generation < 3, heard_ms: 0,
                },
            };
            self.ctl.ui.global::<ui::Linked>().set_partial(false);
            self.ctl.show_link_player(Some(view), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, was_steering);
        }

        fn paint_pause_brief(&self, song: Option<&str>) {
            let mut view = self.ctl.link.shown.borrow().clone().unwrap();
            let entry = view.player.full.now.as_ref().unwrap();
            let mut against = view.against;
            against.at.generation += 1;
            let summary = SteeringSummary {
                peer: view.peer, against, title: entry.title.clone(), artist: entry.artist.clone(), playing: false, entry: song.map(str::to_owned),
            };
            view.stale = true;
            self.ctl.ui.global::<ui::Linked>().set_partial(true);
            let facts = RemotePlayerFacts { song: song.map(str::to_owned), ..RemotePlayerFacts::default() };
            let kept = summary.over_full(&view);
            self.ctl.show_link_player(Some(view), Some(summary), kept, None, facts, 0, true);
        }
    }

    /// C58: the followed player's Full, Copper One playing in queue 1 with five songs to come,
    /// shuffle on, repeat all, at `generation`.
    fn c58_full(now: &str, coming: &[&str], generation: u64) -> RemoteView {
        use nexus_core::{link::{message::At, view::View}, nexus::{client::LineId, line::PlaceId}};
        let entry = |title: &str| Entry {
            id: title.to_lowercase().replace(' ', "-"), title: title.into(), artist: "Wren".into(), album: "Porch".into(),
            duration: 200, queued: false,
        };
        RemoteView {
            peer: LivePeer {
                line: LineId { account_generation: 1, line_generation: 1 },
                device: DeviceId::new(2).unwrap(),
                place: PlaceId::from_bytes([2; 16]),
            },
            against: Against { at: At { generation, minute: 0 }, queue_number: 1 },
            can_set_volume: true, stale: false, confirmed_playing: true, pending: false,
            player: View {
                full: Full {
                    position: 61.0, now: Some(entry(now)), queue: coming.iter().map(|title| entry(title)).collect(),
                    context: "Porch".into(), shuffle: true, repeat: 1, volume: 0.6, ..Full::default()
                },
                playing: true, heard_ms: 0,
            },
        }
    }

    /// C58: core's summary of a newer display of the same player, ahead of `full`, painted at
    /// `now_ms` as `paint_link` paints it: the kept Full as core's `view()` gives it under a
    /// summary (stale, not playing, its volume not to be set), judged by the window's bound.
    fn c58_paint_summary(ctl: &Rc<Controller>, full: &RemoteView, title: &str, playing: bool, now_ms: u64) -> SummaryOverFull {
        c58_paint_summary_with(ctl, full, title, playing, Some(title.to_lowercase().replace(' ', "-")), now_ms)
    }

    fn c58_paint_summary_with(ctl: &Rc<Controller>, full: &RemoteView, title: &str, playing: bool, entry: Option<String>, now_ms: u64) -> SummaryOverFull {
        let mut view = full.clone();
        view.stale = true;
        view.player.playing = false;
        view.confirmed_playing = false;
        view.can_set_volume = false;
        let mut against = view.against;
        against.at.generation += 1;
        let summary = SteeringSummary {
            peer: view.peer, against, title: title.into(), artist: "Wren".into(), playing, entry: entry.clone(),
        };
        ctl.ui.global::<ui::Linked>().set_partial(true);
        let kept = ctl.link.kept_full.borrow_mut().judge(Some(&summary), Some(&view), now_ms);
        let facts = RemotePlayerFacts { song: entry, ..RemotePlayerFacts::default() };
        ctl.show_link_player(Some(view), Some(summary), kept, None, facts, now_ms, true);
        kept
    }

    fn c58_paint_full(ctl: &Rc<Controller>, full: &RemoteView, was_steering: bool, now_ms: u64) {
        // The models the window's start gives the player (`Controller::start`).
        ctl.ui.global::<ui::Player>().set_queue(ModelRc::from(ctl.queue_model.clone()));
        ctl.ui.global::<ui::Player>().set_up_next(ModelRc::from(ctl.up_next_model.clone()));
        ctl.ui.global::<ui::Linked>().set_partial(false);
        ctl.link.kept_full.borrow_mut().judge(None, Some(full), now_ms);
        ctl.show_link_player(Some(full.clone()), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), now_ms, was_steering);
    }

    fn c58_rows(ctl: &Rc<Controller>) -> Vec<String> {
        ctl.ui.global::<ui::Player>().get_queue().iter().map(|track| track.title.to_string()).collect()
    }

    /// C58: while this PC follows another device, a press carried out there (Pause, Next) puts
    /// core's summary ahead of the Full for a moment: the queue panel keeps its rows and the
    /// player bar its modes, song, clocks and heart; when the Full comes, what changed changes.
    /// At the owner's two window sizes, with the queue panel open; pictures with
    /// NEXUS_C58_CAPTURES set.
    #[test]
    fn c58_the_queue_and_the_bar_stay_painted_while_a_summary_is_ahead_of_the_full() {
        with_player_window(|ctl| {
            let coming = ["Copper Two", "Copper Three", "Copper Four", "Copper Five", "Copper Six"];
            for (width, height) in [(820, 560), (1143, 746)] {
                ctl.ui.window().set_size(slint::PhysicalSize::new(width, height));
                let app = ctl.ui.global::<ui::App>();
                app.set_queue_open(true);
                app.set_queue_over(true);
                app.set_queue_tab(0);
                let player = ctl.ui.global::<ui::Player>();
                let linked = ctl.ui.global::<ui::Linked>();
                let full = c58_full("Copper One", &coming, 7);
                // Drawn at 0:61 when the Full came, and at 0:64 three seconds on: the place the
                // bar holds in the window is the drawn one, never the Full's stored 0:61.
                c58_paint_full(ctl, &full, false, 0);
                c58_paint_full(ctl, &full, true, 3_000);
                assert_eq!(player.get_position(), 64.0);
                let shot = |label: &str| {
                    let image = ctl.ui.window().take_snapshot().unwrap();
                    if let Some(folder) = std::env::var_os("NEXUS_C58_CAPTURES") {
                        let path = PathBuf::from(&folder).join(format!("c58-{width}x{height}-{label}.png"));
                        image::save_buffer(path, image.as_bytes(), width, height, image::ColorType::Rgba8).unwrap();
                    }
                    image
                };
                let before = shot("full");
                let painted = |step: &str, title: &str, rows: &[&str]| {
                    assert_eq!(c58_rows(ctl), rows, "{step}: the queue's rows");
                    assert_eq!(player.get_track().title.as_str(), title, "{step}: the song");
                    assert!(player.get_has_track(), "{step}");
                    assert_eq!(player.get_track_id().as_str(), title.to_lowercase().replace(' ', "-"), "{step}: the song's id (its heart)");
                    assert_eq!(player.get_duration(), 200.0, "{step}: its length (the clocks)");
                    assert!(player.get_shuffle() && player.get_repeat() == 1, "{step}: the modes");
                    assert!((player.get_volume() - 0.6).abs() < 0.001, "{step}: the volume");
                    assert_eq!(player.get_context().as_str(), "Porch", "{step}: the context");
                };

                // Pause: the summary names the very entry painted.
                assert_eq!(c58_paint_summary(ctl, &full, "Copper One", false, 3_000), SummaryOverFull::SameEntry);
                painted("pause", "Copper One", &coming);
                assert!(linked.get_partial() && linked.get_painted_full());
                assert!(linked.get_song_shown() && linked.get_like_known() && !linked.get_old_queue());
                assert_eq!(player.get_position(), 64.0, "the bar stops where it was drawn");
                c58_paint_summary(ctl, &full, "Copper One", false, 3_900);
                assert_eq!(player.get_position(), 64.0, "and stays there, stopped");
                let paused = shot("pause-summary");
                // The queue panel and the bar, but for the play button, are as they were.
                let differs = |a: &slint::SharedPixelBuffer<slint::Rgba8Pixel>, b: &slint::SharedPixelBuffer<slint::Rgba8Pixel>, x: std::ops::Range<u32>, y: std::ops::Range<u32>| {
                    y.clone().flat_map(|y| x.clone().map(move |x| (x, y)))
                        .filter(|&(x, y)| a.as_slice()[(y * width + x) as usize] != b.as_slice()[(y * width + x) as usize]).count()
                };
                let panel = (width * 2 / 3)..width;
                let above_bar = 60..(height - 100);
                assert_eq!(differs(&before, &paused, panel.clone(), above_bar.clone()), 0, "{width}x{height}: the queue panel changed under a Pause summary");

                // Next: another song, among the rows: the rows wait for the Full.
                assert_eq!(c58_paint_summary(ctl, &full, "Copper Two", true, 4_000), SummaryOverFull::Moved { row: Some(0) });
                painted("next", "Copper Two", &coming);
                assert_eq!(player.get_position(), 0.0, "the new song from its start");
                let next = shot("next-summary");
                let rows_from = height / 2;
                assert_eq!(differs(&before, &next, panel.clone(), rows_from..(height - 100)), 0, "{width}x{height}: the queue's rows moved under a Next summary");

                // The Full: the rows change.
                let after = c58_full("Copper Two", &coming[1..], 9);
                c58_paint_full(ctl, &after, true, 4_500);
                painted("full after next", "Copper Two", &coming[1..]);
                assert!(!linked.get_partial());
                shot("full-after-next");

                // A song behind (Previous), not among the rows: its words only, the rows kept,
                // the heart and the clocks blank in place.
                assert_eq!(c58_paint_summary(ctl, &after, "Copper One", true, 5_000), SummaryOverFull::Moved { row: None });
                assert_eq!(c58_rows(ctl), &coming[1..]);
                assert!(!linked.get_song_shown() && !linked.get_like_known() && !linked.get_old_queue());
                assert_eq!(player.get_track().title.as_str(), "Copper One");
                assert_eq!((player.get_track_id().as_str(), player.get_duration()), ("", 0.0));
                assert!(player.get_shuffle() && linked.get_painted_full());
                shot("previous-summary");
                c58_paint_full(ctl, &full, true, 5_500);
            }
        });
    }

    /// B6: the picture a flow's song got by its heart's reading stays when the bar is drawn
    /// again: by a Full after another song, under a summary that names it among the rows, and
    /// under one that names a song of no row. That last one is not taken for another song at
    /// every paint. Once nothing is followed it is forgotten.
    #[test]
    fn b6_a_flow_songs_picture_stays_when_the_bar_is_drawn_again() {
        with_player_window(|ctl| {
            const ALBUM: &str = "album:release-group:0f3b1c2d";
            let player = ctl.ui.global::<ui::Player>();
            let cover = || player.get_track().cover.to_string();
            let flow = |mut full: RemoteView| {
                for entry in full.player.full.now.iter_mut().chain(&mut full.player.full.queue) {
                    entry.id = format!("flow-song:6f0d2f2e:{}", entry.id);
                }
                full
            };
            let one = flow(c58_full("Copper One", &["Copper Two"], 7));
            let two = flow(c58_full("Copper Two", &["Copper Three"], 9));
            let id = |title: &str| Some(format!("flow-song:6f0d2f2e:{title}"));
            ctl.set_link_steering(true);
            c58_paint_full(ctl, &one, false, 0);
            assert_eq!(Some(cover()), id("copper-one"), "nothing read yet");
            ctl.link_song_read(&id("copper-one").unwrap(), ALBUM);
            assert_eq!(cover(), ALBUM);
            // The answer for a song no longer on the bar draws nothing.
            c58_paint_full(ctl, &two, true, 500);
            assert_eq!(Some(cover()), id("copper-two"));
            ctl.link_song_read(&id("copper-one").unwrap(), ALBUM);
            assert_eq!(Some(cover()), id("copper-two"), "another song's picture");

            c58_paint_full(ctl, &one, true, 1_000);
            assert_eq!(cover(), ALBUM, "drawn again by a Full");
            c58_paint_full(ctl, &two, true, 1_500);
            ctl.link_song_read(&id("copper-two").unwrap(), ALBUM);
            c58_paint_full(ctl, &one, true, 2_000);
            assert_eq!(c58_paint_summary_with(ctl, &one, "Copper Two", true, id("copper-two"), 2_500), SummaryOverFull::Moved { row: Some(0) });
            assert_eq!(cover(), ALBUM, "under a summary that names a row");

            // Words only: the song before, not among the rows.
            c58_paint_full(ctl, &two, true, 3_000);
            ctl.link_song_read(&id("copper-two").unwrap(), ALBUM);
            let three = flow(c58_full("Copper Three", &[], 11));
            c58_paint_full(ctl, &three, true, 3_500);
            assert_eq!(c58_paint_summary_with(ctl, &three, "Copper Two", true, id("copper-two"), 4_000), SummaryOverFull::Moved { row: None });
            assert_eq!(cover(), ALBUM, "under a summary with its words only");
            let mut marked = player.get_track();
            marked.album = "drawn once".into();
            player.set_track(marked);
            c58_paint_summary_with(ctl, &three, "Copper Two", true, id("copper-two"), 4_250);
            assert_eq!(player.get_track().album.as_str(), "drawn once", "the same song drawn again at a further paint");

            ctl.set_link_steering(false);
            ctl.show_link_rest(None, None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 4_500, false, true);
            c58_paint_full(ctl, &two, false, 5_000);
            assert_eq!(Some(cover()), id("copper-two"), "kept after following ended");
        });
    }

    /// C58: the volume control stays under a summary of the same player (it vanished, and the
    /// bar's buttons to its left moved right, for that moment); not under another player's.
    #[test]
    fn c58_the_volume_stays_under_a_summary_of_the_same_player() {
        let full = c58_full("Copper One", &["Copper Two"], 7);
        let summary = |device: u64| SteeringSummary {
            peer: LivePeer { device: DeviceId::new(device).unwrap(), ..full.peer },
            against: Against { at: nexus_core::link::message::At { generation: 8, minute: 0 }, queue_number: 1 },
            title: "Copper Two".into(), artist: "Wren".into(), playing: true, entry: Some("copper-two".into()),
        };
        assert!(volume_painted(Some(&full), false, SummaryOverFull::Not, None));
        // Core marks the kept Full stale (its volume not to be set); the newest state says.
        let stale = RemoteView { stale: true, can_set_volume: false, ..full.clone() };
        let same = summary(2).over_full(&stale);
        assert_eq!(same, SummaryOverFull::Moved { row: Some(0) });
        assert!(volume_painted(Some(&stale), true, same, Some(true)), "the same player's summary");
        assert!(!volume_painted(Some(&stale), true, same, Some(false)), "a newest state whose volume cannot be set");
        assert!(!volume_painted(Some(&stale), true, same, None), "no newest state heard");
        assert_eq!(summary(3).over_full(&stale), SummaryOverFull::Not);
        assert!(!volume_painted(Some(&stale), true, summary(3).over_full(&stale), Some(true)), "another player's summary");
        assert!(!volume_painted(None, true, same, Some(true)));
        // Past the window's bound the kept Full is not painted, and with it the volume.
        let mut kept = nexus_core::link::device::KeptFull::default();
        assert_eq!(kept.judge(Some(&summary(2)), Some(&stale), 1_000), same);
        let late = kept.judge(Some(&summary(2)), Some(&stale), 1_000 + nexus_core::link::device::KEPT_FULL_MS);
        assert!(!volume_painted(Some(&stale), true, late, Some(true)), "a Full kept past the bound");
        let fixed = RemoteView { can_set_volume: false, ..full.clone() };
        assert!(!volume_painted(Some(&fixed), false, SummaryOverFull::Not, Some(true)), "a player whose volume cannot be set");
    }

    /// C58: in the window, the kept rows take no press that core would judge on the older view
    /// (a jump, a move, a remove, by the keyboard as by the pointer), and give no "That control
    /// was for an older player view"; once the Full is in, they do again.
    #[test]
    fn c58_kept_rows_take_no_press_until_the_full() {
        use slint::platform::{Key, WindowEvent};
        with_player_window(|ctl| {
            let coming = ["Copper Two", "Copper Three", "Copper Four", "Copper Five"];
            let app = ctl.ui.global::<ui::App>();
            app.set_queue_open(true);
            app.set_queue_over(true);
            let player = ctl.ui.global::<ui::Player>();
            let pressed = Rc::new(RefCell::new(Vec::<String>::new()));
            let seen = pressed.clone();
            player.on_queue_activated(move |row| seen.borrow_mut().push(format!("jump {row}")));
            let seen = pressed.clone();
            player.on_queue_moved(move |row, by| seen.borrow_mut().push(format!("move {row} {by}")));
            let seen = pressed.clone();
            player.on_queue_remove(move |row| seen.borrow_mut().push(format!("remove {row}")));
            let full = c58_full("Copper One", &coming, 7);
            c58_paint_full(ctl, &full, false, 0);
            let key = |text: slint::SharedString, alt: bool| {
                let window = ctl.ui.window();
                if alt {
                    window.dispatch_event(WindowEvent::KeyPressed { text: Key::Alt.into() });
                }
                window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                window.dispatch_event(WindowEvent::KeyReleased { text });
                if alt {
                    window.dispatch_event(WindowEvent::KeyReleased { text: Key::Alt.into() });
                }
            };
            let presses = || {
                app.set_keys_in_queue(true);
                player.set_queue_cursor(1);
                key(Key::Return.into(), false);
                key(Key::DownArrow.into(), true);
                key(Key::Delete.into(), false);
                std::mem::take(&mut *pressed.borrow_mut())
            };
            c58_paint_summary(ctl, &full, "Copper Two", true, 500);
            assert_eq!(c58_rows(ctl), coming, "the rows are kept");
            assert_eq!(presses(), Vec::<String>::new(), "a kept row took a press in the window");
            c58_paint_full(ctl, &c58_full("Copper Two", &coming[1..], 9), true, 900);
            assert_eq!(presses(), ["jump 1", "move 1 1", "remove 1"], "the rows take presses again with the Full");
        });
    }

    /// C101: on another device's queue too the keyboard stays on its song: when that device
    /// plays on, when a song is taken out there, and over a move sent from here: on its old row,
    /// as long as that is shown, and never on the neighbour that is to have the place.
    #[test]
    fn c101_the_keyboard_stays_on_its_song_in_another_device_s_queue() {
        with_player_window(|ctl| {
            let player = ctl.ui.global::<ui::Player>();
            ctl.ui.global::<ui::App>().set_keys_in_queue(true);
            ctl.link.steering.set(true);
            let coming = ["Copper Two", "Copper Three", "Copper Four", "Copper Five"];
            let ring = || usize::try_from(player.get_queue_cursor()).ok().map(|row| c58_rows(ctl)[row].clone());
            let paint = |now: &str, coming: &[&str], generation| c58_paint_full(ctl, &c58_full(now, coming, generation), true, 100);
            c58_paint_full(ctl, &c58_full("Copper One", &coming, 7), false, 0);
            player.set_queue_cursor(2);
            paint("Copper Two", &coming[1..], 9);
            assert_eq!(ring().as_deref(), Some("Copper Four"), "the next song came on there");
            paint("Copper Two", &["Copper Four", "Copper Five"], 10);
            assert_eq!(ring().as_deref(), Some("Copper Four"), "the one above it was taken out");
            // Moved from here: the rows are the old ones until that device has moved it.
            ctl.keyboard_goes_along(1);
            assert_eq!(ring().as_deref(), Some("Copper Four"), "before it is moved");
            paint("Copper Two", &["Copper Five", "Copper Four"], 11);
            assert_eq!(ring().as_deref(), Some("Copper Four"), "moved");
            ctl.keyboard_goes_along(0);
            assert_eq!(ring().as_deref(), Some("Copper Four"), "before it is moved back");
            paint("Copper Two", &["Copper Five", "Copper Four", "Copper Six"], 12);
            assert_eq!(ring().as_deref(), Some("Copper Four"), "not moved after all");
            paint("Copper Four", &["Copper Six"], 13);
            assert_eq!(ring(), None, "it plays");
            // Taken out by Delete here, whenever that device has done it; and by somebody else.
            paint("Copper Four", &coming, 14);
            player.set_queue_cursor(1);
            // (What `delete_queue_row` notes; the press itself goes by `link_press`, which this
            // stand-in has no device for: walked with a second PC.)
            ctl.note_queue_delete(1);
            assert_eq!(ring().as_deref(), Some("Copper Three"), "before it is taken out");
            paint("Copper Four", &["Copper Two", "Copper Four", "Copper Five"], 15);
            assert_eq!(ring().as_deref(), Some("Copper Four"), "the place is kept for the next");
            paint("Copper Four", &["Copper Two", "Copper Five"], 16);
            assert_eq!(ring(), None, "taken out on another device");
        });
    }

    /// C102 item 8: Delete pressed on another device's queue, and that device never answers (it
    /// went away). What the Delete noted holds for the song it was pressed on only: a later change
    /// there that takes out another song does not keep the keyboard's place for a song nobody
    /// chose. On 1e4c3e53 it did, whenever that change came.
    #[test]
    fn c102_a_delete_never_answered_keeps_no_place_for_another_song() {
        with_player_window(|ctl| {
            let player = ctl.ui.global::<ui::Player>();
            ctl.ui.global::<ui::App>().set_keys_in_queue(true);
            ctl.link.steering.set(true);
            let coming = ["Copper Two", "Copper Three", "Copper Four", "Copper Five"];
            let ring = || usize::try_from(player.get_queue_cursor()).ok().map(|row| c58_rows(ctl)[row].clone());
            let paint = |coming: &[&str], generation| c58_paint_full(ctl, &c58_full("Copper One", coming, generation), true, 100);
            c58_paint_full(ctl, &c58_full("Copper One", &coming, 7), false, 0);
            // Delete on Copper Three; no answer comes. Down, in the rows still shown.
            player.set_queue_cursor(1);
            ctl.note_queue_delete(1);
            player.set_queue_cursor(2);
            assert_eq!(ring().as_deref(), Some("Copper Four"));
            // Much later, Copper Four is taken out there by somebody else.
            paint(&["Copper Two", "Copper Three", "Copper Five"], 9);
            assert_eq!(ring(), None, "the place was kept for a song nobody chose");
            // A Delete that is answered still keeps the place for the next, as C101 made it.
            player.set_queue_cursor(1);
            ctl.note_queue_delete(1);
            paint(&["Copper Two", "Copper Five"], 10);
            assert_eq!(ring().as_deref(), Some("Copper Five"), "the place is kept for the next");
        });
    }

    type C58Shot = slint::SharedPixelBuffer<slint::Rgba8Pixel>;

    fn c58_shot(ctl: &Rc<Controller>, label: &str) -> C58Shot {
        slint::platform::update_timers_and_animations();
        let image = ctl.ui.window().take_snapshot().unwrap();
        if let Some(folder) = std::env::var_os("NEXUS_C58_CAPTURES") {
            let (width, height) = (image.width(), image.height());
            let path = PathBuf::from(&folder).join(format!("c58-{width}x{height}-{label}.png"));
            image::save_buffer(path, image.as_bytes(), width, height, image::ColorType::Rgba8).unwrap();
        }
        image
    }

    /// The box (x0, y0, x1, y1) holding every pixel that differs between `a` and `b` in rows
    /// `rows`, or None.
    fn c58_differs(a: &C58Shot, b: &C58Shot, rows: std::ops::Range<u32>) -> Option<(u32, u32, u32, u32)> {
        c58_differs_in(a, b, rows, 0..a.width())
    }

    fn c58_differs_in(a: &C58Shot, b: &C58Shot, rows: std::ops::Range<u32>, columns: std::ops::Range<u32>) -> Option<(u32, u32, u32, u32)> {
        let width = a.width();
        let mut found: Option<(u32, u32, u32, u32)> = None;
        for y in rows {
            for x in columns.clone() {
                let at = (y * width + x) as usize;
                if a.as_slice()[at] != b.as_slice()[at] {
                    found = Some(found.map_or((x, y, x, y), |(x0, y0, x1, y1)| (x0.min(x), y0.min(y), x1.max(x), y1.max(y))));
                }
            }
        }
        found
    }

    /// Pixels differing between `a` and `b` in rows `rows`, outside the boxes `except`.
    fn c58_differs_outside(a: &C58Shot, b: &C58Shot, rows: std::ops::Range<u32>, except: &[(u32, u32, u32, u32)]) -> usize {
        let width = a.width();
        rows.flat_map(|y| (0..width).map(move |x| (x, y)))
            .filter(|&(x, y)| !except.iter().any(|&(x0, y0, x1, y1)| (x0..=x1).contains(&x) && (y0..=y1).contains(&y)))
            .filter(|&(x, y)| a.as_slice()[(y * width + x) as usize] != b.as_slice()[(y * width + x) as usize])
            .count()
    }

    fn c58_click(ctl: &Rc<Controller>, x: f32, y: f32, button: slint::platform::PointerEventButton, times: usize) {
        use slint::platform::WindowEvent;
        let position = slint::LogicalPosition::new(x, y);
        let window = ctl.ui.window();
        slint::platform::update_timers_and_animations();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        for _ in 0..times {
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
        }
        window.dispatch_event(WindowEvent::PointerExited);
        slint::platform::update_timers_and_animations();
    }

    fn c58_drag(ctl: &Rc<Controller>, x: f32, from: f32, to: f32) {
        use slint::platform::{PointerEventButton, WindowEvent};
        let window = ctl.ui.window();
        let at = |y: f32| slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerMoved { position: at(from) });
        window.dispatch_event(WindowEvent::PointerPressed { position: at(from), button });
        let mut y = from;
        while y < to {
            y = (y + 8.0).min(to);
            window.dispatch_event(WindowEvent::PointerMoved { position: at(y) });
        }
        window.dispatch_event(WindowEvent::PointerReleased { position: at(to), button });
        window.dispatch_event(WindowEvent::PointerExited);
        slint::platform::update_timers_and_animations();
    }

    /// C58 V7: in the window, opened by core itself (the one-host rig: a Full, then the
    /// player's newer state after a Pause carried out there), the player bar's controls keep
    /// their places, the volume control is drawn (57888fd lost it, and the buttons to its left
    /// moved), and only the play button changes and the heart blanks in place (the summary
    /// names the song by title only). Mute is carried out on the newest state, with no "wasn't
    /// sent". Past the window's bound the kept Full is no longer painted.
    #[test]
    fn c58_in_the_window_the_bar_keeps_its_places_and_its_volume() {
        with_player_window(|ctl| {
            for (width, height) in [(820, 560), (1143, 746)] {
                ctl.ui.window().set_size(slint::PhysicalSize::new(width, height));
                let rig = C50Window::new(ctl, true);
                rig.read(Want::Full, 3, 120);
                rig.paint(120);
                let player = ctl.ui.global::<ui::Player>();
                let linked = ctl.ui.global::<ui::Linked>();
                let volume_drawn = || ctl.ui.global::<ui::Linked>().get_can_set_volume();
                assert_eq!(player.get_track().title.as_str(), "North Arcade");
                assert!(volume_drawn() && !linked.get_partial());
                let before = c58_shot(ctl, "rig-full");
                // The host's newer state, after a Pause carried out there.
                rig.deliver(nexus_core::nexus::line::ToPeer {
                    to: rig.own.place, nonce: Nonce::from_bytes([7; 16]), kind: nexus_core::nexus::line::PeerKind::State, number: None,
                    payload: nexus_core::nexus::line::Payload::read(rig.state(5, false).to_string().as_bytes()).unwrap(),
                }, 121);
                rig.paint(121);
                assert!(linked.get_partial() && linked.get_painted_full(), "{width}x{height}: the window is open");
                assert!(linked.get_song_shown() && !linked.get_like_known(), "the song by title only: its like is not known");
                assert!(volume_drawn(), "{width}x{height}: the volume control is drawn in the window");
                assert_eq!(player.get_track().title.as_str(), "North Arcade");
                assert!(!player.get_playing());
                let window = c58_shot(ctl, "rig-window");
                // What changed in the bar: the play button, and the heart (blank in place).
                let bar = (height - 100)..height;
                let play = (width / 2 - 24, height - 100, width / 2 + 24, height - 50);
                let changed = c58_differs(&before, &window, bar.clone()).expect("the play button changes");
                let heart = c58_differs_outside(&before, &window, bar.clone(), &[play]);
                assert!(heart > 0, "the heart blanks");
                let outside = |boxes: &[(u32, u32, u32, u32)]| c58_differs_outside(&before, &window, bar.clone(), boxes);
                // The heart's box: what differs left of the play button.
                let left = c58_differs_in(&before, &window, bar.clone(), 0..(width / 2 - 24)).expect("the heart's box");
                assert!(left.2 - left.0 <= 24 && left.3 - left.1 <= 24, "{width}x{height}: only the heart's box changes left of the play button: {left:?} (all {changed:?})");
                assert_eq!(outside(&[play, left]), 0, "{width}x{height}: a control of the bar moved or changed in the window");
                eprintln!("{width}x{height}: in the window only the play button and the heart at {left:?} changed; the volume control drawn");

                // Mute: carried out on the newest state, as the volume is. (`link_mute`'s own
                // route needs the app's line; its two steps are these: the level it mutes
                // from, and core carrying out the volume press in the window.)
                let base = rig.device.borrow().volume_key_base(122, &|known, _| known == rig.peer);
                assert_eq!(base, Some(0.75), "mute has a level to mute from in the window");
                let sent = rig.turn(122, |device, turn| device.press_on_player(None, Press::Volume(0.0), Nonce::from_bytes([8; 16]), turn));
                let outcomes = rig.device.borrow_mut().take_press_outcomes();
                assert!(!sent.iter().chain(&outcomes).any(|effect| matches!(effect, LiveEffect::PressRefused { .. } | LiveEffect::Say(_))),
                    "mute was refused: {sent:?} {outcomes:?}");
                assert_eq!(rig.device.borrow().volume_key_base(122, &|known, _| known == rig.peer), Some(0.0), "mute is taken, to be sent");
                // A seek by the keys takes no press in the window, as the seek bar.
                assert!(ctl.link_window());

                // The window's bound: the kept Full is no longer painted as current.
                rig.paint(121 + nexus_core::link::device::KEPT_FULL_MS);
                assert!(linked.get_partial() && !linked.get_painted_full(), "a Full kept past the bound is painted no longer");
            }
        });
    }

    /// C58 V2: the heart takes a press in the window only when the song painted is known by its
    /// id (a like is a deed on a song id); by title and artist only, it is blank in place and
    /// takes none: on the bar, by the pointer, and on the mini player and the taskbar's like.
    #[test]
    fn c58_the_heart_takes_a_press_in_the_window_only_for_a_song_known_by_id() {
        with_player_window(|ctl| {
            let coming = ["Copper Two", "Copper Three"];
            let full = c58_full("Copper One", &coming, 7);
            let player = ctl.ui.global::<ui::Player>();
            let linked = ctl.ui.global::<ui::Linked>();
            let pressed = Rc::new(Cell::new(0));
            let seen = pressed.clone();
            player.on_toggle_star(move || seen.set(seen.get() + 1));
            ctl.link.steering.set(true);
            let mini = ui::MiniPlayer::new().unwrap();
            *ctl.mini.borrow_mut() = Some(mini);
            let mini_like = || ctl.mini.borrow().as_ref().unwrap().get_can_like();
            let tray_like = || {
                ctl.sync_tray();
                ctl.tray_can_like().unwrap()
            };
            c58_paint_full(ctl, &full, false, 0);
            ctl.sync_mini();
            assert!(linked.get_like_known() && mini_like());
            let full_shot = c58_shot(ctl, "heart-full");

            // By title only: blank in place, no press, the mini player's and taskbar's too.
            c58_paint_summary_with(ctl, &full, "Copper One", false, None, 500);
            assert!(!linked.get_like_known());
            assert!(ctl.link_song(-1).is_none(), "the taskbar's like has no song to like");
            ctl.sync_mini();
            assert!(!mini_like(), "the mini player's heart is not drawn \"unliked, enabled\"");
            assert!(!tray_like(), "the taskbar's like is blank");
            let blank = c58_shot(ctl, "heart-title-only");
            let (height, width) = (blank.height(), blank.width());
            let heart = c58_differs_in(&full_shot, &blank, (height - 100)..height, 0..(width / 2 - 24)).expect("the heart blanks");
            assert!(heart.0 < width / 2 && heart.2 - heart.0 <= 24, "the heart's box {heart:?}");
            let (x, y) = ((heart.0 + heart.2) as f32 / 2.0, (heart.1 + heart.3) as f32 / 2.0);
            c58_click(ctl, x, y, slint::platform::PointerEventButton::Left, 1);
            assert_eq!(pressed.get(), 0, "the blank heart took a press");

            // By id, the same song (Pause): carried out.
            c58_paint_summary(ctl, &full, "Copper One", false, 600);
            assert!(linked.get_like_known());
            assert_eq!(ctl.link_song(-1).map(|song| song.id), Some("copper-one".into()));
            ctl.sync_mini();
            assert!(mini_like() && tray_like());
            assert_eq!(c58_differs(&full_shot, &c58_shot(ctl, "heart-by-id"), heart.1..heart.3 + 1)
                .filter(|found| found.0 <= heart.2 && found.2 >= heart.0), None, "the heart is drawn as with the Full");
            c58_click(ctl, x, y, slint::platform::PointerEventButton::Left, 1);
            assert_eq!(pressed.get(), 1, "the heart took no press for a song known by id");

            // By id, a row it moved to (Next): that row's song.
            assert_eq!(c58_paint_summary(ctl, &full, "Copper Two", true, 700), SummaryOverFull::Moved { row: Some(0) });
            assert!(linked.get_like_known());
            assert_eq!(ctl.link_song(-1).map(|song| song.id), Some("copper-two".into()));
            assert!(ctl.link_song(0).is_none(), "the kept rows take no press");
            *ctl.mini.borrow_mut() = None;
        });
    }

    /// C58 V7: the kept rows take no press by the pointer in the window (a double-click, the
    /// menu, a drag, "Clear"); once the Full is in, they do again. The places are found on the
    /// Full first, by the presses themselves.
    #[test]
    fn c58_kept_rows_take_no_pointer_press_until_the_full() {
        use slint::platform::PointerEventButton;
        with_player_window(|ctl| {
            let coming = ["Copper Two", "Copper Three", "Copper Four", "Copper Five"];
            let app = ctl.ui.global::<ui::App>();
            app.set_queue_open(true);
            app.set_queue_over(true);
            app.set_queue_tab(0);
            let player = ctl.ui.global::<ui::Player>();
            let pressed = Rc::new(RefCell::new(Vec::<String>::new()));
            let seen = pressed.clone();
            player.on_queue_activated(move |row| seen.borrow_mut().push(format!("jump {row}")));
            let seen = pressed.clone();
            player.on_queue_menu(move |row, _, _| seen.borrow_mut().push(format!("menu {row}")));
            let seen = pressed.clone();
            player.on_queue_dragged(move |row, by, _| seen.borrow_mut().push(format!("drag {row} {by}")));
            let seen = pressed.clone();
            player.on_clear_queue(move |_, _| seen.borrow_mut().push("clear".into()));
            let take = || std::mem::take(&mut *pressed.borrow_mut());
            let full = c58_full("Copper One", &coming, 7);
            c58_paint_full(ctl, &full, false, 0);
            c58_shot(ctl, "rows-full");
            // At 1143 x 746 with the queue panel open: the second upcoming row ("Copper Three")
            // and "Clear" at the heading's right end. The presses on the Full below prove them.
            let (x, row_y) = (952.0, 356.0);
            let clear = (1096.0, 238.0);
            let presses = || {
                c58_click(ctl, x, row_y, PointerEventButton::Left, 2);
                c58_click(ctl, x, row_y, PointerEventButton::Right, 1);
                c58_drag(ctl, x, row_y, row_y + 130.0);
                c58_click(ctl, clear.0, clear.1, PointerEventButton::Left, 1);
                take()
            };
            assert_eq!(presses(), ["jump 1", "menu 1", "drag 1 2", "clear"], "the presses on the Full");
            c58_paint_full(ctl, &full, true, 100);
            c58_paint_summary(ctl, &full, "Copper Two", true, 500);
            assert_eq!(c58_rows(ctl), coming, "the rows are kept");
            assert_eq!(presses(), Vec::<String>::new(), "a kept row took a pointer press in the window");
            c58_paint_full(ctl, &full, true, 900);
            assert_eq!(presses(), ["jump 1", "menu 1", "drag 1 2", "clear"], "the rows take presses again with the Full");
        });
    }

    /// C58 V1: the mini player keeps both clocks in the window, as the bar does; with nothing
    /// known of the song (a song behind, not among the rows) both are blank.
    #[test]
    fn c58_the_mini_player_keeps_its_clocks_in_the_window() {
        with_player_window(|ctl| {
            let full = c58_full("Copper One", &["Copper Two", "Copper Three"], 7);
            ctl.link.steering.set(true);
            *ctl.mini.borrow_mut() = Some(ui::MiniPlayer::new().unwrap());
            let clocks = || {
                ctl.sync_mini();
                let mini = ctl.mini.borrow();
                let mini = mini.as_ref().unwrap();
                (mini.get_elapsed().to_string(), mini.get_total().to_string())
            };
            c58_paint_full(ctl, &full, false, 0);
            c58_paint_full(ctl, &full, true, 3_000);
            assert_eq!(clocks(), ("1:04".into(), "3:20".into()));
            c58_paint_summary(ctl, &full, "Copper One", false, 3_000);
            assert_eq!(clocks(), ("1:04".into(), "3:20".into()), "Pause: both clocks, where it was drawn");
            c58_paint_summary(ctl, &full, "Copper Two", true, 3_200);
            assert_eq!(clocks(), ("0:00".into(), "3:20".into()), "Next among the rows: both clocks, from its start");
            let after = c58_full("Copper Two", &["Copper Three"], 9);
            c58_paint_full(ctl, &after, true, 3_500);
            c58_paint_summary(ctl, &after, "Copper One", true, 3_600);
            assert_eq!(clocks(), (String::new(), String::new()), "a song not among the rows: no clocks");
            *ctl.mini.borrow_mut() = None;
        });
    }

    /// C58 V6: the heart's place in the bar does not hang on the line under the song: the
    /// song's column is as wide as the wider of title and artist, at least `song-min`, and the
    /// device line ("<device> · Starting…") is cut to it. The line coming and going moves
    /// nothing: the heart, the title, the controls. At both sizes, a short title and a long
    /// one; pictures with NEXUS_C58_CAPTURES set.
    #[test]
    fn c58_the_line_under_the_song_moves_nothing_in_the_bar() {
        with_player_window(|ctl| {
            let player = ctl.ui.global::<ui::Player>();
            let linked = ctl.ui.global::<ui::Linked>();
            linked.set_one_host(true);
            linked.set_following_host(true);
            linked.set_host_name("Hallway Speaker".into());
            linked.set_no_strip(true);
            player.set_has_track(true);
            for (width, height) in [(820, 560), (1143, 746)] {
                ctl.ui.window().set_size(slint::PhysicalSize::new(width, height));
                let bar = (height - 100)..height;
                for (label, title) in [("short", "Rain"), ("long", "The Longest Song Title Anyone Put on a Record, Part Two")] {
                    player.set_track(ui::Track { title: title.into(), artist: "Wren".into(), ..Default::default() });
                    let shot = |line: bool, known: bool, name: &str| {
                        linked.set_device_line(if line { "Hallway Speaker · Starting…" } else { "" }.into());
                        linked.set_device_status(if line { "Starting…" } else { "" }.into());
                        linked.set_like_known(known);
                        c58_shot(ctl, &format!("v6-{label}-{name}"))
                    };
                    let heart_at = |line: bool| {
                        let shown = shot(line, true, if line { "line" } else { "no-line" });
                        let blank = shot(line, false, "blank");
                        (c58_differs_in(&shown, &blank, bar.clone(), 0..(width / 2 - 24)).expect("the heart"), shown)
                    };
                    let (with_line, a) = heart_at(true);
                    let (without, b) = heart_at(false);
                    assert_eq!(with_line, without, "{width}x{height} {label}: the heart moved with the line");
                    // What differs is the line itself, nothing beside or above it.
                    let changed = c58_differs(&a, &b, bar.clone()).expect("the line");
                    assert!(changed.2 < with_line.0, "{width}x{height} {label}: the line reached the heart: {changed:?} {with_line:?}");
                    let title_rows = |image: &C58Shot| (bar.clone()).filter(|&y| (78..with_line.0).any(|x| {
                        let p = image.as_slice()[(y * width + x) as usize];
                        p.r > 200 && p.g > 200 && p.b > 200
                    })).collect::<Vec<_>>();
                    assert_eq!(title_rows(&a), title_rows(&b), "{width}x{height} {label}: the title moved with the line");
                    eprintln!("{width}x{height} {label}: heart at x {}..{} with and without the line; the line within x {}..{}",
                        with_line.0, with_line.2, changed.0, changed.2);
                }
            }
        });
    }

    /// C58 V6, the ruling after it: where the whole "<device> · <status>" does not fit the
    /// song's column (its measured width, not the window's size), the line shows the status
    /// alone, drawn as a line of just those words would be; where it fits, the whole line,
    /// unchanged. Nothing else in the bar differs either way. A 30-character device name at
    /// 1143x746 and "Waiting for the device…" at 820x560 as pictures.
    #[test]
    fn c58_the_line_shows_the_status_alone_where_the_whole_line_does_not_fit() {
        with_player_window(|ctl| {
            let player = ctl.ui.global::<ui::Player>();
            let linked = ctl.ui.global::<ui::Linked>();
            linked.set_one_host(true);
            linked.set_following_host(true);
            linked.set_no_strip(true);
            linked.set_like_known(true);
            player.set_has_track(true);
            let long_title = "The Longest Song Title Anyone Put on a Record, Part Two";
            // (size, title, device, status, the whole line fits)
            let cases = [
                ((820, 560), "Rain", "Hallway Speaker", "Starting…", false),
                ((820, 560), long_title, "Hallway Speaker", "Starting…", false),
                ((820, 560), "Rain", "Hallway Speaker", "Waiting for the device…", false),
                ((1143, 746), long_title, "Hallway Speaker", "Starting…", true),
                ((1143, 746), long_title, "Upstairs Hallway Speaker, East", "Starting…", false),
            ];
            for ((width, height), title, device, status, fits) in cases {
                ctl.ui.window().set_size(slint::PhysicalSize::new(width, height));
                let bar = (height - 100)..height;
                player.set_track(ui::Track { title: title.into(), artist: "Wren".into(), ..Default::default() });
                linked.set_host_name(device.into());
                let shot = |line: &str, alone: &str, label: &str| {
                    linked.set_device_line(line.into());
                    linked.set_device_status(alone.into());
                    c58_shot(ctl, label)
                };
                let whole = format!("{device} · {status}");
                let name = format!("v6-status-{}-{}", if title == "Rain" { "short" } else { "long" },
                    if device.len() > 20 { "long-device" } else if status.starts_with("Waiting") { "waiting" } else { "line" });
                let shown = shot(&whole, status, &name);
                // The same line with no status to fall back on: the whole line, cut to fit.
                let whole_only = shot(&whole, "", "unsaved");
                let status_only = shot(status, "", "unsaved");
                let case = format!("{width}x{height} {title:.8} {device} · {status}");
                if fits {
                    assert_eq!(c58_differs(&shown, &whole_only, bar.clone()), None, "{case}: the whole line fits and is shown whole");
                    assert!(c58_differs(&shown, &status_only, bar.clone()).is_some(), "{case}: the status alone where the whole line fits");
                } else {
                    assert_eq!(c58_differs(&shown, &status_only, bar.clone()), None, "{case}: not the status alone");
                    let changed = c58_differs(&shown, &whole_only, bar.clone()).expect("the cut whole line differs from the status alone");
                    // Only the line itself differs: it stays in the song's column, left of the heart.
                    assert!(changed.2 < width / 2 - 24, "{case}: more than the line changed: {changed:?}");
                }
            }
        });
    }

    /// C58c N20: the mini player's line follows the bar's rule. Where "<device> · <status>"
    /// does not fit the text column, the status alone is drawn, as a line of just those words
    /// would be; where it fits, the whole line, unchanged. Through `sync_mini`, at the mini's
    /// smallest (320), usual (380) and largest (640) widths and one between; pictures with
    /// NEXUS_C58_CAPTURES set.
    #[test]
    fn c58c_the_mini_player_shows_the_status_alone_where_the_whole_line_does_not_fit() {
        with_player_window(|ctl| {
            ctl.install_test_window();
            let linked = ctl.ui.global::<ui::Linked>();
            linked.on_pick_away(|name| { crate::controller::with(|ctl| ctl.link_pick_away(name.as_str())); });
            ctl.link.steering.set(true);
            linked.set_one_host(true);
            linked.set_following_host(true);
            *ctl.mini.borrow_mut() = Some(ui::MiniPlayer::new().unwrap());
            let shot = |line: &str, alone: &str, label: &str| {
                linked.set_device_line(line.into());
                linked.set_device_status(alone.into());
                ctl.sync_mini();
                slint::platform::update_timers_and_animations();
                let mini = ctl.mini.borrow();
                let image = mini.as_ref().unwrap().window().take_snapshot().unwrap();
                if let Some(folder) = std::env::var_os("NEXUS_C58_CAPTURES").filter(|_| label != "unsaved") {
                    let (width, height) = (image.width(), image.height());
                    let path = PathBuf::from(&folder).join(format!("c58c-mini-{width}x{height}-{label}.png"));
                    image::save_buffer(path, image.as_bytes(), width, height, image::ColorType::Rgba8).unwrap();
                }
                image
            };
            // (width, device, status, the whole line fits)
            let cases = [
                (320, "Hallway Speaker", "Waiting for the device…", false),
                (320, "Hallway Speaker", "Starting…", true),
                (380, "Hallway Speaker", "Waiting for the device…", false),
                (380, "Den", "Starting…", true),
                (640, "Hallway Speaker", "Waiting for the device…", true),
                (640, "Upstairs Hallway Speaker, East Wing", "Waiting for the device…", true),
                (460, "Upstairs Hallway Speaker, East Wing", "Waiting for the device…", false),
            ];
            for (width, device, status, fits) in cases {
                ctl.mini.borrow().as_ref().unwrap().window().set_size(slint::PhysicalSize::new(width, 124));
                let whole = format!("{device} · {status}");
                let label = format!("{}-{}", if device.len() > 20 { "long-device" } else { device.split(' ').next().unwrap() },
                    if status.starts_with("Waiting") { "waiting" } else { "starting" });
                let shown = shot(&whole, status, &label);
                let whole_only = shot(&whole, "", "unsaved");
                let status_only = shot(status, "", "unsaved");
                let rows = 0..124;
                let case = format!("{width} {whole}");
                if fits {
                    assert_eq!(c58_differs(&shown, &whole_only, rows.clone()), None, "{case}: the whole line fits and is shown whole");
                    assert!(c58_differs(&shown, &status_only, rows).is_some(), "{case}: the status alone where the whole line fits");
                } else {
                    assert_eq!(c58_differs(&shown, &status_only, rows.clone()), None, "{case}: not the status alone");
                    assert!(c58_differs(&shown, &whole_only, rows).is_some(), "{case}: the whole line, cut");
                }
            }
            *ctl.mini.borrow_mut() = None;
        });
    }

    /// WIN-FIX2 B: this PC and the phone, with a music server that knows `there`; what it was
    /// asked for is kept. This PC's own copy of the library has `copy`.
    struct Missing { server: String, asked: std::sync::Arc<std::sync::Mutex<Vec<String>>> }

    impl Missing {
        fn new(copy: &[&str], there: &[&str]) -> Self {
            use crate::subsonic::fake;
            let songs = copy.iter().map(|id| Song { id: (*id).into(), title: format!("Copy {id}"), ..Default::default() }).collect();
            crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, ..Default::default() })));
            let there: Vec<String> = there.iter().map(|id| (*id).to_owned()).collect();
            let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = asked.clone();
            let server = fake::server(move |target, _, stream| {
                // (It is there: a list from the phone asks before it starts.)
                if target.starts_with("/rest/ping?") {
                    return fake::ok(stream, "");
                }
                let Some(query) = target.strip_prefix("/rest/getSong?") else { return };
                let id = query.split('&').find_map(|part| part.strip_prefix("id=")).unwrap().to_owned();
                let known = there.contains(&id);
                seen.lock().unwrap().push(id.clone());
                if id == "never" {
                    std::thread::sleep(std::time::Duration::from_secs(9));
                } else if known {
                    fake::ok(stream, &format!(r#""song":{{"id":"{id}","title":"Server {id}"}}"#));
                } else {
                    use std::io::Write;
                    let body = r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":70,"message":"none"}}}"#;
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                }
            });
            Self { server, asked }
        }

        fn asked(&self) -> Vec<String> {
            let mut asked = self.asked.lock().unwrap().clone();
            asked.sort();
            asked
        }
    }

    impl Drop for Missing {
        fn drop(&mut self) {
            crate::search::set_current(None);
            TEST_LINE_PEER.set(None);
        }
    }

    /// A window whose lookups come back to it, with a song playing before.
    fn with_lookup_window(events: &crate::controller::test_loop::Loop, missing: &Missing, run: impl FnOnce(&Rc<Controller>, &dyn Fn())) {
        let dir = std::env::temp_dir().join(format!("nexus-lookup-{}", fastrand::u64(..)));
        let ui = ui::MainWindow::new().unwrap();
        ui.show().unwrap();
        ui.global::<ui::App>().set_signed_in(true);
        let mut ctl = Controller::assemble(ui, config::Paths::in_dir(&dir));
        ctl.link.device = Some(LinkDevice::new(LiveDevice::one_host(Here::Pc, 1)));
        let ctl = Rc::new(ctl);
        ctl.install_test_window();
        ctl.set_test_client(crate::subsonic::Client::new(&missing.server, "fixture", "fixture"));
        ctl.replace_queue_at(vec![Song { id: "before".into(), ..Default::default() }], 0, 0.0, 0, "");
        // The lookup is out: what it posts is run until it has come back.
        let settled = || {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            // (Taking the offer has no such mark: it is over when it has played, or said why not.)
            let offered = || OFFERED.get() && queue_ids(&ctl).0 == ["before"] && !ctl.ui.global::<ui::Toast>().get_visible();
            while ctl.link.lookup.get() || offered() {
                events.jobs.recv_timeout(until.saturating_duration_since(std::time::Instant::now())).expect("the lookup's answer")();
            }
        };
        run(&ctl, &settled);
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn queue_ids(ctl: &Rc<Controller>) -> (Vec<String>, usize) {
        let pb = ctl.playback.borrow();
        (pb.order.iter().map(|&at| pb.queue[at].id.clone()).collect(), pb.cursor)
    }

    /// The phone's ask, as this PC's line gives it; what core does of it is done.
    fn phone_asks(rig: &C50Window<'_>, number: u64, body: serde_json::Value) -> Vec<LiveEffect> {
        use nexus_core::nexus::line;
        let ask = line::ToPeer { to: rig.own.place, nonce: Nonce::from_bytes([number as u8 + 40; 16]), kind: line::PeerKind::Ask,
            number: nexus_core::nexus::account::RequestId::new(number), payload: line::Payload::read(body.to_string().as_bytes()).unwrap() };
        rig.ctl.link_with(&Songs::default(), |device, turn|
            device.receive(MarkedPeer::at_ingress(rig.peer.line, ask.forward(&rig.host)), turn)).unwrap()
    }

    /// A song tapped on the phone with this PC the host (`play_this`), or the phone's queue
    /// handed over to it (`adopt`, the phone the host). What the phone is answered.
    fn sent_from_the_phone(ctl: &Rc<Controller>, what: &str, songs: &[&str], index: usize, settled: &dyn Fn()) -> serde_json::Value {
        let with = serde_json::json!({"songs": songs, "index": index, "queued": 0, "position": 0, "context": "Evening"});
        done_from_the_phone(ctl, what, Some(with), settled)
    }

    /// Anything the phone can ask of this PC: `adopt` with the phone the host, `start` with
    /// nobody the host, the rest with this PC the host. What the phone is answered.
    fn done_from_the_phone(ctl: &Rc<Controller>, what: &str, with: Option<serde_json::Value>, settled: &dyn Fn()) -> serde_json::Value {
        use nexus_core::nexus::line;
        let rig = C50Window::named(ctl, true, "Pocket");
        TEST_LINE_PEER.set(Some(rig.peer));
        let now = crate::nexus::link_now_ms();
        if what != "adopt" {
            let host = (what != "start").then_some(rig.own.device);
            rig.device.borrow_mut().host_heard(Heard::Word { line: rig.peer.line, word: line::Word {
                n: 2, device: host, act: host.and_then(|_| Act::new(2)), away: false, car: false, seen: 0,
            } }, now);
        }
        let speaks = rig.device.borrow().speaks_now();
        let state = phone_asks(&rig, 1, serde_json::json!({"t": "look", "want": "brief", "speaks": speaks})).into_iter().find_map(|effect| match effect {
            LiveEffect::Send { peer, .. } => serde_json::from_slice::<serde_json::Value>(peer.payload.bytes()).ok(),
            _ => None,
        }).expect("this PC's state");
        let mut ask = serde_json::json!({
            "t": "do", "do": what, "speaks": speaks, "at": state["at"], "queue_number": state["queue_number"],
            // Good for twelve seconds, by this PC's own clock.
            "until": state["clock"].as_u64().expect("this PC's clock") + 12_000,
        });
        if let Some(with) = with {
            ask["with"] = with;
        }
        let effects = phone_asks(&rig, 2, ask.clone());
        assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::Work { .. })), "{what} was not taken: {effects:?}");
        ctl.link_effects(effects);
        settled();
        // The same ask heard twice is answered from what was kept: the answer it was given.
        phone_asks(&rig, 2, ask).into_iter().find_map(|effect| match effect {
            LiveEffect::Send { peer, .. } => serde_json::from_slice(peer.payload.bytes()).ok(),
            _ => None,
        }).expect("the answer to the phone")
    }

    /// "Play here" on this PC, the phone the host with `songs`.
    fn played_here(ctl: &Rc<Controller>, songs: &[&str], settled: &dyn Fn()) {
        let rig = C50Window::named(ctl, true, "Pocket");
        TEST_LINE_PEER.set(Some(rig.peer));
        use nexus_core::nexus::line;
        let sent = |effects: Vec<LiveEffect>| effects.into_iter()
            .find_map(|effect| match effect { LiveEffect::Send { peer, .. } => Some(peer), _ => None });
        let answered = |ask: line::ToPeer, state: serde_json::Value| {
            let reply = line::ToPeer { to: rig.own.place, nonce: ask.nonce, kind: line::PeerKind::Answer, number: ask.number,
                payload: line::Payload::read(state.to_string().as_bytes()).unwrap() };
            ctl.link_with(&Songs::default(), |device, turn|
                device.receive(MarkedPeer::at_ingress(rig.peer.line, reply.forward(&rig.host)), turn)).unwrap()
        };
        // The press waits for a full look at the phone, and then asks for its queue.
        let pressed = ctl.link_with(&Songs::default(), |device, turn|
            device.play_here_with_bounded_wait(Nonce::from_bytes([60; 16]), turn)).unwrap();
        assert!(sent(pressed).is_none());
        let look = ctl.link_with(&Songs::default(), |device, turn|
            device.ask(rig.peer, LiveAsk::Look(Want::Full), Nonce::from_bytes([61; 16]), turn)).unwrap().unwrap();
        let mut state = rig.state(4, true);
        state["full"] = serde_json::json!({
            "now": {"id": songs[0], "title": "North Arcade", "artist": "Pine Atlas", "duration": 230},
            "position": 0, "queue": [], "more": 0, "context": "Evening", "shuffle": false, "repeat": 0, "volume": 0.75
        });
        let ask = sent(answered(sent(vec![look]).unwrap(), state)).expect("the queue asked for");
        let mut state = rig.state(4, true);
        state["queue"] = serde_json::json!({"songs": songs, "queued": 0, "position": 0, "context": "Evening", "more": 0});
        let effects = answered(ask, state);
        assert!(effects.iter().any(|effect| matches!(effect, LiveEffect::LoadPull { .. })), "no queue came: {effects:?}");
        ctl.link_effects(effects);
        settled();
    }

    thread_local! {
        /// The offer was taken, and what comes of it is waited for.
        static OFFERED: Cell<bool> = const { Cell::new(false) };
    }

    const OFFER: &str = "Play on this computer";

    /// What was tapped for a device that is gone, played here because its offer was taken.
    fn offer_taken(ctl: &Rc<Controller>, songs: &[&str], index: usize, queued: usize, settled: &dyn Fn()) {
        let act = Act::new(7).unwrap();
        ctl.link.host.offer_start.set(Some(act));
        OFFERED.set(true);
        ctl.link_offer_play(act, OfferPlay {
            songs: songs.iter().map(|id| (*id).to_owned()).collect(), index, queued, position: 0.0, context: "Evening".into(), any_start: false,
        });
        settled();
        OFFERED.set(false);
    }

    /// The words here for "Play here" and for the offer, nothing where it loaded; else what the
    /// phone is told.
    fn sent(ctl: &Rc<Controller>, how: &str, songs: &[&str], index: usize, settled: &dyn Fn()) -> String {
        if how == OFFER {
            let toast = ctl.ui.global::<ui::Toast>();
            toast.set_visible(false);
            offer_taken(ctl, songs, index, 0, settled);
            return if toast.get_visible() { toast.get_text().into() } else { String::new() };
        }
        if how == "Play here" {
            let toast = ctl.ui.global::<ui::Toast>();
            toast.set_visible(false);
            played_here(ctl, songs, settled);
            return if toast.get_visible() { toast.get_text().into() } else { String::new() };
        }
        let answer = sent_from_the_phone(ctl, how, songs, index, settled);
        answer["refused"].as_str().map_or_else(|| { assert_eq!(answer["done"], true, "{answer}"); String::new() }, str::to_owned)
    }

    /// What is said where the song to start with can't be had: words both apps have already.
    fn not_loaded(how: &str) -> String {
        match how {
            "Play here" => words::could_not_load_here("Pocket", Here::Pc),
            OFFER => "This computer couldn't do that.".into(),
            _ => "cannot".into(),
        }
    }

    /// X16: a song the server has and this PC's copy does not have yet plays all the same, in
    /// its place, and only it is asked for.
    fn a_song_missing_from_the_copy_plays(events: &crate::controller::test_loop::Loop, how: &str) {
        let missing = Missing::new(&["one", "three"], &["one", "two", "three"]);
        with_lookup_window(events, &missing, |ctl, settled| {
            let index = if how == "Play here" { 0 } else { 1 };
            let songs: &[&str] = if index == 0 { &["two", "three"] } else { &["one", "two", "three"] };
            assert_eq!(sent(ctl, how, songs, index, settled), "", "{how}");
            assert_eq!(queue_ids(ctl), (songs.iter().map(|id| (*id).to_owned()).collect(), index), "{how}");
            assert_eq!(ctl.playback.borrow().current().unwrap().title, "Server two", "{how}");
        });
        assert_eq!(missing.asked(), ["two"], "{how}");
    }

    fn songs_all_in_the_copy_ask_for_nothing(events: &crate::controller::test_loop::Loop, how: &str) {
        let missing = Missing::new(&["one", "two"], &["one", "two"]);
        with_lookup_window(events, &missing, |ctl, settled| {
            assert_eq!(sent(ctl, how, &["one", "two"], 0, settled), "", "{how}");
            assert_eq!(queue_ids(ctl), (vec!["one".into(), "two".into()], 0), "{how}");
        });
        assert_eq!(missing.asked(), Vec::<String>::new(), "{how}");
    }

    fn songs_nobody_has_are_refused(events: &crate::controller::test_loop::Loop, how: &str) {
        let missing = Missing::new(&["one"], &["one"]);
        with_lookup_window(events, &missing, |ctl, settled| {
            assert_ne!(sent(ctl, how, &["gone", "lost"], 0, settled), "", "{how}");
            assert_eq!(queue_ids(ctl), (vec!["before".into()], 0), "{how}");
        });
    }

    /// The song tapped is nowhere to be had, and this PC has others of its list: none of them
    /// starts in its place, and it is refused, never "done".
    fn a_tapped_song_nobody_has_is_refused(events: &crate::controller::test_loop::Loop, how: &str) {
        let missing = Missing::new(&["one", "three"], &["one", "three"]);
        with_lookup_window(events, &missing, |ctl, settled| {
            let index = if how == "Play here" { 0 } else { 1 };
            let songs: &[&str] = if index == 0 { &["gone", "three"] } else { &["one", "gone", "three"] };
            let said = sent(ctl, how, songs, index, settled);
            assert_eq!(queue_ids(ctl), (vec!["before".into()], 0), "{how}: something else started");
            assert_eq!(said, not_loaded(how), "{how}");
        });
        assert_eq!(missing.asked(), ["gone"], "{how}");
    }

    /// More missing than are asked for one by one (no copy at all): the tapped song starts, with
    /// as many of those after it as the limit lets in, then of those before it.
    fn with_too_many_missing_the_tapped_song_starts(events: &crate::controller::test_loop::Loop, how: &str) {
        let ids: Vec<String> = (0..150).map(|n| format!("s{n}")).collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let missing = Missing::new(&[], &ids);
        with_lookup_window(events, &missing, |ctl, settled| {
            let index = if how == "Play here" { 0 } else { 120 };
            assert_eq!(sent(ctl, how, &ids, index, settled), "", "{how}");
            let (queue, cursor) = queue_ids(ctl);
            assert_eq!(queue[cursor], ids[index], "{how}");
            let wanted: Vec<&str> = if index == 0 { ids[..100].to_vec() } else { [&ids[..70], &ids[120..]].concat() };
            assert_eq!(queue, wanted, "{how}");
            assert_eq!(missing.asked.lock().unwrap()[0], ids[index], "{how}: the tapped song is asked for first");
        });
        assert_eq!(missing.asked().len(), 100, "{how}");
    }

    /// A server that doesn't answer: what the copy has plays, inside the 10 s "Play here" has.
    fn a_server_that_says_nothing_is_not_waited_for(events: &crate::controller::test_loop::Loop, how: &str) {
        let missing = Missing::new(&["one"], &[]);
        with_lookup_window(events, &missing, |ctl, settled| {
            let began = std::time::Instant::now();
            assert_eq!(sent(ctl, how, &["one", "never"], 0, settled), "", "{how}");
            assert_eq!(queue_ids(ctl), (vec!["one".into()], 0), "{how}");
            assert!(began.elapsed() < std::time::Duration::from_secs(8), "{how}: {:?}", began.elapsed());
        });
        with_lookup_window(events, &missing, |ctl, settled| {
            let began = std::time::Instant::now();
            let said = sent(ctl, how, &["never", "one"], 0, settled);
            assert_eq!(queue_ids(ctl), (vec!["before".into()], 0), "{how}: something else started");
            assert_eq!(said, not_loaded(how), "{how}");
            assert!(began.elapsed() < std::time::Duration::from_secs(8), "{how}: {:?}", began.elapsed());
        });
    }

    /// The first moments after start-up: the music sign-in is not proven yet (`Proof`), and its
    /// server hangs. The proof is not waited for, and none is begun: what the copy has plays at
    /// once, and a tapped song it lacks is refused at once.
    fn an_unproven_sign_in_is_not_waited_for(events: &crate::controller::test_loop::Loop, how: &str) {
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = asked.clone();
        let hangs = crate::subsonic::fake::server(move |_, _, _| {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_secs(9));
        });
        let missing = Missing::new(&["one"], &[]);
        for (songs, said, queue) in [(["one", "new"], String::new(), "one"), (["new", "one"], not_loaded(how), "before")] {
            with_lookup_window(events, &missing, |ctl, settled| {
                ctl.set_test_client(crate::subsonic::Client::from_pair(&hangs, "fixture", &format!("unproven-{}-{queue}", how.replace(' ', "-")), "token"));
                let began = std::time::Instant::now();
                assert_eq!(sent(ctl, how, &songs, 0, settled), said, "{how}");
                assert!(began.elapsed() < std::time::Duration::from_secs(5), "{how}: {:?}", began.elapsed());
                assert_eq!(queue_ids(ctl), (vec![queue.into()], 0), "{how}");
            });
        }
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0, "{how}: something was asked");
    }

    #[test]
    fn x16_an_unproven_sign_in_is_not_waited_for() {
        let events = crate::controller::test_loop::take();
        for how in ["play_this", "adopt", "Play here"] { an_unproven_sign_in_is_not_waited_for(&events, how); }
    }

    /// The device pressed on says "<PC> isn't answering" this long after the press (core's
    /// `NO_ANSWER_MS`). A look-up that takes all its time leaves two seconds of it for the
    /// press's way here and the answer's way back.
    #[test]
    fn x16_a_whole_look_up_ends_before_the_phone_says_this_pc_isnt_answering() {
        let said = std::time::Duration::from_millis(nexus_core::link::host::NO_ANSWER_MS);
        assert!(LOOK_UP_FOR + std::time::Duration::from_secs(2) <= said, "{LOOK_UP_FOR:?} of {said:?}");
    }

    #[test]
    fn x16_a_server_that_says_nothing_is_not_waited_for() {
        a_server_that_says_nothing_is_not_waited_for(&crate::controller::test_loop::take(), "Play here");
    }
    #[test]
    fn x16_a_song_tapped_on_the_phone_plays_though_the_copy_lacks_it() { a_song_missing_from_the_copy_plays(&crate::controller::test_loop::take(), "play_this"); }
    #[test]
    fn x16_a_queue_handed_over_plays_though_the_copy_lacks_a_song() { a_song_missing_from_the_copy_plays(&crate::controller::test_loop::take(), "adopt"); }
    #[test]
    fn x16_play_here_plays_though_the_copy_lacks_a_song() { a_song_missing_from_the_copy_plays(&crate::controller::test_loop::take(), "Play here"); }

    #[test]
    fn x16_nothing_is_asked_for_when_the_copy_has_every_song() {
        let events = crate::controller::test_loop::take();
        for how in ["play_this", "adopt", "Play here"] { songs_all_in_the_copy_ask_for_nothing(&events, how); }
    }

    #[test]
    fn x16_songs_the_server_lacks_too_are_refused_as_before() {
        let events = crate::controller::test_loop::take();
        for how in ["play_this", "adopt", "Play here"] { songs_nobody_has_are_refused(&events, how); }
    }

    #[test]
    fn x16_a_tapped_song_nobody_has_is_refused_and_no_other_starts() {
        let events = crate::controller::test_loop::take();
        for how in ["play_this", "adopt", "Play here"] { a_tapped_song_nobody_has_is_refused(&events, how); }
    }

    #[test]
    fn x16_with_more_missing_than_are_asked_for_the_tapped_song_starts() {
        let events = crate::controller::test_loop::take();
        for how in ["play_this", "adopt", "Play here"] { with_too_many_missing_the_tapped_song_starts(&events, how); }
    }

    /// The offer to play here what was tapped for a device that is gone goes by the same rule.
    #[test]
    fn offer_plays_the_tapped_song_though_the_copy_lacks_it() { a_song_missing_from_the_copy_plays(&crate::controller::test_loop::take(), OFFER); }
    #[test]
    fn offer_asks_for_nothing_when_the_copy_has_every_song() { songs_all_in_the_copy_ask_for_nothing(&crate::controller::test_loop::take(), OFFER); }
    #[test]
    fn offer_of_songs_nobody_has_is_refused() { songs_nobody_has_are_refused(&crate::controller::test_loop::take(), OFFER); }
    #[test]
    fn offer_of_a_tapped_song_nobody_has_starts_no_other() { a_tapped_song_nobody_has_is_refused(&crate::controller::test_loop::take(), OFFER); }
    #[test]
    fn offer_with_too_many_missing_starts_the_tapped_song() { with_too_many_missing_the_tapped_song_starts(&crate::controller::test_loop::take(), OFFER); }
    #[test]
    fn offer_does_not_wait_for_a_server_that_says_nothing() { a_server_that_says_nothing_is_not_waited_for(&crate::controller::test_loop::take(), OFFER); }
    #[test]
    fn offer_does_not_wait_for_an_unproven_sign_in() { an_unproven_sign_in_is_not_waited_for(&crate::controller::test_loop::take(), OFFER); }

    /// The songs queued by hand on the screen, and no others, are so here: one that nobody has
    /// does not hand its mark to the song after it.
    #[test]
    fn offer_marks_the_songs_queued_by_hand_though_one_of_them_is_missing() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["zero", "one", "two", "three", "four"], &[]);
        let marked = |ctl: &Rc<Controller>| -> Vec<String> {
            ctl.playback.borrow().queue.iter().filter(|song| song.queued).map(|song| song.id.clone()).collect()
        };
        let rows: [(&[&str], usize, usize, &[&str]); 6] = [
            // The first of the two is missing, then the second, then both.
            (&["one", "gone", "two", "three", "four"], 0, 2, &["two"]),
            (&["one", "two", "gone", "three", "four"], 0, 2, &["two"]),
            (&["one", "gone", "lost", "three", "four"], 0, 2, &[]),
            // One missing before the song that starts takes no mark away.
            (&["gone", "one", "two", "three", "four"], 1, 2, &["two", "three"]),
            // Nothing missing, and more marks than songs.
            (&["zero", "one", "two", "three"], 1, 1, &["two"]),
            (&["one", "two"], 0, 9, &["two"]),
        ];
        for (songs, index, queued, wanted) in rows {
            with_lookup_window(&events, &missing, |ctl, settled| {
                offer_taken(ctl, songs, index, queued, settled);
                let had: Vec<String> = songs.iter().filter(|id| !["gone", "lost"].contains(*id)).map(|id| (*id).to_owned()).collect();
                let at = had.iter().position(|id| id == songs[index]).unwrap();
                assert_eq!(queue_ids(ctl), (had, at), "{songs:?}");
                assert_eq!(marked(ctl), wanted, "{songs:?}, {queued} queued by hand after {}", songs[index]);
            });
        }
    }

    /// AT2: a list with the same song twice, tapped at its second place on another device, starts
    /// here at its second place (not the first), whether or not an earlier song is missing.
    #[test]
    fn offer_starts_at_the_tapped_place_when_a_song_appears_twice() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["a", "b", "c"], &[]);
        for (songs, index, expected_queue, expected_cursor) in [
            (&["a", "b", "a"][..], 2usize, &["a", "b", "a"][..], 2usize),
            (&["gone", "a", "b", "a"][..], 3, &["a", "b", "a"][..], 2),
            (&["a", "b", "a", "c"][..], 2, &["a", "b", "a", "c"][..], 2),
        ] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                offer_taken(ctl, songs, index, 0, settled);
                let wanted: Vec<String> = expected_queue.iter().map(|id| (*id).to_owned()).collect();
                assert_eq!(queue_ids(ctl), (wanted, expected_cursor), "{songs:?} at {index}");
            });
        }
    }

    /// CH1: this PC shares its queue, and the phone took the music from it: the queue it holds
    /// is marked as handed on, in memory and on the disk. It is at 41 s of the first of two songs.
    fn handed_to_the_phone(ctl: &Rc<Controller>) {
        ctl.set_test_folder("handed-fixture");
        ctl.test_shares_queue();
        let held = ["before", "after"].map(|id| Song { id: id.into(), ..Default::default() });
        ctl.replace_queue_at(held.to_vec(), 0, 41.0, 0, "");
        ctl.queue_owner.taken_up(nexus_core::handover::HANDED.into());
        ctl.save_queue();
        assert_eq!(kept_place(ctl).taken.as_deref(), Some(nexus_core::handover::HANDED));
        assert!(ctl.link_handed_queue() && ctl.test_queue_save(chrono::Utc::now().timestamp()).is_none());
    }

    fn kept_place(ctl: &Rc<Controller>) -> QueuePlace {
        assert!(ctl.saver.flush());
        let (_, place, _) = ctl.queue_files().unwrap();
        QueuePlace::load(&place).expect("the place on the disk")
    }

    /// CH1: with nothing pressed here, the queue is this PC's own since `chosen`: no mark, and a
    /// save set going that says `song` at `seconds`. It goes on being saved an hour later, as
    /// the next song comes on by itself, and as the app is closed.
    fn is_its_own_and_saved(ctl: &Rc<Controller>, how: &str, chosen: i64, song: &str, seconds: f64) {
        assert!(!ctl.link_handed_queue(), "{how}: still marked as handed to another device");
        let now = chrono::Utc::now().timestamp();
        let first = ctl.test_queue_save(now).unwrap_or_else(|| panic!("{how}: nothing to save"));
        assert!(ctl.test_queue_settling(), "{how}: no save set going");
        let ms = (seconds * 1000.0) as u64;
        assert_eq!((first.queue().current(), first.queue().position_ms()), (song, ms), "{how}");
        assert!((chosen..=now).contains(&first.claimed_at()), "{how}: claimed at {}", first.claimed_at());
        ctl.save_queue();
        let kept = kept_place(ctl);
        assert_eq!((kept.taken.as_deref(), kept.position, kept.sharing_generation.is_some()), (None, seconds, true), "{how}");

        // Stored, and it plays on for an hour. (The words name this PC by now: it follows nobody.)
        assert!(ctl.test_queue_stored(&first), "{how}");
        ctl.set_link_steering(false);
        {
            let mut pb = ctl.playback.borrow_mut();
            pb.position = seconds + 60.0;
            pb.playing = true;
        }
        let later = ctl.test_queue_save(now + 3600).unwrap_or_else(|| panic!("{how}: nothing to save an hour later"));
        assert_eq!((later.claimed_at(), later.queue().position_ms()), (first.claimed_at(), ms + 60_000), "{how}");
        assert!(!ctl.test_queue_settling(), "{how}");
        {
            let mut pb = ctl.playback.borrow_mut();
            pb.cursor = (pb.cursor + 1) % pb.order.len();
        }
        ctl.save_queue();
        assert!(ctl.test_queue_settling(), "{how}: the next song's place was not saved");
        // The last save takes the place of the one settling. (No session here: nothing goes out.)
        ctl.save_shared_queue_at_leaving();
        assert!(!ctl.test_queue_settling(), "{how}: closing asked for no last save");
    }

    /// CH1: a queue put in from the phone, playing or held paused, is this PC's own. Before, it
    /// stayed "handed to another device" until something was pressed here, and nothing of it was
    /// saved: closed, this PC left the phone nothing to go on from.
    #[test]
    fn ch1_a_queue_put_in_from_the_phone_is_this_pcs_own_and_is_saved() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["one", "two"], &["one", "two"]);
        for (what, paused) in [("adopt", false), ("adopt", true), ("play_this", false)] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                handed_to_the_phone(ctl);
                let how = format!("{what}, paused {paused}");
                let mut with = serde_json::json!({"songs": ["one", "two"], "index": 1, "queued": 0, "position": 30, "context": "Evening"});
                if paused {
                    with["paused"] = true.into();
                }
                let chosen = chrono::Utc::now().timestamp();
                let answer = done_from_the_phone(ctl, what, Some(with), settled);
                assert_eq!(answer["done"], true, "{how}: {answer}");
                assert_eq!(queue_ids(ctl), (vec!["one".into(), "two".into()], 1), "{how}");
                is_its_own_and_saved(ctl, &how, chosen, "two", 30.0);
            });
        }
    }

    /// CH1, its neighbour: with nobody playing, this PC tapped in the phone's list starts the
    /// queue it holds, and that is its own from then: one handed on before, and one put back at
    /// a start of the app, which nobody has claimed in this run.
    #[test]
    fn ch1_the_held_queue_started_from_the_phone_is_this_pcs_own_and_is_saved() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["before", "after"], &["before", "after"]);
        for marked in [true, false] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                handed_to_the_phone(ctl);
                if !marked {
                    ctl.queue_owner.restored(None);
                }
                let how = format!("start, marked {marked}");
                let chosen = chrono::Utc::now().timestamp();
                let answer = done_from_the_phone(ctl, "start", None, settled);
                assert_eq!(answer["done"], true, "{how}: {answer}");
                is_its_own_and_saved(ctl, &how, chosen, "before", 41.0);
            });
        }
    }

    /// CH1's bound (592b0116): what the phone presses on the queue that is in here claims nothing.
    #[test]
    fn ch1_a_press_from_the_phone_that_puts_no_queue_in_claims_nothing() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["before", "after"], &["before", "after"]);
        for (what, with) in [
            ("play", None), ("next", None), ("seek", Some(serde_json::json!({"to": 12}))), ("volume", Some(serde_json::json!({"to": 0.25}))),
        ] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                handed_to_the_phone(ctl);
                let answer = done_from_the_phone(ctl, what, with, settled);
                assert_eq!(answer["done"], true, "{what}: {answer}");
                assert!(ctl.link_handed_queue(), "{what}: the mark went");
                assert!(!ctl.test_queue_settling(), "{what}: a save was set going");
                assert_eq!(kept_place(ctl).taken.as_deref(), Some(nexus_core::handover::HANDED), "{what}");
            });
        }
    }

    /// The queue of the two tests below: on a downloaded song at 41 s, playing or paused, with two
    /// to come that are not on this PC.
    fn on_a_downloaded_song(ctl: &Rc<Controller>, playing: bool) {
        let songs = ["here", "away", "later"].map(|id| Song { id: id.into(), title: format!("Copy {id}"), ..Default::default() });
        ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: songs[0].clone(), file: "here.flac".into(), bytes: 5, at: 1 });
        ctl.replace_queue_at(songs.to_vec(), 0, 41.0, 0, "");
        if playing {
            ctl.set_playing_here(true);
        }
    }

    /// WIN-LINK-JUMP-OFFLINE: with the music server away (linking stays up), a row of this PC's
    /// queue is pressed on another of the person's devices, and its song isn't on this PC. It does
    /// what the press here does: this PC says so, a song that plays goes on, a paused one stays
    /// paused, the row keeps its place, and nothing begins by itself once the server is back. On
    /// b061a64a the music stopped, and that song began later.
    #[test]
    fn a_row_pressed_elsewhere_that_is_not_here_offline_stops_nothing() {
        const NOT_HERE: &str = "That isn't downloaded, so it can't play while you're offline";
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later"], &[]);
        for playing in [true, false] {
            with_lookup_window(&events, &missing, |ctl, _| {
                on_a_downloaded_song(ctl, playing);
                let stands = || {
                    let on = {
                        let pb = ctl.playback.borrow();
                        (pb.current_token, pb.turn, pb.position, pb.playing)
                    };
                    (queue_ids(ctl), on)
                };
                let pressed = |place: usize| {
                    let id = queue_ids(ctl).0[queue_ids(ctl).1 + 1 + place].clone();
                    Player { ctl, songs: &Songs::default(), now_ms: 0 }
                        .carry_out(&Command::Jump { at: place as u64, id }, &Ready::Entry(place), Who::Elsewhere)
                };
                let toast = ctl.ui.global::<ui::Toast>();
                ctl.set_unreachable(true);
                let before = stands();
                assert_eq!((before.0.1, before.1.3), (0, playing));
                for place in [0, 1] {
                    toast.set_text("".into());
                    assert_eq!(pressed(place), Carried::Refused, "place {place}, playing: {playing}");
                    assert_eq!((toast.get_text().as_str(), stands()), (NOT_HERE, before.clone()), "place {place}, playing: {playing}");
                    assert!(!ctl.ui.global::<ui::Player>().get_reconnecting() && !ctl.waits_for_server());
                }
                ctl.set_unreachable(false);
                ctl.resume_waiting();
                assert_eq!(stands(), before, "nothing begins by itself, playing: {playing}");

                // With the server there the same press goes to it; and away, to one that is here.
                assert_eq!(pressed(0), Carried::Changed);
                assert_eq!((stands().0.1, stands().1.3), (1, true));
                let later = ctl.playback.borrow().queue[2].clone();
                ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: later, file: "later.flac".into(), bytes: 5, at: 1 });
                ctl.set_unreachable(true);
                assert_eq!(pressed(0), Carried::Changed);
                assert_eq!((stands().0.1, stands().1.3), (2, true));
                ctl.set_unreachable(false);
            });
        }
    }

    /// WIN-LINK-JUMP-OFFLINE, as the phone hears it: "cannot", for which it has its words
    /// ("… couldn't do that."), and never "done". With the server there it is done.
    #[test]
    fn a_row_pressed_on_the_phone_that_is_not_here_offline_is_answered_cannot() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later"], &[]);
        for (away, playing) in [(true, true), (true, false), (false, true), (false, false)] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                on_a_downloaded_song(ctl, playing);
                ctl.set_unreachable(away);
                let answer = done_from_the_phone(ctl, "jump", Some(serde_json::json!({"at": 0, "id": "away"})), settled);
                let how = format!("server away: {away}, playing: {playing}: {answer}");
                if away {
                    assert_eq!(answer["refused"], "cannot", "{how}");
                } else {
                    assert_eq!(answer["done"], true, "{how}");
                }
                assert_eq!(queue_ids(ctl).1, usize::from(!away), "{how}");
                ctl.set_unreachable(false);
            });
        }
    }

    /// What stands on this PC: the queue and the place in it, and the song it is on.
    type Stands = ((Vec<String>, usize), u64, (u64, u64, f64, bool));

    fn stands(ctl: &Rc<Controller>) -> Stands {
        let on = {
            let pb = ctl.playback.borrow();
            (pb.current_token, pb.turn, pb.position, pb.playing)
        };
        (queue_ids(ctl), ctl.queue_number.get(), on)
    }

    /// WIN-LINK-TAP-OFFLINE: with the music server away, the phone sends this PC a list that
    /// starts with a song this PC doesn't have: one tapped there, or the phone's own music as it
    /// plays, moved here. Nothing is touched: the queue, the song it is on, its place, playing or
    /// paused. This PC says so, the phone hears "cannot" (a move leaves the phone playing), and
    /// nothing begins once the server is back. On 50ef9b05 the queue was replaced and the music
    /// stopped.
    #[test]
    fn a_list_from_the_phone_whose_first_song_is_not_here_offline_touches_nothing() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later", "other"], &[]);
        let lists = [(&["other", "here"][..], 0), (&["here", "other", "away"][..], 1)];
        for (what, playing) in [("play_this", true), ("play_this", false), ("adopt", false)] {
            for (songs, index) in lists {
                let how = format!("{what}, {songs:?} at {index}, playing: {playing}");
                with_lookup_window(&events, &missing, |ctl, settled| {
                    on_a_downloaded_song(ctl, false);
                    // (What an earlier test's player still had to say comes now, with nothing playing.)
                    while let Ok(job) = events.jobs.try_recv() { job(); }
                    {
                        // (As if it sounded: the engine, with no such file, would say it doesn't.)
                        let mut pb = ctl.playback.borrow_mut();
                        (pb.playing, pb.current_token) = (playing, 77);
                    }
                    ctl.unreachable.set(true);
                    let before = stands(ctl);
                    let toast = ctl.ui.global::<ui::Toast>();
                    toast.set_text("".into());
                    let answer = sent_from_the_phone(ctl, what, songs, index, settled);
                    assert_eq!(answer["refused"], "cannot", "{how}: {answer}");
                    assert_eq!(stands(ctl), before, "{how}");
                    assert_eq!(toast.get_text(), "That isn't downloaded, so it can't play while you're offline", "{how}");
                    ctl.unreachable.set(false);
                    ctl.resume_waiting();
                    assert_eq!(stands(ctl), before, "nothing begins by itself: {how}");
                });
            }
        }
        // With the server there it is taken, as before. (After all of those above: here a player
        // starts, and on a machine with no sound device its word of that comes to whichever window
        // is there by then. It would pause one marked as playing above, whose answer is then
        // "changed": the player did change while the songs were looked up.)
        for what in ["play_this", "adopt"] {
            for (songs, index) in lists {
                let how = format!("{what}, {songs:?} at {index}, server there");
                with_lookup_window(&events, &missing, |ctl, settled| {
                    on_a_downloaded_song(ctl, false);
                    let answer = sent_from_the_phone(ctl, what, songs, index, settled);
                    assert_eq!(answer["done"], true, "{how}: {answer}");
                    assert_eq!(queue_ids(ctl), (songs.iter().map(|id| (*id).to_owned()).collect(), index), "{how}");
                });
            }
        }
    }

    /// The same music taken by a press on this PC ("Play here"): the other device plays on, and
    /// what this PC holds stays. On 50ef9b05 it was replaced.
    #[test]
    fn music_taken_here_whose_song_is_not_here_offline_touches_nothing() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later", "other"], &[]);
        with_lookup_window(&events, &missing, |ctl, settled| {
            on_a_downloaded_song(ctl, false);
            ctl.unreachable.set(true);
            let before = stands(ctl);
            assert_eq!(sent(ctl, "Play here", &["other", "here"], 0, settled), not_loaded("Play here"));
            assert_eq!(stands(ctl), before);
            ctl.unreachable.set(false);
            ctl.resume_waiting();
            assert_eq!(stands(ctl), before, "nothing begins by itself");
        });
    }

    /// The song it starts with is here, and others of the list are not: the whole list goes in,
    /// nothing left out, whether tapped or moved, and those that are not here are passed over as
    /// they come up. (It held on 50ef9b05.)
    #[test]
    fn a_list_from_the_phone_offline_goes_in_whole_and_what_is_not_here_is_passed_over() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later", "other"], &[]);
        for what in ["play_this", "adopt"] {
            for (songs, index, next) in [
                (&["here", "away", "later"][..], 0, 2),
                (&["other", "here", "away", "later"][..], 1, 3),
            ] {
                let how = format!("{what}, {songs:?} at {index}");
                with_lookup_window(&events, &missing, |ctl, settled| {
                    on_a_downloaded_song(ctl, false);
                    let later = Song { id: "later".into(), title: "Copy later".into(), ..Default::default() };
                    ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: later, file: "later.flac".into(), bytes: 5, at: 1 });
                    ctl.unreachable.set(true);
                    let whole: Vec<String> = songs.iter().map(|id| (*id).to_owned()).collect();
                    let answer = sent_from_the_phone(ctl, what, songs, index, settled);
                    assert_eq!(answer["done"], true, "{how}: {answer}");
                    assert_eq!(queue_ids(ctl), (whole.clone(), index), "{how}");
                    assert!(ctl.playback.borrow().playing, "{how}");
                    ctl.next_track_here();
                    assert_eq!(queue_ids(ctl), (whole, next), "{how}: the next");
                });
            }
        }
    }

    /// As `sent_from_the_phone`, by Play on that list there: the list was asked for, not a song.
    fn list_from_the_phone(ctl: &Rc<Controller>, songs: &[&str], index: usize, settled: &dyn Fn()) -> serde_json::Value {
        let with = serde_json::json!({"songs": songs, "index": index, "queued": 0, "position": 0, "context": "Evening", "any_start": true});
        done_from_the_phone(ctl, "play_this", Some(with), settled)
    }

    fn named_ids(songs: &[&str]) -> Vec<String> {
        songs.iter().map(|id| (*id).to_owned()).collect()
    }

    /// PLAY-ANY-START: with the music server away, Play on an album on the phone begins on this
    /// PC with the next song of it that is here, else the first, as this PC's own Play button
    /// does. The whole list goes in, but for a song this PC doesn't know at all. On c82afc58 the
    /// album was refused.
    #[test]
    fn play_on_the_phone_for_an_album_offline_begins_with_the_first_song_here() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later", "other"], &[]);
        // (The one with music playing goes first: see the tapped song's test on a player's late word.)
        let presses: [(bool, &[&str], usize, &[&str], usize); 6] = [
            (true, &["other", "here", "away"], 0, &["other", "here", "away"], 1),
            (false, &["other", "here", "away"], 0, &["other", "here", "away"], 1),
            (false, &["other", "away", "here"], 0, &["other", "away", "here"], 2),
            (false, &["here", "other"], 1, &["here", "other"], 0),
            (false, &["gone", "here", "away"], 0, &["here", "away"], 0),
            (false, &["here", "gone"], 1, &["here"], 0),
        ];
        for (playing, songs, index, queue, begins) in presses {
            let how = format!("{songs:?} at {index}, playing: {playing}");
            with_lookup_window(&events, &missing, |ctl, settled| {
                on_a_downloaded_song(ctl, false);
                while let Ok(job) = events.jobs.try_recv() { job(); }
                {
                    // (As if it sounded: the engine, with no such file, would say it doesn't.)
                    let mut pb = ctl.playback.borrow_mut();
                    (pb.playing, pb.current_token) = (playing, 77);
                }
                ctl.unreachable.set(true);
                let toast = ctl.ui.global::<ui::Toast>();
                toast.set_text("".into());
                let answer = list_from_the_phone(ctl, songs, index, settled);
                assert_eq!(answer["done"], true, "{how}: {answer}");
                assert_eq!(queue_ids(ctl), (named_ids(queue), begins), "{how}");
                {
                    let pb = ctl.playback.borrow();
                    assert_eq!((pb.playing, pb.position), (true, 0.0), "{how}");
                }
                assert_ne!(toast.get_text(), "That isn't downloaded, so it can't play while you're offline", "{how}");
            });
        }
    }

    /// With none of it here nothing is touched, and what is said is what was said before.
    #[test]
    fn play_on_the_phone_for_an_album_offline_with_none_of_it_here_touches_nothing() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later", "other"], &[]);
        for (playing, songs, words) in [
            (true, ["other", "away"], "That isn't downloaded, so it can't play while you're offline"),
            (false, ["other", "away"], "That isn't downloaded, so it can't play while you're offline"),
            // (A first song this PC doesn't know at all is refused with no word here.)
            (false, ["gone", "away"], ""),
        ] {
            let how = format!("{songs:?}, playing: {playing}");
            with_lookup_window(&events, &missing, |ctl, settled| {
                on_a_downloaded_song(ctl, false);
                while let Ok(job) = events.jobs.try_recv() { job(); }
                {
                    let mut pb = ctl.playback.borrow_mut();
                    (pb.playing, pb.current_token) = (playing, 77);
                }
                ctl.unreachable.set(true);
                let before = stands(ctl);
                let toast = ctl.ui.global::<ui::Toast>();
                toast.set_text("".into());
                let answer = list_from_the_phone(ctl, &songs, 0, settled);
                assert_eq!(answer["refused"], "cannot", "{how}: {answer}");
                assert_eq!((stands(ctl), toast.get_text().as_str()), (before.clone(), words), "{how}");
                ctl.unreachable.set(false);
                ctl.resume_waiting();
                assert_eq!(stands(ctl), before, "nothing begins by itself: {how}");
            });
        }
    }

    /// The phone's music moved here while it is paused is held paused, as before, whether its
    /// song is here or not: nothing is to sound. (It held on 50ef9b05.)
    #[test]
    fn paused_music_moved_here_offline_is_held_as_before() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later", "other"], &[]);
        with_lookup_window(&events, &missing, |ctl, settled| {
            on_a_downloaded_song(ctl, false);
            ctl.unreachable.set(true);
            let with = serde_json::json!({"songs": ["other", "here"], "index": 0, "queued": 0, "position": 30, "context": "Evening", "paused": true});
            let answer = done_from_the_phone(ctl, "adopt", Some(with), settled);
            assert_eq!(answer["done"], true, "{answer}");
            assert_eq!(queue_ids(ctl), (vec!["other".into(), "here".into()], 0));
            assert!(!ctl.playback.borrow().playing);
        });
    }

    /// "Play on this computer", offered for a song that another device couldn't play, asks the
    /// same: not here with the server away, this PC says so, what it holds stays, the start is
    /// over, and nothing begins later. One that is here plays. On 50ef9b05 the queue was replaced.
    #[test]
    fn the_offer_to_play_here_a_song_that_is_not_here_offline_touches_nothing() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later", "other"], &[]);
        for (index, playing, plays) in [(0, true, false), (0, false, false), (1, false, true)] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                let here = Song { id: "here".into(), title: "Copy here".into(), ..Default::default() };
                ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: here, file: "here.flac".into(), bytes: 5, at: 1 });
                // (What an earlier test's player still had to say comes now, with nothing playing.)
                while let Ok(job) = events.jobs.try_recv() { job(); }
                {
                    let mut pb = ctl.playback.borrow_mut();
                    (pb.playing, pb.current_token, pb.position) = (playing, 77, 41.0);
                }
                ctl.unreachable.set(true);
                let before = stands(ctl);
                let said = sent(ctl, OFFER, &["other", "here"], index, settled);
                let how = format!("song {index}, playing: {playing}");
                if plays {
                    assert_eq!((said.as_str(), queue_ids(ctl)), ("", (vec!["other".into(), "here".into()], 1)), "{how}");
                    return;
                }
                assert_eq!(stands(ctl), before, "{how}");
                assert_eq!(said, "That isn't downloaded, so it can't play while you're offline", "{how}");
                assert_eq!(ctl.link.host.offer_start.get(), None, "{how}: the start is over");
                ctl.unreachable.set(false);
                ctl.resume_waiting();
                assert_eq!(stands(ctl), before, "nothing begins by itself: {how}");
            });
        }
    }

    /// As `offer_taken`, for Play on that list: the list was asked for, not a song. What is said.
    fn list_offer_taken(ctl: &Rc<Controller>, songs: &[&str], index: usize, settled: &dyn Fn()) -> String {
        let act = Act::new(7).unwrap();
        ctl.link.host.offer_start.set(Some(act));
        let toast = ctl.ui.global::<ui::Toast>();
        toast.set_visible(false);
        OFFERED.set(true);
        ctl.link_offer_play(act, OfferPlay { songs: named_ids(songs), index, queued: 0, position: 0.0, context: "Evening".into(), any_start: true });
        settled();
        OFFERED.set(false);
        if toast.get_visible() { toast.get_text().into() } else { String::new() }
    }

    /// Play on an album, on another device, was refused, and "Play on this computer" is taken,
    /// with the music server away: it begins here with the next song of it that is here, else the
    /// first, as this PC's own Play button does. The whole list goes in, but for a song this PC
    /// doesn't know at all. On ead535e2 it was refused.
    #[test]
    fn the_offer_to_play_here_an_album_offline_begins_with_the_first_song_here() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later", "other"], &[]);
        let presses: [(bool, &[&str], usize, &[&str], usize); 5] = [
            (true, &["other", "here", "away"], 0, &["other", "here", "away"], 1),
            (false, &["other", "away", "here"], 0, &["other", "away", "here"], 2),
            (false, &["here", "other"], 1, &["here", "other"], 0),
            (false, &["gone", "here", "away"], 0, &["here", "away"], 0),
            (false, &["here", "gone"], 1, &["here"], 0),
        ];
        for (playing, songs, index, queue, begins) in presses {
            let how = format!("{songs:?} at {index}, playing: {playing}");
            with_lookup_window(&events, &missing, |ctl, settled| {
                while let Ok(job) = events.jobs.try_recv() { job(); }
                on_the_song_before(ctl, playing);
                ctl.unreachable.set(true);
                assert_eq!(list_offer_taken(ctl, songs, index, settled), "", "{how}");
                assert_eq!(queue_ids(ctl), (named_ids(queue), begins), "{how}");
                let pb = ctl.playback.borrow();
                assert_eq!((pb.playing, pb.position), (true, 0.0), "{how}");
            });
        }
    }

    /// With none of it here nothing is touched, the start is over, and what is said is what was
    /// said before.
    #[test]
    fn the_offer_to_play_here_an_album_offline_with_none_of_it_here_touches_nothing() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later", "other"], &[]);
        for (songs, words) in [
            (["other", "away"], "That isn't downloaded, so it can't play while you're offline"),
            // (A first song this PC doesn't know at all.)
            (["gone", "away"], "This computer couldn't do that."),
        ] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                while let Ok(job) = events.jobs.try_recv() { job(); }
                on_the_song_before(ctl, false);
                ctl.unreachable.set(true);
                let before = stands(ctl);
                assert_eq!(list_offer_taken(ctl, &songs, 0, settled), words, "{songs:?}");
                assert_eq!(stands(ctl), before, "{songs:?}");
                assert_eq!(ctl.link.host.offer_start.get(), None, "{songs:?}: the start is over");
                ctl.unreachable.set(false);
                ctl.resume_waiting();
                assert_eq!(stands(ctl), before, "nothing begins by itself: {songs:?}");
            });
        }
    }

    /// The same on a PC that doesn't know yet how the music server is. There: the album begins
    /// with its first song. Gone, or with no answer in time: with the first that is here, and one
    /// that gave no answer is not said to be away.
    #[test]
    fn the_offer_to_play_here_an_album_asks_how_the_server_is_before_it_chooses() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        for (is, begins, away) in [(MusicServer::There, 0, false), (MusicServer::Shut, 1, true), (MusicServer::Silent, 1, false)] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                music_server(ctl, is);
                on_the_song_before(ctl, false);
                offer_shown(ctl);
                assert!(!ctl.is_offline(), "{is:?}: it doesn't know yet");
                let pressed = std::time::Instant::now();
                assert_eq!(list_offer_taken(ctl, &["other", "here"], 0, settled), "", "{is:?}");
                assert!(pressed.elapsed() < std::time::Duration::from_secs(5), "{is:?}: {:?}", pressed.elapsed());
                assert_eq!((queue_ids(ctl), ctl.is_offline()), ((named_ids(&["other", "here"]), begins), away), "{is:?}");
            });
        }
    }

    /// A music server as a PC that only follows may find it, before it knows.
    #[derive(Clone, Copy, Debug)]
    enum MusicServer {
        There,
        /// It takes the connection, and closes it with no answer.
        Shut,
        /// It takes the connection, and says nothing.
        Silent,
        /// It is there, and takes longer than a press waits.
        Slow,
    }

    fn music_server(ctl: &Rc<Controller>, is: MusicServer) {
        use crate::subsonic::fake;
        use std::time::Duration;
        let server = fake::server(move |target, _, stream| match is {
            MusicServer::There if target.starts_with("/rest/ping?") => fake::ok(stream, ""),
            MusicServer::Slow if target.starts_with("/rest/ping?") => {
                std::thread::sleep(Duration::from_millis(4500));
                fake::ok(stream, "");
            }
            MusicServer::There | MusicServer::Slow => {}
            MusicServer::Shut => std::thread::sleep(Duration::from_millis(500)),
            MusicServer::Silent => std::thread::sleep(Duration::from_secs(6)),
        });
        ctl.set_test_client(crate::subsonic::Client::new(&server, "fixture", "fixture"));
    }

    /// The song before, playing or paused at 41 s, and "here" downloaded.
    fn on_the_song_before(ctl: &Rc<Controller>, playing: bool) {
        let here = Song { id: "here".into(), title: "Copy here".into(), ..Default::default() };
        ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: here, file: "here.flac".into(), bytes: 5, at: 1 });
        let mut pb = ctl.playback.borrow_mut();
        (pb.playing, pb.current_token, pb.position) = (playing, 77, 41.0);
    }

    /// A song pressed here for the phone, which refused it: "Play on this computer" is offered.
    fn offer_shown(ctl: &Rc<Controller>) {
        let rig = C50Window::named(ctl, true, "Pocket");
        TEST_LINE_PEER.set(Some(rig.peer));
        // (A song pressed waits for a look at the phone that it has answered, as the app has had by
        // then: what the phone tells by itself is not one. A short look: a full one draws the phone's
        // song, whose heart has Liked songs read, and these servers answer nothing but a ping.)
        rig.read(Want::Brief, 2, 150);
        let ids = ["other".to_owned(), "here".to_owned()];
        let ask = rig.turn(200, |device, turn| device.play_from(&ids, 0, "Evening", None, Nonce::from_bytes([3; 16]), turn))
            .expect("the phone is the host").into_iter()
            .find_map(|effect| match effect { LiveEffect::Send { peer, .. } => Some(peer), _ => None }).expect("the song goes to the phone");
        rig.reply(ask, serde_json::json!({"refused": "cannot", "state": rig.state(4, true)}), 210);
        rig.paint(210);
        assert_eq!(ctl.ui.global::<ui::Linked>().get_offer().as_str(), OFFER);
        assert!(ctl.link.music_ask.out.get(), "the server is asked as it appears");
    }

    /// WIN-OFFER-ASKS-FIRST: a PC that only follows plays nothing, and doesn't know yet that the
    /// music server is away. "Play on this computer" for a song that isn't here finds that out
    /// before anything is touched: what this PC holds stays, it says so, and nothing starts later.
    /// On 2fd9a605 the queue was replaced.
    ///
    /// A server that hasn't answered within the press's own limit is not away for that (M1): only
    /// what waited is refused, and the ordinary look, with the app's own limits, says how it is.
    /// On 57da5d60 the whole app went to "Can't reach server" for one that was only slow.
    #[test]
    fn the_offer_on_a_pc_that_does_not_know_the_server_is_away_touches_nothing() {
        const AWAY: &str = "That isn't downloaded, so it can't play while you're offline";
        const NO_ANSWER: &str = "This computer couldn't do that.";
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        for (is, words, away) in [(MusicServer::Shut, AWAY, true), (MusicServer::Silent, NO_ANSWER, false), (MusicServer::Slow, NO_ANSWER, false)] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                music_server(ctl, is);
                on_the_song_before(ctl, false);
                offer_shown(ctl);
                assert!(!ctl.is_offline(), "it doesn't know yet");
                let before = stands(ctl);
                let pressed = std::time::Instant::now();
                let said = sent(ctl, OFFER, &["other", "here"], 0, settled);
                assert_eq!(stands(ctl), before, "{is:?}");
                assert_eq!((said.as_str(), ctl.is_offline()), (words, away), "{is:?}");
                assert_eq!(ctl.link.host.offer_start.get(), None, "{is:?}: the start is over");
                assert!(pressed.elapsed() < std::time::Duration::from_secs(5), "{is:?}: it waits no longer than its limit");
                if matches!(is, MusicServer::Slow) {
                    ordinary_look_answered(ctl, &events);
                    assert!(!ctl.is_offline(), "it was only slow");
                }
                ctl.resume_waiting();
                assert_eq!(stands(ctl), before, "nothing begins by itself: {is:?}");
                // (What it asked is answered in its own window, not in the next one's.)
                events.rest(ctl);
            });
        }
    }

    /// The ordinary look that follows a question with no answer has gone, and come back.
    fn ordinary_look_answered(ctl: &Rc<Controller>, events: &crate::controller::test_loop::Loop) {
        let out = || Arc::strong_count(&ctl.server_checks.borrow()) > 1;
        assert!(out(), "an ordinary look follows");
        while out() {
            events.jobs.recv_timeout(std::time::Duration::from_secs(8)).expect("the look's answer")();
        }
    }

    /// M1: the offer only appears, and nothing is pressed while the question runs out: the app is
    /// not away for it. Taken after that, it is asked again, and nothing is touched.
    #[test]
    fn an_offer_that_only_appears_puts_nothing_away_and_is_asked_again_when_taken() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        with_lookup_window(&events, &missing, |ctl, settled| {
            music_server(ctl, MusicServer::Silent);
            on_the_song_before(ctl, false);
            offer_shown(ctl);
            while ctl.link.music_ask.out.get() {
                events.jobs.recv_timeout(std::time::Duration::from_secs(8)).expect("the question runs out")();
            }
            assert!(!ctl.is_offline(), "nothing was pressed, and nothing has failed");
            let before = stands(ctl);
            // ("gone" is not in the copy: the look-up for it runs out too, before or after.)
            assert_eq!(sent(ctl, OFFER, &["other", "gone"], 0, settled), "This computer couldn't do that.");
            assert_eq!(stands(ctl), before);
        });
    }

    /// The same for the phone's music taken here ("This computer" in Connect).
    #[test]
    fn music_taken_by_a_pc_that_does_not_know_the_server_is_away_touches_nothing() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        with_lookup_window(&events, &missing, |ctl, settled| {
            music_server(ctl, MusicServer::Shut);
            on_the_song_before(ctl, false);
            TEST_LINE_PEER.set(Some(C50Window::named(ctl, true, "Pocket").peer));
            ctl.link_host_pick_here();
            assert!(!ctl.is_offline(), "it doesn't know yet");
            let before = stands(ctl);
            assert_eq!(sent(ctl, "Play here", &["other", "here"], 0, settled), not_loaded("Play here"));
            assert_eq!(stands(ctl), before);
            ctl.resume_waiting();
            assert_eq!(stands(ctl), before, "nothing begins by itself");
        });
    }

    /// Asking costs a press nothing: with the server there the offer plays at once, and a song
    /// that is here waits for no answer at all. (It held on 2fd9a605.)
    #[test]
    fn the_offer_plays_at_once_where_the_server_is_there_or_the_song_is_here() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        for (is, index) in [(MusicServer::There, 0), (MusicServer::There, 1), (MusicServer::Silent, 1)] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                music_server(ctl, is);
                on_the_song_before(ctl, false);
                offer_shown(ctl);
                let pressed = std::time::Instant::now();
                assert_eq!(sent(ctl, OFFER, &["other", "here"], index, settled), "", "{is:?}, song {index}");
                assert!(pressed.elapsed() < std::time::Duration::from_secs(2), "{is:?}, song {index}: {:?}", pressed.elapsed());
                assert_eq!(queue_ids(ctl), (vec!["other".into(), "here".into()], index), "{is:?}");
            });
        }
    }

    /// WIN-OFFER-WAITS-WHEN-JUST-GONE: the music server has just gone, and this PC hasn't noticed.
    /// The phone sends it a list that starts with a song that isn't here: one tapped there, or the
    /// phone's music as it plays, moved here. The server is asked before anything is touched: this
    /// PC says why, the phone hears "cannot", what stands here stays, and nothing begins later. On
    /// 1b20fc3f the queue was replaced, and the song began once the server was back.
    #[test]
    fn a_list_from_the_phone_to_a_pc_that_does_not_know_the_server_is_away_touches_nothing() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later", "other"], &[]);
        for (what, playing) in [("play_this", true), ("play_this", false), ("adopt", false)] {
            for (songs, index) in [(&["other", "here"][..], 0), (&["here", "other", "away"][..], 1)] {
                let how = format!("{what}, {songs:?} at {index}, playing: {playing}");
                with_lookup_window(&events, &missing, |ctl, settled| {
                    music_server(ctl, MusicServer::Shut);
                    on_a_downloaded_song(ctl, false);
                    {
                        // (As if it sounded: the engine, with no such file, would say it doesn't.)
                        let mut pb = ctl.playback.borrow_mut();
                        (pb.playing, pb.current_token) = (playing, 77);
                    }
                    assert!(!ctl.is_offline(), "{how}: it doesn't know yet");
                    let before = stands(ctl);
                    let toast = ctl.ui.global::<ui::Toast>();
                    toast.set_text("".into());
                    let answer = sent_from_the_phone(ctl, what, songs, index, settled);
                    assert_eq!(answer["refused"], "cannot", "{how}: {answer}");
                    assert_eq!(stands(ctl), before, "{how}");
                    assert_eq!(toast.get_text(), "That isn't downloaded, so it can't play while you're offline", "{how}");
                    assert!(ctl.is_offline(), "{how}: it knows now");
                    // (The refusal asks once more: that is answered in its own window.)
                    events.rest(ctl);
                    ctl.unreachable.set(false);
                    ctl.resume_waiting();
                    assert_eq!(stands(ctl), before, "nothing begins by itself: {how}");
                });
            }
        }
    }

    /// PLAY-ANY-START within seconds of the stop: this PC hasn't noticed that the server is gone.
    /// It asks before it chooses, also where the first song of the list isn't known here at all:
    /// it doesn't begin with one that then waits for the server. On c82afc58 it was refused.
    #[test]
    fn play_on_the_phone_for_an_album_as_the_server_goes_begins_with_the_first_song_here() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        for songs in [&["other", "here"][..], &["gone", "other", "here"][..]] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                music_server(ctl, MusicServer::Shut);
                on_the_song_before(ctl, false);
                assert!(!ctl.is_offline(), "{songs:?}: it doesn't know yet");
                let pressed = std::time::Instant::now();
                let answer = list_from_the_phone(ctl, songs, 0, settled);
                assert_eq!(answer["done"], true, "{songs:?}: {answer}");
                assert!(pressed.elapsed() < std::time::Duration::from_secs(5), "{songs:?}: {:?}", pressed.elapsed());
                assert_eq!(queue_ids(ctl), (named_ids(&["other", "here"]), 1), "{songs:?}");
                assert!(ctl.is_offline(), "{songs:?}: it knows now");
            });
        }
    }

    /// Where nothing is in the way a pressed list begins with the song it names: the server is
    /// there; it gives no answer in time, and may only be slow; the song is here.
    #[test]
    fn play_on_the_phone_for_an_album_begins_with_the_song_it_names_where_that_can_play() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        for (is, songs) in [(MusicServer::There, ["other", "here"]), (MusicServer::Silent, ["other", "here"]), (MusicServer::Silent, ["here", "other"])] {
            let how = format!("{is:?}, {songs:?}");
            with_lookup_window(&events, &missing, |ctl, settled| {
                music_server(ctl, is);
                on_the_song_before(ctl, false);
                let pressed = std::time::Instant::now();
                let answer = list_from_the_phone(ctl, &songs, 0, settled);
                assert_eq!(answer["done"], true, "{how}: {answer}");
                assert!(pressed.elapsed() < std::time::Duration::from_millis(4500), "{how}: {:?}", pressed.elapsed());
                assert_eq!(queue_ids(ctl), (named_ids(&songs), 0), "{how}");
                assert!(!ctl.is_offline(), "{how}");
            });
        }
    }

    /// The other way round: Play on a list here, the phone the host, tells the phone that the list
    /// was asked for. A song pressed in it doesn't say so.
    #[test]
    fn play_on_a_list_here_tells_the_phone_that_the_list_was_asked_for() {
        for list in [true, false] {
            // (A thread has one window for good.)
            let alone = || with_player_window(|ctl| {
                let rig = C50Window::named(ctl, true, "Pocket");
                TEST_LINE_PEER.set(Some(rig.peer));
                rig.read(Want::Brief, 2, crate::nexus::link_now_ms());
                let songs = ["hill", "bay"].map(|id| Song { id: id.into(), ..Song::default() });
                TEST_LAST_ASK.set(String::new());
                assert!(if list { ctl.link_host_play_list(&songs, 0, "Evening", None) } else { ctl.link_host_play(&songs, 0, "Evening", None) });
                let said: serde_json::Value = serde_json::from_str(&TEST_LAST_ASK.take()).expect("it goes to the phone");
                assert_eq!((said["do"].as_str(), &said["with"]["songs"]), (Some("play_this"), &serde_json::json!(["hill", "bay"])), "{said}");
                assert_eq!(said["with"].get("any_start"), list.then_some(&serde_json::Value::Bool(true)), "{said}");
                TEST_LINE_PEER.set(None);
            });
            std::thread::scope(|threads| threads.spawn(alone).join().unwrap());
        }
    }

    /// Which of the two a press here is: Play on a list, or a song (and what is like one).
    #[test]
    fn a_press_for_another_device_is_a_list_only_where_the_list_was_asked_for() {
        use crate::jam_guest::aims::Asked;
        with_player_window(|ctl| {
            let rig = C50Window::named(ctl, false, "Hallway Speaker");
            TEST_LINE_PEER.set(Some(rig.peer));
            rig.read(Want::Full, 3, 150);
            rig.paint(150);
            for (asked, lists) in [(Asked::List, 1), (Asked::Song, 0), (Asked::Radio, 0)] {
                TEST_LISTS.set(0);
                let songs = ["hill", "bay"].map(|id| Song { id: id.into(), ..Song::default() });
                ctl.play_songs(songs.to_vec(), 0, "Evening", asked);
                assert_eq!(TEST_LISTS.get(), lists, "{asked:?}");
                assert!(ctl.playback.borrow().queue.is_empty(), "{asked:?}: it was not for this PC");
            }
            TEST_LINE_PEER.set(None);
        });
    }

    /// Asking costs the phone's press nothing: with the server there the song starts at once, and
    /// one that is here asks nothing and waits for nothing. (It held on 1b20fc3f.)
    #[test]
    fn a_list_from_the_phone_starts_at_once_where_the_server_is_there_or_its_song_is_here() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        for what in ["play_this", "adopt"] {
            for (is, index) in [(MusicServer::There, 0), (MusicServer::There, 1), (MusicServer::Silent, 1)] {
                let how = format!("{what}, {is:?}, song {index}");
                with_lookup_window(&events, &missing, |ctl, settled| {
                    music_server(ctl, is);
                    on_the_song_before(ctl, false);
                    let pressed = std::time::Instant::now();
                    let answer = sent_from_the_phone(ctl, what, &["other", "here"], index, settled);
                    assert_eq!(answer["done"], true, "{how}: {answer}");
                    assert!(pressed.elapsed() < std::time::Duration::from_secs(2), "{how}: {:?}", pressed.elapsed());
                    assert_eq!(queue_ids(ctl), (vec!["other".into(), "here".into()], index), "{how}");
                    assert!(index == 0 || !ctl.link.music_ask.out.get(), "{how}: asked for a song that is here");
                });
            }
        }
    }

    /// A server that gives no answer in time may only be slow: the phone's song starts, as before,
    /// inside the 5 s after which the phone says that this PC isn't answering, and the app is not
    /// away for it. ("Play on this computer" refuses there: its music goes on elsewhere.) On
    /// 1b20fc3f it started as well, but no look at the server followed.
    #[test]
    fn a_list_from_the_phone_starts_where_the_server_gives_no_answer_in_time() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        for what in ["play_this", "adopt"] {
            for is in [MusicServer::Silent, MusicServer::Slow] {
                with_lookup_window(&events, &missing, |ctl, settled| {
                    music_server(ctl, is);
                    on_the_song_before(ctl, false);
                    let pressed = std::time::Instant::now();
                    let answer = sent_from_the_phone(ctl, what, &["other", "here"], 0, settled);
                    assert_eq!(answer["done"], true, "{what}, {is:?}: {answer}");
                    assert!(pressed.elapsed() < std::time::Duration::from_millis(4500), "{what}, {is:?}: {:?}", pressed.elapsed());
                    assert_eq!(queue_ids(ctl), (vec!["other".into(), "here".into()], 0), "{what}, {is:?}");
                    assert!(!ctl.is_offline(), "{what}, {is:?}: no answer yet is not away");
                    if matches!(is, MusicServer::Slow) {
                        ordinary_look_answered(ctl, &events);
                        assert!(!ctl.is_offline(), "{what}: it was only slow");
                    }
                });
            }
        }
    }

    /// The server is asked beside the look-up of the songs, not after it: a song this PC's copy
    /// lacks, looked up in 2.5 s, from a server whose answer to the question runs out at 3 s,
    /// starts inside the phone's 5 s. (On 1b20fc3f nothing was asked.)
    #[test]
    fn the_server_is_asked_while_the_phones_songs_are_looked_up() {
        use crate::subsonic::fake;
        use std::time::Duration;
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here"], &[]);
        with_lookup_window(&events, &missing, |ctl, settled| {
            let server = fake::server(|target, _, stream| {
                if target.starts_with("/rest/getSong?") {
                    std::thread::sleep(Duration::from_millis(2500));
                    fake::ok(stream, r#""song":{"id":"new","title":"Server new"}"#);
                } else {
                    std::thread::sleep(Duration::from_secs(6));
                }
            });
            ctl.set_test_client(crate::subsonic::Client::new(&server, "fixture", "fixture"));
            on_the_song_before(ctl, false);
            let pressed = std::time::Instant::now();
            let answer = sent_from_the_phone(ctl, "play_this", &["new", "here"], 0, settled);
            assert_eq!(answer["done"], true, "{answer}");
            assert!(pressed.elapsed() < Duration::from_millis(4500), "one after the other: {:?}", pressed.elapsed());
            assert_eq!(queue_ids(ctl), (vec!["new".into(), "here".into()], 0));
        });
    }

    /// The phone's paused music moved here is held paused all the same: nothing is to sound, so
    /// nothing is refused for a server that has just gone. (It held on 1b20fc3f.)
    #[test]
    fn paused_music_moved_to_a_pc_that_does_not_know_the_server_is_away_is_held() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        with_lookup_window(&events, &missing, |ctl, settled| {
            music_server(ctl, MusicServer::Shut);
            on_the_song_before(ctl, false);
            let with = serde_json::json!({"songs": ["other", "here"], "index": 0, "queued": 0, "position": 30, "context": "Evening", "paused": true});
            let answer = done_from_the_phone(ctl, "adopt", Some(with), settled);
            assert_eq!(answer["done"], true, "{answer}");
            assert_eq!(queue_ids(ctl), (vec!["other".into(), "here".into()], 0));
            assert!(!ctl.playback.borrow().playing);
        });
    }

    /// A row of this PC's queue, pressed on the phone. `meanwhile` is done as the phone's press has
    /// been taken in, before anything it waits for has come.
    fn row_pressed_on_the_phone(ctl: &Rc<Controller>, at: u64, id: &str, meanwhile: &dyn Fn(), settled: &dyn Fn()) -> serde_json::Value {
        done_from_the_phone(ctl, "jump", Some(serde_json::json!({"at": at, "id": id})), &|| {
            meanwhile();
            settled();
        })
    }

    /// WIN-LINK-CORE-2 A: the music server has just gone, and this PC hasn't noticed. A row of its
    /// queue whose song isn't here is pressed on the phone. The server is asked first: this PC says
    /// why, the phone hears "cannot", what plays goes on, and nothing begins later. On 021888d3 the
    /// music stopped, and that song began once the server was back.
    #[test]
    fn a_row_pressed_on_the_phone_on_a_pc_that_does_not_know_the_server_is_away_stops_nothing() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later"], &[]);
        for (at, id, playing) in [(0, "away", true), (0, "away", false), (1, "later", true)] {
            let how = format!("row {at}, playing: {playing}");
            with_lookup_window(&events, &missing, |ctl, settled| {
                music_server(ctl, MusicServer::Shut);
                on_a_downloaded_song(ctl, false);
                {
                    // (As if it sounded: the engine, with no such file, would say it doesn't.)
                    let mut pb = ctl.playback.borrow_mut();
                    (pb.playing, pb.current_token) = (playing, 77);
                }
                assert!(!ctl.is_offline(), "{how}: it doesn't know yet");
                let before = stands(ctl);
                let toast = ctl.ui.global::<ui::Toast>();
                toast.set_text("".into());
                let answer = row_pressed_on_the_phone(ctl, at, id, &|| {}, settled);
                assert_eq!(answer["refused"], "cannot", "{how}: {answer}");
                assert_eq!(stands(ctl), before, "{how}");
                assert_eq!(toast.get_text(), "That isn't downloaded, so it can't play while you're offline", "{how}");
                assert!(ctl.is_offline(), "{how}: it knows now");
                // (The refusal asks once more: that is answered in its own window.)
                events.rest(ctl);
                ctl.unreachable.set(false);
                ctl.resume_waiting();
                assert_eq!(stands(ctl), before, "nothing begins by itself: {how}");
            });
        }
    }

    /// The queue here is replaced while a row pressed on the phone waits for the server: the row is
    /// of the queue before, so the phone hears "changed" and the new queue stands. On 021888d3
    /// nothing waited: the row was taken at once.
    #[test]
    fn a_row_pressed_on_the_phone_is_dropped_when_the_queue_changes_while_it_waits() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later"], &[]);
        with_lookup_window(&events, &missing, |ctl, settled| {
            on_a_downloaded_song(ctl, false);
            let another = || ctl.replace_queue_at(vec![Song { id: "another".into(), ..Default::default() }], 0, 0.0, 0, "");
            let answer = row_pressed_on_the_phone(ctl, 0, "away", &another, settled);
            assert_eq!(answer["refused"], "changed", "{answer}");
            assert_eq!(queue_ids(ctl), (vec!["another".into()], 0));
        });
    }

    /// Asking costs the row nothing: with the server there it is taken at once, and one whose song
    /// is here asks nothing and waits for nothing. (It held on 021888d3.)
    #[test]
    fn a_row_pressed_on_the_phone_is_taken_at_once_where_the_server_is_there_or_its_song_is_here() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later"], &[]);
        for (is, at, id) in [(MusicServer::There, 0, "away"), (MusicServer::Silent, 1, "later")] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                music_server(ctl, is);
                on_a_downloaded_song(ctl, false);
                let later = Song { id: "later".into(), title: "Copy later".into(), ..Default::default() };
                ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: later, file: "later.flac".into(), bytes: 5, at: 1 });
                let pressed = std::time::Instant::now();
                let answer = row_pressed_on_the_phone(ctl, at, id, &|| {}, settled);
                assert_eq!(answer["done"], true, "{is:?}: {answer}");
                assert!(pressed.elapsed() < std::time::Duration::from_secs(2), "{is:?}: {:?}", pressed.elapsed());
                assert_eq!(queue_ids(ctl).1, at as usize + 1, "{is:?}");
                assert!(id == "away" || !ctl.link.music_ask.out.get(), "asked for a song that is here");
            });
        }
    }

    /// A server that gives no answer in time may only be slow: the row is taken, as before, inside
    /// the 5 s after which the phone says that this PC isn't answering, and the app is not away for
    /// it. On 021888d3 it was taken as well, but no look at the server followed.
    #[test]
    fn a_row_pressed_on_the_phone_is_taken_where_the_server_gives_no_answer_in_time() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["here", "away", "later"], &[]);
        for is in [MusicServer::Silent, MusicServer::Slow] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                music_server(ctl, is);
                on_a_downloaded_song(ctl, false);
                let pressed = std::time::Instant::now();
                let answer = row_pressed_on_the_phone(ctl, 0, "away", &|| {}, settled);
                assert_eq!(answer["done"], true, "{is:?}: {answer}");
                assert!(pressed.elapsed() < std::time::Duration::from_millis(4500), "{is:?}: {:?}", pressed.elapsed());
                assert_eq!(queue_ids(ctl).1, 1, "{is:?}");
                assert!(!ctl.is_offline(), "{is:?}: no answer yet is not away");
                if matches!(is, MusicServer::Slow) {
                    ordinary_look_answered(ctl, &events);
                    assert!(!ctl.is_offline(), "it was only slow");
                }
            });
        }
    }

    /// A press refused because the server was away asks at once whether it is back, so that the
    /// next press works: the offer here, and a song tapped on the phone for this PC. On 2fd9a605
    /// this PC went on refusing until its next look, up to 15 s later.
    #[test]
    fn a_refused_press_asks_whether_the_server_is_back() {
        let events = crate::controller::test_loop::take();
        let missing = Missing::new(&["other", "here"], &[]);
        for how in [OFFER, "play_this"] {
            with_lookup_window(&events, &missing, |ctl, settled| {
                music_server(ctl, MusicServer::There);
                on_the_song_before(ctl, false);
                ctl.unreachable.set(true);
                let before = stands(ctl);
                assert_ne!(sent(ctl, how, &["other", "here"], 0, settled), "", "{how}: refused");
                while ctl.is_offline() {
                    events.jobs.recv_timeout(std::time::Duration::from_secs(8)).expect("the server is asked again")();
                }
                assert_eq!(stands(ctl), before, "{how}: nothing begins by itself");
            });
        }
    }

    /// C58c: a seek standing on the bar's clock, as the slider leaves one: asked for 177 s,
    /// drawn at 12 s.
    fn c58c_seek_asked(ctl: &Rc<Controller>) {
        let now = crate::nexus::link_now_ms();
        let mut clock = ctl.link.window_clock.borrow_mut();
        clock.drew(12.0, now);
        clock.seek_asked(177.0, Nonce::from_bytes([77; 16]), now);
    }

    /// Whether the clock still stands at the place a seek asked for (in a window of the same
    /// song, paused, with no place heard).
    fn c58c_seek_stands(ctl: &Rc<Controller>) -> bool {
        let full = c58_full("Copper One", &[], 7);
        let summary = SteeringSummary {
            peer: full.peer, against: full.against, title: String::new(), artist: String::new(), playing: false, entry: None,
        };
        let shown = ctl.link.window_clock.borrow()
            .shown(SummaryOverFull::SameEntry, &summary, None, 0, 230.0, crate::nexus::link_now_ms());
        shown.position == 177.0
    }

    /// C58c S16: in steer mode, a seek pressed on the bar that core refuses before sending
    /// ends its place on the clock: core's outcome reaches the clock through `link_effects`
    /// as it does in one-host mode. The press goes through the app's own path with the kept
    /// Full as painted under a summary (stale), which core refuses as an older view; the same
    /// device stays painted and followed, so nothing else lets the seek go.
    #[test]
    fn c58c_in_steer_mode_a_seek_refused_before_it_is_sent_ends_its_place() {
        with_player_window(|ctl| {
            let rig = C50Window::named(ctl, false, "Hallway Speaker");
            TEST_LINE_PEER.set(Some(rig.peer));
            rig.read(Want::Full, 3, 150);
            rig.paint(150);
            let mut view = ctl.link.shown.borrow().clone().expect("the Full painted");
            view.stale = true;
            ctl.link_press_view_from(Some(&view), Press::Seek(177.0), true);
            assert!(ctl.link_steering(), "still following the device");
            assert_eq!(ctl.link.shown.borrow().as_ref().map(|view| view.peer), Some(rig.peer), "still the same device painted");
            assert!(!c58c_seek_stands(ctl), "a seek refused before it was sent still stands on the clock");
            TEST_LINE_PEER.set(None);
        });
    }

    /// C58c S16: the clock forgets a seek when the device followed changes: when none is
    /// followed any more ("This computer" picked), no seek asked of the last device stands.
    #[test]
    fn c58c_in_steer_mode_letting_the_device_go_ends_a_seeks_place() {
        with_player_window(|ctl| {
            let rig = C50Window::named(ctl, false, "Hallway Speaker");
            TEST_LINE_PEER.set(Some(rig.peer));
            rig.read(Want::Full, 3, 150);
            rig.paint(150);
            c58c_seek_asked(ctl);
            rig.paint(160);
            assert!(c58c_seek_stands(ctl), "the same device painted again: the seek stands");
            ctl.link_let_go();
            assert!(!ctl.link_steering());
            assert!(!c58c_seek_stands(ctl), "the device let go: its seek no longer stands");
            TEST_LINE_PEER.set(None);
        });
    }

    /// Letting the device go ("This computer" picked, or Stop steering) takes the note about
    /// the last press with it: no "Playing on …" stays up once nothing is steered. (The old
    /// device's tests held this rule in core alone; this is where a person sees it.)
    #[test]
    fn the_note_that_says_where_the_music_is_goes_when_the_device_is_let_go_of() {
        with_player_window(|ctl| {
            let rig = C50Window::named(ctl, false, "Pocket");
            TEST_LINE_PEER.set(Some(rig.peer));
            rig.read(Want::Full, 3, 150);
            rig.paint(150);
            assert!(ctl.link_steering(), "following Pocket");
            let toast = ctl.ui.global::<ui::Toast>();
            ctl.link_press_notice(&Said::plain("Playing on Pocket."));
            assert!(toast.get_visible() && toast.get_link_outcome() && toast.get_text().as_str() == "Playing on Pocket.", "the note shows");
            ctl.link_let_go();
            assert!(!ctl.link_steering(), "Pocket let go of");
            assert!(!toast.get_visible() && !toast.get_link_outcome() && toast.get_text().is_empty(), "the note stayed: {}", toast.get_text());
            TEST_LINE_PEER.set(None);
        });
    }

    /// C58c N18, steer mode: anything else pressed here ends a seek's place on the clock: Play
    /// song, Add to queue, Play here and Play there.
    #[test]
    fn c58c_in_steer_mode_play_add_play_here_and_play_there_each_end_a_seeks_place() {
        let song = Song { id: "porch".into(), title: "Porch".into(), ..Song::default() };
        with_player_window(|ctl| {
            let rig = C50Window::named(ctl, false, "Hallway Speaker");
            TEST_LINE_PEER.set(Some(rig.peer));
            rig.paint(150);
            let key = ctl.link.rows.borrow().iter().find(|(_, peer)| *peer == rig.peer).map(|(key, _)| key.clone())
                .expect("the device's row");
            let presses: [(&str, &dyn Fn()); 4] = [
                ("Play song", &|| { ctl.link_play(std::slice::from_ref(&song), 0, "Porch", None); }),
                ("Add to queue", &|| { ctl.link_add(std::slice::from_ref(&song), false); }),
                ("Play here", &|| ctl.link_play_here()),
                ("Play there", &|| ctl.link_choose(&key, false)),
            ];
            for (name, press) in presses {
                rig.paint(160);
                c58c_seek_asked(ctl);
                assert!(c58c_seek_stands(ctl), "{name}: set up");
                press();
                assert!(!c58c_seek_stands(ctl), "steer mode, {name}: the seek still stands");
            }
            TEST_LINE_PEER.set(None);
        });
    }

    fn followed_presses<'a>(ctl: &'a Rc<Controller>, song: &'a Song) -> [(&'static str, Box<dyn Fn() + 'a>); 8] {
        [
            ("Play / Pause", Box::new(|| ctl.toggle_play())), ("Next", Box::new(|| ctl.next_track())), ("Previous", Box::new(|| ctl.previous_track())),
            ("Seek", Box::new(|| ctl.seek(30.0))), ("Volume", Box::new(|| ctl.set_volume(0.3))), ("Louder", Box::new(|| { ctl.link_change_volume(0.05); })),
            ("Mute", Box::new(|| { ctl.link_mute(); })), ("Add to queue", Box::new(|| ctl.enqueue(vec![song.clone()], false))),
        ]
    }

    /// JAM-W1: a device was followed when a Jam was joined. Nothing pressed in the Jam reaches
    /// it, it cannot be moved to, and it is never painted over the Jam, though it goes on being
    /// looked at; and when the Jam is left it is followed as before, and takes a press as before.
    #[test]
    fn a_followed_device_is_left_alone_in_a_jam_and_is_there_after_it() {
        use crate::controller::jam_guest::tests::Server;
        let song = Song { id: "porch".into(), title: "Porch".into(), artist: "Fern".into(), ..Song::default() };
        // With no Jam each of them is the device's.
        for at in 0..8 {
            // (A thread has one window for good.)
            let alone = || with_player_window(|ctl| {
                let rig = C50Window::named(ctl, false, "Hallway Speaker");
                TEST_LINE_PEER.set(Some(rig.peer));
                rig.read(Want::Full, 3, 150);
                rig.paint(150);
                TEST_SENT.set(0);
                let (name, press) = &followed_presses(ctl, &song)[at];
                press();
                assert!(TEST_SENT.get() > 0, "{name} does not reach the device without a Jam");
                TEST_LINE_PEER.set(None);
            });
            std::thread::scope(|threads| threads.spawn(alone).join().unwrap());
        }
        with_player_window(|ctl| {
            let stage = crate::jam_guest::stage::set();
            ctl.wire_guest();
            let rig = C50Window::named(ctl, false, "Hallway Speaker");
            TEST_LINE_PEER.set(Some(rig.peer));
            rig.read(Want::Full, 3, 150);
            rig.paint(150);
            let key = ctl.link.rows.borrow().iter().find(|(_, peer)| *peer == rig.peer).map(|(key, _)| key.clone()).expect("the device's row");
            let player = ctl.ui.global::<ui::Player>();
            let shows = || (player.get_track().title.to_string(), player.get_playing(), ctl.ui.global::<ui::Linked>().get_steering().to_string());
            let before = shows();
            assert_eq!(before.0, "North Arcade");

            let mut server = Server::joined(ctl, true);
            crate::controller::jam_guest::tests::SOUNDS.set(Some(false));
            assert_eq!(ctl.ui.get_named(), "Tune - Band");
            TEST_SENT.set(0);
            for (name, press) in followed_presses(ctl, &song) {
                press();
                server.hears(500);
                rig.paint(200);
                assert_eq!(TEST_SENT.get(), 0, "{name} reached the device");
                assert!(ctl.in_a_jam() && ctl.link_steering(), "{name}");
                assert_eq!(ctl.ui.get_named(), "Tune - Band", "{name}");
            }
            ctl.link_choose(&key, false);
            assert_eq!(TEST_SENT.get(), 0, "it was moved to");
            assert!(ctl.ui.global::<ui::Toast>().get_text().contains(words::IN_A_JAM), "{}", ctl.ui.global::<ui::Toast>().get_text());

            ctl.guest_press(nexus_core::nexus::jam::joined::shown::Press::Leave);
            rig.paint(210);
            assert_eq!(shows(), before);
            assert_eq!(ctl.ui.get_named(), "North Arcade - Pine Atlas");
            ctl.toggle_play();
            assert!(TEST_SENT.get() > 0, "a press is its again");
            crate::controller::jam_guest::tests::SOUNDS.set(None);
            TEST_LINE_PEER.set(None);
            drop(stage);
        });
    }

    /// C58c N18, one-host mode: Play song, Add to queue, Play here and Play there each end a
    /// seek's place on the clock (`link_user_host_press`, which all four go through).
    #[test]
    fn c58c_in_one_host_mode_play_add_play_here_and_play_there_each_end_a_seeks_place() {
        let song = Song { id: "porch".into(), title: "Porch".into(), ..Song::default() };
        with_player_window(|ctl| {
            let rig = C50Window::new(ctl, true);
            TEST_LINE_PEER.set(Some(rig.peer));
            let presses: [(&str, &dyn Fn()); 4] = [
                ("Play song", &|| { ctl.link_host_play(std::slice::from_ref(&song), 0, "Porch", None); }),
                ("Add to queue", &|| { ctl.link_host_add(std::slice::from_ref(&song), false); }),
                ("Play here", &|| ctl.link_host_pick_here()),
                ("Play there", &|| ctl.link_user_host_press(PLAY_THERE, |device, turn, nonce| device.choose(rig.peer, false, nonce, turn))),
            ];
            for (name, press) in presses {
                c58c_seek_asked(ctl);
                assert!(c58c_seek_stands(ctl), "{name}: set up");
                press();
                assert!(!c58c_seek_stands(ctl), "one-host mode, {name}: the seek still stands");
            }
            TEST_LINE_PEER.set(None);
        });
    }

    /// C58 V9: this PC playing its own music has the bar it had before the slice. The song's
    /// column takes the format line's width as it did, with no minimum, and the format is not
    /// cut: the heart and the label stand where dc1687b drew them, measured there with this
    /// same test's shots (the whole bar matched pixel for pixel too).
    #[test]
    fn c58_the_local_bar_keeps_its_places_as_before_the_slice() {
        with_player_window(|ctl| {
            let player = ctl.ui.global::<ui::Player>();
            player.set_has_track(true);
            let long = "The Longest Song Title Anyone Put on a Record, Part Two";
            let flac = "FLAC · 24-bit · 96 kHz · Exclusive";
            // (size, title, format, dc1687b's heart box, dc1687b's label box)
            type Box4 = Option<(u32, u32, u32, u32)>;
            let cases: [((u32, u32), &str, &str, Box4, Box4); 8] = [
                ((820, 560), "Rain", flac, Some((205, 512, 221, 525)), Some((78, 512, 221, 542))),
                ((820, 560), "Rain", "MP3 · 320 kbps", Some((177, 512, 193, 525)), Some((78, 512, 193, 544))),
                ((820, 560), "Rain", "", Some((129, 512, 145, 525)), None),
                ((820, 560), long, flac, Some((205, 512, 221, 525)), Some((78, 534, 179, 542))),
                ((1143, 746), "Rain", flac, Some((264, 698, 280, 711)), Some((78, 698, 280, 728))),
                ((1143, 746), "Rain", "MP3 · 320 kbps", Some((177, 698, 193, 711)), Some((78, 698, 193, 730))),
                ((1143, 746), "Rain", "", Some((129, 698, 145, 711)), None),
                ((1143, 746), long, flac, Some((296, 698, 312, 711)), Some((78, 720, 240, 728))),
            ];
            for ((width, height), title, format, heart_before, label_before) in cases {
                ctl.ui.window().set_size(slint::PhysicalSize::new(width, height));
                let bar = (height - 100)..height;
                let track = |starred| ui::Track { title: title.into(), artist: "Wren".into(), starred, ..Default::default() };
                player.set_lossless(format.starts_with("FLAC"));
                player.set_format(format.into());
                player.set_track(track(false));
                let shown = c58_shot(ctl, &format!("v9-local-{}-{}", if title == long { "long" } else { "short" }, format.len()));
                player.set_track(track(true));
                let liked = c58_shot(ctl, "unsaved");
                player.set_track(track(false));
                player.set_format("".into());
                let no_format = c58_shot(ctl, "unsaved");
                let case = format!("{width}x{height} {title:.8} {format:?}");
                assert_eq!(c58_differs_in(&shown, &liked, bar.clone(), 0..(width / 2 - 24)), heart_before, "{case}: the heart");
                assert_eq!(c58_differs(&shown, &no_format, bar.clone()), label_before, "{case}: the format label");
            }
        });
    }

    #[test]
    fn main_seek_rail_obeys_the_players_revision_and_the_painted_remote_song() {
        with_player_window(|ctl| {
            let rail = SeekWindow::new(ctl);
            rail.paint_remote("One", 1, false);
            rail.pointer(true);
            rail.pointer(false);
            rail.expect_one_seek("remote control");

            ctl.ui.global::<ui::Player>().set_seek_revision(10);
            rail.pointer(true);
            ctl.invalidate_seek_gesture();
            rail.pointer(false);
            assert!(rail.seeks.borrow().is_empty(), "the real rail ignored Player.seek-revision");

            rail.pointer(true);
            rail.paint_remote("Two", 2, true);
            rail.pointer(false);
            assert!(rail.seeks.borrow().is_empty(), "the new song did not disarm the old gesture");

            rail.pointer(true);
            rail.paint_remote("Two", 3, true);
            rail.pointer(false);
            rail.expect_one_seek("same song after Pause");

            rail.pointer(true);
            rail.paint_pause_brief(Some("Two"));
            rail.pointer(false);
            rail.expect_one_seek("same song in the Pause notice, before its Full");

            rail.pointer(true);
            rail.pointer(false);
            assert!(rail.seeks.borrow().is_empty(), "a fresh drag needs Full details");

            rail.paint_remote("Two", 4, true);
            rail.pointer(true);
            rail.paint_pause_brief(None);
            rail.paint_remote("Two", 5, true);
            rail.pointer(false);
            rail.expect_one_seek("same song after a legacy Pause notice and Full");

            rail.pointer(true);
            rail.paint_pause_brief(Some("three"));
            rail.pointer(false);
            assert!(rail.seeks.borrow().is_empty(), "a new song id disarms the drag even with the old title");
        });
    }

    #[test]
    fn main_seek_rail_keeps_a_local_drag_through_a_same_entry_reload() {
        with_player_window(|ctl| {
            let rail = SeekWindow::new(ctl);
            let song = Song { id: "one".into(), title: "One".into(), duration: 240, ..Song::default() };
            ctl.replace_queue_at(vec![song.clone(), song.clone()], 0, 0.0, 0, "");
            ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:1", "cove", ""));
            ctl.set_playing_here(true);
            let player = ctl.ui.global::<ui::Player>();
            assert!(player.get_buffering(), "the local entry was loaded");
            rail.pointer(true);
            rail.pointer(false);
            rail.expect_one_seek("local control");

            rail.pointer(true);
            player.set_buffering(false);
            ctl.reload_current();
            assert!(player.get_buffering(), "the decoder was asked to reload the same entry");
            rail.pointer(false);
            rail.expect_one_seek("same local entry after reload");

            rail.pointer(true);
            ctl.playback.borrow_mut().cursor = 1;
            ctl.track_changed();
            rail.pointer(false);
            assert!(rail.seeks.borrow().is_empty(), "a second occurrence is a different entry");

            rail.pointer(true);
            ctl.replace_queue_at(vec![song], 0, 0.0, 0, "");
            rail.pointer(false);
            assert!(rail.seeks.borrow().is_empty(), "the same song on a replacement queue is a new entry");
        });
    }

    #[test]
    fn c74_host_row_about_table() {
        let cases: &[(&str, bool, bool, bool, bool, Option<(&str, &str)>, &str)] = &[
            ("host playing, title + artist", true, false, false, true, Some(("North Arcade", "Pine Atlas")), "North Arcade — Pine Atlas"),
            ("host playing, title only", true, false, false, true, Some(("North Arcade", "")), "North Arcade"),
            ("host paused, title + artist", true, false, false, false, Some(("North Arcade", "Pine Atlas")), "Paused · North Arcade — Pine Atlas"),
            ("host paused, title only", true, false, false, false, Some(("North Arcade", "")), "Paused · North Arcade"),
            ("host known, song not yet known (None)", true, false, false, false, None, ""),
            ("host known, empty title", true, false, false, true, Some(("", "Pine Atlas")), ""),
            ("host held/dimmed", true, true, false, true, Some(("North Arcade", "Pine Atlas")), ""),
            ("host waiting on press", true, false, true, true, Some(("North Arcade", "Pine Atlas")), words::WAITING_FOR_DEVICE),
            ("host dimmed overrides waiting", true, true, true, true, Some(("North Arcade", "Pine Atlas")), ""),
            ("non-host playing", false, false, false, true, Some(("North Arcade", "Pine Atlas")), ""),
            ("non-host paused", false, false, false, false, Some(("North Arcade", "Pine Atlas")), ""),
            ("non-host waiting", false, false, true, false, Some(("North Arcade", "Pine Atlas")), ""),
        ];
        for &(label, is_host, dimmed, waiting, playing, song, want) in cases {
            assert_eq!(host_row_about(is_host, dimmed, waiting, playing, song), want, "{label}");
        }
    }

    #[test]
    fn c74_device_list_rows_across_all_states() {
        use nexus_core::link::{message::{At, Entry, Full}, view::{RemoteView, View}};
        use nexus_core::nexus::{client::LineId, line::PlaceId};

        let make_row = |name: &str, id: u64, core_about: &str| {
            let line = LineId { account_generation: 1, line_generation: 1 };
            let peer = LivePeer { line, place: PlaceId::from_bytes([id as u8; 16]), device: DeviceId::new(id).unwrap() };
            HostRow { peer, name: name.into(), about: core_about.into(), tappable: true, moving: false, update: String::new() }
        };
        let make_summary = |row: &HostRow, title: &str, artist: &str, playing: bool| SteeringSummary {
            peer: row.peer,
            against: Against { at: At { generation: 1, minute: 0 }, queue_number: 1 },
            title: title.into(),
            artist: artist.into(),
            playing,
            entry: None,
        };
        let make_full = |row: &HostRow, song: Option<(&str, &str)>, playing: bool| RemoteView {
            peer: row.peer,
            against: Against { at: At { generation: 1, minute: 0 }, queue_number: 1 },
            can_set_volume: true,
            stale: false,
            confirmed_playing: playing,
            pending: false,
            player: View {
                full: Full {
                    now: song.map(|(title, artist)| Entry {
                        id: "s1".into(), title: title.into(), artist: artist.into(),
                        album: String::new(), duration: 180, queued: false,
                    }),
                    position: 10.0, queue: Vec::new(), more: 0, context: String::new(),
                    shuffle: false, repeat: 0, volume: 0.8,
                },
                playing,
                heard_ms: 100,
            },
        };
        let mut kinds = HashMap::new();
        kinds.insert(2, DeviceKind::Phone);
        kinds.insert(3, DeviceKind::Pc);
        kinds.insert(4, DeviceKind::Phone);
        let make_roster = |id: u64, name: &str, kind: DeviceKind, this_one: bool| DeviceRow {
            id, name: name.into(), kind, this_one, session: Some(id), seen: String::new(),
            can_force_out: false, working: false,
        };
        let roster = vec![
            make_roster(1, "Porch", DeviceKind::Pc, true),
            make_roster(2, "Pocket", DeviceKind::Phone, false),
            make_roster(3, "Study PC", DeviceKind::Pc, false),
            make_roster(4, "Away Phone", DeviceKind::Phone, false),
        ];
        let no_detail = |_: u64, _: &str| String::new();
        let play_on_abouts = |linked: &ui::Linked| -> Vec<(String, String)> {
            linked.get_play_on().iter().map(|d| (d.name.to_string(), d.about.to_string())).collect()
        };
        let not_here_abouts = |linked: &ui::Linked| -> Vec<(String, String, bool)> {
            linked.get_not_here().iter().map(|d| (d.name.to_string(), d.about.to_string(), d.tappable)).collect()
        };

        with_player_window(|ctl| {
            ctl.install_test_window();
            let linked = ctl.ui.global::<ui::Linked>();
            linked.on_pick_away(|name| { crate::controller::with(|ctl| ctl.link_pick_away(name.as_str())); });
            let phone = make_row("Pocket", 2, "Paused on Harbour Lights");
            let other_pc = make_row("Study PC", 3, "Paused on Old Song");
            let away_live = make_row("Spare Phone", 5, "Paused on Gone Song");

            let base_view = |shown: Shown, host_name: Option<&str>, dim: bool| HostView {
                judging: nexus_core::link::host::Judging::Yes,
                shown,
                host_name: host_name.map(str::to_owned),
                line: host_name.map(words::playing_on).unwrap_or_default(),
                dim,
                playing_on: None,
                nothing_playing: if shown == Shown::Nobody { words::NOTHING_PLAYING.into() } else { String::new() },
                plays_here: if shown == Shown::Nobody { words::music_you_start_plays(Here::Pc) } else { String::new() },
                play_on: Vec::new(),
                not_here: Vec::new(),
                trouble: String::new(),
                offer: String::new(),
                offer_play: None,
                settings: String::new(),
                host_player: None,
                press_waiting: Default::default(),
                left: None,
            };

            // 1. PC host playing and paused: "This computer" is top (Slint formats Player.track),
            //    while idle phone and second PC carry NO song line even when core says "Paused on ...".
            let mut v = base_view(Shown::Here, None, false);
            v.play_on = vec![phone.clone(), other_pc.clone()];
            v.not_here = vec![away_live.clone()];
            ctl.show_host(Some(&v), None, false, &roster, &kinds, &no_detail);
            assert!(linked.get_host_here() && linked.get_host_name().is_empty());
            assert_eq!(play_on_abouts(&linked), vec![("Pocket".into(), String::new()), ("Study PC".into(), String::new())]);
            assert_eq!(not_here_abouts(&linked), vec![
                ("Spare Phone".into(), String::new(), false),
                ("Away Phone".into(), String::new(), false),
            ]);

            // 2. Phone host playing / paused (both summary and Full, with and without artist),
            //    and second PC host playing / paused.
            let host_cases: &[(&str, &HostRow, bool, bool, bool, &str, &str, &str)] = &[
                ("phone host playing (summary, artist)", &phone, true, true, true, "North Arcade", "Pine Atlas", "North Arcade — Pine Atlas"),
                ("phone host playing (summary, no artist)", &phone, true, true, true, "North Arcade", "", "North Arcade"),
                ("phone host paused (summary, artist)", &phone, true, true, false, "North Arcade", "Pine Atlas", "Paused · North Arcade — Pine Atlas"),
                ("phone host paused (summary, no artist)", &phone, true, true, false, "North Arcade", "", "Paused · North Arcade"),
                ("phone host playing (full, artist)", &phone, true, false, true, "Harbour Lights", "Sea Glass", "Harbour Lights — Sea Glass"),
                ("phone host paused (full, artist)", &phone, true, false, false, "Harbour Lights", "Sea Glass", "Paused · Harbour Lights — Sea Glass"),
                ("phone host paused (full, no artist)", &phone, true, false, false, "Harbour Lights", "", "Paused · Harbour Lights"),
                ("second PC host playing (full, artist)", &other_pc, false, false, true, "Lantern", "Cove", "Lantern — Cove"),
                ("second PC host paused (full, artist)", &other_pc, false, false, false, "Lantern", "Cove", "Paused · Lantern — Cove"),
            ];
            for &(label, host_row, expect_phone, use_summary, playing, title, artist, want) in host_cases {
                let peer_other = if host_row.peer.device == phone.peer.device { other_pc.clone() } else { phone.clone() };
                let mut v = base_view(Shown::There { device: host_row.peer.device, car: false }, Some(&host_row.name), false);
                v.playing_on = Some(host_row.clone());
                v.play_on = vec![peer_other.clone()];
                let summary = if use_summary { Some(make_summary(host_row, title, artist, playing)) } else { None };
                if !use_summary {
                    v.host_player = Some(make_full(host_row, Some((title, artist)), playing));
                }
                ctl.show_host(Some(&v), summary.as_ref(), false, &roster, &kinds, &no_detail);
                assert_eq!(linked.get_playing_on().about.as_str(), want, "{label}");
                assert_eq!(linked.get_playing_on().phone, expect_phone, "{label}");
                assert_eq!(play_on_abouts(&linked), vec![(peer_other.name.clone(), String::new())], "{label}: non-host bare");
            }

            // 3. A device that held music a moment ago (phone was host, PC becomes host):
            //    phone enters play_on with core's "Paused on ..." and loses its song line at once.
            let mut v = base_view(Shown::Here, None, false);
            v.play_on = vec![make_row("Pocket", 2, "Paused on North Arcade")];
            ctl.show_host(Some(&v), None, false, &roster, &kinds, &no_detail);
            assert!(linked.get_host_here());
            assert_eq!(play_on_abouts(&linked), vec![("Pocket".into(), String::new())]);

            // 4. Nobody holds music: all rows bare, top shows Nothing is playing.
            let mut v = base_view(Shown::Nobody, None, false);
            v.play_on = vec![phone.clone(), other_pc.clone()];
            ctl.show_host(Some(&v), None, false, &roster, &kinds, &no_detail);
            assert!(!linked.get_host_here() && linked.get_host_name().is_empty());
            assert_eq!(linked.get_nothing_playing().as_str(), words::NOTHING_PLAYING);
            assert_eq!(play_on_abouts(&linked), vec![("Pocket".into(), String::new()), ("Study PC".into(), String::new())]);

            // 4b. PH1: nobody is the host and core offers the phone's restored queue: its row is at
            //     the top with its paused song, "This computer" can take it, and no host is named.
            let mut v = base_view(Shown::Nobody, None, false);
            v.nothing_playing = String::new();
            v.plays_here = String::new();
            v.playing_on = Some(phone.clone());
            v.play_on = vec![other_pc.clone()];
            v.left = Some(nexus_core::link::device::LeftMusic { peer: phone.peer, title: "Harbour Lights".into(), artist: "Wren".into() });
            ctl.show_host(Some(&v), None, false, &roster, &kinds, &no_detail);
            assert!(!linked.get_host_here() && linked.get_host_name().is_empty() && linked.get_device_line().is_empty());
            assert_eq!(linked.get_playing_on().name.as_str(), "Pocket");
            assert_eq!(linked.get_playing_on().about.as_str(), "Paused · Harbour Lights — Wren");
            assert!(linked.get_here_tappable());
            assert_eq!(play_on_abouts(&linked), vec![("Study PC".into(), String::new())]);

            // 5. Host known, song not yet known (no summary/full, or empty title): bare, never "No song reported".
            let mut v = base_view(Shown::There { device: phone.peer.device, car: false }, Some("Pocket"), false);
            v.playing_on = Some(phone.clone());
            ctl.show_host(Some(&v), None, false, &roster, &kinds, &no_detail);
            assert_eq!(linked.get_playing_on().about.as_str(), "");
            let empty_summary = make_summary(&phone, "", "", false);
            ctl.show_host(Some(&v), Some(&empty_summary), false, &roster, &kinds, &no_detail);
            assert_eq!(linked.get_playing_on().about.as_str(), "");

            // 6. Held / dimmed host: song line cleared.
            let mut v = base_view(Shown::Held { device: phone.peer.device }, Some("Pocket"), true);
            v.playing_on = Some(phone.clone());
            v.host_player = Some(make_full(&phone, Some(("North Arcade", "Pine Atlas")), true));
            ctl.show_host(Some(&v), None, false, &roster, &kinds, &no_detail);
            assert!(linked.get_dimmed() && linked.get_playing_on().about.is_empty());

            // 7. One-host linking OFF (steer mode): untouched, peer rows still carry core's "Paused on ...".
            let steer = C50Window::new(ctl, false);
            let ask = steer.pause(101);
            steer.answer_pause(ask, 150);
            let devices: Vec<_> = linked.get_devices().iter().collect();
            assert_eq!(devices.len(), 1);
            assert_eq!(devices[0].about.as_str(), "Paused on North Arcade");
        });
    }

    /// C76 Part B: pressing a grey row under "Not here just now" shows the ordinary toast
    /// `Open Nexus Music on <device name>, then choose it here.`, works identically for phone and PC,
    /// keeps the row unplayable (`tappable == false`), and sends nothing over the link.
    #[test]
    fn c76_pressing_not_here_row_shows_open_first_toast_and_sends_nothing() {
        use nexus_core::nexus::{client::LineId, line::PlaceId};

        with_player_window(|ctl| {
            ctl.install_test_window();
            let linked = ctl.ui.global::<ui::Linked>();
            linked.on_pick_away(|name| { crate::controller::with(|ctl| ctl.link_pick_away(name.as_str())); });
            let toast = ctl.ui.global::<ui::Toast>();
            linked.set_one_host(true);
            linked.set_open(true);
            let line = LineId { account_generation: 1, line_generation: 1 };
            let phone = HostRow {
                peer: LivePeer { line, place: PlaceId::from_bytes([2; 16]), device: DeviceId::new(2).unwrap() },
                name: "Pocket Phone".into(),
                about: String::new(),
                update: String::new(),
                tappable: false,
                moving: false,
            };
            let pc = HostRow {
                peer: LivePeer { line, place: PlaceId::from_bytes([3; 16]), device: DeviceId::new(3).unwrap() },
                name: "Study PC".into(),
                about: String::new(),
                update: String::new(),
                tappable: false,
                moving: false,
            };
            let make_roster = |id: u64, name: &str, kind: DeviceKind, this_one: bool| DeviceRow {
                id, name: name.into(), kind, this_one, session: Some(id), seen: String::new(),
                can_force_out: false, working: false,
            };
            let roster = vec![
                make_roster(1, "Porch", DeviceKind::Pc, true),
                make_roster(2, "Pocket Phone", DeviceKind::Phone, false),
                make_roster(3, "Study PC", DeviceKind::Pc, false),
            ];
            let kinds: HashMap<u64, DeviceKind> = [(2, DeviceKind::Phone), (3, DeviceKind::Pc)].into_iter().collect();
            let view = HostView {
                judging: nexus_core::link::host::Judging::Yes,
                shown: Shown::Here,
                host_name: None,
                line: String::new(),
                dim: false,
                playing_on: None,
                nothing_playing: String::new(),
                plays_here: String::new(),
                play_on: Vec::new(),
                not_here: vec![phone, pc],
                trouble: String::new(),
                offer: String::new(),
                offer_play: None,
                settings: String::new(),
                host_player: None,
                press_waiting: Default::default(),
                left: None,
            };

            for (width, height) in [(1143u32, 746u32), (820u32, 560u32)] {
                ctl.ui.window().set_size(slint::PhysicalSize::new(width, height));
                ctl.show_host(Some(&view), None, false, &roster, &kinds, &|_, _| String::new());
                let x = width as f32 - 140.0;

                // Click phone row under "Not here just now".
                toast.set_text("".into());
                toast.set_visible(false);
                c58_click(ctl, x, 296.0, slint::platform::PointerEventButton::Left, 1);
                assert!(toast.get_visible(), "{width}x{height}: toast must appear on phone away row");
                assert_eq!(toast.get_text().as_str(), "Open Nexus Music on Pocket Phone, then choose it here.");

                // Click PC row under "Not here just now" (same words).
                toast.set_text("".into());
                toast.set_visible(false);
                c58_click(ctl, x, 344.0, slint::platform::PointerEventButton::Left, 1);
                assert!(toast.get_visible(), "{width}x{height}: toast must appear on PC away row");
                assert_eq!(toast.get_text().as_str(), "Open Nexus Music on Study PC, then choose it here.");

                // Rows stay unplayable (`tappable == false`) and nothing was sent over the link.
                let rows: Vec<_> = linked.get_not_here().iter().collect();
                assert_eq!(rows.len(), 2);
                assert!(rows.iter().all(|r| !r.tappable), "away rows must never become tappable");
                assert!(ctl.link.device.as_ref().unwrap().borrow_mut().take_press_outcomes().is_empty());
            }
            ctl.release_test_window();
        });
    }

    /// LYRICS-FOLLOW: while this PC follows the phone, Lyrics and Now Playing show the phone's
    /// song's lyrics (not this PC's own last song), bump `top_rev` on song changes, follow the
    /// shown remote position, show the ordinary empty state when the song has no lyrics, and
    /// restore this PC's own song's lyrics on hand-back.
    #[test]
    fn lyrics_follow_the_shown_phone_song_and_return_to_local_on_handback() {
        use crate::subsonic::{Client, Song, fake};
        use nexus_core::{link::{message::At, view::View}, nexus::{client::LineId, line::PlaceId}};
        use slint::Model as _;

        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new("nexus-lyrics-follow")));
        let ctl = Controller::test_window(config::Paths::in_dir(&dir));
        let address = fake::server(move |path, _, stream| {
            if !path.contains("getLyricsBySongId") {
                return fake::ok(stream, "");
            }
            let body = if path.contains("id=local-a") {
                r#""lyricsList":{"structuredLyrics":[{"synced":true,"line":[{"start":10000,"value":"Local A line 1"},{"start":25000,"value":"Local A line 2"}]}]}"#
            } else if path.contains("id=phone-b") {
                r#""lyricsList":{"structuredLyrics":[{"synced":true,"line":[{"start":12000,"value":"Phone B line 1"},{"start":30000,"value":"Phone B line 2"}]}]}"#
            } else if path.contains("id=phone-c") {
                r#""lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":"Phone C untimed line"}]}]}"#
            } else {
                ""
            };
            fake::ok(stream, body);
        });
        ctl.set_test_client(Client::new(&address, "walker", "made-up"));

        let remote_view = |id: &str, position: f64, generation: u64| RemoteView {
            peer: LivePeer {
                line: LineId { account_generation: 1, line_generation: 1 },
                device: DeviceId::new(2).unwrap(),
                place: PlaceId::from_bytes([2; 16]),
            },
            against: Against { at: At { generation, minute: 0 }, queue_number: 1 },
            can_set_volume: true, stale: false, confirmed_playing: true, pending: false,
            player: View {
                full: Full {
                    position,
                    now: Some(Entry { id: id.into(), title: id.into(), artist: "Wren".into(), duration: 200, ..Entry::default() }),
                    ..Full::default()
                },
                playing: true, heard_ms: 0,
            },
        };
        let page = ctl.ui.global::<ui::Lyrics>();
        let first_line = || page.get_lines().row_data(0).map(|row| row.text.to_string()).unwrap_or_default();

        // 1. Local song `local-a` is playing at 15 s with Lyrics open.
        {
            let mut pb = ctl.playback.borrow_mut();
            pb.queue = vec![Song { id: "local-a".into(), title: "Local A".into(), artist: "Wren".into(), duration: 200, ..Default::default() }];
            pb.order = vec![0];
            pb.cursor = 0;
            pb.position = 15.0;
        }
        ctl.track_changed();
        ctl.navigate(crate::controller::Route::Lyrics);
        events.rest(&ctl);
        assert_eq!(first_line(), "Local A line 1");
        let rev = page.get_top_rev();

        // 2. PC starts following the phone on `phone-b` at 15 s: lyrics switch to `phone-b`,
        // `top_rev` bumps, rows start inactive (`-1`) so Slint's `changed active` scrolls on
        // the next paint, and the next paint lights timed line 0 (12 s).
        ctl.set_link_steering(true);
        ctl.show_link_rest(Some(remote_view("phone-b", 15.0, 1)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, false);
        events.rest(&ctl);
        assert_eq!(first_line(), "Phone B line 1", "followed phone song's lyrics must replace local song's");
        let rev = {
            let now = page.get_top_rev();
            assert!(now > rev, "switching to a different followed song must bump top_rev");
            now
        };
        assert_eq!(page.get_active(), -1, "new lyrics rows must start inactive so the next paint triggers scroll");
        ctl.show_link_rest(Some(remote_view("phone-b", 15.0, 1)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        assert_eq!(page.get_active(), 0, "timed lyrics must follow the shown remote position on the next paint");

        // 3. Same followed song advances to 35 s: `top_rev` stays put and active line moves to 1.
        ctl.show_link_rest(Some(remote_view("phone-b", 15.0, 1)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 20_000, true, true);
        assert_eq!(page.get_top_rev(), rev, "advancing position on same followed song must not bump top_rev");
        assert_eq!(page.get_active(), 1, "active lyric line must advance with the phone's position");

        // 4. Phone changes to untimed `phone-c`: lyrics update and `top_rev` bumps.
        ctl.show_link_rest(Some(remote_view("phone-c", 0.0, 2)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 21_000, true, true);
        events.rest(&ctl);
        assert_eq!(first_line(), "Phone C untimed line");
        assert!(!page.get_timed());
        let rev = {
            let now = page.get_top_rev();
            assert!(now > rev, "changing followed song must bump top_rev");
            now
        };

        // 5. Phone changes to `phone-none` (no lyrics on server): ordinary empty state, never old words.
        ctl.show_link_rest(Some(remote_view("phone-none", 0.0, 3)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 22_000, true, true);
        events.rest(&ctl);
        assert_eq!(page.get_lines().row_count(), 0, "song without lyrics must never show previous song's words");
        assert_eq!(page.get_status().as_str(), "No lyrics for this song");
        let rev = {
            let now = page.get_top_rev();
            assert!(now > rev, "changing to a song without lyrics must bump top_rev");
            now
        };

        // 6. Hand-back to local PC: lyrics return to this PC's own `local-a` and bump `top_rev`.
        ctl.set_link_steering(false);
        ctl.show_link_rest(None, None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 23_000, false, true);
        events.rest(&ctl);
        assert_eq!(first_line(), "Local A line 1", "hand-back must restore this PC's own song lyrics");
        assert!(page.get_top_rev() > rev, "hand-back to a different local song must bump top_rev");
        assert_eq!(page.get_active(), -1, "restored local lyrics rows start inactive until the next tick");
        ctl.follow_lyrics(15.0);
        assert_eq!(page.get_active(), 0, "local song's active line must match local position");

        // 7. Navigating to Lyrics while already following (opened from another page) loads the
        // phone's song with active `-1` until the next paint (O10 M1: lets `changed active` scroll).
        ctl.navigate(crate::controller::Route::Settings);
        ctl.set_link_steering(true);
        ctl.show_link_rest(Some(remote_view("phone-b", 15.0, 4)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, false);
        ctl.navigate(crate::controller::Route::Lyrics);
        events.rest(&ctl);
        assert_eq!(first_line(), "Phone B line 1", "opening Lyrics while already following must load phone's song");
        assert_eq!(page.get_active(), -1, "opening Lyrics mid-song must not pre-light active before rows exist");
        ctl.show_link_rest(Some(remote_view("phone-b", 15.0, 4)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        assert_eq!(page.get_active(), 0);

        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LYRICS-LATERS L2: while following the phone on Repeat One, the same song wrapping from near
    /// its end back to its start bumps `Lyrics.top_rev` so untimed lyrics return to the top;
    /// ordinary backward seeks and wraps without Repeat One do not.
    #[test]
    fn l2_remote_repeat_one_wrap_resets_untimed_lyrics_to_top() {
        use crate::subsonic::{Client, fake};
        use nexus_core::{link::{message::At, view::View}, nexus::{client::LineId, line::PlaceId}};

        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new("nexus-lyrics-l2-repeat")));
        let ctl = Controller::test_window(config::Paths::in_dir(&dir));
        let address = fake::server(move |path, _, stream| {
            if !path.contains("getLyricsBySongId") {
                return fake::ok(stream, "");
            }
            fake::ok(stream, r#""lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":"Untimed line 1"},{"value":"Untimed line 2"}]}]}"#)
        });
        ctl.set_test_client(Client::new(&address, "walker", "made-up"));

        let remote_view = |position: f64, repeat: u8, playing: bool, generation: u64| RemoteView {
            peer: LivePeer {
                line: LineId { account_generation: 1, line_generation: 1 },
                device: DeviceId::new(2).unwrap(),
                place: PlaceId::from_bytes([2; 16]),
            },
            against: Against { at: At { generation, minute: 0 }, queue_number: 1 },
            can_set_volume: true, stale: false, confirmed_playing: playing, pending: false,
            player: View {
                full: Full {
                    position,
                    repeat,
                    now: Some(Entry { id: "phone-u".into(), title: "Untimed".into(), artist: "Wren".into(), duration: 200, ..Entry::default() }),
                    ..Full::default()
                },
                playing, heard_ms: 0,
            },
        };

        let page = ctl.ui.global::<ui::Lyrics>();
        ctl.navigate(crate::controller::Route::Lyrics);
        ctl.set_link_steering(true);
        ctl.show_link_rest(Some(remote_view(195.0, 2, true, 1)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, false);
        events.rest(&ctl);
        assert!(!page.get_timed());
        let rev = page.get_top_rev();

        // Guard 1: seeking backward to the middle while Repeat One is on does not reset scroll.
        ctl.show_link_rest(Some(remote_view(40.0, 2, true, 2)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        assert_eq!(page.get_top_rev(), rev, "backward seek to middle must not bump top_rev");

        // Guard 2: seeking backward from the middle to near 0 s while Repeat One is on does not reset scroll.
        ctl.show_link_rest(Some(remote_view(120.0, 2, true, 3)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        ctl.show_link_rest(Some(remote_view(0.5, 2, true, 4)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        assert_eq!(page.get_top_rev(), rev, "seek from middle to start must not bump top_rev");

        // Guard 3: jumping from near end to start without Repeat One does not reset scroll.
        ctl.show_link_rest(Some(remote_view(198.0, 0, true, 5)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        ctl.show_link_rest(Some(remote_view(0.5, 0, true, 6)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        assert_eq!(page.get_top_rev(), rev, "jump without Repeat One must not bump top_rev");

        // L2: Repeat One wrap from near end (198 s) back to start (0.5 s) bumps top_rev once.
        ctl.show_link_rest(Some(remote_view(198.0, 2, true, 7)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        assert_eq!(page.get_top_rev(), rev);
        ctl.show_link_rest(Some(remote_view(0.5, 2, true, 8)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        let wrapped = page.get_top_rev();
        assert!(wrapped > rev, "Repeat One wrap on followed phone must bump top_rev for untimed lyrics");

        // Guard 4: next tick advancing forward from 0.5 s to 0.75 s does not double-bump.
        ctl.show_link_rest(Some(remote_view(0.5, 2, true, 8)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 250, true, true);
        assert_eq!(page.get_top_rev(), wrapped, "tick after wrap must not double-bump top_rev");

        // O10 S1: a slow line or 5 s routine look may first see the new round around 6 s.
        ctl.show_link_rest(Some(remote_view(198.0, 2, true, 9)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        assert_eq!(page.get_top_rev(), wrapped);
        ctl.show_link_rest(Some(remote_view(6.0, 2, true, 10)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, true);
        assert!(page.get_top_rev() > wrapped, "Repeat One wrap first seen at 6 s on a slow line must bump top_rev");

        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LYRICS-LATERS L3: when the PC has the phone's title (a words-only summary) without its song
    /// id, the Lyrics page shows "Looking for lyrics…" rather than "Play a song to see its lyrics",
    /// loads the real lyrics once the Full arrives, and still says "Play a song to see its lyrics"
    /// when the phone has no song at all.
    #[test]
    fn l3_title_without_song_id_while_following_says_looking_for_lyrics() {
        use crate::subsonic::{Client, fake};
        use nexus_core::{link::{message::At, view::View}, nexus::{client::LineId, line::PlaceId}};
        use slint::Model as _;

        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new("nexus-lyrics-l3-title")));
        let ctl = Controller::test_window(config::Paths::in_dir(&dir));
        let address = fake::server(move |path, _, stream| {
            if !path.contains("getLyricsBySongId") {
                return fake::ok(stream, "");
            }
            let body = if path.contains("id=phone-a") {
                r#""lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":"Phone A line 1"}]}]}"#
            } else if path.contains("id=phone-b") {
                r#""lyricsList":{"structuredLyrics":[{"synced":false,"line":[{"value":"Phone B line 1"}]}]}"#
            } else {
                ""
            };
            fake::ok(stream, body);
        });
        ctl.set_test_client(Client::new(&address, "walker", "made-up"));

        let peer = LivePeer {
            line: LineId { account_generation: 1, line_generation: 1 },
            device: DeviceId::new(2).unwrap(),
            place: PlaceId::from_bytes([2; 16]),
        };
        let remote_view = |now: Option<Entry>, generation: u64| RemoteView {
            peer,
            against: Against { at: At { generation, minute: 0 }, queue_number: 1 },
            can_set_volume: true, stale: false, confirmed_playing: now.is_some(), pending: false,
            player: View {
                full: Full { now, ..Full::default() },
                playing: true, heard_ms: 0,
            },
        };
        let entry = |id: &str| Entry { id: id.into(), title: id.into(), artist: "Wren".into(), duration: 200, ..Entry::default() };

        let page = ctl.ui.global::<ui::Lyrics>();
        let first_line = || page.get_lines().row_data(0).map(|row| row.text.to_string()).unwrap_or_default();

        // 1. Following `phone-a` with Lyrics open.
        ctl.navigate(crate::controller::Route::Lyrics);
        ctl.set_link_steering(true);
        ctl.show_link_rest(Some(remote_view(Some(entry("phone-a")), 1)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, false);
        events.rest(&ctl);
        assert_eq!(first_line(), "Phone A line 1");

        // 2. Phone switches songs and drops out > 5 s: PC has title "Phone B" via summary, no song id.
        let summary = SteeringSummary {
            peer,
            against: Against { at: At { generation: 2, minute: 0 }, queue_number: 1 },
            title: "Phone B".into(),
            artist: "Wren".into(),
            playing: true,
            entry: None,
        };
        ctl.show_link_rest(None, Some(summary), SummaryOverFull::Not, None, RemotePlayerFacts::default(), 6_000, true, true);
        assert_eq!(page.get_lines().row_count(), 0, "old song words must clear");
        assert_eq!(page.get_status().as_str(), "Looking for lyrics…", "a shown title without a song id must not say Play a song");
        assert_eq!(page.get_note().as_str(), "");

        // 3. Phone reconnects and Full arrives with `phone-b` id: real lyrics load.
        ctl.show_link_rest(Some(remote_view(Some(entry("phone-b")), 3)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 7_000, true, true);
        events.rest(&ctl);
        assert_eq!(first_line(), "Phone B line 1");

        // 4. Guard: phone clears its queue (no title, no song): says "Play a song to see its lyrics".
        ctl.show_link_rest(Some(remote_view(None, 4)), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 8_000, true, true);
        assert_eq!(page.get_lines().row_count(), 0);
        assert_eq!(page.get_status().as_str(), "Play a song to see its lyrics");

        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WIN-FOLLOWING-ARTIST-LINKS (fault 9): while the PC follows the phone, a song whose id is
    /// in the PC's library copy gets the same per-performer artist links, album link, and
    /// "Go to artist" menu entry as when the PC plays that song itself (bar, Now Playing, queue,
    /// summary window). A song not in the PC's library copy stays plain text with no server ask.
    #[test]
    fn followed_phone_song_uses_library_artist_links_and_keeps_unmatched_plain() {
        use crate::subsonic::{Client, Credit, fake};
        use nexus_core::{link::{message::At, view::View}, nexus::{client::LineId, line::PlaceId}};
        use slint::Model as _;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ClearLibrary;
        impl Drop for ClearLibrary {
            fn drop(&mut self) {
                crate::search::set_current(None);
            }
        }

        let events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new("nexus-following-artist-links")));
        let ctl = Controller::test_window(config::Paths::in_dir(&dir));
        let server_hits = std::sync::Arc::new(AtomicUsize::new(0));
        let hits = server_hits.clone();
        let address = fake::server(move |path, _, stream| {
            // Only count song lookups (opening an artist page or bar heart look is separate).
            if path.starts_with("/rest/getSong") {
                hits.fetch_add(1, Ordering::SeqCst);
            }
            fake::ok(stream, "");
        });
        ctl.set_test_client(Client::new(&address, "walker", "made-up"));

        let credit = |id: &str, name: &str| Credit { id: id.into(), name: name.into(), ..Default::default() };
        let single = Song {
            id: "s-one".into(),
            title: "Morning Pier".into(),
            artist: "Alder Reed".into(),
            artist_id: "alder".into(),
            artists: vec![credit("alder", "Alder Reed")],
            album: "Harbour".into(),
            album_id: "alb-harbour".into(),
            duration: 210,
            size: 100,
            ..Default::default()
        };
        let collab = Song {
            id: "s-multi".into(),
            title: "Pier Duet".into(),
            artist: "Alder Reed".into(),
            display_artist: "Alder Reed & Birch Vale feat. Cedar Moss".into(),
            artist_id: "alder".into(),
            artists: vec![
                credit("alder", "Alder Reed"),
                credit("birch", "Birch Vale"),
                credit("cedar", "Cedar Moss"),
            ],
            album: "Quayside".into(),
            album_id: "alb-quayside".into(),
            duration: 240,
            size: 100,
            ..Default::default()
        };
        let comp = Song {
            id: "s-comp".into(),
            title: "Shade".into(),
            artist: "Acacia".into(),
            artist_id: "various".into(),
            artists: vec![credit("acacia", "Acacia")],
            album_artists: vec![credit("various", "Various Artists")],
            album: "Sampler".into(),
            album_id: "alb-sampler".into(),
            duration: 180,
            size: 100,
            ..Default::default()
        };

        let _clear = ClearLibrary;
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
            songs: vec![single.clone(), collab.clone(), comp.clone()],
            ..Default::default()
        })));

        let peer = LivePeer {
            line: LineId { account_generation: 1, line_generation: 1 },
            device: DeviceId::new(2).unwrap(),
            place: PlaceId::from_bytes([2; 16]),
        };
        let remote_view = |now: Option<Entry>, queue: Vec<Entry>, generation: u64| RemoteView {
            peer,
            against: Against { at: At { generation, minute: 0 }, queue_number: 1 },
            can_set_volume: true, stale: false, confirmed_playing: now.is_some(), pending: false,
            player: View {
                full: Full { now, queue, ..Full::default() },
                playing: true, heard_ms: 0,
            },
        };
        let entry = |id: &str, title: &str, artist: &str, album: &str| Entry {
            id: id.into(), title: title.into(), artist: artist.into(), album: album.into(), duration: 200, ..Entry::default()
        };
        let artist_links_of = |track: &ui::Track| {
            let parts: Vec<(String, String, String, String)> = track
                .artists
                .iter()
                .map(|part| (part.before.to_string(), part.text.to_string(), part.id.to_string(), part.name.to_string()))
                .collect();
            (track.artist.to_string(), track.artist_id.to_string(), parts)
        };
        let go_artist_rows = |ctl: &Rc<Controller>| -> Vec<(String, String, bool)> {
            ctl.ui.global::<ui::Menu>().get_entries().iter()
                .filter(|entry| entry.id.starts_with("go-artist"))
                .map(|entry| (entry.id.to_string(), entry.label.to_string(), entry.submenu))
                .collect()
        };

        let player = ctl.ui.global::<ui::Player>();
        ctl.set_link_steering(true);

        // 1. Multi-performer song playing on phone + compilation and unmatched song in its queue.
        let e_multi = entry("s-multi", "Pier Duet", "Alder Reed & Birch Vale feat. Cedar Moss", "Quayside");
        let e_comp = entry("s-comp", "Shade", "Acacia", "Sampler");
        let e_unknown = entry("s-unknown", "Mystery", "Unknown Band", "Elsewhere");
        ctl.show_link_rest(
            Some(remote_view(Some(e_multi.clone()), vec![e_comp, e_unknown.clone()], 1)),
            None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, false,
        );
        assert_eq!(
            artist_links_of(&player.get_track()),
            artist_links_of(&ctl.track_row(&collab)),
            "followed multi-performer song must carry the same per-performer links as local play"
        );
        assert_eq!(player.get_track().album_id.as_str(), "alb-quayside");

        // Player bar right-click menu: one "Go to artist" submenu with all three performers.
        ctl.open_queue_menu(-1, 0.0, 0.0);
        assert_eq!(go_artist_rows(&ctl), vec![("go-artist".into(), "Go to artist".into(), true)]);
        let sub: Vec<(String, String)> = ctl.submenu_entries("go-artist").unwrap()
            .into_iter().map(|entry| (entry.id.to_string(), entry.label.to_string())).collect();
        assert_eq!(sub, vec![
            ("go-artist:alder".into(), "Alder Reed".into()),
            ("go-artist:birch".into(), "Birch Vale".into()),
            ("go-artist:cedar".into(), "Cedar Moss".into()),
        ]);

        // Queue rows: compilation song links to performer "acacia", unmatched song stays plain.
        let q0 = ctl.queue_model.row_data(0).expect("queue row 0");
        assert_eq!(artist_links_of(&q0), artist_links_of(&ctl.track_row(&comp)));
        let q1 = ctl.queue_model.row_data(1).expect("queue row 1");
        assert_eq!(q1.artist.as_str(), "Unknown Band");
        assert_eq!(q1.artist_id.as_str(), "");
        assert!(q1.artists.iter().all(|part| part.id.is_empty()), "unmatched queue song stays plain");

        // 2. Single-performer song playing on phone: same link as local play, direct "Go to artist".
        let e_one = entry("s-one", "Morning Pier", "Alder Reed", "Harbour");
        ctl.show_link_rest(
            Some(remote_view(Some(e_one), vec![], 2)),
            None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 1_000, true, true,
        );
        assert_eq!(artist_links_of(&player.get_track()), artist_links_of(&ctl.track_row(&single)));
        ctl.open_queue_menu(-1, 0.0, 0.0);
        assert_eq!(go_artist_rows(&ctl), vec![("go-artist".into(), "Go to artist".into(), false)]);
        ctl.menu_activated("go-artist");
        assert_eq!(ctl.current_route(), Some(crate::controller::Route::Artist("alder".into())));

        // 3. Summary-only window before Full arrives, when `facts.song` names a library song.
        let summary = SteeringSummary {
            peer,
            against: Against { at: At { generation: 3, minute: 0 }, queue_number: 1 },
            title: "Pier Duet".into(),
            artist: "Alder Reed & Birch Vale feat. Cedar Moss".into(),
            playing: true,
            entry: None,
        };
        let facts = RemotePlayerFacts { song: Some("s-multi".into()), ..RemotePlayerFacts::default() };
        ctl.show_link_rest(None, Some(summary), SummaryOverFull::Not, None, facts, 2_000, true, true);
        assert_eq!(artist_links_of(&player.get_track()), artist_links_of(&ctl.track_row(&collab)));

        // 4. Unmatched song playing on phone: stays plain text, no "Go to artist", no server ask.
        let hits_before = server_hits.load(Ordering::SeqCst);
        ctl.show_link_rest(
            Some(remote_view(Some(e_unknown), vec![], 4)),
            None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 3_000, true, true,
        );
        let plain = player.get_track();
        assert_eq!(plain.artist.as_str(), "Unknown Band");
        assert_eq!(plain.artist_id.as_str(), "");
        assert!(plain.artists.iter().all(|part| part.id.is_empty()), "unmatched song must stay plain text");
        ctl.open_queue_menu(-1, 0.0, 0.0);
        assert!(go_artist_rows(&ctl).is_empty(), "unmatched song has no Go to artist row");
        events.rest(&ctl);
        assert_eq!(server_hits.load(Ordering::SeqCst), hits_before, "unmatched song must not ask the server");

        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WIN-FOLLOWING-ARTIST-LINKS: if the PC starts following before its library copy loads,
    /// `refresh_link_tracks` fills in the artist links once the library copy arrives.
    #[test]
    fn followed_phone_artist_links_refresh_when_library_copy_loads() {
        use crate::subsonic::Credit;
        use nexus_core::{link::{message::At, view::View}, nexus::{client::LineId, line::PlaceId}};
        use slint::Model as _;

        struct ClearLibrary;
        impl Drop for ClearLibrary {
            fn drop(&mut self) {
                crate::search::set_current(None);
            }
        }

        let _events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new("nexus-following-artist-refresh")));
        let ctl = Controller::test_window(config::Paths::in_dir(&dir));
        let _clear = ClearLibrary;
        crate::search::set_current(None);

        let peer = LivePeer {
            line: LineId { account_generation: 1, line_generation: 1 },
            device: DeviceId::new(2).unwrap(),
            place: PlaceId::from_bytes([2; 16]),
        };
        let entry = Entry {
            id: "s-late".into(),
            title: "Pier Duet".into(),
            artist: "Alder Reed & Birch Vale".into(),
            album: "Quayside".into(),
            duration: 210,
            ..Entry::default()
        };
        let view = RemoteView {
            peer,
            against: Against { at: At { generation: 1, minute: 0 }, queue_number: 1 },
            can_set_volume: true, stale: false, confirmed_playing: true, pending: false,
            player: View {
                full: Full { now: Some(entry.clone()), queue: vec![entry], ..Full::default() },
                playing: true, heard_ms: 0,
            },
        };
        let player = ctl.ui.global::<ui::Player>();
        ctl.set_link_steering(true);
        ctl.show_link_rest(Some(view), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, false);
        assert_eq!(player.get_track().artist_id.as_str(), "", "no links before library copy loads");

        let credit = |id: &str, name: &str| Credit { id: id.into(), name: name.into(), ..Default::default() };
        let collab = Song {
            id: "s-late".into(),
            title: "Pier Duet".into(),
            artist: "Alder Reed".into(),
            display_artist: "Alder Reed & Birch Vale".into(),
            artist_id: "alder".into(),
            artists: vec![credit("alder", "Alder Reed"), credit("birch", "Birch Vale")],
            album: "Quayside".into(),
            album_id: "alb-quayside".into(),
            duration: 210,
            size: 100,
            ..Default::default()
        };
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
            songs: vec![collab.clone()],
            ..Default::default()
        })));
        ctl.refresh_link_tracks();

        let ids_of = |track: &ui::Track| -> Vec<String> {
            track.artists.iter().map(|part| part.id.to_string()).collect()
        };
        assert_eq!(ids_of(&player.get_track()), ids_of(&ctl.track_row(&collab)));
        assert_eq!(player.get_track().artist_id.as_str(), "alder");
        let q0 = ctl.queue_model.row_data(0).expect("queue row 0");
        assert_eq!(ids_of(&q0), ids_of(&ctl.track_row(&collab)));

        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WIN-FOLLOWING-ARTIST-LINKS (SHOULD): when the phone plays the same recording on another
    /// album (different song id matching by recording), performer links come from the library
    /// match and the album link is NOT taken from the other album (both when the wire entry names
    /// another album and when it leaves album blank, in Full, queue, menu, and summary).
    #[test]
    fn followed_phone_same_recording_other_album_keeps_performer_links_without_wrong_album() {
        use crate::subsonic::Credit;
        use nexus_core::{link::{message::At, view::View}, nexus::{client::LineId, line::PlaceId}};
        use slint::Model as _;

        struct ClearLibrary;
        impl Drop for ClearLibrary {
            fn drop(&mut self) {
                crate::search::set_current(None);
            }
        }

        let _events = crate::controller::test_loop::take();
        let dir = std::env::temp_dir().join(config::temp_for(std::path::Path::new("nexus-following-other-album")));
        let ctl = Controller::test_window(config::Paths::in_dir(&dir));
        let _clear = ClearLibrary;

        let credit = |id: &str, name: &str| Credit { id: id.into(), name: name.into(), ..Default::default() };
        let studio = Song {
            id: "song:recording:rec-1".into(),
            title: "Pier Duet".into(),
            artist: "Alder Reed".into(),
            display_artist: "Alder Reed & Birch Vale".into(),
            artist_id: "alder".into(),
            artists: vec![credit("alder", "Alder Reed"), credit("birch", "Birch Vale")],
            album: "First Light".into(),
            album_id: "alb-first".into(),
            duration: 210,
            size: 100,
            ..Default::default()
        };
        let extra = Song {
            id: "album-song:99:recording:rec-1".into(),
            album: "Bonus Disc".into(),
            album_id: "alb-bonus".into(),
            ..studio.clone()
        };
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
            songs: vec![extra, studio.clone()],
            ..Default::default()
        })));

        let peer = LivePeer {
            line: LineId { account_generation: 1, line_generation: 1 },
            device: DeviceId::new(2).unwrap(),
            place: PlaceId::from_bytes([2; 16]),
        };
        let other_album_now = Entry {
            id: "album-song:42:recording:rec-1".into(),
            title: "Pier Duet".into(),
            artist: "Alder Reed & Birch Vale".into(),
            album: "Greatest Hits".into(),
            duration: 210,
            ..Entry::default()
        };
        let other_album_blank = Entry {
            id: "album-song:42:recording:rec-1".into(),
            title: "Pier Duet".into(),
            artist: "Alder Reed & Birch Vale".into(),
            album: String::new(),
            duration: 210,
            ..Entry::default()
        };
        let view = RemoteView {
            peer,
            against: Against { at: At { generation: 1, minute: 0 }, queue_number: 1 },
            can_set_volume: true, stale: false, confirmed_playing: true, pending: false,
            player: View {
                full: Full { now: Some(other_album_now), queue: vec![other_album_blank], ..Full::default() },
                playing: true, heard_ms: 0,
            },
        };
        let links_of = |track: &ui::Track| {
            let parts: Vec<(String, String, String, String)> = track
                .artists
                .iter()
                .map(|part| (part.before.to_string(), part.text.to_string(), part.id.to_string(), part.name.to_string()))
                .collect();
            (track.artist.to_string(), track.artist_id.to_string(), parts)
        };
        let expected_links = links_of(&ctl.track_row(&studio));

        let player = ctl.ui.global::<ui::Player>();
        ctl.set_link_steering(true);
        ctl.show_link_rest(Some(view), None, SummaryOverFull::Not, None, RemotePlayerFacts::default(), 0, true, false);

        // 1. Now playing (other album named): right performer links, album link NOT taken from "First Light".
        let now = player.get_track();
        assert_eq!(links_of(&now), expected_links);
        assert_eq!(now.album.as_str(), "Greatest Hits");
        assert_eq!(now.album_id.as_str(), "", "album link must not be taken from the other album");

        // Right-click menu: "Go to artist" submenu present, "Go to album" absent.
        ctl.open_queue_menu(-1, 0.0, 0.0);
        let menu_ids: Vec<String> = ctl.ui.global::<ui::Menu>().get_entries().iter().map(|e| e.id.to_string()).collect();
        assert!(menu_ids.iter().any(|id| id == "go-artist"), "Go to artist must be offered");
        assert!(!menu_ids.iter().any(|id| id == "go-album"), "Go to album must not link to the other album");

        // 2. Queue row (same recording, blank album on wire): right performer links, NO album or album_id from other album.
        let q0 = ctl.queue_model.row_data(0).expect("queue row 0");
        assert_eq!(links_of(&q0), expected_links);
        assert_eq!(q0.album.as_str(), "", "blank album must not be filled from another album's copy");
        assert_eq!(q0.album_id.as_str(), "", "album link must not be taken from another album's copy");

        // 3. Summary window with the other-album id: right performer links, no album link from other album.
        let summary = SteeringSummary {
            peer,
            against: Against { at: At { generation: 2, minute: 0 }, queue_number: 1 },
            title: "Pier Duet".into(),
            artist: "Alder Reed & Birch Vale".into(),
            playing: true,
            entry: None,
        };
        let facts = RemotePlayerFacts { song: Some("album-song:42:recording:rec-1".into()), ..RemotePlayerFacts::default() };
        ctl.show_link_rest(None, Some(summary), SummaryOverFull::Not, None, facts, 1_000, true, true);
        let sum = player.get_track();
        assert_eq!(links_of(&sum), expected_links);
        assert_eq!(sum.album_id.as_str(), "", "summary must not take album link from another album");

        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// WIN-FOLLOWING-ARTIST-LINKS (SHOULD): one-pass `LibraryLookup::for_ids` agrees with
    /// `Index::song` on exact id, recording-id fallback tie-breaking, unknown id, and empty id.
    #[test]
    fn library_lookup_matches_index_song_by_id_and_recording() {
        let make = |id: &str| Song { id: id.into(), title: id.into(), ..Default::default() };
        let index = crate::search::Index::new(crate::search::Library {
            songs: vec![
                make("album-song:99:recording:rec-a"),
                make("song:recording:rec-a"),
                make("album-song:12:recording:rec-a"),
                make("album-song:20:recording:rec-b"),
                make("album-song:10:recording:rec-b"),
            ],
            ..Default::default()
        });
        let queries = [
            "album-song:12:recording:rec-a",
            "album-song:42:recording:rec-a",
            "song:recording:rec-b",
            "album-song:99:recording:rec-b",
            "song:recording:missing",
            "",
        ];
        let lookup = LibraryLookup::for_ids(&index, queries);
        for query in queries {
            let expected = (!query.is_empty()).then(|| index.song(query)).flatten().map(|s| s.id.as_str());
            let got = lookup.song(query).map(|s| s.id.as_str());
            assert_eq!(got, expected, "mismatch for {query:?}");
        }
        assert_eq!(lookup.song("album-song:42:recording:rec-a").map(|s| s.id.as_str()), Some("song:recording:rec-a"));
        assert_eq!(lookup.song("song:recording:rec-b").map(|s| s.id.as_str()), Some("album-song:10:recording:rec-b"));
    }
}

/// The music server asked whether it is there, for music offered or taken here
/// (`Controller::link_ask_music`): a PC that only follows plays nothing, and doesn't notice by
/// itself that the server has gone.
#[derive(Default)]
struct MusicAsk {
    out: Cell<bool>,
    /// The last one had no answer in time.
    no_answer: Cell<bool>,
    /// What came to nothing by that is being run (`Controller::link_no_answer`).
    refusing: Cell<bool>,
    /// What waits for the answer (`Controller::link_once_asked`).
    waits: RefCell<Vec<Box<dyn FnOnce(&Rc<Controller>)>>>,
    /// The press whose offer was on the screen when it was last asked for one.
    offered: Cell<Option<Nonce>>,
}

/// One-host mode's side of the player (design D2, 4.1 to 4.8; slice W20): what the player
/// did since the last turn, the stop that core ruled and the fence it leaves.
#[derive(Default)]
pub(crate) struct HostDrive {
    /// The player as the last turn left it.
    seen: Cell<Option<Seen>>,
    /// A person's press here on what plays, since the last turn: when it was made.
    pressed: Cell<Option<u64>>,
    /// The saved-queue writers' fence, in memory: the activation stopped by the word. (A save
    /// already on its way has its own permit, taken back by `fence_shared_queue_handoff`.)
    fence: Cell<Option<Act>>,
    /// The stop behind the fence was carried out and committed (else it is still due).
    fence_committed: Cell<bool>,
    /// The offer taken: the activation core made for it, while its music is on its way here.
    offer_start: Cell<Option<Act>>,
    /// The next press acts here, whatever is shown (the offer taken).
    here_once: Cell<bool>,
    stepping: Cell<bool>,
    /// The view last traced, for the walks' log.
    shown: RefCell<String>,
    /// The output as last sampled, for "sounding" (fresh output only).
    output: Cell<Option<Output>>,
    /// A quit or sign-out waiting for `leaving` to be written, and its timer.
    leaving: Cell<bool>,
    leave: RefCell<Option<Rc<slint::Timer>>>,
}

impl HostDrive {
    /// The account changed (sign-out, another account): one account's stop does not fence
    /// another's saves, and nothing of the old one's player turn carries over.
    fn account_changed(&self) {
        self.fence.set(None);
        self.fence_committed.set(false);
        self.player_discarded();
    }

    fn player_discarded(&self) {
        self.offer_start.set(None);
        self.pressed.set(None);
        self.seen.set(None);
        self.output.set(None);
    }

    /// A press was sent to the host: an offer still loading here is cancelled.
    fn sent_to_host(&self) {
        self.offer_start.set(None);
    }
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

const PLAY_HERE: &str = "Play on this computer";
const PLAY_THERE: &str = "Play on another device";

fn held_words(offline: bool) -> &'static str {
    if offline { "Offline mode. Play controls are on hold." }
    else { "Waiting for the host connection." }
}

fn host_press_name(press: Press) -> &'static str {
    match press {
        Press::Toggle => "Play/Pause",
        Press::Play(true) => "Play",
        Press::Play(false) => "Pause",
        Press::Next => "Next",
        Press::Previous => "Previous",
        Press::Seek(_) => "Seek",
        Press::Volume(_) => "Volume change",
        Press::Remove(_) => "Remove from queue",
        Press::Jump(_) => "Play queue entry",
        Press::Move(..) => "Move queue entry",
        Press::Clear(_) => "Clear queue",
        Press::Shuffle => "Shuffle",
        Press::Repeat => "Repeat",
    }
}

/// The signed-in account's generation, which a scoped notice must match to be shown.
fn link_generation() -> Option<u64> {
    #[cfg(test)]
    if let Some(generation) = TEST_GENERATION.with(Cell::get) {
        return Some(generation);
    }
    crate::nexus::link_account().map(|(scope, _)| scope.generation)
}

#[cfg(test)]
thread_local! {
    /// A test's signed-in account generation (a test window has no session).
    static TEST_GENERATION: Cell<Option<u64>> = const { Cell::new(None) };
}

/// When Connect's host view is next to be looked at again: the held view's end, a bounded
/// take's turn, a press waiting. (F16 M3: none of these is owed again and again at the same
/// moment while no line is open.)
fn host_view_deadline(device: &LiveDevice, now_ms: u64) -> Option<u64> {
    device.host_rule().and_then(HostRule::held_view_deadline).into_iter()
        .chain(device.bounded_take_deadline())
        .chain(device.press_waiting_deadline_ms(now_ms)).min()
}

/// PH1, the double press: how long after Connect's rows trade places a press on them does
/// nothing. A take or a hand-over swaps "This computer" and the other device's row, so the
/// second press of a double-click lands on the other row and undoes the first. Windows counts
/// two presses as a double-click when they come within its double-click time, 500 ms unless
/// changed; the rows move after the first press, so 500 ms from the move covers the second
/// press of any double-click at the default. A deliberate press comes after the person has
/// seen the rows move, well after that.
const CONNECT_SETTLE_MS: u64 = 500;

/// PH1, the double press: Connect's rows as last painted, and when they last traded places.
#[derive(Default)]
struct ConnectSettle {
    order: Option<Vec<Option<u64>>>,
    moved_at: Option<u64>,
}

impl ConnectSettle {
    /// The rows as painted now, in their order (None: this computer). The first paint is not
    /// a move.
    fn painted(&mut self, order: Vec<Option<u64>>, now_ms: u64) {
        if self.order.as_ref().is_some_and(|before| *before != order) {
            self.moved_at = Some(now_ms);
        }
        self.order = Some(order);
    }

    /// Whether a press on Connect's rows now does nothing: a take or a hand-over is under way,
    /// or the rows traded places less than a moment ago. A clock gone back holds nothing.
    fn waits(&self, now_ms: u64, under_way: bool) -> bool {
        under_way || self.moved_at.is_some_and(|at| now_ms >= at && now_ms - at < CONNECT_SETTLE_MS)
    }
}

#[derive(Default)]
struct HostPresses {
    pending: HashMap<Nonce, (&'static str, Option<String>)>,
}

impl HostPresses {
    fn receipts(&mut self, effects: &[LiveEffect]) {
        for effect in effects {
            match PressResult::from_effect(effect) {
                Some(PressResult::CarriedOut { id, .. } | PressResult::ReadAnswered { id }
                    | PressResult::NotDelivered { id } | PressResult::Unknown { id }) => {
                    self.pending.remove(&id.nonce);
                }
                Some(PressResult::Refused { nonce, reason: PressFailure::Remote(_), .. }) => {
                    self.pending.remove(&nonce);
                }
                _ => {}
            }
        }
    }

    fn settle(&mut self, outgoing: Vec<LiveEffect>) -> Vec<String> {
        let mut words = Vec::new();
        for outcome in outgoing {
            match PressResult::from_effect(&outcome) {
                Some(PressResult::Refused { nonce, reason: PressFailure::BeforeSend(reason), announced, .. }) => {
                    if let Some((name, target)) = self.pending.remove(&nonce) && !announced {
                        let why = match reason {
                            PressRefusalReason::SelectionChanged => "The host or its connection changed.",
                            PressRefusalReason::Expired => "The request timed out.",
                            PressRefusalReason::ViewUnavailable => "The player information wasn’t available.",
                            _ => "",
                        };
                        let to = target.map_or_else(String::new, |target| format!(" to {target}"));
                        words.push(if why.is_empty() { format!("{name} wasn’t sent{to}. Check Connect and try again.") }
                            else { format!("{name} wasn’t sent{to}. {why} Check Connect and try again.") });
                    }
                }
                Some(PressResult::RoutedHere { nonce } | PressResult::Replaced { nonce }) => { self.pending.remove(&nonce); }
                Some(PressResult::NotDelivered { id }) => {
                    if let Some((name, _)) = self.pending.remove(&id.nonce) {
                        words.push(format!("{name} wasn’t delivered."));
                    }
                }
                Some(PressResult::Unknown { id }) => {
                    if let Some((name, _)) = self.pending.remove(&id.nonce) {
                        words.push(format!("{name} couldn’t be confirmed."));
                    }
                }
                Some(PressResult::OutcomesLost) => {
                    words.extend(self.pending.drain().map(|(_, (name, _))| format!("{name} couldn’t be confirmed.")));
                }
                _ => {}
            }
        }
        words
    }
}

fn followed_summary(shown: Option<Shown>, current: Option<SteeringSummary>,
    previous: Option<&SteeringSummary>, fresh_full: bool) -> Option<SteeringSummary>
{
    match shown? {
        Shown::There { .. } if current.is_some() || fresh_full => current,
        Shown::There { device, .. } | Shown::Held { device } => previous
            .filter(|summary| summary.peer.device == device)
            .map(|summary| SteeringSummary { playing: false, ..summary.clone() }),
        Shown::Here | Shown::Nobody => None,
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

/// Quit or sign-out waits for `leaving` only on a line that has had Ready and is live: one
/// still opening, or down, has nothing to say it on.
fn leave_waits(open: bool, live: bool) -> bool {
    open && live
}

/// The longest quit or sign-out waits for `leaving` to be written and the line closed: the
/// line's own bound on a report's write (C21), and well inside Windows' time at session end.
pub(crate) const LEAVE_MS: u64 = 2_000;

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
            // Another track the player means (the run-on into the next song, a crossfade):
            // output that was moving a moment ago carries on moving; else wait to see it move.
            _ => Output { token, at, moved_ms: last.and_then(|last| last.moved_ms).filter(|moved| now_ms.saturating_sub(*moved) <= FRESH_MS) },
        }),
        Some(_) => None,
    };
    let sounding = next.and_then(|output| output.moved_ms).is_some_and(|moved| now_ms.saturating_sub(moved) <= FRESH_MS);
    (sounding, next)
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
        let device = self.link.device.as_ref()?;
        device.advance_host_view(crate::nexus::link_now_ms());
        device.borrow().host_route(pressed)
    }

    /// Where a press here goes in one-host mode, by core's route alone.
    fn link_host_goes(&self, pressed: Pressed) -> Goes {
        goes(self.link_host_route(pressed))
    }

    #[cfg(any(windows, test))]
    pub(crate) fn link_tray_playing(&self) -> Option<bool> {
        self.link.tray_playing.get()
    }

    fn link_arm_host_view(self: &Rc<Self>, deadline: Option<u64>, now_ms: u64) {
        if self.link.host_view_wake.replace(deadline) == deadline {
            return;
        }
        self.link.host_view_timer.stop();
        if let Some(at) = deadline {
            let weak = Rc::downgrade(self);
            crate::nexus::trace(format_args!("linking: host view wake armed in {} ms", at.saturating_sub(now_ms).max(1)));
            self.link.host_view_timer.start(slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(at.saturating_sub(now_ms).max(1)), move || {
                    if let Some(ctl) = weak.upgrade() {
                        ctl.link.host_view_wake.set(None);
                        if !one_host() {
                            ctl.show_link();
                            return;
                        }
                        ctl.link_turn(|device, turn| {
                            if device.bounded_take_deadline().is_some_and(|at| at <= turn.now_ms) {
                                device.poll(nonce(), turn)
                            } else {
                                Vec::new()
                            }
                        });
                    }
                });
        }
    }

    /// Every press notice arrives here. F16 second closing round (M2, M4): core's `KeptNotice`
    /// decides whether it shows now (alone, or after those that waited) or waits behind a
    /// notice kept until read; nothing is dropped. (Decided here, where the app's own words
    /// arrive too, not only core's batch.)
    fn link_press_notice(self: &Rc<Self>, said: &Said) {
        let show = self.link.kept.borrow_mut().arrive(said, crate::nexus::link_now_ms());
        match show {
            Some(show) => self.show_press_notice(&show),
            None => crate::nexus::trace(format_args!("linking: notice waits behind the kept one")),
        }
    }

    /// Shows a press notice as the toast, whether Connect is open or not: Connect draws no
    /// notice of its own (C56). One kept until read (a reason, or more behind it: K1) has no
    /// timer, every word, and "OK". While "Queue cleared · Undo" shows, it waits for that toast
    /// to end (K4): a kept one is in `kept` already; a plain one is held here.
    fn show_press_notice(self: &Rc<Self>, said: &Said) {
        if self.queue_undo_showing() {
            if !said.kept_until_read() {
                self.link.after_undo.replace(Some(said.words.clone()));
            }
            return;
        }
        self.hide_press_notice();
        self.toast_link_outcome(&said.words, said.kept_until_read());
    }

    /// Whether the toast shows the notice kept until read.
    pub(crate) fn link_toast_kept(&self) -> bool {
        let toast = self.ui.global::<ui::Toast>();
        toast.get_visible() && toast.get_link_outcome() && self.link.toast_kept.get()
    }

    /// "OK" on the kept notice's toast: read.
    pub(crate) fn link_toast_read(self: &Rc<Self>) {
        crate::nexus::trace(format_args!("linking: kept notice read (OK)"));
        self.hide_press_notice();
        self.link_kept_read();
    }

    /// The kept notice was read: what waited behind it is shown now, as one.
    fn link_kept_read(self: &Rc<Self>) {
        let next = self.link.kept.borrow_mut().read(crate::nexus::link_now_ms());
        if let Some(next) = next {
            self.show_press_notice(&next);
        }
    }

    /// This computer's player started (F16 M6, the player's own start): a kept take's end
    /// ("nothing was moved") is no longer true and goes; what waited is shown.
    fn link_plays_here(self: &Rc<Self>) {
        let ended = self.link.kept.borrow_mut().plays_here(crate::nexus::link_now_ms());
        if let Some(next) = ended {
            crate::nexus::trace(format_args!("linking: kept take end gone (this computer plays)"));
            self.hide_press_notice();
            if let Some(next) = next {
                self.show_press_notice(&next);
            }
        }
    }

    /// After an app toast (a plain note, "Queue cleared"): the kept notice is shown again; an
    /// app toast never loses it. Else a plain link notice that waited for "Undo" to end (K4).
    pub(crate) fn link_reshow_kept(&self) {
        if self.ui.global::<ui::Toast>().get_visible() {
            return;
        }
        let kept = self.link.kept.borrow().kept().cloned();
        let waited = self.link.after_undo.take();
        if let Some(kept) = kept {
            self.toast_link_outcome(&kept.words, true);
        } else if let Some(words) = waited {
            self.toast_link_outcome(&words, false);
        }
    }

    fn say_host_press(self: &Rc<Self>, words: String) {
        self.link_press_notice(&Said::plain(&words));
    }

    pub(crate) fn host_press_toast(&self) -> slint::SharedString {
        let toast = self.ui.global::<ui::Toast>();
        if toast.get_visible() && toast.get_link_outcome() { toast.get_text() } else { "".into() }
    }

    /// A press: the notice about the last press goes. A kept one has been read by it (F16
    /// M2), once however many paths the press takes; what waited behind it is shown.
    fn clear_host_press_notice(self: &Rc<Self>) {
        if self.link.press_read.replace(true) {
            return;
        }
        // Once the press has been handled: what waited, if the press said nothing (S2).
        post(|ctl| {
            ctl.link.press_read.set(false);
            let next = ctl.link.kept.borrow_mut().flush(crate::nexus::link_now_ms());
            if let Some(next) = next {
                ctl.show_press_notice(&next);
            }
        });
        if self.link.kept.borrow().kept().is_some() {
            crate::nexus::trace(format_args!("linking: kept notice read (a press)"));
        }
        self.hide_press_notice();
        // (A plain notice held behind "Undo" was about an earlier press: it goes too.)
        self.link.after_undo.take();
        // (What waited is held for this press's outcome, which is shown first: S2.)
        self.link.kept.borrow_mut().read_by_press();
    }

    fn hide_press_notice(&self) {
        let toast = self.ui.global::<ui::Toast>();
        if toast.get_link_outcome() {
            toast.set_link_outcome(false);
            toast.set_visible(false);
            toast.set_text("".into());
            self.sync_mini_link();
        }
    }

    /// Something other than a seek was pressed here: a seek's place no longer stands (core's
    /// `WindowClock`).
    fn link_clock_pressed(&self) {
        self.link.window_clock.borrow_mut().pressed();
    }

    /// What came of presses, for a seek asked here (core's `WindowClock`), against the player's
    /// version painted now.
    fn link_clock_settled(&self, effects: &[LiveEffect]) {
        let painted = self.link.shown_summary.borrow().as_ref().map(|summary| summary.against)
            .or_else(|| self.link.shown.borrow().as_ref().map(|view| view.against));
        let mut clock = self.link.window_clock.borrow_mut();
        for result in effects.iter().filter_map(PressResult::from_effect) {
            clock.settled(&result, painted);
        }
    }

    fn link_show_press_outcomes(self: &Rc<Self>) {
        let Some(device) = &self.link.device else { return };
        let outcomes = std::mem::take(&mut *device.outcomes.borrow_mut());
        self.link_clock_settled(&outcomes);
        let messages = self.link.host_presses.borrow_mut().settle(outcomes);
        if !messages.is_empty() {
            self.say_host_press(messages.join(" "));
        }
    }

    fn link_user_host_press(self: &Rc<Self>, name: &'static str,
        action: impl FnOnce(&mut LiveDevice, &mut LiveTurn<'_>, Nonce) -> Vec<LiveEffect>)
    {
        self.clear_host_press_notice();
        // Any press here ends a seek's place on the clock; a seek records its own after this.
        self.link_clock_pressed();
        let Some(nonce) = nonce() else { return self.say_host_press(words::no_random(Here::Pc)) };
        self.link_turn(|device, turn| {
            self.link.host_presses.borrow_mut().pending.insert(nonce, (name, device.steering().map(str::to_owned)));
            action(device, turn, nonce)
        });
    }

    /// A press on a Connect row (`Linked.pick`), unless the rows are settling.
    fn link_connect_pick(self: &Rc<Self>, place: &str) {
        if !self.link_connect_waits() {
            self.link_choose(place, false);
        }
    }

    /// A press on "This computer" in Connect (`Linked.pick-here`), unless the rows are settling.
    fn link_connect_pick_here(self: &Rc<Self>) {
        if !self.link_connect_waits() {
            self.link_host_pick_here();
        }
    }

    /// PH1, the double press: a press on Connect's rows does nothing while a take or a
    /// hand-over is under way (core's: the take, or a row's move until the word names it, it is
    /// refused or lost, or its time runs out), or for a moment after the rows traded places.
    fn link_connect_waits(&self) -> bool {
        let now_ms = crate::nexus::link_now_ms();
        let under_way = self.link.device.as_ref().and_then(|device| device.try_borrow().ok()).is_some_and(|device| {
            device.take_under_way() || device.host_view(now_ms, &authorized).is_some_and(|view|
                view.playing_on.iter().chain(&view.play_on).chain(&view.not_here).any(|row| row.moving))
        });
        let waits = self.link.connect_settle.borrow().waits(now_ms, under_way);
        if waits {
            crate::nexus::trace(format_args!("one-host: a Connect press while a move is under way or the rows settle: nothing done"));
        }
        waits
    }

    fn link_host_pick_here(self: &Rc<Self>) {
        // (The next press on "This computer" reads a kept notice: F16 M2. In one-host mode
        // every note is a press notice, so this takes any other away too.)
        self.clear_host_press_notice();
        self.link_ask_music();
        match self.link_host_goes(Pressed::Transport) {
            Goes::Host => self.link_user_host_press(PLAY_HERE, |device, turn, nonce|
                device.play_here_with_bounded_wait(nonce, turn)),
            Goes::Nowhere => self.link_host_blocked(PLAY_HERE),
            // PH1: nobody is the host, and core offers music left here: taken as a host's is.
            Goes::Here if self.link_left_music() => self.link_user_host_press(PLAY_HERE, |device, turn, nonce|
                device.play_here_with_bounded_wait(nonce, turn)),
            Goes::Here => self.say_host_press(format!("{PLAY_HERE} wasn’t sent. No other host was available here.")),
        }
    }

    /// PH1: core offers music left here to take (nobody is the host).
    fn link_left_music(&self) -> bool {
        self.link.device.as_ref().and_then(|device| device.try_borrow().ok()
            .and_then(|device| device.host_view(crate::nexus::link_now_ms(), &authorized)))
            .is_some_and(|view| view.left.is_some())
    }

    fn link_host_blocked(self: &Rc<Self>, name: &str) {
        let reason = if self.is_offline() { "Offline mode was on." } else { "The host connection was unavailable." };
        self.say_host_press(format!("{name} wasn’t sent. {reason}"));
    }

    /// The judged route chooses the player. The full command evidence in core chooses
    /// what to send, even while the bar has a newer Brief.
    fn link_host_press(self: &Rc<Self>, press: Press, slider: bool) -> bool {
        self.clear_host_press_notice();
        match self.link_host_goes(Pressed::Transport) {
            Goes::Here => {
                let requires_track = matches!(press, Press::Toggle | Press::Play(_) | Press::Next | Press::Previous | Press::Seek(_));
                if requires_track && self.ways.whose().is_none() && self.playback.borrow().current().is_none() {
                    self.say_host_press(format!("{} wasn’t applied. This computer has no song selected.", host_press_name(press)));
                    return true;
                }
                false
            }
            Goes::Nowhere => {
                let name = if matches!(press, Press::Toggle) {
                    if self.ui.global::<ui::Player>().get_playing() { "Pause" } else { "Play" }
                } else {
                    host_press_name(press)
                };
                self.link_host_blocked(name);
                true
            }
            Goes::Host => {
                self.link.host.sent_to_host();
                let view = self.link.shown.borrow().clone();
                self.link_press_view_from(view.as_ref(), press, slider);
                true
            }
        }
    }

    /// A tapped song, album or list goes to the host or starts here under the held-view rule.
    fn link_host_play(self: &Rc<Self>, songs: &[Song], start: usize, context: &str, list: Option<SourceList>) -> bool {
        self.link_host_starts(songs, |ids, device, turn, nonce| device.play_from(ids, start, context, list, nonce, turn))
    }

    fn link_host_starts(self: &Rc<Self>, songs: &[Song],
        starts: impl FnOnce(&[String], &mut LiveDevice, &mut LiveTurn<'_>, Nonce) -> Option<Vec<LiveEffect>>) -> bool
    {
        self.clear_host_press_notice();
        if self.link_host_goes(Pressed::Song) != Goes::Host {
            return false;
        }
        self.link.host.sent_to_host();
        let ids: Vec<_> = songs.iter().map(|song| song.id.clone()).collect();
        self.link_user_host_press("Play song", |device, turn, nonce| starts(&ids, device, turn, nonce)
            .unwrap_or_else(|| vec![LiveEffect::Say(words::NOT_HERE.into())]));
        true
    }

    /// The same for a list's Play button: the list was asked for, not a song of it.
    fn link_host_play_list(self: &Rc<Self>, songs: &[Song], start: usize, context: &str, list: Option<SourceList>) -> bool {
        self.link_host_starts(songs, |ids, device, turn, nonce| device.play_list(ids, start, context, list, nonce, turn))
    }

    fn link_host_add(self: &Rc<Self>, songs: &[Song], next: bool) -> bool {
        match self.link_host_goes(Pressed::Transport) {
            Goes::Here => false,
            Goes::Nowhere => {
                self.link_host_blocked("Add to queue");
                true
            }
            Goes::Host => {
                let ids: Vec<_> = songs.iter().map(|song| song.id.clone()).collect();
                self.link_user_host_press("Add to queue", |device, turn, nonce|
                    device.add(&ids, next, nonce, turn).unwrap_or_else(|| vec![LiveEffect::Say(words::NOT_HERE.into())]));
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
        // A press: it reads a kept notice as every other press does (F16 M6).
        self.clear_host_press_notice();
        if !one_host() {
            return;
        }
        // Core takes the offer showing now, once, and makes the deliberate start; it hands back
        // what was tapped, or nothing for this computer's own player.
        let now_ms = crate::nexus::link_now_ms();
        let taken = self.link.device.as_ref().and_then(|device| device.borrow_mut().host_take_offer(now_ms));
        let Some(taken) = taken else { return self.show_link() };
        crate::nexus::trace(format_args!("one-host: offer taken as {}", taken.act.get()));
        self.link.host.offer_start.set(Some(taken.act));
        match taken.play {
            Some(play) => self.link_offer_play(taken.act, play),
            None if self.playback.borrow().current().is_none() => self.link_offer_empty(),
            None => {
                self.link.host.here_once.set(true);
                self.set_playing_here(true);
                self.link.host.here_once.set(false);
            }
        }
        self.link_host_step();
    }

    /// "Play on this computer" is on the screen: the music server is asked once for each press it
    /// is offered for, so that its answer is here by the time it is taken.
    fn link_offer_drawn(self: &Rc<Self>) {
        if self.ui.global::<ui::Linked>().get_offer().is_empty() {
            return;
        }
        let press = self.link.device.as_ref().and_then(|device| device.try_borrow().ok().and_then(|device| device.host_trouble_press()));
        if press.is_some() && self.link.music_ask.offered.replace(press) != press {
            self.link_ask_music();
        }
    }

    /// Nothing to play here for the offer.
    fn link_offer_empty(self: &Rc<Self>) {
        self.link_offer_ends(words::nothing_to_play_on("this computer"));
    }

    /// Nothing starts for the offer, and the start core made is dropped. Why not.
    fn link_offer_ends(self: &Rc<Self>, why: String) {
        if let Some(device) = &self.link.device {
            device.borrow_mut().host_ended();
        }
        self.link.host.offer_start.set(None);
        self.toast_note(why);
    }

    /// What was tapped, played here for the offer: the songs found as a command's are, then
    /// loaded and started as an adopt is.
    fn link_offer_play(self: &Rc<Self>, act: Act, play: OfferPlay) {
        // (Asked as the offer appeared. With no answer then, it is asked again.)
        if self.link.music_ask.no_answer.get() {
            self.link_ask_music();
        }
        let index = crate::search::current();
        let client = self.client();
        self.api_pool.spawn(move || {
            // The tapped song first, then those after it, then those before it.
            let (before, on) = play.songs.split_at(play.index.min(play.songs.len()));
            let found = found_songs(index.as_ref(), client, &[on, before].concat(), true, || true);
            post(move |ctl| {
                // It starts once the server has said whether it is there, unless its song is here.
                // (Of a list that was asked for, the first song known here is the one to begin.)
                let (before, on) = play.songs.split_at(play.index.min(play.songs.len()));
                let first = if play.any_start {
                    on.iter().chain(before).find_map(|id| found.get(id))
                } else {
                    on.first().and_then(|id| found.get(id))
                };
                let needs_it = first.is_some_and(|song| !ctl.plays_offline(song));
                let start = move |ctl: &Rc<Controller>| ctl.link_offer_start(act, &play, &found);
                if needs_it { ctl.link_once_asked(start) } else { start(ctl) }
            });
        });
    }

    fn link_offer_start(self: &Rc<Self>, act: Act, play: &OfferPlay, found: &HashMap<String, Song>) {
        // Only while that start is still the one here.
        if self.link.host.offer_start.get() != Some(act) {
            return;
        }
        // Play on a list: where the song it names can't play here now, the next one that can
        // begins, else the first that can, as for this PC's own Play button. A server that gave no
        // answer is not waited for. With none that can it ends below, for the song it names.
        let no_server = self.is_offline() || self.link_no_answer();
        let begun = play.begun_where(|id| found.get(id).is_some_and(|song| !no_server || self.plays_offline(song)));
        let play = begun.as_ref().unwrap_or(play);
        let songs: Vec<Song> = play.songs.iter().filter_map(|id| found.get(id).cloned()).collect();
        // Otherwise the song that was tapped, or none: never another of its list.
        let Some(begin) = play.songs.get(play.index)
            .filter(|id| found.contains_key(*id))
            .map(|_| play.songs[..play.index].iter().filter(|id| found.contains_key(*id)).count())
        else {
            self.link_offer_ends(words::outcome(Outcome::Refused(Why::Cannot), "This computer"));
            return self.link_host_step();
        };
        // As a song pressed here: with no server one that isn't here can't play. Nothing is
        // touched, and the start is over.
        if songs.get(begin).is_some_and(|song| self.cant_play_offline(song)) {
            self.link_offer_ends(crate::playback::NOT_WHILE_OFFLINE.into());
            self.link_ask_music();
            return self.link_host_step();
        }
        // Nor for a server that gave no answer: it may only be slow, and that isn't said to be offline.
        if self.link_no_answer() && songs.get(begin).is_some_and(|song| !self.plays_offline(song)) {
            self.link_offer_ends(words::outcome(Outcome::Refused(Why::Cannot), "This computer"));
            return self.link_host_step();
        }
        // The songs queued by hand are counted in the list as it was sent: one that wasn't
        // found must not hand its mark to the song after it.
        let queued = play.songs.iter().skip(play.index + 1).take(play.queued)
            .filter(|id| found.contains_key(*id)).count();
        self.link.host.here_once.set(true);
        self.link_adopt(songs, begin, queued, play.position, &play.context, true, None);
        self.link.host.here_once.set(false);
        self.link_host_step();
    }

    /// The queue was discarded on this window turn. Its start belongs to that queue,
    /// even if the account change has already cleared the last player observation.
    pub(crate) fn link_host_player_discarded(&self) {
        if let Some(device) = &self.link.device && device.follows {
            self.link.host.player_discarded();
            device.borrow_mut().host_ended();
        }
    }

    /// Windows ending the session (C57-2), in two halves so that what is local is saved
    /// between them: core's `leaving` state goes to the line, which writes it, bounded, and
    /// closes. True when it is worth waiting for that (`link_host_leave_wait`). Nothing to wait
    /// for with no line (Offline, signed out, switch off). Safe twice.
    #[cfg_attr(not(windows), allow(dead_code))] // Windows session end only.
    pub(crate) fn link_host_leave_word(self: &Rc<Self>) -> bool {
        self.guest_goes();
        crate::jam::happened(JamEvent::Quit);
        self.link_host_leave_start()
    }

    /// Waits for the line to close after the word, at most [`LEAVE_MS`]; ends as soon as it
    /// has. Nothing when there was nothing to wait for.
    #[cfg_attr(not(windows), allow(dead_code))] // Windows session end only.
    pub(crate) fn link_host_leave_wait(&self, waits: bool) {
        if !waits {
            return;
        }
        let until = crate::nexus::link_now_ms().saturating_add(LEAVE_MS);
        while crate::nexus::link_line_open() && crate::nexus::link_now_ms() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        crate::nexus::trace(format_args!("one-host: left, line open {}", crate::nexus::link_line_open()));
    }

    /// Hands core's `leaving` state to the line; true when it is worth waiting for the line to
    /// write it and close (a live line).
    fn link_host_leave_start(&self) -> bool {
        if !one_host() {
            return false;
        }
        let Some(report) = self.link.device.as_ref().and_then(|device| device.try_borrow_mut().ok()?.host_leave()) else { return false };
        let waits = leave_waits(crate::nexus::link_line_open(), crate::nexus::link_line_live());
        crate::nexus::trace(format_args!("one-host: leaving {report:?}, waits {waits}"));
        crate::nexus::link_host_report(report);
        waits
    }

    /// Quit or sign-out without holding the window: `leaving` goes to the line, the windows
    /// are hidden for a quit, and `then` runs once the line has closed, or after [`LEAVE_MS`].
    /// Off, or with no live line: `then` at once. Asked again while one is under way: nothing.
    pub(crate) fn link_host_leave_then(self: &Rc<Self>, hide_windows: bool, then: impl FnOnce(&Rc<Controller>) + 'static) {
        if hide_windows {
            self.guest_goes();
        }
        if !one_host() {
            return then(self);
        }
        if self.link.host.leaving.get() {
            return;
        }
        // Before the line is told that this computer leaves, which closes it.
        crate::jam::happened(if hide_windows { JamEvent::Quit } else { JamEvent::SignedOut });
        if !self.link_host_leave_start() {
            return then(self);
        }
        if hide_windows {
            let _ = self.ui.hide();
            if let Some(mini) = self.mini.borrow().as_ref() {
                let _ = mini.hide();
            }
        }
        let until = crate::nexus::link_now_ms().saturating_add(LEAVE_MS);
        self.link.host.leaving.set(true);
        let then = Cell::new(Some(then));
        let timer = Rc::new(slint::Timer::default());
        let me = Rc::downgrade(&timer);
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(10), move || {
            if crate::nexus::link_line_open() && crate::nexus::link_now_ms() < until {
                return;
            }
            if let Some(timer) = me.upgrade() {
                timer.stop();
            }
            if let Some(then) = then.take() {
                crate::nexus::trace(format_args!("one-host: left, line open {}", crate::nexus::link_line_open()));
                crate::controller::with(|ctl| {
                    ctl.link.host.leaving.set(false);
                    then(ctl);
                });
            }
        });
        // Kept (stopped once done); replaced, outside its own call, by the next leave.
        *self.link.host.leave.borrow_mut() = Some(timer);
    }

    /// The line client's status, for Settings' line in one-host mode (`HostView.settings`).
    pub(crate) fn link_host_line_status(self: &Rc<Self>, status: nexus_core::nexus::client::LineStatus) {
        LINE_STATUS.set(Some(status));
        if !one_host() {
            return;
        }
        if let Some(device) = &self.link.device
            && let Ok(mut device) = device.try_borrow_mut()
        {
            host_status(&mut device, status);
        }
        self.show_link();
    }

    /// The saved-queue writer may not save or resume: this computer's activation was
    /// stopped by the word and nothing newer was pressed here (the lead's ruling, 2).
    pub(crate) fn link_host_fenced(&self) -> bool {
        one_host() && self.link.host.fence.get().is_some()
    }

    fn link_host_fence(&self, act: Option<Act>) {
        let lifted = act.is_none() && self.link.host.fence.get().is_some();
        self.link.host.fence.set(act);
        if lifted {
            // The shared saves stopped at the fence start again (round-2 review LATER 4).
            post(|ctl| ctl.resume_shared_queue_if_running());
        }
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
            self.link_show_press_outcomes();
            self.link_host_step();
            // A word that shows a host (again) owes it a full look: sent now and painted, not
            // on the next player tick (W32).
            self.link_turn(due_looks);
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
                self.host_observe(device, turn);
                device.host_tick(turn.now_ms);
                self.host_stop(device, turn, &mut out);
                (out, device.host_report(turn.now_ms))
            });
            if let Some((effects, report)) = effects {
                // The explicit leave already went to its session in link_host_leave_start.
                // The player can still report leaving until it receives the next Ready.
                if let Some(report) = report.filter(|report| !report.leaving) {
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
    fn host_observe(&self, device: &mut LiveDevice, turn: &mut LiveTurn<'_>) {
        let host = &self.link.host;
        let facts = turn.player.facts();
        let now = Seen {
            playing: facts.playing, queue: facts.queue_number, has: turn.player.has_song(),
            act: device.host_rule().and_then(HostRule::act),
        };
        // With no turn before, the player is taken as having been quiet: a press already
        // under way is a start.
        let seen = host.seen.get().unwrap_or(Seen { playing: false, act: None, ..now });
        let pressed = host.pressed.take();
        let (playing, tokens, sample) = self.link_output();
        let (sounding, output) = fresh_output(host.output.get(), playing, tokens, sample, turn.now_ms);
        host.output.set(output);
        // A stop core has asked for and the player has not carried out keeps its activation
        // (core holds it until `host_stopped`): its sound is told as it is.
        let what = observed(seen, now, pressed, sounding, turn.now_ms);
        // F16 M6: this computer's player started (sound wanted, from quiet or on a new queue),
        // whoever started it; a kept "nothing was moved" goes, after this turn.
        if now.playing && (!seen.playing || now.queue != seen.queue) {
            post(|ctl| ctl.link_plays_here());
        }
        // The offer taken: core made that start; its music arriving here is not another one.
        let offered = host.offer_start.get().is_some_and(|act| now.act == Some(act));
        if let Some(pressed_ms) = what.activate.filter(|_| !offered)
            && let Some(act) = device.activated(false, false, pressed_ms)
        {
            crate::nexus::trace(format_args!("one-host: activated {} here", act.get()));
        }
        if what.activate.is_some() || now.act != host.offer_start.get() {
            host.offer_start.set(None);
        }
        // A newer activation here (a press, a command carried out, a take) ends the fence.
        if let Some(act) = device.host_rule().and_then(HostRule::act)
            && host.fence.get().is_some_and(|fenced| fenced != act && !device.host_retired(act))
        {
            self.link_host_fence(None);
        }
        device.host_sounding(what.sounding);
        if what.paused {
            device.host_paused();
        }
        if what.ended {
            device.host_ended();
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
        let latest_claim = crate::nexus::link_claim_for_stop;
        let Some(due) = device.host_stop_due(&latest_claim) else {
            // A stop the player had not carried out is no longer due (a newer start replaced
            // it): its fence goes; a committed one stays until a newer press.
            if !host.fence_committed.get() && host.fence.get().is_some() {
                self.link_host_fence(None);
            }
            return;
        };
        // The fence goes up before the stop's own pause can reach any queue writer.
        self.link_host_fence(Some(due.act));
        host.fence_committed.set(false);
        self.fence_shared_queue_handoff();
        // Core stops the player (nobody's choice) and commits only if it really stopped;
        // otherwise the stop stays due and is tried again on the next turn (ruling 1).
        let Some((stop, effects)) = device.host_turn(turn, &latest_claim) else {
            crate::nexus::trace(format_args!("one-host: stop of {} not carried out yet", due.act.get()));
            return;
        };
        out.extend(effects);
        host.fence_committed.set(true);
        if let Some(seen) = host.seen.get() {
            host.seen.set(Some(Seen { playing: turn.player.facts().playing, act: None, ..seen }));
        }
        crate::nexus::trace(format_args!(
            "one-host: stopped {} holding {} lost {}", stop.act.get(), stop.holding, stop.lost,
        ));
        let act = stop.act;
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
