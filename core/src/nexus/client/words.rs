//! Every sentence the backend's part of the app shows, for a PC and for a phone.
// to be nexus::words': design 5.4 gives every sentence a person is shown a module of its own.
// Until it is made, these are the sentences, and nothing else in either app says them.

use super::{DeviceKind, PasswordState, SignInState};

/// The recap notice's dialog, beside its buttons, while an Accept is out or held (C53).
pub const RECAP_ACCEPTING: &str = "Accepting…";
/// The recap notice's dialog, beside its buttons, when the last Accept could not reach the
/// server and nothing is held: the next press tries again (C53).
pub const RECAP_UNREACHED: &str = "Couldn't reach your Nexus server. Try again.";
/// The same, pressed while Offline mode is on: the person's own switch, which "Try again"
/// cannot help (C53).
pub const RECAP_OFFLINE: &str = "Offline mode is on. Turn it off to accept.";
/// The same, when another server answers at the address: nothing is sent to it (C53).
pub const RECAP_STRANGER: &str = "A different server answers at this address, so nothing is sent to it.";
/// The same, when this copy of the app is too old for the server (C53).
pub const RECAP_TOO_OLD: &str = "This copy of Nexus Music is too old for your Nexus server. Update it.";
/// The same, when Accept was held while the dialog was not on screen (C53).
pub const RECAP_NOT_SENT: &str = "Not accepted yet. Press Accept again.";
/// The one Settings row that leads to the recap notice, while the account has it and has not
/// accepted it (C54; the phone's words).
pub const RECAP_ROW_OFFERED: &str = "New recording notice. Read it when you are ready.";
/// The same row once the server has confirmed this account's yes (C54; the phone's words).
pub const RECAP_ROW_ACCEPTED: &str = "Yearly recap recording accepted.";
/// The same row while core does not yet know which (C54; the phone's words).
pub const RECAP_ROW_CHECKING: &str = "Checking for a recording notice…";
/// The same row while nothing is known and Offline mode is on (C54 closing round).
pub const RECAP_ROW_OFFLINE: &str = "Offline mode is on. Turn it off to check for a recording notice.";
/// The same row while nothing is known and the server could not be asked or gave no answer
/// core could use; it asks again the next time it comes into view (C54 closing round).
pub const RECAP_ROW_UNREACHED: &str = "Couldn't reach your Nexus server.";

/// A2: the one-time notice about yearly recap recording, on by default.
pub const RECAP_ONCE_TITLE: &str = "Your yearly recap";
pub const RECAP_ONCE_BODY: &str = concat!(
    "Nexus Music keeps a detailed record of what you play (which songs, when, for how long and on which device) ",
    "so it can make you a yearly recap. It starts when you press OK. Press Switch off to leave it off. Later, recaps will be able to show ",
    "how your listening compares with other people on this server, by name; you can leave comparisons in Settings, ",
    "About. You can switch this off at any time in Settings, About. Switching off keeps what was already recorded ",
    "until you use Delete history in Settings.",
);
/// Its buttons. OK and Switch off settle it; Read what is recorded opens the existing text of
/// what is recorded and settles nothing.
pub const RECAP_ONCE_OK: &str = "OK";
pub const RECAP_ONCE_SWITCH_OFF: &str = "Switch off";
pub const RECAP_ONCE_READ: &str = "Read what is recorded";
/// A2: Settings, About: the recording switch, its two positions, and the line under it.
pub const RECAP_RECORDING_ROW: &str = "Yearly recap recording";
pub const RECAP_RECORDING_ON: &str = "On";
pub const RECAP_RECORDING_OFF: &str = "Off";
pub const RECAP_RECORDING_LINE: &str = "Off stops the detailed record for your yearly recap. Your plays still count in Your stats, and what was already recorded is kept until you use Delete history in Settings.";
/// A2: Settings, About: the comparisons switch, shown only while recording is on.
pub const RECAP_COMPARISONS_ROW: &str = "Include me in comparisons";
/// A2: under the recording switch while its state is not known yet: being read, or Offline
/// mode on (otherwise the recap row's own words for why).
pub const RECAP_STATE_CHECKING: &str = "Checking…";
pub const RECAP_STATE_OFFLINE: &str = "Offline mode is on. Turn it off to change this.";
/// A2: while a press's call is out.
pub const RECAP_SAVING: &str = "Saving…";
/// A2: a press whose call failed (no connection, a refusal, no answer): nothing changed.
pub const RECAP_NOT_SAVED: &str = "That couldn't be saved, so nothing has changed. Try again when your Nexus server can be reached.";

/// H1: the question about a listening history the server holds, in the owner's words.
pub const HELD_TITLE: &str = "Your deleted listening history is back";
pub const HELD_QUESTION: &str = "Your server was put back to an older copy, which has listening history you had deleted. Keep it, or delete it again?";
/// Under the question.
pub const HELD_MEANWHILE: &str = "What you play until you answer is kept on this device, and added to your history afterwards either way.";
pub const HELD_KEEP: &str = "Keep it";
pub const HELD_DELETE: &str = "Delete it again";
pub const HELD_LATER: &str = "Later";
/// Over the password, after "Delete it again".
pub const HELD_PASSWORD: &str = "Enter your Nexus password to delete it again.";
pub const HELD_WORKING: &str = "Telling your Nexus server…";
/// Where the history itself would be shown.
pub const HELD_STATS: &str = "Your server has listening history you had deleted. Choose whether to keep it, and your listening shows here again.";
pub const HELD_ANSWER: &str = "Answer now";
pub const HELD_KEPT: &str = "Your listening history was kept.";
pub const HELD_DELETED: &str = "Your listening history was deleted again.";
/// It is answered, and this device does not know how: elsewhere, or its own answer's reply was lost.
pub const HELD_SETTLED: &str = "That has been answered. Your listening is being added to your history again.";
pub const HELD_UNREACHED: &str = "Couldn't reach your Nexus server. Try again.";
/// The answer was written, its reply was lost, and trusted looks still showed the history held up to the limit.
pub const HELD_STILL_HELD: &str = "That didn't go through. Try again.";
/// The answer was written, its reply was lost, and no trusted look returned within the limit.
pub const HELD_UNCONFIRMED: &str = "Your Nexus server didn't answer in time, so your choice may or may not have gone through. Try again in a moment.";
pub const HELD_NOT_TAKEN: &str = "Your Nexus server didn't take that. Try again.";
pub const HELD_WRONG_PASSWORD: &str = "That password didn't match. Try again.";
pub const HELD_NO_PASSWORD: &str = "Enter your current Nexus password.";

pub(super) fn held_busy(seconds: u64) -> String {
    match seconds {
        1 => "Your Nexus server is busy. Try again in 1 second.".to_owned(),
        n => format!("Your Nexus server is busy. Try again in {n} seconds."),
    }
}

/// The live feedback and submit decision shared by both password-choosing forms.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PasswordConfirmation {
    Empty,
    Mismatch,
    Match,
}

impl PasswordConfirmation {
    pub fn compare(password: &str, confirmation: &str) -> Self {
        if confirmation.is_empty() {
            Self::Empty
        } else if confirmation == password {
            Self::Match
        } else {
            Self::Mismatch
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::Empty => "",
            Self::Mismatch => "The new password and its confirmation don't match.",
            Self::Match => "Passwords match.",
        }
    }

    pub fn can_submit(self) -> bool {
        self == Self::Match
    }
}

/// Label the action that the eye button will take.
pub fn password_visibility(visible: bool) -> &'static str {
    if visible { "Hide password" } else { "Show password" }
}

pub fn api_key_visibility(visible: bool) -> &'static str {
    if visible { "Hide API key" } else { "Show API key" }
}

/// Button text for sign-in, including a manual retry countdown.
pub fn sign_in_button(working: bool, wait_s: u64) -> String {
    if working {
        "Signing in…".to_owned()
    } else if wait_s > 0 {
        format!("Try again in {wait_s} s")
    } else {
        "Sign in".to_owned()
    }
}

pub const SIGN_IN_SLOW_MS: u64 = 5_000;
pub const SIGN_IN_SLOW: &str = "Still trying to sign in…";

/// The same explanation for a password backoff, including every password grant.
pub fn too_many_tries(seconds: u64) -> String {
    match seconds {
        1 => "Too many password attempts. Try again in 1 second.".to_owned(),
        n => format!("Too many password attempts. Try again in {n} seconds."),
    }
}

/// "this PC" or "this phone".
fn this(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Pc => "this PC",
        DeviceKind::Phone => "this phone",
    }
}

/// "Busy, come back", with the seconds the backend said, if it said (8.3: a password may
/// wait its turn; it is never refused for wrong ones before it).
pub fn busy(seconds: u64) -> String {
    match seconds {
        0 => "Your Nexus server is busy. Try again in a moment.".to_owned(),
        1 => "Your Nexus server is busy. Try again in a second.".to_owned(),
        n => format!("Your Nexus server is busy. Try again in {n} seconds."),
    }
}

pub(super) fn sign_in(state: SignInState, kind: DeviceKind, wait_s: u64) -> String {
    match state {
        SignInState::Idle => String::new(),
        SignInState::Working => String::new(),
        SignInState::WrongLogin => "Wrong email or password.".to_owned(),
        SignInState::NeedsHttps => "Your Nexus server's address must start with https://.".to_owned(),
        SignInState::BadAddress => "That doesn't look like a server's address. Check it and try again.".to_owned(),
        SignInState::BadEmail => "That doesn't look like an email address.".to_owned(),
        SignInState::NoPassword => "Type your password.".to_owned(),
        SignInState::NoNexusServer => "There's no Nexus server at this address. Check it with whoever runs your server.".to_owned(),
        SignInState::CantReach => "Your Nexus server can't be reached. Check the address and your connection, then try again.".to_owned(),
        // Which it is, nobody can tell from here (a clock that is ahead looks the same as a
        // certificate that has run out): the likelier first.
        SignInState::NotSecure => format!(
            "A secure connection to this server couldn't be made. Check the address. If it's right, check {}'s date and time, or ask whoever runs your server.",
            this(kind)
        ),
        SignInState::WrongClock => format!(
            "{}'s clock looks wrong, so a secure connection couldn't be made. Set the date and time, then try again.",
            capital(this(kind))
        ),
        SignInState::NeedsPermission => {
            "Your Nexus server is on your home network. To reach it, allow Nexus Music to find and connect to nearby devices.".to_owned()
        }
        SignInState::AccountOff => "This account is switched off. Ask whoever runs your Nexus server.".to_owned(),
        SignInState::Busy => busy(wait_s),
        SignInState::TooManyTries => too_many_tries(wait_s),
        SignInState::AppTooOld => "This copy of Nexus Music is too old for your Nexus server. Update it. Your music plays as usual.".to_owned(),
        SignInState::ServerTooOld => "Your Nexus server is too old for this copy of Nexus Music. Ask whoever runs it to update it.".to_owned(),
        SignInState::Offline => "Offline mode is on. Turn it off to sign in.".to_owned(),
        SignInState::NoRandom => format!("Nexus Music couldn't make a key for {}. Try again.", this(kind)),
        SignInState::PasswordsDiffer => "The two passwords are not the same.".to_owned(),
        SignInState::PasswordNotAllowed => password_rule(),
        SignInState::SignedOut => format!("You're signed out on {}. Your downloads are still here.", this(kind)),
        SignInState::ForcedOut => format!("{} was signed out of Nexus Music. Sign in again to carry on. Your downloads are still here.", capital(this(kind))),
        // Said both when the server's data was put back and when another server now answers
        // at this address (7.1): either way, signing in again is what carries on.
        SignInState::StartAgain => "Your Nexus server needs you to sign in again. Your music plays as usual.".to_owned(),
    }
}

/// C37: another backend answers at the signed-in address. Nothing is forgotten: the session
/// and the music login are kept for the right server's return.
pub(super) fn different_server() -> &'static str {
    "A different server now answers at your Nexus server's address, so nothing is sent to it. Nothing is forgotten: if your own server comes back there, everything carries on by itself. If it has moved for good, sign in again. Your music plays as usual."
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn password_rule() -> String {
    format!(
        "A password is {} to {} characters, and not your email.",
        super::account::PASSWORD_MIN_CHARS,
        super::account::PASSWORD_MAX_CHARS
    )
}

pub(super) fn password(state: PasswordState, wait_s: u64, offline: bool) -> String {
    match state {
        PasswordState::Idle | PasswordState::Working => String::new(),
        PasswordState::Changed => "Your password is changed. Your other devices are signed out.".to_owned(),
        PasswordState::WrongCurrent => "That isn't your current password.".to_owned(),
        PasswordState::NotAllowed => password_rule(),
        PasswordState::Differ => "The new password and its confirmation don't match.".to_owned(),
        PasswordState::Busy => busy(wait_s),
        PasswordState::TooManyTries => too_many_tries(wait_s),
        PasswordState::CantReach if offline => "Offline mode is on. Turn it off to change your password.".to_owned(),
        PasswordState::CantReach => "Your Nexus server can't be reached. Try again when it can.".to_owned(),
        PasswordState::AccountOff => "This account is switched off, so your password wasn't changed. Ask whoever runs your Nexus server.".to_owned(),
        PasswordState::NotChanged => "Your password wasn't changed. Try again in a moment.".to_owned(),
    }
}

/// The row under Settings (17).
pub(super) enum Row<'a> {
    SignedOut,
    Offline,
    TooOld,
    Connected,
    Stranger,
    NeedsPermission,
    SignedIn(&'a str),
    Down { since: String },
}

pub(super) fn row(row: Row<'_>) -> String {
    match row {
        Row::SignedOut => "Nexus server: not signed in".to_owned(),
        Row::Offline => "Nexus server: not asked while Offline mode is on. Your music plays as usual.".to_owned(),
        Row::TooOld => "This copy of Nexus Music is too old for your Nexus server. Update it. Your music plays as usual.".to_owned(),
        Row::Connected => "Nexus server: connected".to_owned(),
        Row::NeedsPermission => {
            "Nexus server: on your home network. Allow Nexus Music to find and connect to nearby devices to reach it. Your music plays as usual.".to_owned()
        }
        Row::Stranger => "Nexus server: a different server answers at this address, so nothing is sent to it. Your music plays as usual.".to_owned(),
        Row::SignedIn(email) => format!("Nexus server: signed in as {email}"),
        Row::Down { since } => format!("Nexus server: not reachable since {since}. Your music plays as usual."),
    }
}

/// A time of day, as `14:02`, from milliseconds since 1970 UTC and minutes east of UTC.
pub(super) fn time_of_day(ms: u64, offset_minutes: i32) -> String {
    let minutes = i64::try_from(ms / 60_000).unwrap_or(0).saturating_add(i64::from(offset_minutes)).rem_euclid(24 * 60);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// What is said of the music login (6.3).
#[derive(Clone, Copy)]
pub(super) enum Music {
    /// Refused, and being renewed now.
    Renewing,
    /// Refused, and the backend can't be reached to renew it.
    WhenReachable,
    /// Refused, Offline is on.
    WhenOnline,
    /// Refused, and the backend has none newer.
    NoNewer,
    /// Refused, and nobody is signed in to renew it.
    SignInToRenew,
    /// The account has no music login set (9.4).
    NoneSet,
    /// The backend has one and cannot use it just now (9.4).
    UnusableNow,
    /// The music server is on the home network and the phone lacks the permission (6.4).
    NeedsPermission,
}

impl Music {
    pub(super) fn needs_attention(self) -> bool {
        matches!(self, Self::NoneSet | Self::NoNewer | Self::SignInToRenew)
    }
}

pub(super) fn music(music: Music) -> String {
    match music {
        Music::Renewing => "Your music sign-in is being renewed. What's downloaded plays meanwhile.".to_owned(),
        Music::WhenReachable => "Your music sign-in needs renewing. It will be, when your Nexus server can be reached.".to_owned(),
        Music::WhenOnline => "Your music sign-in needs renewing. It will be, when Offline mode is off.".to_owned(),
        Music::NoNewer => {
            "Your music server turned down your sign-in, and your Nexus server has no newer one. Ask whoever runs your server. What's downloaded plays meanwhile."
                .to_owned()
        }
        Music::SignInToRenew => "Your music sign-in needs renewing. Sign in to your Nexus server to renew it. What's downloaded plays meanwhile.".to_owned(),
        Music::NoneSet => "Your Nexus server has no music sign-in for you yet. Ask whoever runs it.".to_owned(),
        Music::UnusableNow => "Your music sign-in can't be used just now. What's downloaded plays meanwhile.".to_owned(),
        Music::NeedsPermission => {
            "Your music server is on your home network. To reach it, allow Nexus Music to find and connect to nearby devices. What's downloaded plays meanwhile."
                .to_owned()
        }
    }
}

/// The car's short line while a login is set aside (6.3, in the design's words).
pub(super) fn car() -> String {
    "Online music is unavailable until your sign-in is renewed".to_owned()
}

/// How recently a device in the list was used.
pub(super) fn seen(this_one: bool, signed_in: bool, last_ms: u64, now_ms: u64) -> String {
    if this_one {
        return "This device".to_owned();
    }
    if !signed_in {
        return "Signed out".to_owned();
    }
    const HOUR: u64 = 60 * 60 * 1000;
    let age = now_ms.saturating_sub(last_ms);
    match age / (24 * HOUR) {
        _ if age < HOUR => "Used in the last hour".to_owned(),
        0 => "Used today".to_owned(),
        1 => "Used yesterday".to_owned(),
        days => format!("Used {days} days ago"),
    }
}

pub(super) enum Devices {
    CantReach,
    Offline,
    Failed,
    ForcedOut { music_cut_off: bool },
    Gone,
    /// C61: a force out was sent and its answer could not be read.
    Unconfirmed,
    /// C61 (L5): the server answered, busy.
    Busy { seconds: u64 },
    /// C61 (L5): the server answered: this account is switched off.
    AccountOff,
    /// C61 (L3, L5): not signed out: the server answered and refused it, or it was never written.
    NotSignedOut,
}

pub(super) fn devices(devices: Devices) -> String {
    match devices {
        Devices::CantReach => "Your Nexus server can't be reached. Your music plays as usual.".to_owned(),
        Devices::Offline => "Offline mode is on. Turn it off to see your devices.".to_owned(),
        Devices::Failed => "Your devices couldn't be listed. Try again in a moment.".to_owned(),
        Devices::ForcedOut { music_cut_off: true } => "That device is signed out, and can no longer play your music.".to_owned(),
        Devices::ForcedOut { music_cut_off: false } => {
            "That device can no longer use Nexus Music. It still knows your music server's password: change that too.".to_owned()
        }
        Devices::Gone => "That device was already gone.".to_owned(),
        Devices::Busy { seconds } => format!("{} That device wasn't signed out.", busy(seconds)),
        Devices::AccountOff => "This account is switched off, so that device wasn't signed out. Ask whoever runs your Nexus server.".to_owned(),
        Devices::NotSignedOut => "That device wasn't signed out. Try again in a moment.".to_owned(),
        Devices::Unconfirmed => {
            "Your Nexus server's answer couldn't be read, so it isn't known whether that device was signed out. The list shows it once your server answers.".to_owned()
        }
    }
}

/// C61 (R5): a password change was sent and its answer could not be read.
pub(super) const PASSWORD_UNCONFIRMED: &str = "Your Nexus server's answer couldn't be read, so it isn't known whether your password changed. Next time you sign in, try the new one: if it doesn't work, your old one still does.";

/// What an app's Connect says when it can't link (W28).
pub(super) fn connect(reason: super::ConnectReason) -> &'static str {
    use super::ConnectReason::*;
    match reason {
        Offline => "Offline mode is on. Linking is paused.",
        Connecting => "Connecting to your Nexus server…",
        CantReach => "Can't reach your Nexus server. Linking comes back by itself when it can.",
        NoLinking => line(super::LineStatus::Unsupported),
        TooOld => "This copy of Nexus Music is too old for your Nexus server. Update it.",
        // (C28: it keeps trying, the wait doubling up to 15 minutes and then every 15 minutes.)
        Refused => "The linking connection was refused by your server or something in front of it. Nexus Music keeps trying, less often each time, up to every 15 minutes.",
    }
}

pub(super) fn line(status: super::LineStatus) -> &'static str {
    use super::LineStatus::*;
    match status {
        Disabled => "Link my devices is off.",
        Unsupported => "This Nexus server does not offer device linking.",
        Offline => "Device linking is paused while Offline is on.",
        Away => "Device linking is paused while this device is away.",
        Opening => "Connecting to your devices…",
        Ready => "Connected to your devices.",
        Unavailable | Reopening => "Device linking is unavailable. Your shared settings and saved queue can still sync when your Nexus server is reachable.",
    }
}

#[cfg(test)]
mod connect_tests {
    use super::super::ConnectReason;

    /// W28: one sentence for each reason Connect can't link, read by the PC and the phone.
    #[test]
    fn each_reason_connect_cannot_link_has_its_sentence() {
        assert_eq!(ConnectReason::Offline.words(), "Offline mode is on. Linking is paused.");
        assert_eq!(ConnectReason::Connecting.words(), "Connecting to your Nexus server…");
        assert_eq!(ConnectReason::CantReach.words(), "Can't reach your Nexus server. Linking comes back by itself when it can.");
        assert_eq!(ConnectReason::NoLinking.words(), "This Nexus server does not offer device linking.");
        assert_eq!(ConnectReason::TooOld.words(), "This copy of Nexus Music is too old for your Nexus server. Update it.");
    }
}
