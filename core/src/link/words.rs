//! What the person is told about their devices: every sentence, in one place, so that the
//! PC and the phone say the same thing of the same event.
//!
//! The only difference between them is what a device calls itself ([`Here`]).

use super::message::{SPEAKS, Tell, Why};
use super::moving::Gave;
use super::secret::Stop;
use super::steer::{Outcome, Wait};

/// What kind of device is speaking: what it calls itself in a sentence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Here {
    Pc,
    Phone,
}

impl Here {
    /// At the start of a sentence.
    pub fn this(self) -> &'static str {
        match self {
            Here::Pc => "This PC",
            Here::Phone => "This phone",
        }
    }

    /// Inside one.
    pub fn this_lower(self) -> &'static str {
        match self {
            Here::Pc => "this PC",
            Here::Phone => "this phone",
        }
    }
}

pub const RELAY_NEEDS_UPDATING: &str = "This relay needs updating before your devices can be linked.";
pub const HOST_LINK_WRONG: &str = "The host link isn't right for this relay.";
pub const SERVER_SILENT: &str = "Your devices can't be seen: the music server hasn't answered for ten minutes.";
pub const RESETTING: &str = "Resetting linking…";
pub const WAS_PUBLIC: &str = "Your devices' link could be seen by others on the music server. It has been made private and reset.";
pub const NEEDS_RESETTING: &str = "Your devices' link on the music server needs resetting, and couldn't be. It will be tried again.";
pub const RESET_HALF_DONE: &str = "Linking was reset, but the music server stopped answering before that could be confirmed. It will be asked again.";
pub const RESET_NOT_DONE: &str = "Linking couldn't be reset: the music server didn't answer. Try again.";
pub const RESET_DONE: &str = "Linking was reset. Your other devices rejoin by themselves within two minutes.";
/// Linking has stopped on this device after a fault, until the app is next started. (It
/// says nothing of the person's other devices: a stop may already have been sent to one.)
pub fn fault(here: Here) -> String {
    format!("Linking has stopped on {} until the app is next opened.", here.this_lower())
}

/// A session's stay at the relay could not be begun on this device at all.
pub const NO_STAY: &str = "This device couldn't begin to keep its place among your devices. It tries again when linking next starts.";

pub const NOT_RADIO: &str = "Radio stations can't be added from here";
pub const IN_A_JAM: &str = "Leave the jam before moving to another device";
/// A device seen before that has no place in the room: while this one has, and while it
/// is still finding its own.
pub const NOT_HERE: &str = "Not here just now";
pub const LOOKING_FOR_IT: &str = "Looking for it…";
pub const WAITING_FOR_DEVICE: &str = "Waiting for the device…";

/// Why a look came to nothing.
pub fn stopped(stop: Stop, here: Here) -> String {
    match stop {
        Stop::NotStated => "This music server doesn't say whose a playlist is or whether it is private, so devices can't be linked through it.".to_string(),
        Stop::Later => format!("Update Nexus Music on {} to link it with your other devices.", here.this_lower()),
        Stop::Mismatch => "The music server's answer about your devices' link didn't add up. It will be asked again.".to_string(),
        Stop::HasSongs => "You have a playlist named “Nexus Music link” with songs in it. Rename or delete it, and your devices can be linked.".to_string(),
        Stop::Taken => "You have a playlist named “Nexus Music link”. Rename or delete it, and your devices can be linked.".to_string(),
    }
}

pub fn no_random(here: Here) -> String {
    format!("{} couldn't make random numbers, so linking is off.", here.this())
}

/// What a device is doing, in a few words, for the list. `age_s` is how old the state is.
pub fn about(tell: &Tell, age_s: u64) -> String {
    about_player(&tell.steering, tell.busy, &tell.title, tell.playing, age_s)
}

/// Why something could not be asked of a device just now.
pub fn not_sent(wait: Wait, name: &str, here: Here) -> String {
    match wait {
        Wait::Look => format!("Looking at {name} first. Press again in a moment."),
        Wait::Busy => format!("{name} is in the middle of something. Press again in a moment."),
        Wait::Unanswered => format!("Still waiting for {name} to answer."),
        Wait::Speaks(theirs) => update_to_control(name, theirs, here, true),
    }
}

/// What is said of a device that does not speak as this one does (5.10): which of the two
/// to update. It is the one whose number is lower; this one knows it is behind when the
/// other's is higher than its own. `named`: said where the device is not already named
/// (anywhere but under its own row in the list).
pub fn update_to_control(name: &str, theirs: u64, here: Here, named: bool) -> String {
    match (theirs > SPEAKS, named) {
        (false, _) => format!("Update Nexus Music on {name} to control it from here"),
        (true, false) => format!("Update Nexus Music on {} to control it from here", here.this_lower()),
        (true, true) => format!("Update Nexus Music on {} to control {name} from here", here.this_lower()),
    }
}

/// "Play here", when the device being steered turns out not to speak as this one does:
/// nothing is moved.
pub fn update_to_move(name: &str, theirs: u64, here: Here) -> String {
    format!("{}. Nothing was moved.", update_to_control(name, theirs, here, true))
}

pub fn asked_to_pause(name: &str) -> String {
    format!("Asked {name} to pause…")
}

pub fn paused(name: &str) -> String {
    format!("Paused {name}.")
}

pub fn added(count: usize, name: &str) -> String {
    if count == 1 { format!("Added to the queue on {name}") } else { format!("Added {count} songs to the queue on {name}") }
}

/// Only call it a prefix when every entry we sent was added.
pub fn added_from_list(count: usize, sent: usize, requested: usize, name: &str) -> String {
    if sent == requested {
        return added(count, name);
    }
    let first = if count == sent { "the first " } else { "" };
    format!("Added {first}{count} of {requested} songs to the queue on {name}.")
}

pub fn sent_part_of_list(sent: usize, requested: usize, name: &str) -> String {
    format!("{name} was sent {sent} of {requested} songs to play.")
}

/// A queue played on the device being steered, of which some songs did not fit.
pub fn sent_as_many_as_fit(name: &str, left: usize) -> String {
    format!("{name} was sent as many songs as fit; {left} were left out.")
}

pub fn cannot_play_there(name: &str) -> String {
    format!("That can't be played on {name} from here")
}

/// The qualifier used beside equal device names and in their results.
pub fn device_detail(kind: crate::nexus::account::DeviceKind, id: u64) -> String {
    use crate::nexus::account::DeviceKind;
    let kind = match kind {
        DeviceKind::Pc => "PC",
        DeviceKind::Phone => "Phone",
    };
    format!("{kind} {id}")
}

pub fn moving(name: &str) -> String {
    format!("Moving what's playing to {name}…")
}

/// What the person is told when something asked of another device was not done, or what
/// became of it is not known. Nothing, when it was done: the screen shows that.
pub fn outcome(outcome: Outcome, name: &str) -> String {
    match outcome {
        Outcome::Done => String::new(),
        Outcome::Refused(Why::Changed) => format!("{name} changed before that reached it. Nothing was done."),
        Outcome::Refused(Why::Busy) => format!("{name} was in the middle of something. Nothing was done."),
        Outcome::Refused(Why::Late) => format!("That took too long to reach {name}. Nothing was done."),
        Outcome::Refused(Why::Invalid | Why::Cannot | Why::NotHost) => format!("{name} couldn't do that."),
        Outcome::Refused(Why::Empty) => nothing_to_play_on(name),

        // (Never said as a refusal; and if it were, there would be nothing to tell.)
        Outcome::Refused(Why::Nothing) => String::new(),
        Outcome::NotReached => format!("That hadn't reached {name} when checked."),
        Outcome::Unknown => format!("{name} changed, or didn't answer. Check what is playing before you press again."),
    }
}

pub(super) fn press_song_unknown(name: &str) -> String {
    format!("Couldn't confirm which song is on {name}. Nothing was done.")
}

pub(super) fn press_song_changed(name: &str) -> String {
    format!("The song on {name} changed. Check what is playing there and try again.")
}

pub(super) fn press_chain_changed(name: &str, count: usize) -> String {
    format!("Something changed on {name}. {}", press_chain_count(count))
}

pub(super) fn press_chain_count(count: usize) -> String {
    let noun = if count == 1 { "press wasn't" } else { "presses weren't" };
    format!("{count} {noun} carried out.")
}

/// An answered PC press uses the reason it actually received. A phone Play
/// that returned Cannot can be tried once the app is open on that phone.
pub(super) fn pc_press_refused(why: Why, name: &str, phone_play: bool) -> String {
    match why {
        Why::Changed => format!("The player on {name} changed before the request could be carried out. Check what’s playing there and try again. Nothing was done."),
        Why::Busy => format!("{name} was busy. Wait for it to finish and try again."),
        Why::Late => format!("That took too long to reach {name}. Check its connection and try again."),
        Why::Invalid => format!("{name} did not accept that request. Check its player and try again."),
        Why::Cannot if phone_play => phone_play_refused(name),
        Why::Cannot => format!("{name} couldn’t carry out that request. Check its player before trying again."),
        Why::NotHost => format!("{name} declined the playback request. Open Connect to see which device is playing."),
        Why::Empty => format!("{name} had nothing to play. Choose a song there and try again."),
        Why::Nothing => format!("That request had nothing to change on {name}. Check its player before trying again."),
    }
}

pub(super) fn pc_press_outcome(outcome: Outcome, name: &str, phone_play: bool) -> String {
    match outcome {
        Outcome::Done => String::new(),
        Outcome::Refused(why) => pc_press_refused(why, name, phone_play),
        Outcome::NotReached => format!("The request didn’t reach {name}. Check its connection and try again."),
        Outcome::Unknown => format!("{name} didn’t confirm the request. It may have gone through. Check what is playing there before pressing again."),
    }
}

pub(super) fn phone_play_refused(name: &str) -> String {
    format!("Couldn't start playback on {name}. Open Nexus Music there and try again.")
}

/// What the person is told when music was to move to another device. `sent` songs went,
/// and `left` did not fit.
pub fn gave(gave: Gave, name: &str, left: usize, sent: usize, here: Here) -> String {
    let (this, this_lower) = (here.this(), here.this_lower());
    match gave {
        Gave::Moved if left > 0 => format!("Playing on {name}. The next {sent} of {} songs were moved.", sent + left),
        Gave::Moved => format!("Playing on {name}."),
        Gave::StartedAndThisChanged => format!("{name} has started. {this} was given something else to do meanwhile, so it was left as it is: both may be playing."),
        Gave::StartedLate => format!("{name} has started, too late for {this_lower} to stop by itself. Both are playing."),
        Gave::Stayed(Why::Busy) => format!("{name} was in the middle of something, so nothing was moved. Still playing here."),
        // (Before the queue reached it, or after it took the queue and before it sounded.)
        Gave::Stayed(Why::Changed) => format!("{name} was given something else to do before it started. Still playing here."),
        Gave::Stayed(Why::Late) => format!("That took too long to reach {name}, so nothing was moved. Still playing here."),
        // (A queue to take over is never "nothing to do": if that is ever said of one, it was not taken.)
        Gave::Stayed(Why::Cannot | Why::Invalid | Why::Nothing | Why::NotHost | Why::Empty) => format!("{name} couldn't play that. Still playing here."),
        Gave::NotReached => format!("That hadn't reached {name} when checked. Still playing here; {name} may yet start."),
        Gave::Unknown => format!("{name} didn't answer. Still playing here; check whether {name} started too."),
    }
}

/// "Play here": what became of the pause that was to stop the other device.
pub fn took(outcome: Outcome, name: &str) -> String {
    match outcome {
        Outcome::Done => format!("Playing here. {name} is paused."),
        // (It did not know what it was told: an older version of the app.)
        Outcome::Refused(Why::Invalid) => format!("Playing here. {name} couldn't be told to stop, so it may still be playing."),
        // (It was told, and its player did not stop.)
        Outcome::Refused(Why::Cannot) => format!("Playing here. {name} couldn't be stopped, so it is still playing too."),
        Outcome::Refused(_) => format!("Playing here. {name} was given something else to do before it could be paused, so it may still be playing."),
        Outcome::NotReached | Outcome::Unknown => format!("Playing here. {name} didn't answer, so it may still be playing."),
    }
}

/// "Play here", when linking ended (the secret was reset, the sign-in changed, the relay
/// could not be reached any more) before the other device could be told to stop.
pub fn took_and_linking_ended(name: &str) -> String {
    format!("Playing here. Linking stopped before {name} could be told, so it may still be playing.")
}

/// This device's music has started on the other, and this one did not stop when asked.
pub fn gave_and_did_not_stop(name: &str, here: Here) -> String {
    format!("{name} has started, and {} couldn't be stopped. Both are playing.", here.this_lower())
}

/// "Play here", when the other device's queue could not be put in this device's player.
pub fn could_not_load_here(name: &str, here: Here) -> String {
    format!("{} couldn't load that. {name} is still playing.", here.this())
}

/// "Play here", when the device the music came from left before it could be told to stop.
pub fn took_and_it_has_left(name: &str) -> String {
    format!("Playing here. {name} is no longer there to be told, so it may still be playing.")
}

pub fn queue_never_came(name: &str) -> String {
    format!("{name} didn't answer, so nothing was moved. It may still be playing.")
}

/// F16: "This computer" on a one-host PC, when its own ten seconds ran out before the queue
/// came: true whether the host was silent, answered busy, or an earlier command was still out.
pub fn take_timed_out(name: &str) -> String {
    format!("Couldn't get the queue from {name} in time, so nothing was moved. It may still be playing.")
}

pub fn cannot_be_reached_to_move(name: &str) -> String {
    format!("{name} can't be reached, so nothing was moved.")
}

pub fn none_of_those_songs(name: &str, here: Here) -> String {
    format!("{}'s library has none of those songs. {name} is still playing.", here.this())
}

pub fn chosen_here_meanwhile(name: &str) -> String {
    format!("Something else was chosen here, so {name} was left as it is: it is still playing.")
}

pub fn did_not_start_here(name: &str, here: Here) -> String {
    format!("{} didn't start in time, so {name} was left playing.", here.this())
}

pub(super) fn steering_take_did_not_start(name: &str, here: Here) -> String {
    format!("{} didn't start in time. Check what's playing on {name} before trying again.", here.this())
}

pub fn gone(name: &str, here: Here) -> String {
    format!("{name} can't be reached any more, so the player is back on {}.", here.this_lower())
}

#[cfg(test)]
mod tests {
    use super::super::message::At;
    use super::*;

    fn state(playing: bool) -> Tell {
        Tell { re: None, ok: None, why: None, device: [7; 16], name: "Study PC".into(), speaks: SPEAKS, at: At { generation: 4, minute: 0 }, busy: false, by: None, done: false, playing, title: "Harbour Lights".into(), artist: "The Tide".into(), steering: String::new(), full: None, queue: None }
    }

    /// C56: the owner's words for a start here that lost to another device.
    #[test]
    fn a_start_that_lost_says_playback_has_moved_to_another_device() {
        assert_eq!(MOVED_ELSEWHERE, "Playback has moved to another device.");
    }

    #[test]
    fn what_a_device_is_doing_is_said_in_a_few_words() {
        assert_eq!(about(&state(true), 3), "Playing Harbour Lights");
        assert_eq!(about(&state(false), 3), "Paused on Harbour Lights");
        assert_eq!(about(&Tell { title: String::new(), ..state(false) }, 3), "Nothing playing");
        assert_eq!(about(&Tell { busy: true, ..state(true) }, 3), "In the middle of something…");
        // One that is steering another says so, whatever its own player holds.
        assert_eq!(about(&Tell { steering: "Laptop".into(), busy: true, ..state(false) }, 3), "Steering Laptop");
        // What is shown says how old it is once it is older than a look and its answer.
        assert_eq!(about(&state(true), 49), "Playing Harbour Lights");
        assert_eq!(about(&state(true), 50), "Playing Harbour Lights (as of 50 seconds ago)");
    }

    #[test]
    fn the_person_is_told_which_device_is_playing_however_a_move_ends() {
        // Every end of a move says where the music is, by name.
        for ended in [Gave::Moved, Gave::StartedAndThisChanged, Gave::StartedLate, Gave::Stayed(Why::Busy), Gave::Stayed(Why::Changed), Gave::Stayed(Why::Late), Gave::Stayed(Why::Cannot), Gave::Stayed(Why::Invalid), Gave::NotReached, Gave::Unknown] {
            for here in [Here::Pc, Here::Phone] {
                let words = gave(ended, "Study PC", 0, 12, here);
                assert!(words.contains("Study PC"), "{words}");
                let stays = words.contains("here") || words.contains(here.this()) || words.contains("Both") || words.contains(here.this_lower());
                assert_eq!(stays, ended != Gave::Moved, "{ended:?}: {words}");
            }
        }
        assert_eq!(gave(Gave::Moved, "Study PC", 2_000, 3_000, Here::Pc), "Playing on Study PC. The next 3000 of 5000 songs were moved.");
        assert_eq!(gave(Gave::StartedLate, "Study PC", 0, 1, Here::Phone), "Study PC has started, too late for this phone to stop by itself. Both are playing.");
        // "Play here": each end says the music is here, and what is known of the other.
        for ended in [Outcome::Done, Outcome::Refused(Why::Changed), Outcome::Refused(Why::Invalid), Outcome::NotReached, Outcome::Unknown] {
            let words = took(ended, "Study PC");
            assert!(words.starts_with("Playing here. Study PC "), "{words}");
            assert_eq!(words.ends_with("may still be playing."), ended != Outcome::Done, "{words}");
        }
        // A device on a version that does not know it is being told the music has moved
        // answers that it did not understand: said as what is true, not as a choice made there.
        assert_eq!(took(Outcome::Refused(Why::Invalid), "Study PC"), "Playing here. Study PC couldn't be told to stop, so it may still be playing.");
        // And anything else asked of a device that was not done says so, and why.
        for ended in [Outcome::Refused(Why::Changed), Outcome::Refused(Why::Busy), Outcome::Refused(Why::Late), Outcome::Refused(Why::Cannot), Outcome::NotReached, Outcome::Unknown] {
            assert!(outcome(ended, "Study PC").contains("Study PC"));
        }
        assert_eq!(outcome(Outcome::Done, "Study PC"), "");
    }

    #[test]
    fn a_device_calls_itself_what_it_is() {
        assert_eq!(no_random(Here::Pc), "This PC couldn't make random numbers, so linking is off.");
        assert_eq!(gone("Study PC", Here::Phone), "Study PC can't be reached any more, so the player is back on this phone.");
        assert_eq!(stopped(Stop::Later, Here::Pc), "Update Nexus Music on this PC to link it with your other devices.");
        assert_eq!(none_of_those_songs("Study PC", Here::Pc), "This PC's library has none of those songs. Study PC is still playing.");
        assert_eq!((added(1, "Den"), added(3, "Den")), ("Added to the queue on Den".to_string(), "Added 3 songs to the queue on Den".to_string()));
        assert_eq!(not_sent(Wait::Unanswered, "Den", Here::Pc), "Still waiting for Den to answer.");
    }

    /// The words a person reads after a command, a move or "Play here", pinned word for word.
    /// These fifteen were pinned only by the old device's tests (removal slice 2): a change
    /// to any of them must be seen by a test.
    #[test]
    fn the_sentences_said_after_a_command_or_a_move_are_pinned_word_for_word() {
        let (name, pc) = ("Den", Here::Pc);
        let pinned: [(String, &str); 15] = [
            (outcome(Outcome::Refused(Why::Changed), name), "Den changed before that reached it. Nothing was done."),
            (outcome(Outcome::Refused(Why::Late), name), "That took too long to reach Den. Nothing was done."),
            (outcome(Outcome::NotReached, name), "That hadn't reached Den when checked."),
            (not_sent(Wait::Busy, name, pc), "Den is in the middle of something. Press again in a moment."),
            (gave(Gave::StartedAndThisChanged, name, 0, 1, pc), "Den has started. This PC was given something else to do meanwhile, so it was left as it is: both may be playing."),
            (gave(Gave::Stayed(Why::Changed), name, 0, 1, pc), "Den was given something else to do before it started. Still playing here."),
            (gave(Gave::NotReached, name, 0, 1, pc), "That hadn't reached Den when checked. Still playing here; Den may yet start."),
            (gave(Gave::Unknown, name, 0, 1, pc), "Den didn't answer. Still playing here; check whether Den started too."),
            (took(Outcome::Refused(Why::Cannot), name), "Playing here. Den couldn't be stopped, so it is still playing too."),
            (took(Outcome::Refused(Why::Changed), name), "Playing here. Den was given something else to do before it could be paused, so it may still be playing."),
            (took(Outcome::Unknown, name), "Playing here. Den didn't answer, so it may still be playing."),
            (took_and_linking_ended(name), "Playing here. Linking stopped before Den could be told, so it may still be playing."),
            (took_and_it_has_left(name), "Playing here. Den is no longer there to be told, so it may still be playing."),
            (queue_never_came(name), "Den didn't answer, so nothing was moved. It may still be playing."),
            (did_not_start_here(name, pc), "This PC didn't start in time, so Den was left playing."),
        ];
        for (said, pinned) in pinned {
            assert_eq!(said, pinned);
        }
    }

    /// 5.10: the device to update is the one that is behind, and each sentence names it.
    #[test]
    fn a_device_of_another_generation_is_said_as_which_one_to_update() {
        // Under the device's own row in the list.
        assert_eq!(update_to_control("Study PC", 1, Here::Pc, false), "Update Nexus Music on Study PC to control it from here");
        assert_eq!(update_to_control("Study PC", SPEAKS + 1, Here::Pc, false), "Update Nexus Music on this PC to control it from here");
        assert_eq!(update_to_control("Study PC", SPEAKS + 1, Here::Phone, false), "Update Nexus Music on this phone to control it from here");
        // Anywhere else: the other device is named.
        assert_eq!(update_to_control("Study PC", 1, Here::Phone, true), "Update Nexus Music on Study PC to control it from here");
        assert_eq!(update_to_control("Study PC", SPEAKS + 1, Here::Phone, true), "Update Nexus Music on this phone to control Study PC from here");
        assert_eq!(not_sent(Wait::Speaks(1), "Den", Here::Pc), "Update Nexus Music on Den to control it from here");
        assert_eq!(not_sent(Wait::Speaks(SPEAKS + 1), "Den", Here::Pc), "Update Nexus Music on this PC to control Den from here");
        assert_eq!(update_to_move("Den", 1, Here::Pc), "Update Nexus Music on Den to control it from here. Nothing was moved.");
    }
}

/// A local Play detached the phone from the target without sending a command.
pub fn phone_took_control(name: &str) -> String {
    format!("You pressed Play here, so this phone stopped steering {name}. {name} was left as it was.")
}

/// A taker started, but the handoff fence retired or its mark failed.
pub fn started_and_kept_playing(name: &str, here: Here) -> String {
    format!("{name} has started. {} was left as it was. Both may be playing.", here.this())
}

pub fn live_about(state: &super::message::LiveState, age_s: u64) -> String {
    about_player(&state.steering, state.busy, &state.title, state.playing, age_s)
}

fn about_player(steering: &str, busy: bool, title: &str, playing: bool, age_s: u64) -> String {
    let mut about = match (steering.is_empty(), busy, title.is_empty(), playing) {
        (false, ..) => format!("Steering {steering}"),
        (_, true, _, _) => "In the middle of something…".into(),
        (_, _, true, _) => "Nothing playing".into(),
        (_, _, _, true) => format!("Playing {title}"),
        (_, _, _, false) => format!("Paused on {title}"),
    };
    if age_s >= 50 {
        about.push_str(&format!(" (as of {age_s} seconds ago)"));
    }
    about
}

pub fn pull_line_lost(name: &str) -> String {
    format!("Linking stopped before {name} could be told to pause. {name} may still be playing.")
}

/// F16 rule 4: the host answered the take's ask but sent no queue with it.
pub fn answered_without_queue(name: &str) -> String {
    format!("{name} answered without its queue, so nothing was moved. It may still be playing.")
}

pub fn cannot_get_playing_queue(name: &str) -> String {
    format!("{name} has no playing queue to move right now.")
}

/// The pulled queue audibly started after the giver's stop deadline.
pub fn took_late(name: &str) -> String {
    format!("Playing here. It started too late to tell {name} to pause, so {name} may still be playing.")
}

pub const STEERING_VIEW_CHANGED: &str = "That control was for an older player view. Check the player and press again.";

pub fn steering_presses_full(name: &str) -> String {
    format!("Too many presses are waiting for {name}. This press wasn't sent.")
}

pub fn steering_presses_dropped(name: &str, count: usize) -> String {
    let last = if count == 1 { "press wasn't" } else { "presses weren't" };
    format!("{count} queued {last} sent to {name}.")
}

pub fn remote_volume_unavailable(name: &str) -> String {
    format!("Volume on {name} can't be set from here.")
}

// One-host mode (design D2, 3.1, 3.2 and 4.6). The "Steering …" words above stay for steer mode.

/// The device line, when another device is the host.
pub fn playing_on(name: &str) -> String {
    format!("Playing on {name}")
}

/// What a device calls itself in "Play on this …" and "Music you start plays on this …".
fn this_device(here: Here) -> &'static str {
    match here {
        Here::Pc => "this computer",
        Here::Phone => "this phone",
    }
}

/// The offer, under the line for a press that did not get through.
pub fn play_on_this(here: Here) -> &'static str {
    match here {
        Here::Pc => "Play on this computer",
        Here::Phone => "Play on this phone",
    }
}

/// The top of the list with nobody the host.
pub const NOTHING_PLAYING: &str = "Nothing is playing";

/// The line under it.
pub fn music_you_start_plays(here: Here) -> String {
    format!("Music you start plays on {}.", this_device(here))
}

/// The line under the controls for a press that did not get through (4.6).
pub fn trouble(trouble: super::host::Trouble, name: &str) -> String {
    use super::host::Trouble;
    match trouble {
        Trouble::CouldNot => format!("{name} couldn't do that."),
        Trouble::DidNotGet => format!("{name} didn't get that."),
        Trouble::NotAnswering => format!("{name} isn't answering."),
        Trouble::CannotStart => format!("{name} can't be started from here."),
    }
}

/// A start pressed here that lost to a later start elsewhere (4.7; the owner's words, C56).
pub const MOVED_ELSEWHERE: &str = "Playback has moved to another device.";

/// Nothing in the player of the device picked from the list (3.1).
pub fn nothing_to_play_on(name: &str) -> String {
    format!("Nothing to play on {name}.")
}

/// Settings, when the server does not judge (3.1).
pub const SERVER_DOES_NOT_JUDGE: &str = "Your Nexus server needs an update before your devices can be linked. Each device plays by itself.";
/// Settings, when the server has linking switched off.
pub const SERVER_LINKING_OFF: &str = "Your Nexus server has device linking switched off. Each device plays by itself.";

/// Pressing a grey row under "Not here just now" in the device list.
pub fn open_first(name: &str) -> String {
    format!("Open Nexus Music on {name}, then choose it here.")
}

#[cfg(test)]
mod open_first_tests {
    use super::*;

    #[test]
    fn open_first_uses_same_words_for_any_device() {
        assert_eq!(open_first("Pocket Phone"), "Open Nexus Music on Pocket Phone, then choose it here.");
        assert_eq!(open_first("Study PC"), "Open Nexus Music on Study PC, then choose it here.");
    }
}
