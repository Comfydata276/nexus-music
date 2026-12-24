//! The clean Diagnostics page, its one upload, and when to send it (§14).
//! The app supplies observations and time. Storage, transport and the device switch
//! itself belong to the caller.

use std::collections::{BTreeSet, VecDeque};
use std::fmt::{self, Write};

use chrono::{DateTime, NaiveDateTime, Utc};
use serde::Serialize;
use serde_json::value::RawValue;

use super::account::{self, DeviceKind, Reply, ReplyResult, RequestHead, RequestId};
use super::events::{LossCounts, TIME_MAX_MS};
use super::proto::Version;
use super::wire::{self, BadMessage, Fields, WireBody};

pub use super::events::{FaultShape, Wrong};

pub const MAX_ENTRIES: usize = 200;
pub const MAX_LINE_CHARS: usize = 300;
pub const CALL_BYTES: usize = 64 * 1024;
pub const MIN_GAP_MS: u64 = 10 * 60 * 1000;
pub const FIRST_REPORT_WAIT_MS: u64 = 5 * 60 * 1000;
pub const DAY_MS: u64 = 24 * 60 * 60 * 1000;
pub const MAX_PER_DAY: usize = 30;
pub const STORED_REPORTS: usize = 31;
pub const MAX_AGE_MS: u64 = 30 * DAY_MS;

// The design does not say what "a few minutes" means. Wait five minutes, coalescing
// faults during that wait without resetting its start.
pub const FAULT_WAIT_MS: u64 = 5 * 60 * 1000;

// The design does not say the call's path or JSON keys. The common authenticated
// envelope supplies the operation id (§12.2); the payload is just the displayed text.
pub const SEND_PATH: &str = "/nexus/api/diag/send";

/// The default for a device with no preference. Pass the server default applicable
/// to this device. Once the person chooses on or off, that choice wins every time.
pub fn enabled(device: Option<bool>, server_default: Option<bool>) -> bool {
    device.or(server_default).unwrap_or(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    Fault,
    Daily,
}

/// The caller keeps this per device, including across restarts. "Sent" means the
/// attempt started; a missing reply wastes only that attempt. Record before I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    started_ms: u64,
    fault_ms: Option<u64>,
    attempts: VecDeque<u64>,
}

impl Schedule {
    pub fn new(started_ms: u64) -> Option<Self> {
        Self::restore(started_ms, None, &[])
    }

    pub fn restore(started_ms: u64, fault_ms: Option<u64>, attempts: &[u64]) -> Option<Self> {
        if started_ms > TIME_MAX_MS
            || attempts.len() > MAX_PER_DAY
            || attempts
                .iter()
                .any(|&at| !(started_ms..=TIME_MAX_MS).contains(&at))
            || attempts.windows(2).any(|pair| match pair {
                [before, after] => !elapsed(*before, *after, MIN_GAP_MS),
                _ => true,
            })
            || fault_ms.is_some_and(|at| {
                !(attempts.last().copied().unwrap_or(started_ms)..=TIME_MAX_MS).contains(&at)
            })
        {
            return None;
        }
        Some(Self {
            started_ms,
            fault_ms,
            attempts: attempts.iter().copied().collect(),
        })
    }

    pub fn started_ms(&self) -> u64 {
        self.started_ms
    }

    pub fn fault_ms(&self) -> Option<u64> {
        self.fault_ms
    }

    pub fn attempts(&self) -> impl Iterator<Item = u64> + '_ {
        self.attempts.iter().copied()
    }

    pub fn note_fault(&mut self, at_ms: u64) {
        self.forget_future(at_ms);
        let latest = self.attempts.back().copied().unwrap_or(self.started_ms);
        if (latest..=TIME_MAX_MS).contains(&at_ms) {
            self.fault_ms = Some(self.fault_ms.map_or(at_ms, |was| was.min(at_ms)));
        }
    }

    /// Use a rolling 24-hour cap. The first report waits five minutes from sign-in,
    /// and each subsequent daily report waits a full day from the last attempt.
    /// The design does not say how to handle clock changes. Keep the existing
    /// wait for small backward steps, but ignore times more than a day ahead.
    pub fn due(&self, now_ms: u64, enabled: bool, in_use: bool) -> Option<Due> {
        if !enabled || !in_use || now_ms > TIME_MAX_MS {
            return None;
        }
        let cutoff = now_ms.saturating_add(DAY_MS);
        let started = if self.started_ms > cutoff { now_ms } else { self.started_ms };
        let attempts = self.attempts.iter().copied().take_while(|&at| at <= cutoff);
        let last = attempts.clone().last();
        let fault = self.fault_ms.filter(|&at| at <= cutoff);
        if now_ms < started
            || fault.is_some_and(|at| at > now_ms)
            || last.is_some_and(|at| !elapsed(at, now_ms, MIN_GAP_MS))
            || attempts.filter(|&at| !elapsed(at, now_ms, DAY_MS)).count() == MAX_PER_DAY
        {
            return None;
        }
        if fault.is_some_and(|at| elapsed(at, now_ms, FAULT_WAIT_MS)) {
            Some(Due::Fault)
        } else if last.map_or_else(
            || elapsed(started, now_ms, FIRST_REPORT_WAIT_MS),
            |last| elapsed(last, now_ms, DAY_MS),
        ) {
            Some(Due::Daily)
        } else {
            None
        }
    }

    /// Consume one due attempt. A report sent by either timer covers the notes so far.
    pub fn take_due(&mut self, now_ms: u64, enabled: bool, in_use: bool) -> Option<Due> {
        self.forget_future(now_ms);
        let due = self.due(now_ms, enabled, in_use)?;
        self.attempts.retain(|&at| !elapsed(at, now_ms, DAY_MS));
        self.attempts.push_back(now_ms);
        self.fault_ms = None;
        Some(due)
    }

    fn forget_future(&mut self, now_ms: u64) {
        if now_ms > TIME_MAX_MS {
            return;
        }
        let cutoff = now_ms.saturating_add(DAY_MS);
        if self.started_ms > cutoff {
            self.started_ms = now_ms;
        }
        self.attempts.retain(|&at| at <= cutoff);
        self.fault_ms = self.fault_ms.filter(|&at| at <= cutoff);
    }
}

fn elapsed(from: u64, to: u64, ms: u64) -> bool {
    to.checked_sub(from).is_some_and(|age| age >= ms)
}

/// Indices of the reports the server can keep. Give their server receipt times,
/// latest first, for one device. Device or account deletion removes all of them.
pub fn reports_to_keep(received: &[u64], now_ms: u64) -> impl Iterator<Item = usize> {
    received
        .iter()
        .enumerate()
        .filter_map(move |(index, &at)| {
            (now_ms.checked_sub(at).is_some_and(|age| age <= MAX_AGE_MS)).then_some(index)
        })
        .take(STORED_REPORTS)
}

// The design does not say which device details and line shapes are safe to carry.
// Only the templates below are accepted. No caller-supplied name, address, path,
// package identifier, device model string, decoder name or build tag is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct About {
    pub version: Version,
    pub device: DeviceKind,
    /// Use zero for a component the OS omits. Android 14 is written as 14.0.0.
    pub os: Version,
    pub signed_in: bool,
    pub https: bool,
    pub offline: bool,
    /// Whether local network permission is held. PCs have no such setting.
    pub local_permission: Option<bool>,
    pub android_auto: Option<bool>,
    pub loss: LossCounts,
    pub pc: Option<PcDetails>,
}

macro_rules! words {
    ($name:ident { $($variant:ident => $label:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($variant),+ }

        impl $name {
            fn text(self) -> &'static str {
                match self { $(Self::$variant => $label),+ }
            }

            fn read(text: &str) -> Option<Self> {
                match text { $($label => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

/// Known app source files. The display spelling is a name of its own (a basename, with its
/// folder before it where two are alike), never an input path.
macro_rules! source_files {
    ($($kind:ident => $relative:literal, $basename:literal;)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum SourceFile {
            $($kind,)+
            Other,
        }

        impl SourceFile {
            #[cfg(test)]
            const ALL: &'static [(Self, &'static str, &'static str)] = &[$((Self::$kind, $relative, $basename),)+];

            /// Rust can supply a relative app path or an absolute path under the app's
            /// compile-time project root. A dependency is outside that root.
            pub fn from_location(path: &str, app_root: &str) -> Self {
                let path = path.replace('\\', "/");
                let root = app_root.replace('\\', "/");
                let relative = path.strip_prefix(root.trim_end_matches('/'))
                    .and_then(|suffix| suffix.strip_prefix('/'))
                    .unwrap_or(&path);
                match relative {
                    $($relative => Self::$kind,)+
                    _ => Self::Other,
                }
            }

            fn text(self) -> &'static str {
                match self {
                    $(Self::$kind => $basename,)+
                    Self::Other => "other",
                }
            }

            fn read(text: &str) -> Option<Self> {
                match text {
                    $($basename => Some(Self::$kind),)+
                    "other" => Some(Self::Other),
                    _ => None,
                }
            }
        }
    };
}

source_files! {
    Actions => "src/actions.rs", "actions.rs";
    Added => "src/added.rs", "added.rs";
    Asked => "src/asked.rs", "asked.rs";
    Dsp => "src/audio/dsp.rs", "dsp.rs";
    Engine => "src/audio/engine.rs", "engine.rs";
    Exclusive => "src/audio/exclusive.rs", "exclusive.rs";
    Mod => "src/audio/mod.rs", "mod.rs";
    Source => "src/audio/source.rs", "source.rs";
    Bulk => "src/bulk.rs", "bulk.rs";
    Config => "src/config.rs", "config.rs";
    Controller => "src/controller.rs", "controller.rs";
    Corehttp => "src/corehttp.rs", "corehttp.rs";
    Covers => "src/covers.rs", "covers.rs";
    Tests => "src/diagnostics/tests.rs", "tests.rs";
    Diagnostics => "src/diagnostics.rs", "diagnostics.rs";
    Discover => "src/discover.rs", "discover.rs";
    Downloads => "src/downloads.rs", "downloads.rs";
    Frame => "src/frame.rs", "frame.rs";
    Gate => "src/gate.rs", "gate.rs";
    Import => "src/import.rs", "import.rs";
    Instance => "src/instance.rs", "instance.rs";
    Jam => "src/jam.rs", "jam.rs";
    Journal => "src/journal.rs", "journal.rs";
    JournalReader => "src/journal/reader.rs", "reader.rs";
    JournalWriter => "src/journal/writer.rs", "writer.rs";
    Keep => "src/keep.rs", "keep.rs";
    Lidarr => "src/lidarr.rs", "lidarr.rs";
    Link => "src/link.rs", "link.rs";
    Listenbrainz => "src/listenbrainz.rs", "listenbrainz.rs";
    Lyrics => "src/lyrics.rs", "lyrics.rs";
    Main => "src/main.rs", "main.rs";
    Media => "src/media.rs", "media.rs";
    Mixes => "src/mixes.rs", "mixes.rs";
    Musicbrainz => "src/musicbrainz.rs", "musicbrainz.rs";
    Nexus => "src/nexus/mod.rs", "nexus.rs";
    Offline => "src/offline.rs", "offline.rs";
    Pages => "src/pages.rs", "pages.rs";
    Picker => "src/picker.rs", "picker.rs";
    Meanwhile => "src/pins/meanwhile.rs", "meanwhile.rs";
    Pins => "src/pins.rs", "pins.rs";
    Playback => "src/playback.rs", "playback.rs";
    Playlists => "src/playlists.rs", "playlists.rs";
    Plays => "src/plays.rs", "plays.rs";
    Pool => "src/pool.rs", "pool.rs";
    Saver => "src/saver.rs", "saver.rs";
    Search => "src/search.rs", "search.rs";
    Songcache => "src/songcache.rs", "songcache.rs";
    Subsonic => "src/subsonic.rs", "subsonic.rs";
    Sync => "src/sync.rs", "sync.rs";
    Taskbar => "src/taskbar.rs", "taskbar.rs";
    NetworkTests => "src/update/network_tests.rs", "network_tests.rs";
    Update => "src/update.rs", "update.rs";
    Ways => "src/ways.rs", "ways.rs";
    AppNexusCalls => "src/app_nexus_calls.rs", "app_nexus_calls.rs";
    Asks => "src/asks.rs", "asks.rs";
    AsksSound => "src/asks/sound.rs", "sound.rs";
    DeviceName => "src/config/device_name.rs", "device_name.rs";
    Confirmation => "src/confirmation.rs", "confirmation.rs";
    Asking => "src/controller/asking.rs", "asking.rs";
    ControllerDecember => "src/controller/december.rs", "controller_december.rs";
    Habits => "src/controller/habits.rs", "habits.rs";
    ControllerJam => "src/controller/jam.rs", "controller_jam.rs";
    Sounds => "src/controller/sounds.rs", "sounds.rs";
    PastJams => "src/controller/jam/past.rs", "past.rs";
    ControllerJamGuest => "src/controller/jam_guest.rs", "controller_jam_guest.rs";
    JamGuestScreen => "src/controller/jam_guest/screen.rs", "screen.rs";
    Likes => "src/controller/likes.rs", "likes.rs";
    LyricSearch => "src/controller/lyric_search.rs", "lyric_search.rs";
    OwnLists => "src/controller/own_lists.rs", "own_lists.rs";
    Sampling => "src/controller/sampling.rs", "sampling.rs";
    DiagnosticsPlace => "src/diagnostics/place.rs", "place.rs";
    DiagnosticsSending => "src/diagnostics/sending.rs", "sending.rs";
    Ids => "src/ids.rs", "ids.rs";
    JamGuest => "src/jam_guest.rs", "jam_guest.rs";
    RecapLane => "src/journal/writer/recap_lane.rs", "recap_lane.rs";
    Keyboard => "src/keyboard.rs", "keyboard.rs";
    KeyboardDeviceName => "src/keyboard/device_name.rs", "keyboard_device_name.rs";
    KeyboardNames => "src/keyboard/names.rs", "names.rs";
    KeyboardNotices => "src/keyboard/notices.rs", "notices.rs";
    KeyboardPageNotice => "src/keyboard/page_notice.rs", "page_notice.rs";
    KeyboardQueue => "src/keyboard/queue.rs", "queue.rs";
    KeyboardRecapChoice => "src/keyboard/recap_choice.rs", "recap_choice.rs";
    Listening => "src/listening.rs", "listening.rs";
    ListeningReads => "src/listening/reads.rs", "reads.rs";
    LocalTime => "src/local_time.rs", "local_time.rs";
    NexusCall => "src/nexus/call.rs", "call.rs";
    NexusClock => "src/nexus/clock.rs", "clock.rs";
    NexusLive => "src/nexus/live.rs", "live.rs";
    NexusLiveGuest => "src/nexus/live/guest.rs", "guest.rs";
    NexusLiveWait => "src/nexus/live/wait.rs", "wait.rs";
    NexusSignin => "src/nexus/signin.rs", "signin.rs";
    NexusAppCalls => "src/nexus/signin/app_calls.rs", "app_calls.rs";
    NexusBoundaries => "src/nexus/signin/boundaries.rs", "boundaries.rs";
    NexusHeld => "src/nexus/signin/held.rs", "held.rs";
    NexusVault => "src/nexus/vault.rs", "vault.rs";
    Beyond => "src/pages/beyond.rs", "beyond.rs";
    PagesDecember => "src/pages/december.rs", "pages_december.rs";
    OutsideSearch => "src/pages/outside_search.rs", "outside_search.rs";
    PagesStats => "src/pages/stats.rs", "stats.rs";
    Requests => "src/requests.rs", "requests.rs";
    Session => "src/session.rs", "session.rs";
    SyncNetwork => "src/sync/network.rs", "network.rs";
    SyncProfile => "src/sync/profile.rs", "profile.rs";
    ProfileStorage => "src/sync/profile/storage.rs", "storage.rs";
    SyncShared => "src/sync/shared.rs", "shared.rs";
    SharedPlayer => "src/sync/shared/player.rs", "player.rs";
    SharedRecent => "src/sync/shared/recent.rs", "recent.rs";
    Version => "src/version.rs", "version.rs";
    VersionForm => "src/version_form.rs", "version_form.rs";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source {
    pub file: SourceFile,
    pub line: u32,
}

/// Diagnostics can locate a panic within the app. Journal faults keep their original
/// shape and wire format in the events module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    pub place: FaultPlace,
    pub shape: FaultShape,
    pub source: Option<Source>,
}

impl Fault {
    pub const fn new(place: FaultPlace, shape: FaultShape) -> Self {
        Self { place, shape, source: None }
    }
}

/// The output the audio engine actually obtained. Device names and error text
/// are never part of this type.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SoundOutput {
    #[default]
    Unknown,
    WaitingForExclusive,
    Shared { rate_hz: u32 },
    Exclusive { rate_hz: u32, bits: u32 },
    ExclusiveRefused { rate_hz: u32 },
    NoDevice,
}

impl fmt::Display for SoundOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Unknown => f.write_str("unknown"),
            Self::WaitingForExclusive => f.write_str("waiting for exclusive playback"),
            Self::Shared { rate_hz } => write!(f, "shared at {rate_hz} Hz"),
            Self::Exclusive { rate_hz, bits } => write!(f, "exclusive at {rate_hz} Hz, {bits} bit"),
            Self::ExclusiveRefused { rate_hz } => write!(f, "exclusive refused, shared at {rate_hz} Hz"),
            Self::NoDevice => f.write_str("no device"),
        }
    }
}

impl SoundOutput {
    fn read(text: &str) -> Option<Self> {
        if let Some(rate) = text.strip_prefix("shared at ") {
            return Some(Self::Shared { rate_hz: number(rate.strip_suffix(" Hz")?)? });
        }
        if let Some(exclusive) = text.strip_prefix("exclusive at ") {
            let (rate, bits) = exclusive.split_once(" Hz, ")?;
            return Some(Self::Exclusive { rate_hz: number(rate)?, bits: number(bits.strip_suffix(" bit")?)? });
        }
        if let Some(rate) = text.strip_prefix("exclusive refused, shared at ") {
            return Some(Self::ExclusiveRefused { rate_hz: number(rate.strip_suffix(" Hz")?)? });
        }
        match text {
            "unknown" => Some(Self::Unknown),
            "waiting for exclusive playback" => Some(Self::WaitingForExclusive),
            "no device" => Some(Self::NoDevice),
            _ => None,
        }
    }
}

words!(Level { Quiet => "quiet", Normal => "normal", Loud => "loud" });
words!(LevelBy { Automatic => "automatic", Song => "song", Album => "album" });

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PcDetails {
    pub music_version: Option<Version>,
    pub unreachable: bool,
    pub output: SoundOutput,
    pub exclusive: bool,
    pub bitrate_kbps: u32,
    pub gapless: bool,
    pub crossfade_ms: u32,
    pub levelling: Option<(Level, LevelBy)>,
    pub equaliser: bool,
    pub mono: bool,
    pub cache_limit_mb: u32,
    pub sharing: bool,
    pub requests: bool,
    pub library_songs: u64,
    pub downloads: u64,
    pub pending: u64,
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn read_on_off(value: &str) -> Option<bool> {
    match value { "on" => Some(true), "off" => Some(false), _ => None }
}

const MUSIC_VERSION: &str = "Music server version: ";

impl PcDetails {
    fn write(self, text: &mut String) -> fmt::Result {
        write!(text, "\n{MUSIC_VERSION}")?;
        match self.music_version {
            Some(version) => write!(text, "{version}")?,
            None => text.push_str("unknown"),
        }
        let level = self.levelling.map(|(level, mode)| (level.text(), mode.text()));
        write!(text,
            "\nMusic server out of reach: {}\nSound output: {}\nExclusive mode: {}, streaming limit: {} kbps\nGapless: {}, crossfade: {} ms\nLevelling: {}",
            yes(self.unreachable), self.output, on_off(self.exclusive), self.bitrate_kbps,
            on_off(self.gapless), self.crossfade_ms, level.map_or("off", |(level, _)| level),
        )?;
        if let Some((_, mode)) = level {
            write!(text, " by {mode}")?;
        }
        write!(text,
            "\nEqualiser: {}, mono: {}\nCache limit: {} MB\nDevice sharing: {}, requests: {}\nLibrary songs: {}, downloaded songs: {}, changes waiting: {}",
            on_off(self.equaliser), on_off(self.mono), self.cache_limit_mb, on_off(self.sharing),
            on_off(self.requests), self.library_songs, self.downloads, self.pending,
        )
    }

    fn read<'a>(lines: &mut impl Iterator<Item = &'a str>) -> Option<Self> {
        let mut field = |prefix| lines.next()?.strip_prefix(prefix);
        let music_version = match field(MUSIC_VERSION)? {
            "unknown" => None,
            value => Some(Version::parse(value)?),
        };
        let unreachable = read_yes(field("Music server out of reach: ")?)?;
        let output = SoundOutput::read(field("Sound output: ")?)?;
        let (exclusive, bitrate) = field("Exclusive mode: ")?.split_once(", streaming limit: ")?;
        let (gapless, crossfade) = field("Gapless: ")?.split_once(", crossfade: ")?;
        let levelling = match field("Levelling: ")? {
            "off" => None,
            value => {
                let (level, mode) = value.split_once(" by ")?;
                Some((Level::read(level)?, LevelBy::read(mode)?))
            }
        };
        let (equaliser, mono) = field("Equaliser: ")?.split_once(", mono: ")?;
        let cache = field("Cache limit: ")?.strip_suffix(" MB")?;
        let (sharing, requests) = field("Device sharing: ")?.split_once(", requests: ")?;
        let (songs, remaining) = field("Library songs: ")?.split_once(", downloaded songs: ")?;
        let (downloads, pending) = remaining.split_once(", changes waiting: ")?;
        Some(Self {
            music_version, unreachable, output, levelling,
            exclusive: read_on_off(exclusive)?,
            bitrate_kbps: number(bitrate.strip_suffix(" kbps")?)?,
            gapless: read_on_off(gapless)?,
            crossfade_ms: number(crossfade.strip_suffix(" ms")?)?,
            equaliser: read_on_off(equaliser)?,
            mono: read_on_off(mono)?,
            cache_limit_mb: number(cache)?,
            sharing: read_on_off(sharing)?,
            requests: read_on_off(requests)?,
            library_songs: decimal(songs)?,
            downloads: decimal(downloads)?,
            pending: decimal(pending)?,
        })
    }
}

/// A numeric triplet, optionally followed by Navidrome's parenthesized build label.
/// The label is discarded, including when it was filled with private text.
pub fn music_version(value: &str) -> Option<Version> {
    let version = value.strip_suffix(')')
        .and_then(|value| value.split_once(" ("))
        .map_or(value, |(version, _)| version);
    Version::parse(version)
}

words!(Reach {
    None => "nothing reached",
    NameLookedUp => "name looked up",
    ConnectionOpened => "connection opened",
    MadeSecure => "made secure",
    Answered => "answered",
});
words!(Network {
    Wifi => "Wi-Fi",
    Mobile => "mobile",
    Ethernet => "Ethernet",
    Vpn => "VPN",
    Other => "other",
    Unknown => "unknown",
});
words!(Note {
    PlayerStarted => "Player started",
    ForegroundEntered => "Foreground entered",
    SoundMoved => "Audio output is moving",
    AndroidAutoAdmitted => "Android Auto connected",
    AndroidAutoRefused => "Android Auto connection refused",
    OtherControllerAdmitted => "Other controller connected",
    OtherControllerRefused => "Other controller connection refused",
    SignInDone => "Nexus sign-in done",
    SignInRefused => "Nexus sign-in refused",
    SignInTooManyTries => "Nexus sign-in had too many tries",
    MusicLoginAskedAgain => "Music login asked for again",
    StartAgain => "Nexus asked to start again",
    EventsSent => "Events sent",
    EventsRefused => "Events refused",
    AppMessage => "App message shown",
    DownloadsFolderChanged => "Downloads folder changed",
    MediaButtonStarted => "Media button started the player",
    MediaButtonNothingToResume => "Media button had nothing to resume",
    MediaButtonStartRefused => "Android refused to start the player from a media button",
    SharedLibraryUnavailable => "Shared library could not be loaded",
});
words!(SessionEnded {
    SignedOut => "signed out",
    ForcedOut => "forced out",
    Expired => "expired",
    PasswordChanged => "password changed",
    PasswordReset => "password reset",
    DataPutBack => "data put back",
    AccountSwitchedOff => "account switched off",
    AccountDeleted => "account deleted",
    Other => "other",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trace {
    pub reach: Reach,
    pub local_address: Option<bool>,
    pub local_permission: Option<bool>,
    pub network: Network,
}

impl Trace {
    fn read(text: &str) -> Option<Self> {
        let (reach, rest) = text.split_once(", local address ")?;
        let (local, rest) = rest.split_once(", local permission ")?;
        let (permission, network) = rest.split_once(", network ")?;
        Some(Self {
            reach: Reach::read(reach)?,
            local_address: read_maybe(local)?,
            local_permission: read_maybe(permission)?,
            network: Network::read(network)?,
        })
    }
}

impl fmt::Display for Trace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}, local address {}, local permission {}, network {}",
            self.reach.text(),
            maybe(self.local_address),
            maybe(self.local_permission),
            self.network.text()
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    Note(Note),
    Fault(Fault),
    SessionEnded(SessionEnded),
    ForegroundAfterMs(u32),
    // The design does not say how to carry the platform's reason. Keep only its code.
    DownloadJobStopped(u8),
    LastAttempt(Trace),
    LastFailure(Trace),
}

// The design does not say a timing observation's range. Cap it at one hour.
pub const MAX_FOREGROUND_MS: u32 = 60 * 60 * 1000;

words!(FaultPlace {
    Playback => "playback",
    AudioOutput => "audio output",
    Library => "library",
    Downloads => "downloads",
    Foreground => "foreground",
    MusicServer => "music server",
    NexusServer => "Nexus server",
    Journal => "journal",
    Updates => "updates",
    App => "app",
});

const SHAPES: &[(FaultShape, &str)] = &[
    (FaultShape::NameLookup, "name lookup"),
    (FaultShape::Connection, "connection"),
    (FaultShape::SecureConnection, "secure connection"),
    (FaultShape::Timeout, "timeout"),
    (FaultShape::Permission, "permission"),
    (FaultShape::Refused, "refused"),
    (FaultShape::Unavailable, "unavailable"),
    (FaultShape::UnexpectedAnswer, "unexpected answer"),
    (FaultShape::Read, "read"),
    (FaultShape::Write, "write"),
    (FaultShape::Decode, "decode"),
    (FaultShape::NoSound, "no sound"),
    (FaultShape::QueueFull, "queue full"),
    (FaultShape::JournalFull, "journal full"),
    (FaultShape::BorrowConflict, "borrow conflict"),
    (FaultShape::PoisonedLock, "poisoned lock"),
    (FaultShape::MissingValue, "missing value"),
    (FaultShape::UnexpectedResultError, "unexpected result error"),
    (FaultShape::Bounds, "out of bounds"),
    (FaultShape::Assertion, "assertion failed"),
    (FaultShape::Overflow, "overflow"),
    (FaultShape::NoPayload, "no panic payload"),
    (FaultShape::Panic, "panic"),
    (FaultShape::Other, "other"),
];

/// Classify the Rust panic payload using fixed markers. The result has no text field.
/// The design does not say how to recognize panic kinds. Unknown wording is a panic
/// without a more specific shape. The Windows hook writes "no message" for a
/// non-text payload.
pub fn classify_rust_panic(message: &str) -> FaultShape {
    if matches!(message, "no message" | "no payload") || message.chars().all(char::is_whitespace) {
        FaultShape::NoPayload
    } else if ["BorrowMutError", "BorrowError", "already borrowed", "already mutably borrowed"]
        .iter()
        .any(|marker| message.contains(marker))
    {
        FaultShape::BorrowConflict
    } else if message.contains("PoisonError") {
        FaultShape::PoisonedLock
    } else if message.contains("called `Option::unwrap()` on a `None` value") {
        FaultShape::MissingValue
    } else if message.contains("called `Result::unwrap()` on an `Err` value") {
        FaultShape::UnexpectedResultError
    } else if ["index out of bounds", "out of range for slice", "is not a char boundary", "slice index starts at"]
        .iter()
        .any(|marker| message.contains(marker))
    {
        FaultShape::Bounds
    } else if message.contains("assertion failed")
        || (message.contains("assertion `") && message.contains("` failed"))
    {
        FaultShape::Assertion
    } else if message.contains("with overflow") || message.contains("capacity overflow") {
        FaultShape::Overflow
    } else {
        FaultShape::Panic
    }
}

fn label<T: PartialEq>(table: &[(T, &'static str)], what: T) -> &'static str {
    table
        .iter()
        .find_map(|(key, label)| (*key == what).then_some(*label))
        .unwrap_or("other")
}

fn word<T: Copy>(table: &[(T, &str)], text: &str) -> Option<T> {
    table
        .iter()
        .find_map(|(key, label)| (*label == text).then_some(*key))
}

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Note(note) => f.write_str(note.text()),
            Self::Fault(fault) => {
                write!(f, "Fault in {}: {}", fault.place.text(), label(SHAPES, fault.shape))?;
                if let Some(source) = fault.source {
                    write!(f, " at {}:{}", source.file.text(), source.line)?;
                }
                Ok(())
            }
            Self::SessionEnded(why) => write!(f, "Nexus session ended: {}", why.text()),
            Self::ForegroundAfterMs(ms) => write!(f, "Foreground entered after {ms} ms"),
            Self::DownloadJobStopped(reason) => {
                write!(f, "Android stopped the download job (reason {reason})")
            }
            Self::LastAttempt(trace) => write!(f, "Nexus last attempt: {trace}"),
            Self::LastFailure(trace) => write!(f, "Nexus last failure: {trace}"),
        }
    }
}

impl Line {
    fn read(text: &str) -> Option<Self> {
        if let Some(note) = Note::read(text) {
            return Some(Self::Note(note));
        }
        if let Some(fault) = text.strip_prefix("Fault in ") {
            let (place, shape) = fault.split_once(": ")?;
            let (shape, source) = match shape.split_once(" at ") {
                Some((shape, source)) => {
                    let (file, line) = source.split_once(':')?;
                    (shape, Some(Source { file: SourceFile::read(file)?, line: number(line)? }))
                }
                None => (shape, None),
            };
            return Some(Self::Fault(Fault {
                place: FaultPlace::read(place)?,
                shape: word(SHAPES, shape)?,
                source,
            }));
        }
        if let Some(why) = text.strip_prefix("Nexus session ended: ") {
            return SessionEnded::read(why).map(Self::SessionEnded);
        }
        if let Some(ms) = text
            .strip_prefix("Foreground entered after ")
            .and_then(|ms| ms.strip_suffix(" ms"))
        {
            let ms = number(ms)?;
            return (ms <= MAX_FOREGROUND_MS).then_some(Self::ForegroundAfterMs(ms));
        }
        if let Some(reason) = text.strip_prefix("Android stopped the download job (reason ").and_then(|reason| reason.strip_suffix(')')) {
            return Some(Self::DownloadJobStopped(u8::try_from(number(reason)?).ok()?));
        }
        if let Some(trace) = text.strip_prefix("Nexus last attempt: ") {
            return Trace::read(trace).map(Self::LastAttempt);
        }
        text.strip_prefix("Nexus last failure: ")
            .and_then(Trace::read)
            .map(Self::LastFailure)
    }

    fn latest_slot(self) -> Option<LatestSlot> {
        match self {
            Self::LastAttempt(_) => Some(LatestSlot::Attempt),
            Self::LastFailure(_) => Some(LatestSlot::Failure),
            // The design does not say how to group timing values. Keep only the latest.
            Self::ForegroundAfterMs(_) => Some(LatestSlot::Foreground),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LatestSlot {
    Attempt,
    Failure,
    Foreground,
}

fn number(text: &str) -> Option<u32> {
    u32::try_from(decimal(text)?).ok()
}

fn decimal(text: &str) -> Option<u64> {
    if text.is_empty() || text.len() > 20 || !text.bytes().all(|b| b.is_ascii_digit())
        || (text.len() > 1 && text.starts_with('0'))
    {
        return None;
    }
    text.parse().ok()
}

/// Match only a fixed template, after the phone's whitespace cleanup. Unknown raw
/// lines are dropped as a whole. Truncating unknown text could publish part of a secret.
pub fn clean_line(raw: &str) -> Option<Line> {
    if raw.len() > MAX_LINE_CHARS {
        return None;
    }
    let single_line = raw.replace(['\r', '\n', '\t'], " ");
    Line::read(single_line.trim())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub first_ms: u64,
    pub last_ms: u64,
    pub count: u32,
    pub line: Line,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Record {
    // In observation order, most recently seen last.
    entries: VecDeque<Entry>,
}

impl Record {
    pub fn entries(&self) -> &VecDeque<Entry> {
        &self.entries
    }

    pub fn note(&mut self, at_ms: u64, line: Line) {
        self.note_times(at_ms, line, 1);
    }

    pub fn note_times(&mut self, at_ms: u64, line: Line, count: u32) {
        if at_ms > TIME_MAX_MS
            || count == 0
            || matches!(line, Line::ForegroundAfterMs(ms) if ms > MAX_FOREGROUND_MS)
        {
            return;
        }
        let count = if line.latest_slot().is_some() {
            1
        } else {
            count
        };
        self.add(Entry {
            first_ms: at_ms,
            last_ms: at_ms,
            count,
            line,
        });
    }

    pub fn note_text(&mut self, at_ms: u64, raw: &str) {
        if let Some(line) = clean_line(raw) {
            self.note(at_ms, line);
        }
    }

    pub fn note_attempt(&mut self, at_ms: u64, trace: Trace, failed: bool) {
        self.note(at_ms, Line::LastAttempt(trace));
        if failed {
            self.note(at_ms, Line::LastFailure(trace));
        }
    }

    /// Apply observations made while the app read the earlier record from disk.
    pub fn merge_later(&mut self, later: Self) {
        for entry in later.entries {
            self.add(entry);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn add(&mut self, mut entry: Entry) {
        let slot = entry.line.latest_slot();
        let index = self.entries.iter().position(|old| {
            if slot.is_some() {
                old.line.latest_slot() == slot
            } else {
                old.line == entry.line
            }
        });
        if let Some(old) = index.and_then(|index| self.entries.remove(index)) {
            if slot.is_none() {
                // The clock may move backwards. Keep the extreme times and observation order.
                entry.first_ms = entry.first_ms.min(old.first_ms);
                entry.last_ms = entry.last_ms.max(old.last_ms);
                entry.count = entry.count.saturating_add(old.count);
            }
        }
        self.entries.push_back(entry);
        if self.entries.len() > MAX_ENTRIES {
            // The design does not say how to keep both required traces when the record
            // fills. Reserve their places and age out the oldest other observation.
            if let Some(index) = self.entries.iter().position(|entry| {
                !matches!(
                    entry.line.latest_slot(),
                    Some(LatestSlot::Attempt | LatestSlot::Failure)
                )
            }) {
                self.entries.remove(index);
            }
        }
    }
}

const HEADING: &str = "What the player has met (times in UTC):";
const EMPTY: &str = "  (nothing yet)";
// Use the phone's whole-second display. The file/report can only restore this
// precision. In-memory observations keep the supplied millisecond times.
const DATE: &str = "%Y-%m-%d %H:%M:%S";
const LINE_FULL: &str = "Events dropped because the journal queue was full: ";
const FILES_FULL: &str = "Events lost because the waiting files were full: ";
const REFUSED_FOR_GOOD: &str = "Events refused for good: ";

fn yes(on: bool) -> &'static str {
    if on { "yes" } else { "no" }
}

fn maybe(on: Option<bool>) -> &'static str {
    on.map_or("unknown", yes)
}

fn read_yes(text: &str) -> Option<bool> {
    match text {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

fn read_maybe(text: &str) -> Option<Option<bool>> {
    if text == "unknown" {
        Some(None)
    } else {
        read_yes(text).map(Some)
    }
}

fn date(at: u64) -> Result<DateTime<Utc>, Wrong> {
    i64::try_from(at)
        .ok()
        .and_then(DateTime::from_timestamp_millis)
        .ok_or(Wrong::Field)
}

fn read_date(text: &str) -> Option<u64> {
    let at = NaiveDateTime::parse_from_str(text, DATE).ok()?.and_utc();
    let ms = u64::try_from(at.timestamp_millis()).ok()?;
    (ms <= TIME_MAX_MS).then_some(ms)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub about: About,
    pub record: Record,
}

impl Report {
    /// The design does not say the text's grammar. A canonical fixed-template report
    /// gives both apps one text to show, allows their record to be read back, and lets
    /// the server reject a text containing anything outside that vocabulary.
    pub fn text(&self) -> Result<String, Wrong> {
        let mut text = String::new();
        let a = self.about;
        let device = match a.device {
            DeviceKind::Pc => "PC",
            DeviceKind::Phone => "phone",
        };
        if a.device == DeviceKind::Pc && (a.android_auto.is_some() || a.local_permission.is_some())
        {
            return Err(Wrong::Field);
        }
        if a.device == DeviceKind::Phone && a.pc.is_some() {
            return Err(Wrong::Field);
        }
        write!(text, "Nexus Music {} on {device} (OS {})\nSigned in: {}\nHTTPS: {}\nOffline: {}",
            a.version, a.os, yes(a.signed_in), yes(a.https), yes(a.offline)).map_err(|_| Wrong::Form)?;
        if a.device == DeviceKind::Phone {
            write!(text, "\nLocal network permission: {}\nAndroid Auto: {}",
                maybe(a.local_permission), maybe(a.android_auto)).map_err(|_| Wrong::Form)?;
        }
        if let Some(pc) = a.pc {
            pc.write(&mut text).map_err(|_| Wrong::Form)?;
        }
        write!(text, "\n{LINE_FULL}{}\n{FILES_FULL}{}\n{REFUSED_FOR_GOOD}{}\n\n{HEADING}",
            a.loss.line_full, a.loss.files_full, a.loss.refused).map_err(|_| Wrong::Form)?;
        if self.record.entries.is_empty() {
            write!(text, "\n{EMPTY}").map_err(|_| Wrong::Form)?;
        }
        for entry in &self.record.entries {
            let last = date(entry.last_ms)?;
            let start = text.len();
            write!(text, "\n  {}  {}", last.format(DATE), entry.line).map_err(|_| Wrong::Form)?;
            if entry.count > 1 {
                let first = date(entry.first_ms)?;
                write!(
                    text,
                    "  ({} times since {})",
                    entry.count,
                    first.format(DATE)
                )
                .map_err(|_| Wrong::Form)?;
            }
            if text
                .get(start..)
                .is_none_or(|line| line.trim_start_matches('\n').chars().count() > MAX_LINE_CHARS)
            {
                return Err(Wrong::Size);
            }
        }
        Ok(text)
    }

    pub fn read(text: &str) -> Result<Self, Wrong> {
        if text.len() > CALL_BYTES {
            return Err(Wrong::Size);
        }
        let report = Self::parse(text).ok_or(Wrong::Form)?;
        if report.text()? != text {
            return Err(Wrong::Form);
        }
        Ok(report)
    }

    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.split('\n').peekable();
        let (version, rest) = lines.next()?.strip_prefix("Nexus Music ")?.split_once(" on ")?;
        let (device, os) = rest.strip_suffix(')')?.split_once(" (OS ")?;
        let device = match device {
            "PC" => DeviceKind::Pc,
            "phone" => DeviceKind::Phone,
            _ => return None,
        };
        let signed_in = read_yes(lines.next()?.strip_prefix("Signed in: ")?)?;
        let https = read_yes(lines.next()?.strip_prefix("HTTPS: ")?)?;
        let offline = read_yes(lines.next()?.strip_prefix("Offline: ")?)?;
        let (local_permission, android_auto) = if device == DeviceKind::Phone {
            (
                read_maybe(lines.next()?.strip_prefix("Local network permission: ")?)?,
                read_maybe(lines.next()?.strip_prefix("Android Auto: ")?)?,
            )
        } else {
            (None, None)
        };
        let pc = if device == DeviceKind::Pc && lines.peek()?.starts_with(MUSIC_VERSION) {
            Some(PcDetails::read(&mut lines)?)
        } else {
            None
        };
        let about = About {
            version: Version::parse(version)?,
            device,
            os: Version::parse(os)?,
            signed_in, https, offline, local_permission, android_auto, pc,
            loss: LossCounts {
                line_full: decimal(lines.next()?.strip_prefix(LINE_FULL)?)?,
                files_full: decimal(lines.next()?.strip_prefix(FILES_FULL)?)?,
                refused: decimal(lines.next()?.strip_prefix(REFUSED_FOR_GOOD)?)?,
            },
        };
        if lines.next()? != "" || lines.next()? != HEADING {
            return None;
        }
        let mut record = Record::default();
        let first = lines.next()?;
        if first == EMPTY {
            return lines.next().is_none().then_some(Self { about, record });
        }
        let mut seen = BTreeSet::new();
        let mut slots = BTreeSet::new();
        for line in std::iter::once(first).chain(lines) {
            if record.entries.len() == MAX_ENTRIES || line.len() > MAX_LINE_CHARS {
                return None;
            }
            let (last, rest) = line.strip_prefix("  ")?.split_once("  ")?;
            let last_ms = read_date(last)?;
            let (words, first_ms, count) =
                if let Some((words, count_and_first)) = rest.split_once("  (") {
                    let (count, first) = count_and_first
                        .strip_suffix(')')?
                        .split_once(" times since ")?;
                    (words, read_date(first)?, number(count)?)
                } else {
                    (rest, last_ms, 1)
                };
            let line = Line::read(words)?;
            if first_ms > last_ms || count == 0 || (count == 1 && first_ms != last_ms) {
                return None;
            }
            if let Some(slot) = line.latest_slot() {
                if !slots.insert(slot) || count != 1 {
                    return None;
                }
            }
            // Line's text is entirely fixed or a bounded number, and is the identity
            // used by the phone to count repeated observations.
            if !seen.insert(words) {
                return None;
            }
            record.entries.push_back(Entry {
                first_ms,
                last_ms,
                count,
                line,
            });
        }
        Some(Self { about, record })
    }
}

/// The one upload. The shared request head carries the protocol and restore
/// numbers. The request id identifies this write under §12.2.
#[derive(Serialize)]
pub struct Upload {
    pub head: RequestHead,
    pub request_id: RequestId,
    text: String,
}

impl Upload {
    pub fn new(head: RequestHead, request_id: RequestId, report: &Report) -> Result<Self, Wrong> {
        Ok(Self {
            head,
            request_id,
            text: report.text()?,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn write(&self) -> Result<WireBody, Wrong> {
        wire::encode(self).map_err(Into::into)
    }

    pub fn read(whole_body: &[u8]) -> Result<Self, Wrong> {
        wire::read(whole_body).map_err(Into::into)
    }
}

impl wire::Value for Upload {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let fields = Fields::read(raw)?;
        let text = wire::json_string(fields.0.get("text").ok_or(BadMessage::Form)?)?;
        Report::read(&text).map_err(|_| BadMessage::Form)?;
        Ok(Self {
            head: fields.get("head")?,
            request_id: fields.get("request_id")?,
            text: text.to_string(),
        })
    }
}

impl wire::Message for Upload {
    const MAX_BYTES: usize = CALL_BYTES;
}

// The design does not say what goes in the successful result beyond the shared
// receipt. Use an empty object so the upload answer never returns a report.
wire::object! { Uploaded {} }
impl ReplyResult for Uploaded {}

pub type UploadReply = Reply<Uploaded>;

pub fn read_reply(status: u16, whole_body: &[u8]) -> Result<UploadReply, Wrong> {
    account::read_reply(status, whole_body).map_err(Into::into)
}

pub fn write_reply(reply: &UploadReply) -> Result<WireBody, Wrong> {
    wire::encode(reply).map_err(Into::into)
}

#[cfg(test)]
mod tests;
