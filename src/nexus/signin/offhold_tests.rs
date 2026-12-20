//! A2-OFFHOLD: once core decides Off for an account and life (the person's Switch off, or a read
//! that answers Off or not told), nothing more goes into the recap form on this device: not one
//! play, not one action, also across quit. Core's decision reaches the journal by the effects
//! worker, which can still be busy with an earlier list (an upload's Taken waited for, a window
//! callback); meanwhile the window captures and the writer writes.
//!
//! Each case runs the real machine and core (the window's press, the ask thread's answers) with
//! the worker held: its lists are taken here and not done until the case lets them go, as the
//! worker would after the Taken it was waiting for. The window's journal captures on this thread
//! and the writer's turn is played by the probe (`drain`), before the worker's and after it.
//! The journal's older tests hand core's switch to the journal directly (`journal.rs`,
//! `a_switch_off_ends_the_recap_form_in_this_run_at_once`; `writer.rs`,
//! `a_switch_off_is_kept_and_no_later_start_records_the_recap_form`): they start after the
//! interval these cover.

use super::*;
use super::tests::{profile, saved};
use crate::journal::{self, ActionTime, StarAction};
use crate::journal::tests::JournalProbe;
use nexus_core::nexus::account::{Receipt, Reply, Stamp, StampTag};
use nexus_core::nexus::events::{Kind, Sound, Stopped, recap};
use nexus_core::nexus::proto::{BackendId, Version};

const ORIGIN: &str = "https://nexus.example.org";

/// The real machine, signed in at a server that takes choices, its worker held: every list the
/// steps give stays here until the case lets it go.
struct OffRig {
    jobs: Receiver<Job>,
    held: Vec<Batch>,
}

impl OffRig {
    fn start() -> OffRig {
        let (sender, jobs) = mpsc::channel();
        *WORKER.lock().unwrap() = Some(sender);
        let app = App { version: Version::parse("0.41.0").unwrap(), kind: DeviceKind::Pc, device_name: crate::config::device_name("") };
        let mut saved = saved();
        saved.notice = None;
        let kept = Kept {
            device_secret: Some(DeviceKey { secret: DeviceSecret::from_bytes([42; 32]), backend_id: Some("5c".repeat(16)) }),
            saved: Some(saved),
            ..Kept::default()
        };
        let out = {
            let mut machine = machine();
            machine.client = Client::default();
            machine.epoch += 1;
            machine.started = true;
            machine.started_at = None;
            machine.asks.clear();
            machine.app = Some(app.clone());
            machine.client.start_with_line_at(app, kept, live::now_ms(), &given()).things
        };
        let mut rig = OffRig { jobs, held: Vec::new() };
        tell(Happened::Recap(RecapInput::Enable));
        let hello = out.iter().find_map(|thing| match thing {
            Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id),
            _ => None,
        }).unwrap_or_else(|| panic!("the start's check: {out:?}"));
        let body = proto::Hello::new(
            Version::parse("0.2.0").unwrap(), BackendId::from_hex(&"5c".repeat(16)).unwrap(), proto::SPEAKS,
            &[proto::HAS_ACCOUNTS, recap::CAPABILITY, recap::NOTICE_CAPABILITY, recap::CHOICE_CAPABILITY],
        ).unwrap().to_json().into_bytes();
        rig.answer(hello, proto::HELLO, body);
        assert!(machine().client.app_session().is_some_and(|session| session.verified), "signed in and checked");
        rig
    }

    fn answer(&mut self, ask: u64, path: &str, body: Vec<u8>) {
        let reply = call::Reply { status: 200, body: Zeroizing::new(body), server_ms: None, backend: None };
        let now = super::super::clock::Point::now();
        ask_ended(ask, None, format!("{ORIGIN}{path}"), Ok(reply), now, now);
    }

    /// What the steps since gave the worker, kept back; the choice calls among them.
    fn take(&mut self) -> Vec<(u64, Option<String>)> {
        let mut choices = Vec::new();
        while let Ok(job) = self.jobs.recv_timeout(Duration::from_millis(200)) {
            if let Job::Batch(batch) = job {
                for thing in &batch.dos {
                    if let Do::Ask(ask) = thing && ask.url.ends_with(recap::CHOICE_PATH) {
                        let body: serde_json::Value = ask.body.as_ref()
                            .map_or(serde_json::Value::Null, |body| serde_json::from_str(body.expose()).unwrap());
                        choices.push((ask.id, body["choice"].as_str().map(str::to_owned)));
                    }
                }
                self.held.push(batch);
            }
        }
        choices
    }

    /// The one read of the state asked since.
    fn read(&mut self) -> u64 {
        let found = self.take();
        let [(read, None)] = found.as_slice() else { panic!("one read of the state: {found:?}") };
        *read
    }

    /// The one press sent since.
    fn pressed(&mut self, choice: &str) -> u64 {
        let found = self.take();
        let [(press, Some(chose))] = found.as_slice() else { panic!("one press: {found:?}") };
        assert_eq!(chose, choice);
        *press
    }

    fn state(&mut self, ask: u64, recording: recap::Recording) {
        let version = if recording == recap::Recording::Accepted { recap::NOTICE_VERSION } else { 0 };
        let saved = saved();
        let receipt = Receipt {
            stamp: Stamp {
                backend: BackendId::from_hex(&saved.backend_id).unwrap(), restore: saved.restore, account: saved.account,
                life: saved.life, change: 1, tag: StampTag::from_bytes([1; 32]),
            },
            music_login_count: 3,
        };
        let reply = Reply::Done { result: recap::RecapState { version, account_full: false, recording, in_comparisons: true }, receipt };
        self.answer(ask, recap::CHOICE_PATH, serde_json::to_vec(&reply).unwrap());
    }

    /// Core's switches in the lists held so far, in order (`true` for on).
    fn switches(&self) -> Vec<bool> {
        self.held.iter().flat_map(|batch| &batch.recap).filter_map(|(effect, _)| match effect {
            RecapJournalDo::SwitchOn { .. } => Some(true),
            RecapJournalDo::SwitchOff { .. } => Some(false),
            _ => None,
        }).collect()
    }

    /// How many lists held come before core's last switch off.
    fn before_the_off(&self) -> usize {
        self.held.iter().rposition(|batch| batch.recap.iter().any(|(effect, _)| matches!(effect, RecapJournalDo::SwitchOff { .. })))
            .expect("core's off held")
    }

    /// The worker done waiting: the first `lists` lists held, handed to the journal in order as
    /// it hands them (on the window's thread; this one).
    fn let_go(&mut self, lists: usize) {
        for batch in self.held.drain(..lists.min(self.held.len())) {
            for (effect, decision) in batch.recap {
                if matches!(effect, RecapJournalDo::SwitchOn { .. } | RecapJournalDo::SwitchOff { .. }) {
                    let _ = journal::handle_recap_decided(effect, decision, |_| {});
                }
            }
        }
    }

    fn let_all_go(&mut self) {
        self.take();
        self.let_go(usize::MAX);
    }
}

impl Drop for OffRig {
    fn drop(&mut self) {
        *WORKER.lock().unwrap() = None;
        // The machine left as a start finds it, nothing signed in: a later test's list must not
        // publish this rig's session (`app_calls::publish` compares with the machine's).
        let mut machine = machine();
        machine.client = Client::default();
        machine.epoch += 1;
        machine.started = false;
        machine.started_at = None;
        machine.asks.clear();
        machine.app = None;
        machine.session = None;
        machine.recap = None;
        machine.recap_choice = None;
        machine.held = None;
    }
}

/// How core decides Off.
#[derive(Clone, Copy, Debug)]
enum Way {
    /// The person's Switch off (the read had said on).
    Press,
    /// A read that answers off (switched off on another device).
    ReadOff,
    /// A read that answers not told.
    ReadNotTold,
}

fn song(id: &str) -> crate::subsonic::Song {
    crate::subsonic::Song { id: id.into(), title: id.into(), duration: 200, ..Default::default() }
}

/// A start of `id` with the sound its player gave, heard for three seconds.
fn play_sounded(token: u64, id: &str, sound: Sound) {
    journal::source(token, sound, true);
    play(token, id);
}

/// A start of `id`, heard for three seconds (a recap checkpoint's worth); no sound given for it.
fn play(token: u64, id: &str) {
    journal::started(token, &song(id), "", None, 0., 0., None);
    journal::sample(3., 3.);
}

/// An action of each kind the window records: a download and a like.
fn act() {
    if let Some(time) = ActionTime::now() {
        time.download(true, "downloaded-meanwhile");
    }
    if let Some(like) = StarAction::now() {
        // The window's key for a song (`StarAction::record`, core `LikeTarget::from_subsonic`).
        like.record("id", "liked-meanwhile", true, false);
    }
}

/// Dropped in this order: the probe and the worker's line before the lock (`_one`, last) lets the
/// next case in.
struct Case {
    dir: std::path::PathBuf,
    root: std::path::PathBuf,
    probe: JournalProbe,
    rig: OffRig,
    /// The recap journal's files once the play before the off was kept.
    before: std::collections::BTreeMap<std::path::PathBuf, String>,
    /// The Switch off out, for `Way::Press`.
    press: Option<u64>,
    _one: std::sync::MutexGuard<'static, ()>,
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A play in the recap form kept, still playing; then core decides Off by `way` and its lists
/// are held by the worker.
fn decided_off(way: Way, name: &str) -> Case {
    let (one, dir, _paths) = profile(name);
    let root = dir.join("listening-journal");
    let saved = saved();
    let account = JournalAccount { backend_id: BackendId::from_hex(&saved.backend_id).unwrap(), account: saved.account };
    let probe = JournalProbe::window(account, saved.life);
    play(1, "before");
    probe.drain(&root);
    assert_eq!(probe.recap_songs(&root), ["before"], "on: the recap form");
    assert_eq!(probe.kept(&root), (true, false), "on: the switch kept");
    let before = probe.recap_files(&root);
    let mut rig = OffRig::start();
    let read = rig.read();
    let mut press = None;
    match way {
        Way::Press => {
            rig.state(read, recap::Recording::On);
            rig.take();
            assert_eq!(rig.switches(), [true], "the read: on");
            tell(Happened::Recap(RecapInput::Choose(RecapPress::SwitchOff)));
            press = Some(rig.pressed("off"));
        }
        Way::ReadOff => {
            rig.state(read, recap::Recording::Off);
            rig.take();
        }
        Way::ReadNotTold => {
            rig.state(read, recap::Recording::NotTold);
            rig.take();
        }
    }
    assert_eq!(rig.switches().last(), Some(&false), "{way:?}: core decided off");
    Case { _one: one, dir, root, probe, rig, before, press }
}

/// The window, after core's off and before the worker hands it on: a Next (the play before
/// stopped, the next started), a start the person chose, three seconds heard, a download and a
/// like.
fn the_window_meanwhile() {
    journal::stop(Stopped::Next);
    play(2, "next");
    journal::stop(Stopped::AnotherChoice);
    play(3, "chosen");
    act();
}

fn nothing_more_in_the_recap_form(way: Way, name: &str) {
    let mut case = decided_off(way, name);
    the_window_meanwhile();
    case.probe.drain(&case.root);
    assert_eq!(case.probe.recap_files(&case.root), case.before, "{way:?}: nothing more in the recap form, before the worker hands the off on");
    assert_eq!(case.probe.ordinary_songs(&case.root), ["next", "chosen"], "{way:?}: the plays kept in the ordinary form");
    case.rig.let_all_go();
    journal::stop(Stopped::Stopped);
    case.probe.drain(&case.root);
    assert_eq!(case.probe.recap_files(&case.root), case.before, "{way:?}: nor once it has");
    assert_eq!(case.probe.kept(&case.root), (false, true), "{way:?}: off kept");
    journal::closing_turn();
}

#[test]
fn a_switch_off_pressed_while_the_worker_waits_records_nothing_more_in_the_recap_form() {
    nothing_more_in_the_recap_form(Way::Press, "offhold-press");
}

#[test]
fn a_read_answering_off_while_the_worker_waits_records_nothing_more_in_the_recap_form() {
    nothing_more_in_the_recap_form(Way::ReadOff, "offhold-read-off");
}

#[test]
fn a_read_answering_not_told_while_the_worker_waits_records_nothing_more_in_the_recap_form() {
    nothing_more_in_the_recap_form(Way::ReadNotTold, "offhold-read-not-told");
}

/// The read's on was decided before the press's off: handed on after it, it does not lift the
/// off. A later on, decided and kept, does: the plays after it are detailed again.
#[test]
fn an_older_on_handed_on_after_an_off_does_not_lift_it_and_a_later_on_does() {
    let mut case = decided_off(Way::Press, "offhold-older-on");
    let older = case.rig.before_the_off();
    case.rig.let_go(older);
    the_window_meanwhile();
    case.probe.drain(&case.root);
    assert_eq!(case.probe.recap_files(&case.root), case.before, "the read's older on handed on: still nothing in the recap form");
    case.rig.let_all_go();
    case.probe.drain(&case.root);
    assert_eq!(case.probe.kept(&case.root), (false, true), "off kept");
    // The press answered: off. Then Switch on, answered on, kept by the journal.
    case.rig.state(case.press.unwrap(), recap::Recording::Off);
    tell(Happened::Recap(RecapInput::Choose(RecapPress::SwitchOn)));
    let on = case.rig.pressed("on");
    case.rig.state(on, recap::Recording::Accepted);
    case.rig.let_all_go();
    case.probe.drain(&case.root);
    assert_eq!(case.probe.kept(&case.root), (true, false), "on kept");
    journal::stop(Stopped::Next);
    play(4, "after-on");
    act();
    journal::stop(Stopped::Stopped);
    case.probe.drain(&case.root);
    assert_eq!(case.probe.recap_songs(&case.root), ["before", "after-on"], "on again: the recap form");
    let actions = serde_json::to_string(&case.probe.stored_actions(&case.root)).unwrap();
    assert!(actions.contains("liked-meanwhile") && actions.contains("downloaded-meanwhile"),
        "on again: the like and the download recorded (the off case's control): {actions}");
    journal::closing_turn();
}

/// Quit while the worker still holds core's off: the play stopped by the quit is not kept in the
/// recap form, and the off is kept on disk for the next start.
#[test]
fn quit_with_an_off_not_yet_handed_on_records_nothing_in_the_recap_form() {
    for way in [Way::Press, Way::ReadOff] {
        let case = decided_off(way, &format!("offhold-quit-{way:?}"));
        journal::closing_turn();
        case.probe.drain(&case.root);
        assert_eq!(case.probe.recap_files(&case.root), case.before, "{way:?}: the play the quit stopped is not in the recap form");
        assert_eq!(case.probe.kept(&case.root), (false, true), "{way:?}: off kept for the next start");
    }
}

/// Off kept; a search begun, its results not yet in; then Switch on, answered on and kept by the
/// journal. (The play before the off is still open: the probe's next writer, a new one at each
/// drain, closes it in the recap form, as a restart would; it was played under the yes. So these
/// cases look at the search's own rows, not at the recap journal's files.)
fn a_search_begun_while_off_then_on(name: &str) -> Case {
    let mut case = decided_off(Way::Press, name);
    case.rig.let_all_go();
    case.probe.drain(&case.root);
    assert_eq!(case.probe.kept(&case.root), (false, true), "off kept");
    case.rig.state(case.press.unwrap(), recap::Recording::Off);
    journal::begin_search("copper rooms", true);
    tell(Happened::Recap(RecapInput::Choose(RecapPress::SwitchOn)));
    let on = case.rig.pressed("on");
    case.rig.state(on, recap::Recording::Accepted);
    case.rig.let_all_go();
    case.probe.drain(&case.root);
    assert_eq!(case.probe.kept(&case.root), (true, false), "on kept before the search finished");
    assert_eq!(case.probe.searches(&case.root), (Vec::new(), Vec::new()), "the search not yet written");
    case
}

const SEARCHED: [&str; 2] = ["copper rooms in Library", "copper rooms in Requests"];

/// A search begun while Off whose results come in after an On is kept: done while Off, it stays in
/// the ordinary form (its words and time are the Off's), the library's row and the Requests one.
#[test]
fn a_search_begun_while_off_stays_ordinary_when_an_on_is_kept_before_its_results() {
    let case = a_search_begun_while_off_then_on("offhold-search-results");
    journal::search_results(journal::search_ticket("copper rooms"), 3, Some(1));
    case.probe.drain(&case.root);
    assert_eq!(case.probe.searches(&case.root), (SEARCHED.map(String::from).to_vec(), Vec::new()),
        "the search begun while off: in the ordinary form, not the recap form");
    journal::closing_turn();
}

/// The same search still waiting for its results at quit: the quit's flush keeps it ordinary.
#[test]
fn a_search_begun_while_off_stays_ordinary_when_quit_flushes_it_after_an_on() {
    let case = a_search_begun_while_off_then_on("offhold-search-quit");
    journal::closing_turn();
    case.probe.drain(&case.root);
    assert_eq!(case.probe.searches(&case.root), (SEARCHED.map(String::from).to_vec(), Vec::new()),
        "the search flushed at quit: in the ordinary form, not the recap form");
}

/// A start offline where only the kept marker says Off (no decision of core's in this run): a
/// search begun then, an On decided and kept before its results: ordinary.
#[test]
fn a_search_begun_offline_under_the_kept_off_stays_ordinary_when_an_on_is_kept_before_its_results() {
    let (_one, dir, _paths) = profile("offhold-search-offline");
    let root = dir.join("listening-journal");
    let saved = saved();
    let account = JournalAccount { backend_id: BackendId::from_hex(&saved.backend_id).unwrap(), account: saved.account };
    let probe = JournalProbe::window(account, saved.life);
    for (effect, decision) in journal::recap_decided(vec![RecapJournalDo::SwitchOff { account, life: saved.life }]) {
        let _ = journal::handle_recap_decided(effect, decision, |_| {});
    }
    journal::closing_turn();
    probe.drain(&root);
    assert_eq!(probe.kept(&root), (false, true), "the last run: off kept");
    probe.restart_offline(&root);
    assert!(!journal::recording_recap(), "offline under the kept off: not recording the recap form");
    journal::begin_search("copper rooms", true);
    for (effect, decision) in journal::recap_decided(vec![RecapJournalDo::SwitchOn { account, life: saved.life }]) {
        let _ = journal::handle_recap_decided(effect, decision, |_| {});
    }
    probe.drain(&root);
    assert_eq!(probe.kept(&root), (true, false), "on kept before the search finished");
    let on_kept = probe.recap_files(&root);
    journal::search_results(journal::search_ticket("copper rooms"), 3, Some(1));
    probe.drain(&root);
    assert_eq!(probe.recap_files(&root), on_kept, "the search begun under the kept off: nothing in the recap form");
    assert_eq!(probe.searches(&root), (SEARCHED.map(String::from).to_vec(), Vec::new()), "the search in the ordinary form");
    journal::closing_turn();
    drop(probe);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Captured while On and still queued for the writer when core decides Off, the off not yet
/// handed on (nothing on disk says off): a stop, a start with its sound, three seconds heard, a
/// download and a like. The capture's check cannot act (all of it was captured while on), nor the
/// kept marker: this is the writer's own check of the hold.
fn captured_while_on_then_off_decided(name: &str, sound: Option<Sound>) -> (Vec<Kind>, usize) {
    let (_one, dir, _paths) = profile(name);
    let root = dir.join("listening-journal");
    let saved = saved();
    let account = JournalAccount { backend_id: BackendId::from_hex(&saved.backend_id).unwrap(), account: saved.account };
    let probe = JournalProbe::window(account, saved.life);
    play_sounded(1, "before", Sound::Streamed);
    probe.drain(&root);
    assert_eq!(probe.recap_songs(&root), ["before"], "on: the recap form");
    let before = probe.recap_files(&root);
    journal::stop(Stopped::Next);
    match sound {
        Some(sound) => play_sounded(2, "queued", sound),
        None => play(2, "queued"),
    }
    act();
    assert_eq!(journal::recap_decided(vec![RecapJournalDo::SwitchOff { account, life: saved.life }]).len(), 1);
    probe.drain(&root);
    assert_eq!(probe.kept(&root), (true, false), "the off not handed on: the switch still kept");
    assert_eq!(probe.recap_files(&root), before, "queued while on, written after core's off: nothing more in the recap form");
    let rows = probe.ordinary_rows(&root);
    journal::closing_turn();
    probe.drain(&root);
    assert_eq!(probe.recap_files(&root), before, "nor at quit");
    drop(probe);
    let _ = std::fs::remove_dir_all(&dir);
    rows
}

fn starts(rows: &[Kind]) -> Vec<(String, Sound)> {
    rows.iter().filter_map(|row| match row {
        Kind::Start { song_id, sound, .. } => Some((song_id.clone(), *sound)),
        _ => None,
    }).collect()
}

#[test]
fn what_was_queued_while_on_when_core_decides_off_is_written_in_the_ordinary_form() {
    let (rows, skipped) = captured_while_on_then_off_decided("offhold-writer-guard", Some(Sound::KeptCopy));
    assert_eq!((starts(&rows), skipped), (vec![("queued".to_owned(), Sound::KeptCopy)], 0), "the start in the ordinary form");
}

/// The same with no sound given for the start (the window captures it as unknown while on, as the
/// recap form allows): the ordinary form needs one, so it reads back with the ordinary capture's.
#[test]
fn a_start_queued_while_on_without_its_sound_reads_back_from_the_ordinary_form() {
    let (rows, skipped) = captured_while_on_then_off_decided("offhold-unsounded", None);
    assert_eq!((starts(&rows), skipped), (vec![("queued".to_owned(), Sound::Streamed)], 0), "the start read back from the ordinary form");
}
