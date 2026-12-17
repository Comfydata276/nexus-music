//! O1 (18 Dec): "Guests can steer" switched off refuses every verb a guest steers by, and a song
//! asked for to play next, wherever the press is when it goes off: before the server has taken
//! it, between the server and the host, and between the host and its window. Nothing changes in
//! the queue or at the player, and the guest is told `not_allowed`, as for the one or two verbs
//! the other tests press.
//!
//! A verb added later cannot pass by unseen: [`gate`] and [`gate_at_host`] have no wildcard arm,
//! so a new one does not compile until its gate is decided there, and
//! [`every_verb_is_in_the_tables`] reads the verbs from the wire's own lists and fails until a
//! press of it is in [`playing_presses`] and [`waiting_presses`].

use super::host::{Party, entry_of, pressed, shown_to};
use super::*;
use crate::nexus::jam::app::{AddSong, MoveTo, OnEntry, OnSong, Repeat, RepeatTo, SeekTo, Switch, Withdraw};
use crate::nexus::jam::host::Do;

/// What a guest presses: a verb it steers by, or a song to play next.
#[derive(Clone, Debug)]
enum Press {
    Steer(guest::Act),
    Next,
}

/// Whether "Guests can steer" holds a press back.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Gate {
    Steers,
    Free,
}

/// The gate of each verb a guest says, decided here verb by verb. No wildcard arm: a verb added
/// to `guest::Act` does not compile until its gate is decided.
fn gate(act: &guest::Act) -> Gate {
    use guest::Act;
    match act {
        Act::Play(_) => Gate::Steers,
        Act::Pause(_) => Gate::Steers,
        Act::Skip(_) => Gate::Steers,
        Act::Back(_) => Gate::Steers,
        Act::Seek(_) => Gate::Steers,
        Act::Jump(_) => Gate::Steers,
        Act::Remove(_) => Gate::Steers,
        Act::Move(_) => Gate::Steers,
        Act::Clear(_) => Gate::Steers,
        Act::Shuffle(_) => Gate::Steers,
        Act::Repeat(_) => Gate::Steers,
    }
}

/// The same of what the server sends the host, which the host's own rule reads by
/// [`Change::steers`]. No wildcard arm either.
fn gate_at_host(change: &Change) -> Gate {
    match change {
        Change::Add(add) if add.next => Gate::Steers,
        Change::Add(_) => Gate::Free,
        Change::Withdraw(_) => Gate::Free,
        Change::Play(_) => Gate::Steers,
        Change::Pause(_) => Gate::Steers,
        Change::Skip(_) => Gate::Steers,
        Change::Back(_) => Gate::Steers,
        Change::Seek(_) => Gate::Steers,
        Change::Jump(_) => Gate::Steers,
        Change::Remove(_) => Gate::Steers,
        Change::Move(_) => Gate::Steers,
        Change::Clear(_) => Gate::Steers,
        Change::Shuffle(_) => Gate::Steers,
        Change::Repeat(_) => Gate::Steers,
    }
}

/// What the server sends on for a guest's verb.
fn change_of(act: guest::Act) -> Change {
    use guest::Act;
    match act {
        Act::Play(on) => Change::Play(on),
        Act::Pause(on) => Change::Pause(on),
        Act::Skip(on) => Change::Skip(on),
        Act::Back(on) => Change::Back(on),
        Act::Seek(to) => Change::Seek(to),
        Act::Jump(on) => Change::Jump(on),
        Act::Remove(on) => Change::Remove(on),
        Act::Move(to) => Change::Move(to),
        Act::Clear(nothing) => Change::Clear(nothing),
        Act::Shuffle(on) => Change::Shuffle(on),
        Act::Repeat(to) => Change::Repeat(to),
    }
}

/// The words of a `says!` list, read from its source: the wire's own list of verbs.
fn words(source: &str, opening: &str) -> Vec<String> {
    let (_, block) = source.split_once(opening).unwrap_or_else(|| panic!("`{opening}` is not in the source"));
    let mut words: Vec<String> = block.lines().map(str::trim).take_while(|line| !line.starts_with('}'))
        .filter_map(|line| line.split_once("=> \"").and_then(|(_, word)| word.split_once('"')).map(|(word, _)| word.to_owned()))
        .collect();
    assert!(words.len() > 1, "`{opening}` read as {words:?}");
    words.sort();
    words
}

/// The word a verb goes on the wire as.
fn word(said: &impl serde::Serialize) -> String {
    let value = serde_json::to_value(said).expect("in form");
    let words: Vec<_> = value.as_object().expect("a word and what it says").keys().cloned().collect();
    assert_eq!(words.len(), 1, "{words:?}");
    words[0].clone()
}

/// A Jam playing A, with B queued by hand and C next on the album, and Sam, who steers. Paused
/// by the host, if `paused`, so that a Play has something to do.
fn playing(paused: bool) -> (Party, Guest) {
    let mut party = Party::playing();
    let sam = party.join("Sam");
    if paused {
        let todo = party.host.player(party.deck.facts(), false, false, party.rig.now);
        party.perform(todo);
        party.settle();
    }
    (party, sam)
}

/// One press of each verb, and one to play next, each one that the server and the host take
/// while steering is on, against what `playing` shows. (Play is pressed on a paused song.)
fn playing_presses(view: &View) -> Vec<Press> {
    use guest::Act;
    let a = view.now.as_ref().expect("playing").song;
    let on = OnSong { song: Some(a) };
    let c = entry_of(view, "C");
    [
        Act::Play(on.clone()),
        Act::Pause(on.clone()),
        Act::Skip(on.clone()),
        Act::Back(on),
        Act::Seek(SeekTo { song: a, to_ms: 30_000 }),
        Act::Jump(OnEntry { entry: c }),
        Act::Remove(OnEntry { entry: c }),
        Act::Move(MoveTo { entry: c, after: None }),
        Act::Clear(Default::default()),
        Act::Shuffle(Switch { on: true }),
        Act::Repeat(RepeatTo { mode: Repeat::All }),
    ].into_iter().map(Press::Steer).chain([Press::Next]).collect()
}

/// A Jam begun in silence, with Jo's D and E waiting, and Sam, who steers.
fn waiting() -> (Party, Guest) {
    let mut party = Party::new();
    let (mut jo, sam) = (party.join("Jo"), party.join("Sam"));
    for id in ["D", "E"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    assert_eq!(party.board(&sam), "Waiting: D(Jo) E(Jo)");
    (party, sam)
}

/// One press of each verb, and one to play next, against what `waiting` shows. Skip, back, seek,
/// shuffle and repeat are refused while nothing plays even with steering on; they are pressed
/// all the same, since with it off the answer is to be `not_allowed`, as for the rest.
fn waiting_presses(view: &View) -> Vec<Press> {
    use guest::Act;
    let none = OnSong { song: None };
    let (d, e) = (entry_of(view, "D"), entry_of(view, "E"));
    [
        Act::Play(none.clone()),
        Act::Pause(none.clone()),
        Act::Skip(none.clone()),
        Act::Back(none),
        Act::Seek(SeekTo { song: d, to_ms: 30_000 }),
        Act::Jump(OnEntry { entry: d }),
        Act::Remove(OnEntry { entry: d }),
        Act::Move(MoveTo { entry: e, after: None }),
        Act::Clear(Default::default()),
        Act::Shuffle(Switch { on: true }),
        Act::Repeat(RepeatTo { mode: Repeat::All }),
    ].into_iter().map(Press::Steer).chain([Press::Next]).collect()
}

/// What a press says on the wire, against this state of what the guest was shown. A song to
/// play next is F, found first.
fn said(party: &mut Party, guest: &mut Guest, revision: u64, press: &Press) -> impl FnOnce(u64, &Welcome) -> FromGuest + use<> {
    let (act, handle) = match press {
        Press::Steer(act) => (Some(act.clone()), None),
        Press::Next => (None, Some(party.handle(guest, "F"))),
    };
    move |n, welcome| match (act, handle) {
        (Some(act), _) => FromGuest::Steer(guest::Steer { n, run: welcome.run, generation: welcome.generation, revision, r#do: act }),
        (None, Some(handle)) => FromGuest::Add(guest::Add { n, run: welcome.run, generation: welcome.generation, handle, next: true }),
        (None, None) => unreachable!(),
    }
}

/// A press as the server hands it to the host, held back from the host; `None` if the server
/// does not let it through.
fn held(party: &mut Party, guest: &mut Guest, revision: u64, press: &Press) -> Option<Apply> {
    let said = said(party, guest, revision, press);
    party.rig.seen.clear();
    guest.n += 1;
    party.rig.say(guest.conn, said(guest.n, &guest.welcome));
    let mut applies = party.rig.applies();
    assert!(applies.len() <= 1, "{applies:?}");
    applies.pop()
}

/// Everything of the queue and the player that a guest is shown, and the host's own queue.
fn still(party: &mut Party, guest: &Guest) -> String {
    let view = party.view(guest);
    let entries = |entries: &[guest::Entry]| entries.iter().map(|entry| format!("{:?}/{:?}", entry.entry, entry.by)).collect::<Vec<_>>().join(" ");
    format!(
        "deck {} at {}; {:?} now {:?} queue [{}] later [{}] shuffle {} repeat {:?}",
        party.deck.order(), party.deck.at, view.state, view.now.as_ref().map(|now| (now.song, now.duration_ms)),
        entries(&view.queue), entries(&view.later), view.shuffle, view.repeat,
    )
}

/// What the host answered of this op since `from`, in order.
fn answers(party: &Party, from: usize, op: u64) -> Vec<Result<(), WhyNot>> {
    party.sent[from..].iter().filter_map(|text| match FromHost::read(text.as_bytes()).expect("one the server reads") {
        FromHost::Applied(it) if it.op == op => Some(Ok(())),
        FromHost::Refused(it) if it.op == op => Some(Err(it.why)),
        _ => None,
    }).collect()
}

/// The edits in what the host asks of its window.
fn edits(todo: &[Do]) -> Vec<u64> {
    todo.iter().filter_map(|what| match what {
        Do::Queue { edit, .. } | Do::Take { edit, .. } | Do::Steer { edit, .. } | Do::Play(_, Some(edit)) | Do::Jump(_, Some(edit), _) => Some(*edit),
        _ => None,
    }).collect()
}

fn switch_off(party: &mut Party) {
    let off = party.host.let_steer(false, party.rig.now);
    party.perform(off);
}

fn last_told(party: &Party, guest: &Guest) -> Option<Outcome> {
    outcomes(&told(&party.rig.seen, guest.conn)).last().copied()
}

/// Whoever adds a verb to the wire finds it here: every verb the guests' and the host's lists
/// have is pressed in both tables, every one of them is steering, and the host's own rule
/// agrees with the gates decided in this file.
#[test]
fn every_verb_is_in_the_tables() {
    let acts = words(include_str!("../guest.rs"), "Act {");
    assert_eq!(acts.len(), 11, "eleven verbs today: {acts:?}");
    let (mut party, sam) = playing(false);
    let playing_view = shown_to(&mut party, &sam);
    let (mut party, sam) = waiting();
    let waiting_view = shown_to(&mut party, &sam);
    for presses in [playing_presses(&playing_view), waiting_presses(&waiting_view)] {
        let mut pressed: Vec<String> = presses.iter().filter_map(|press| match press {
            Press::Steer(act) => {
                assert_eq!(gate(act), Gate::Steers, "{act:?}");
                Some(word(act))
            }
            Press::Next => None,
        }).collect();
        pressed.sort();
        assert_eq!(pressed, acts, "every verb a guest says, once each");
        assert!(presses.iter().any(|press| matches!(press, Press::Next)), "and a song to play next");
    }
    // At the host: the same verbs, and an add and a take back, which are not steering unless the
    // add is to play next.
    let add = |next| Change::Add(AddSong { handle: handle(1), query: 1, library: 7, next });
    let changes: Vec<Change> = playing_presses(&playing_view).into_iter()
        .filter_map(|press| if let Press::Steer(act) = press { Some(change_of(act)) } else { None })
        .chain([add(true), add(false), Change::Withdraw(Withdraw { pick: song(1) })]).collect();
    let mut sent: Vec<String> = changes.iter().map(word).collect();
    sent.sort();
    sent.dedup();
    assert_eq!(sent, words(include_str!("../app.rs"), "says!(Change {"), "every change the server sends the host");
    for change in &changes {
        assert_eq!(change.steers(), gate_at_host(change) == Gate::Steers, "the host's rule for {change:?}");
    }
}

/// Switched off before the press: the server refuses every one `not_allowed`, sends nothing on
/// to the host, and nothing changes; adding to the end goes on.
#[test]
fn with_steering_off_the_server_refuses_every_verb() {
    let cases: [(&str, fn() -> (Party, Guest), fn(&View) -> Vec<Press>); 2] =
        [("playing", || playing(false), playing_presses), ("waiting", waiting, waiting_presses)];
    for (mode, ready, presses) in cases {
        let (mut party, mut sam) = ready();
        switch_off(&mut party);
        party.settle();
        let view = shown_to(&mut party, &sam);
        assert!(!view.steer, "{mode}: the guests are shown it is off");
        let before = still(&mut party, &sam);
        for press in presses(&view) {
            let applies = party.applies.len();
            let said = said(&mut party, &mut sam, view.revision, &press);
            assert_eq!(party.ask(&mut sam, said), Outcome::NotAllowed, "{mode}: {press:?}");
            assert_eq!(party.applies.len(), applies, "{mode}: {press:?} is not sent to the host");
            assert_eq!(still(&mut party, &sam), before, "{mode}: {press:?} changes nothing");
        }
        assert_eq!(party.add(&mut sam, "G"), Outcome::Added, "{mode}: adding goes on");
    }
}

/// Switched off after the server let the press through and before the host has it: the host
/// refuses it `not_allowed` and does nothing at its player, and the guest is told so. Each press
/// is first shown to be made, in a Jam of its own, while steering is on.
#[test]
fn steering_switched_off_on_the_way_to_the_host_is_refused_there() {
    let cases: [(&str, fn(bool) -> (Party, Guest), fn(&View) -> Vec<Press>); 2] =
        [("playing", playing, playing_presses), ("waiting", |_| waiting(), waiting_presses)];
    for (mode, ready, presses) in cases {
        let (mut party, sam) = ready(false);
        let count = presses(&shown_to(&mut party, &sam)).len();
        for at in 0..count {
            let paused = mode == "playing" && at == 0;
            // On: the server lets it through, and the host takes it (or, while nothing plays,
            // refuses it for what it is, not for steering).
            let (mut party, mut sam) = ready(paused);
            let view = shown_to(&mut party, &sam);
            let press = presses(&view).swap_remove(at);
            let from = party.sent.len();
            let taken = held(&mut party, &mut sam, view.revision, &press);
            if let Some(apply) = taken {
                let op = apply.op;
                party.host.told(ToHost::Apply(apply), party.rig.now);
                assert_ne!(answers(&party, from, op).first().copied().unwrap_or(Ok(())), Err(WhyNot::NotAllowed), "{mode}: {press:?} while on");
            }
            // Off on the way.
            let (mut party, mut sam) = ready(paused);
            let view = shown_to(&mut party, &sam);
            let press = presses(&view).swap_remove(at);
            let before = still(&mut party, &sam);
            let (apply, genuine) = match held(&mut party, &mut sam, view.revision, &press) {
                Some(apply) => (apply, true),
                // The server refuses this one while nothing plays even with steering on: the
                // host is sent it all the same, as a server that let it through would.
                None => {
                    let Press::Steer(act) = &press else { panic!("{mode}: {press:?} not let through") };
                    let template = pressed(&mut party, &mut sam, view.revision, guest::Act::Pause(OnSong { song: None }));
                    (Apply { op: template.op + 100, change: change_of(act.clone()), ..template }, false)
                }
            };
            switch_off(&mut party);
            party.rig.seen.clear();
            let (op, from) = (apply.op, party.sent.len());
            let todo = party.host.told(ToHost::Apply(apply), party.rig.now);
            assert!(todo.is_empty(), "{mode}: {press:?} is not made at the player: {} to do", todo.len());
            party.settle();
            assert_eq!(answers(&party, from, op), [Err(WhyNot::NotAllowed)], "{mode}: {press:?}");
            if genuine {
                assert_eq!(last_told(&party, &sam), Some(Outcome::NotAllowed), "{mode}: {press:?}: the guest is told");
            }
            assert_eq!(still(&mut party, &sam), before, "{mode}: {press:?} changes nothing");
        }
    }
}

/// Switched off after the host took the press and before its window comes to it: the window's
/// own check refuses it, the guest has one answer, `not_allowed`, and nothing is made. Every
/// press that leaves an edit to the window: all of them while a song plays, and Play and Jump
/// (which begin a request) while nothing does.
#[test]
fn steering_switched_off_before_the_window_comes_to_a_press_makes_nothing() {
    let mut rows: Vec<(&str, usize)> = (0..12).map(|at| ("playing", at)).collect();
    rows.extend([("waiting", 0), ("waiting", 5)]);
    for (mode, at) in rows {
        let ready = || if mode == "playing" { playing(at == 0) } else { waiting() };
        let presses = |view: &View| if mode == "playing" { playing_presses(view) } else { waiting_presses(view) };
        // On: the window makes it.
        let (mut party, mut sam) = ready();
        let view = shown_to(&mut party, &sam);
        let press = presses(&view).swap_remove(at);
        let apply = held(&mut party, &mut sam, view.revision, &press).unwrap_or_else(|| panic!("{mode}: {press:?} let through"));
        let (op, from) = (apply.op, party.sent.len());
        let todo = party.host.told(ToHost::Apply(apply), party.rig.now);
        assert_eq!(edits(&todo).len(), 1, "{mode}: {press:?} is an edit at the window");
        party.perform(todo);
        party.settle();
        assert_eq!(answers(&party, from, op), [Ok(())], "{mode}: {press:?} made while on");
        // Off between the host and its window.
        let (mut party, mut sam) = ready();
        let view = shown_to(&mut party, &sam);
        let press = presses(&view).swap_remove(at);
        let before = still(&mut party, &sam);
        let apply = held(&mut party, &mut sam, view.revision, &press).expect("let through");
        let (op, from) = (apply.op, party.sent.len());
        let todo = party.host.told(ToHost::Apply(apply), party.rig.now);
        let edit = edits(&todo)[0];
        switch_off(&mut party);
        assert!(!party.host.edits(edit, party.rig.now), "{mode}: {press:?}: the window may not make it");
        party.perform(todo);
        party.settle();
        assert_eq!(answers(&party, from, op), [Err(WhyNot::NotAllowed)], "{mode}: {press:?}: one answer");
        assert_eq!(last_told(&party, &sam), Some(Outcome::NotAllowed), "{mode}: {press:?}: the guest is told");
        assert_eq!(still(&mut party, &sam), before, "{mode}: {press:?} changes nothing");
    }
}
