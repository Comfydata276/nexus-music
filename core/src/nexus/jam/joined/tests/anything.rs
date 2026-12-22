//! Whatever happens and in whatever order: what must hold of every guest at every moment.

use super::super::AGAIN;
use super::*;

/// The same numbers every time.
struct Dice(u64);

impl Dice {
    fn below(&mut self, many: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % many
    }

    fn one<T: Clone>(&mut self, of: &[T]) -> T {
        of[self.below(of.len() as u64) as usize].clone()
    }
}

const TITLES: [&str; 6] = ["Bright", "Cloud", "Dawn", "Echo", "One", "Two"];

const OUTCOMES: [Outcome; 23] = [
    Outcome::Added, Outcome::Withdrawn, Outcome::AlreadyWaiting, Outcome::Playing, Outcome::Unavailable, Outcome::Full, Outcome::FiveWaiting, Outcome::Gone, Outcome::NotYours, Outcome::SearchAgain,
    Outcome::Changed, Outcome::HostAway, Outcome::TooFast, Outcome::Busy, Outcome::Unknown, Outcome::Moved, Outcome::Removed, Outcome::Cleared, Outcome::Skipped, Outcome::Done, Outcome::Already,
    Outcome::NotAllowed, Outcome::Radio,
];

const WHYS: [Why; 6] = [Why::TooFast, Why::Busy, Why::SearchSlow, Why::ReadAgain, Why::OutOfOrder, Why::Text];

fn any_view(dice: &mut Dice, n: u64) -> View {
    let state = dice.one(&[State::Playing, State::Playing, State::Playing, State::Playing, State::Playing, State::Waiting, State::Changing, State::Radio, State::HostAway]);
    let mut entries: Vec<Entry> = TITLES.iter().map(|title| Entry { by: dice.one(&[None, Some(1), Some(2)]), ..pick(title, 1) }).collect();
    entries.retain(|_| dice.below(3) > 0);
    let later = entries.split_off(entries.len() / 2 + 1.min(entries.len() / 2));
    View {
        state, steer: dice.below(4) > 0, now: (state == State::Playing).then(|| song(dice.one(&["Tune", "Rain", "One"]))), queue: queue(entries), more: later.len() as u64,
        later: queue(later.into_iter().filter(|entry| entry.by.is_some())), ..view(n)
    }
}

fn playing_with(view: View) -> View {
    View { state: State::Playing, now: Some(song("Tune")), ..view }
}

/// `rows`: rows are tapped too, whose jump may be made late. Without, every jump is a Play now's.
fn any_press(dice: &mut Dice, rows: bool) -> Press {
    let title = dice.one(&TITLES);
    let when = dice.one(&[When::Later, When::Next, When::Now]);
    match dice.below(22) {
        0 => Press::Play,
        1 => Press::Pause,
        2 => Press::Skip,
        3 => Press::Back,
        4 => Press::Seek { song: id("Tune"), to_ms: dice.below(300_000) },
        5 => Press::Shuffle(dice.below(2) == 0),
        6 => Press::Repeat(dice.one(&[Repeat::Off, Repeat::All, Repeat::One])),
        7 if rows => Press::Jump(id(title)),
        7 => Press::Choose(handle(title)),
        8 => Press::Move { entry: id(title), after: Some(id(dice.one(&TITLES))).filter(|_| when != When::Now) },
        9 => Press::Remove(id(title)),
        10 => Press::TakeBack(id(title)),
        11 | 12 => Press::Clear,
        13 => Press::Type(title.to_lowercase()),
        14 => Press::Search,
        15 => Press::SearchAgain,
        16 | 17 => Press::Choose(handle(title)),
        18 | 19 => Press::Add(handle(title), when),
        _ => Press::Own { title: title.into(), artist: "Band".into(), when },
    }
}

/// When each never-late thing was last allowed to be asked for: since the newest hide or loss.
struct Watch {
    seen: usize,
    /// How many of that line's frames were looked at.
    frames: usize,
    since: Time,
    clear: Option<Time>,
    /// The last tap that may play a song, and whether only such a one makes a jump.
    tap: Option<Time>,
    taps_only: bool,
    /// Until then nothing is tapped that may play a song, so a jump that goes is an old one.
    quiet: Time,
    /// The change that has no answer yet.
    out: Option<u64>,
    /// How often in a row it was too soon to ask again: the guest asks on, so many times at most.
    too_soon: usize,
    /// How often a change was asked after on, all in all.
    asked_after: usize,
}

impl Watch {
    /// Whatever was pressed until now is not to be done late.
    fn away(&mut self, now: Time) {
        (self.since, self.clear, self.tap, self.quiet) = (now, None, None, now + 15_000);
    }

    /// The server's word. A "too fast" is no answer to a change: what became of it is asked again.
    fn hears(&mut self, said: &ToGuest) {
        match said {
            ToGuest::Result(Told { n, .. }) => {
                self.out.take_if(|out| *out == *n);
            }
            ToGuest::No(No { why: Why::TooFast, n }) if n.is_none() || *n == self.out => {
                self.asked_after += usize::from(self.out.is_some() && *n == self.out);
                self.too_soon += 1;
                if self.too_soon > AGAIN.len() {
                    self.too_soon = 0;
                    self.out.take_if(|_| n.is_some());
                }
            }
            ToGuest::No(No { n: Some(n), .. }) => {
                self.out.take_if(|out| *out == *n);
            }
            _ => {}
        }
    }
}

fn number(said: &FromGuest) -> Option<u64> {
    match said {
        FromGuest::Add(it) => Some(it.n),
        FromGuest::Withdraw(it) => Some(it.n),
        FromGuest::Steer(it) => Some(it.n),
        _ => None,
    }
}

fn check(app: &App, watch: &mut Watch, at: &str) {
    let last = app.sockets.len() - 1;
    let socket = &app.sockets[last];
    // Never more than the server takes in a second, and hello first and once.
    for two in socket.times.windows(2) {
        assert!(two[1] - two[0] >= GAP, "{at}: two frames within {} ms", two[1] - two[0]);
    }
    for (nth, said) in socket.said.iter().enumerate() {
        assert_eq!(nth == 0, matches!(said, FromGuest::Join(_) | FromGuest::Resume(_)), "{at}: a hello, first and once");
    }
    if watch.seen != last {
        (watch.seen, watch.frames, watch.clear, watch.tap, watch.out, watch.too_soon) = (last, 0, None, None, None, 0);
    }
    // A Clear only goes for a press since the last hide or loss, and within its half minute.
    let new = &socket.said[watch.frames..];
    watch.frames = socket.said.len();
    if new.iter().any(|said| matches!(said, FromGuest::Steer(Steer { r#do: Act::Clear(_), .. }))) {
        let pressed = watch.clear.expect(at);
        assert!(pressed >= watch.since && app.now - pressed <= 30_000, "{at}: a Clear pressed {} ms ago", app.now - pressed);
    }
    // Nor does a Play now start its song.
    if watch.taps_only && new.iter().any(|said| matches!(said, FromGuest::Steer(Steer { r#do: Act::Jump(_), .. }))) {
        let tapped = watch.tap.unwrap_or_else(|| panic!("{at}: a jump, and nothing was tapped since the last hide or loss"));
        assert!(tapped >= watch.since && app.now - tapped <= 30_000, "{at}: a jump tapped {} ms ago", app.now - tapped);
    }
    // One change at a time.
    for n in new.iter().filter_map(number) {
        assert_eq!(watch.out.replace(n), None, "{at}: {n} goes and the last has no answer");
    }
    // Numbers rise by one on a line, whatever became of the one before.
    let numbers: Vec<u64> = socket.said.iter().filter_map(number).collect();
    assert!(numbers.windows(2).all(|two| two[1] == two[0] + 1), "{at}: {numbers:?}");
    let shown = app.shown();
    assert!(shown.message.is_none_or(|message| !message.words.is_empty()), "{at}: a message with nothing in it");
    if let Some(jam) = shown.jam {
        let can = jam.controls;
        let never_hidden = [can.play_pause, can.skip, can.back, can.shuffle, can.repeat, can.add];
        assert!(never_hidden.iter().all(|can| *can != Can::Hidden), "{at}: {can:?}");
        let all = [can.play_pause, can.skip, can.back, can.seek, can.shuffle, can.repeat, can.clear, can.rows, can.add, can.next];
        if jam.line != Line::Steady {
            assert!(all.iter().all(|can| *can != Can::Yes), "{at}: {can:?}");
            assert!(jam.queue.iter().chain(&jam.later).all(|row| row.take_back != Can::Yes), "{at}");
        }
        assert!(jam.find.results.len() <= 10 && jam.queue.len() <= 100, "{at}");
    }
}

#[test]
fn whatever_happens_in_whatever_order_these_hold() {
    let (mut steers, mut adds, mut jumps, mut backs, mut played, mut gone, mut asked_after) = (0, 0, 0, 0, 0, 0, 0);
    for seed in 1..=200u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut app = App::steering().searched(&TITLES);
        let mut watch = Watch { seen: 0, frames: 0, since: app.now, clear: None, tap: None, taps_only: seed % 2 == 0, quiet: 0, out: None, too_soon: 0, asked_after: 0 };
        let (mut n, mut hidden) = (2, false);
        for step in 0..250 {
            let at = format!("seed {seed}, step {step}");
            app.luck(dice.below(100));
            let last = app.sockets.len() - 1;
            let ready = app.sockets[last].ready;
            if ready == Ready::Opening && dice.below(3) > 0 {
                app.opened();
                if app.sockets[last].ready == Ready::Open && app.stage() == Stage::In {
                    // The server heard all of what was said on the last line, or all but the end of it.
                    let heard = app.steers().iter().map(|it| it.n).chain(app.adds().iter().map(|it| it.n)).chain(app.withdraws().iter().map(|it| it.n)).max().unwrap_or(0);
                    app.told(ToGuest::Welcome(Welcome { next: heard + dice.below(2) + u64::from(heard == 0), ..welcome("p", "Sam") }));
                }
            } else if ready == Ready::Open && dice.below(5) > 0 {
                app.told(beat());
            }
            let ready = app.sockets[last].ready;
            // The worst moment to go away is with a jump on its way.
            let jumping = watch.out.is_some() && matches!(app.sockets[last].said.iter().rfind(|said| !matches!(said, FromGuest::Beat(_))), Some(FromGuest::Steer(Steer { r#do: Act::Jump(_), .. })));
            let away = jumping && !hidden && dice.below(3) == 0;
            gone += usize::from(away && watch.taps_only);
            match if away { 14 + dice.below(2) } else { dice.below(20) } {
                0..=6 => {
                    let mut press = any_press(&mut dice, !watch.taps_only);
                    if watch.taps_only && dice.below(2) == 0 {
                        press = Press::Choose(handle(dice.one(&TITLES)));
                    }
                    match press {
                        Press::Clear => watch.clear = Some(app.now),
                        Press::Choose(_) | Press::Add(_, When::Now) | Press::Own { when: When::Now, .. } if watch.taps_only && app.now < watch.quiet => press = Press::Search,
                        Press::Choose(_) | Press::Add(_, When::Now) | Press::Own { when: When::Now, .. } => watch.tap = Some(app.now),
                        _ => {}
                    }
                    app.press(press);
                }
                7 | 8 if ready == Ready::Open => {
                    n += 1;
                    let mut view = any_view(&mut dice, n);
                    // (Where a Play now is what is looked at, there is mostly a host that lets it be.)
                    if watch.taps_only && dice.below(8) > 0 {
                        view = View { steer: true, ..playing_with(view) };
                    }
                    app.view(view);
                }
                9..=13 if ready == Ready::Open => {
                    // What was said last is answered, one way or another.
                    let mut heard = Vec::new();
                    let back = match app.sockets[last].said.iter().rfind(|said| !matches!(said, FromGuest::Beat(_))) {
                        // As a host does it: the song stands first in the next state, and then the answer.
                        Some(FromGuest::Add(add)) if watch.taps_only && add.next && dice.below(4) > 0 => {
                            n += 1;
                            let title = TITLES.iter().find(|title| handle(title) == add.handle).unwrap();
                            let waits = Entry { entry: id(&format!("{title}, {n}")), ..mine(title) };
                            let before = playing_with(any_view(&mut dice, n));
                            let rest: Vec<Entry> = before.queue.iter().filter(|entry| entry.title != waits.title).cloned().collect();
                            heard.push(ToGuest::View(View { steer: true, queue: queue([waits].into_iter().chain(rest)), later: Upto::none(), more: 0, ..before }));
                            answer(add.n, Outcome::Added)
                        }
                        Some(FromGuest::Search(it)) if dice.below(4) > 0 => matches(it.n, &TITLES.map(|title| (title, "Band"))),
                        Some(FromGuest::Search(it)) => no(dice.one(&WHYS), Some(it.n)),
                        // Refused by the server itself, before any host sees it.
                        Some(said @ (FromGuest::Add(_) | FromGuest::Withdraw(_) | FromGuest::Steer(_))) if dice.below(6) == 0 => no(if dice.below(2) == 0 { Why::TooFast } else { dice.one(&WHYS) }, number(said)),
                        // A song is often not to be had at once, which is what makes a jump go again.
                        Some(FromGuest::Steer(Steer { n, r#do: Act::Jump(_), .. })) if dice.below(2) == 0 => answer(*n, dice.one(&[Outcome::Busy, Outcome::Changed, Outcome::TooFast])),
                        Some(FromGuest::Add(Add { n, .. }) | FromGuest::Withdraw(TakeBack { n, .. }) | FromGuest::Steer(Steer { n, .. })) => answer(*n, if dice.below(3) == 0 { Outcome::Added } else { dice.one(&OUTCOMES) }),
                        Some(FromGuest::Read(guest::Read { n: Some(n) })) if dice.below(3) > 0 => answer(*n, dice.one(&[Outcome::Busy, Outcome::Changed, Outcome::Done, Outcome::Added])),
                        Some(FromGuest::Read(it)) if dice.below(2) == 0 => no(dice.one(&WHYS), it.n),
                        _ => beat(),
                    };
                    watch.hears(&back);
                    heard.push(back);
                    heard.into_iter().for_each(|said| app.told(said));
                }
                14 if (away || dice.below(6) == 0) && ready == Ready::Open => {
                    app.closed();
                    watch.away(app.now);
                }
                15 if away || hidden || dice.below(3) == 0 => {
                    hidden = !hidden;
                    if hidden {
                        watch.away(app.now);
                        app.hide();
                    } else {
                        app.look();
                    }
                }
                16 if dice.below(8) == 0 => {
                    app.network(dice.below(2) == 0);
                    watch.since = watch.since.max(if app.sockets[last].ready == Ready::Closed { app.now } else { 0 });
                }
                _ => {}
            }
            check(&app, &mut watch, &at);
            // Time goes by in small steps, so that each frame is looked at as it goes.
            let until = app.now + dice.one(&[0, 50, 300, 300, 900, 1_500]);
            while let Some(due) = app.machine.due().filter(|due| *due <= until) {
                app.now = app.now.max(due);
                let todo = app.machine.tick(app.now);
                app.does(todo);
                check(&app, &mut watch, &at);
            }
            app.now = until;
            if app.stage() != Stage::In {
                break;
            }
        }
        steers += app.steers().len();
        adds += app.adds().len();
        jumps += app.steers().iter().filter(|steer| matches!(steer.r#do, Act::Jump(_))).count();
        played += if watch.taps_only { app.steers().iter().filter(|steer| matches!(steer.r#do, Act::Jump(_))).count() } else { 0 };
        backs += app.sockets.len() - 1;
        asked_after += watch.asked_after;
        // And out of it, whatever it was in the middle of, there is nothing left to do.
        app.press(Press::Leave);
        app.pass(10_000);
        assert_eq!((app.machine.due(), app.line().ready), (None, Ready::Closed), "seed {seed}");
        assert!(app.shown().jam.is_none());
    }
    // It was not all refused at the first step.
    assert!(steers + adds > 1_200 && jumps > 50 && backs > 300 && played > 60 && gone > 60 && asked_after > 50, "{steers} {adds} {jumps} {backs} {played} {gone} {asked_after}");
}
