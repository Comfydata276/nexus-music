//! The guest page's cases (`server/tests/page.test.mjs`) for the apps' own guest, each under the
//! page's own name for it, and the apps' own besides. The server is the test: every message goes
//! over in its real form, both ways.

mod aims;
mod anything;
mod changes;
mod finding;
mod going;
mod play;

use super::shown::*;
use super::{Do, Heard, Joined, words};
use crate::nexus::jam::app::{MoveTo, OnEntry, OnSong, Repeat, RepeatTo, SeekTo, Switch};
use crate::nexus::jam::form::{Nothing, Upto};
use crate::nexus::jam::guest::{self, Act, Add, Closing, Entry, FromGuest, Matches, No, Now, Outcome, State, Steer, TakeBack, Told, ToGuest, View, Welcome, Why};
use crate::nexus::jam::ids::{Handle, Link, Pixels, Proof, RunId, SongId};
use crate::nexus::jam::text::{Label, Shown as Text};
use crate::nexus::jam::{Time, app};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const LINK: &str = "https://jams.example.org/jam/0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a";
const GAP: Time = 300;
/// What the first search is numbered.
const FIRST: u64 = 1_000_000_000;

// ----- What the server says ------------------------------------------------------------------

fn bytes<const N: usize>(name: &str) -> [u8; N] {
    let mut out = [0; N];
    // A short name whole, and a long one by its end, which is where they differ.
    let from = name.len().saturating_sub(N);
    out.iter_mut().zip(name.as_bytes()[from..].iter()).for_each(|(to, byte)| *to = *byte);
    out
}

fn id(title: &str) -> SongId {
    SongId::from_bytes(bytes(title))
}

fn handle(title: &str) -> Handle {
    Handle::from_bytes(bytes(title))
}

fn label(name: &str) -> Label {
    Label::kept(name).unwrap()
}

fn run(name: &str) -> RunId {
    RunId::from_bytes(bytes(name))
}

fn proof(name: &str) -> Proof {
    Proof::from_bytes(bytes(name))
}

/// What the page's tests call `pick`: a request, of this guest (1) or of another.
fn pick(title: &str, by: u64) -> Entry {
    Entry { name: Some(label(if by == 1 { "Sam" } else { "Ann" })), by: Some(by), ..host_song(title) }
}

fn mine(title: &str) -> Entry {
    pick(title, 1)
}

fn host_song(title: &str) -> Entry {
    Entry { entry: id(title), title: Text::new(title), artist: Text::new("Band"), by: None, name: None }
}

fn view(n: u64) -> View {
    View {
        run: run("r"), generation: 1, n, revision: n + 10, state: State::Waiting, open: true, search: true, steer: false, here: 1,
        people: Upto::new(vec![guest::Person { participant: 1, name: label("Sam") }]).unwrap(), now: None, queue: Upto::none(), more: 0, later: Upto::none(), shuffle: false,
        repeat: Repeat::Off,
    }
}

fn song(title: &str) -> Now {
    Now { song: id(title), title: Text::new(title), artist: Text::new("Band"), duration_ms: 200_000, position_ms: 10_000, ago_ms: 0, sounding: true, by: None, name: None }
}

fn playing(n: u64) -> View {
    View { state: State::Playing, now: Some(song("Tune")), ..view(n) }
}

/// The page's `order`: the host's, somebody's, one's own, the host's.
fn order() -> Vec<Entry> {
    vec![host_song("Bright"), pick("Cloud", 2), mine("Dawn"), host_song("Echo")]
}

/// The page's `shared`: the host lets the guests steer.
fn shared(n: u64) -> View {
    View { steer: true, queue: Upto::new(order()).unwrap(), ..playing(n) }
}

fn queue<const MAX: usize>(entries: impl IntoIterator<Item = Entry>) -> Upto<Entry, MAX> {
    Upto::new(entries.into_iter().collect()).unwrap()
}

fn answer(n: u64, outcome: Outcome) -> ToGuest {
    ToGuest::Result(Told { n, outcome })
}

fn no(why: Why, n: Option<u64>) -> ToGuest {
    ToGuest::No(No { why, n })
}

fn over(why: Closing) -> ToGuest {
    ToGuest::Over(guest::Over { why })
}

fn beat() -> ToGuest {
    ToGuest::Beat(Nothing {})
}

fn matches(n: u64, songs: &[(&str, &str)]) -> ToGuest {
    let found = songs.iter().map(|(title, artist)| app::Song { handle: handle(title), title: Text::new(title), artist: Text::new(artist) }).collect();
    ToGuest::Matches(Matches { n, found: Upto::new(found).unwrap() })
}

fn welcome(proof_is: &str, name: &str) -> Welcome {
    Welcome { participant: 1, name: label(name), proof: proof(proof_is), run: run("r"), generation: 1, next: 1, next_search: 1, picks_max: 5, terms: 1 }
}

// ----- The app -------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ready {
    Opening,
    Open,
    Closed,
}

struct Socket {
    line: u64,
    link: Link,
    ready: Ready,
    said: Vec<FromGuest>,
    times: Vec<Time>,
    answers: usize,
    closes: usize,
}

struct App {
    machine: Joined,
    now: Time,
    sockets: Vec<Socket>,
    luck: Arc<AtomicU64>,
}

impl App {
    fn new() -> Self {
        // The middle of what chance may give: every wait is as long as it is called.
        let luck = Arc::new(AtomicU64::new(1 << 63));
        let drawn = luck.clone();
        let machine = Joined::new(move |out| {
            out.iter_mut().zip(drawn.load(Ordering::Relaxed).to_be_bytes().iter().cycle()).for_each(|(to, byte)| *to = *byte);
            true
        });
        Self { machine, now: 1_000_000, sockets: Vec::new(), luck }
    }

    /// From none of the way to nearly all of it, in hundredths.
    fn luck(&self, hundredths: u64) {
        self.luck.store(u64::MAX / 100 * hundredths, Ordering::Relaxed);
    }

    fn does(&mut self, todo: Vec<Do>) {
        for what in todo {
            match what {
                Do::Open { line, link } => {
                    assert!(self.sockets.iter().all(|socket| socket.line < line), "each line has a number of its own");
                    assert!(self.sockets.last().is_none_or(|last| last.ready == Ready::Closed), "one line at a time");
                    self.sockets.push(Socket { line, link, ready: Ready::Opening, said: Vec::new(), times: Vec::new(), answers: 0, closes: 0 });
                }
                Do::Send { line, text } => {
                    let now = self.now;
                    let socket = self.sockets.iter_mut().find(|socket| socket.line == line).expect("a line there is");
                    assert_eq!(socket.ready, Ready::Open, "said on an open line");
                    socket.said.push(FromGuest::read(text.as_bytes()).expect("one the server reads"));
                    socket.times.push(now);
                }
                Do::Close { line } => {
                    let socket = self.sockets.iter_mut().find(|socket| socket.line == line).expect("a line there is");
                    assert_ne!(socket.ready, Ready::Closed, "closed once");
                    (socket.closes, socket.ready) = (socket.closes + 1, Ready::Closed);
                }
            }
        }
        // Whatever happened, what is shown can be shown, and says nothing in a log.
        let shown = self.machine.shown();
        assert_eq!((shown.stage == Stage::In, shown.stage == Stage::Over), (shown.jam.is_some(), shown.ended.is_some()));
    }

    fn press(&mut self, press: Press) {
        let todo = self.machine.press(press, self.now);
        self.does(todo);
    }

    fn join(&mut self, name: &str) {
        self.press(Press::Join { link: LINK.into(), name: name.into() });
    }

    fn at(&self, socket: usize) -> &Socket {
        &self.sockets[socket]
    }

    fn line(&self) -> &Socket {
        self.sockets.last().expect("a line")
    }

    /// What was said on the last line.
    fn on_line(&self) -> &[FromGuest] {
        &self.line().said
    }

    fn hears(&mut self, socket: usize, heard: Heard<'_>) {
        let line = self.sockets[socket].line;
        let todo = self.machine.line(line, heard, self.now);
        self.does(todo);
    }

    fn opened(&mut self) {
        let last = self.sockets.len() - 1;
        self.sockets[last].ready = Ready::Open;
        self.hears(last, Heard::Opened);
    }

    fn told(&mut self, message: ToGuest) {
        self.told_on(self.sockets.len() - 1, message);
    }

    fn told_on(&mut self, socket: usize, message: ToGuest) {
        let body = message.encode().expect("a message that fits");
        self.hears(socket, Heard::Message(body.bytes()));
    }

    fn view(&mut self, view: View) {
        self.told(ToGuest::View(view));
    }

    fn closed(&mut self) {
        let last = self.sockets.len() - 1;
        self.sockets[last].ready = Ready::Closed;
        self.hears(last, Heard::Closed);
    }

    fn welcomed(&mut self, welcome: Welcome) {
        if self.line().ready == Ready::Opening {
            self.opened();
        }
        self.told(ToGuest::Welcome(welcome));
    }

    fn joined() -> Self {
        let mut app = Self::new();
        app.join("Sam");
        app.welcomed(welcome("p1", "Sam"));
        app.view(view(1));
        app.pass(GAP);
        app
    }

    /// In a Jam whose guests steer, with a song playing and four ahead.
    fn steering() -> Self {
        Self::steering_in(shared(2))
    }

    fn steering_in(view: View) -> Self {
        let mut app = Self::joined();
        app.view(view);
        app
    }

    fn pass(&mut self, ms: Time) {
        let until = self.now + ms;
        for turns in 0.. {
            assert!(turns < 100_000, "timer loop did not settle");
            let Some(due) = self.machine.due().filter(|due| *due <= until) else { break };
            self.now = self.now.max(due);
            let todo = self.machine.tick(self.now);
            self.does(todo);
        }
        self.now = until;
    }

    /// Time goes by for everybody else: the phone sleeps, and nothing of the app's runs.
    fn sleep(&mut self, ms: Time) {
        self.now += ms;
    }

    fn hide(&mut self) {
        let todo = self.machine.sight(false, self.now);
        self.does(todo);
    }

    fn look(&mut self) {
        let todo = self.machine.sight(true, self.now);
        self.does(todo);
    }

    fn network(&mut self, up: bool) {
        let todo = self.machine.network(up, self.now);
        self.does(todo);
    }

    /// Time passes until a line is opened, within `ms`.
    fn next_line(&mut self, ms: Time) {
        let (seen, until) = (self.sockets.len(), self.now + ms);
        while self.sockets.len() == seen {
            assert!(self.now < until, "no new line within {ms} ms");
            self.pass(50);
        }
    }

    /// The line is cut, and there is a new one with a new proof.
    fn back(&mut self, proof: &str, next: u64) {
        self.closed();
        self.next_line(2_000);
        self.welcomed(Welcome { next, ..welcome(proof, "Sam") });
    }

    /// As a server that answers: each sign of life at once, and whatever `answer` gives.
    fn answered_by(&mut self, ms: Time, mut answer: impl FnMut(&FromGuest, Time) -> Vec<ToGuest>) {
        let until = self.now + ms;
        while self.now < until {
            let last = self.sockets.len() - 1;
            while self.sockets[last].answers < self.sockets[last].said.len() {
                assert!(self.sockets[last].answers < 100_000, "reply loop did not settle");
                let said = self.sockets[last].said[self.sockets[last].answers].clone();
                self.sockets[last].answers += 1;
                let back = if matches!(said, FromGuest::Beat(_)) { vec![beat()] } else { answer(&said, self.now) };
                for back in back {
                    self.told_on(last, back);
                }
            }
            self.pass(100);
        }
    }

    /// Until "You're in as Sam." has gone.
    fn quiet(mut self) -> Self {
        self.answered(9_000);
        assert_eq!(self.said(), "");
        self
    }

    fn answered(&mut self, ms: Time) {
        self.answered_by(ms, |_, _| Vec::new());
    }

    // ----- What was said, on every line there has been ---

    fn all<T>(&self, wanted: impl Fn(&FromGuest) -> Option<T>) -> Vec<T> {
        self.sockets.iter().flat_map(|socket| &socket.said).filter_map(wanted).collect()
    }

    fn joins(&self) -> Vec<String> {
        self.all(|said| if let FromGuest::Join(it) = said { Some(it.name.as_str().to_owned()) } else { None })
    }

    fn resumes(&self) -> Vec<Proof> {
        self.all(|said| if let FromGuest::Resume(it) = said { Some(it.proof) } else { None })
    }

    fn beats(&self) -> usize {
        self.all(|said| matches!(said, FromGuest::Beat(_)).then_some(())).len()
    }

    fn reads(&self) -> Vec<Option<u64>> {
        self.all(|said| if let FromGuest::Read(it) = said { Some(it.n) } else { None })
    }

    fn searches(&self) -> Vec<(u64, String)> {
        self.all(|said| if let FromGuest::Search(it) = said { Some((it.n, it.text.as_str().to_owned())) } else { None })
    }

    fn sought(&self) -> Vec<String> {
        self.searches().into_iter().map(|(_, text)| text).collect()
    }

    fn adds(&self) -> Vec<Add> {
        self.all(|said| if let FromGuest::Add(it) = said { Some(it.clone()) } else { None })
    }

    fn withdraws(&self) -> Vec<TakeBack> {
        self.all(|said| if let FromGuest::Withdraw(it) = said { Some(it.clone()) } else { None })
    }

    fn steers(&self) -> Vec<Steer> {
        self.all(|said| if let FromGuest::Steer(it) = said { Some(it.clone()) } else { None })
    }

    /// What was steered, once all that was pressed has had time to go.
    fn acts(&mut self) -> Vec<Act> {
        self.pass(3 * GAP);
        self.steers().into_iter().map(|steer| steer.r#do).collect()
    }

    // ----- What is shown ---

    fn shown(&self) -> Shown {
        self.machine.shown()
    }

    fn stage(&self) -> Stage {
        self.shown().stage
    }

    fn jam(&self) -> Jam {
        self.shown().jam.expect("in the Jam")
    }

    fn controls(&self) -> Controls {
        self.jam().controls
    }

    /// The message there is, or "" for none: one with nothing in it is never shown.
    fn said(&self) -> String {
        self.shown().message.map_or(String::new(), |message| {
            assert_ne!(message.words, "", "a message with no words");
            message.words
        })
    }

    fn working(&self) -> String {
        self.jam().working
    }

    fn is_away(&self) -> bool {
        self.jam().line == Line::Reconnecting
    }

    fn position(&self) -> u64 {
        let song = self.jam().song.expect("a song");
        song.position.now(self.now, song.duration_ms)
    }

    fn stands(&self) -> Vec<Stands> {
        self.jam().find.results.iter().map(|found| found.stands).collect()
    }

    // ----- What a person does ---

    fn enter(&mut self, text: &str) {
        self.press(Press::Type(text.into()));
        self.press(Press::Search);
    }

    fn found(&mut self, titles: &[&str]) {
        let songs: Vec<(&str, &str)> = titles.iter().map(|title| (*title, "Band")).collect();
        let n = self.searches().last().expect("a search").0;
        self.told(matches(n, &songs));
    }

    fn searched(mut self, titles: &[&str]) -> Self {
        self.enter("band");
        self.pass(GAP);
        self.found(titles);
        self
    }

    /// The page's Add.
    fn add(&mut self, title: &str) {
        self.press(Press::Add(handle(title), When::Later));
    }

    fn outcome(&mut self, n: u64, outcome: Outcome) {
        self.told(answer(n, outcome));
    }
}

fn on(title: &str) -> OnSong {
    OnSong { song: Some(id(title)) }
}

fn jump(title: &str) -> Act {
    Act::Jump(OnEntry { entry: id(title) })
}

fn sent(n: u64, revision: u64, act: Act) -> Steer {
    Steer { n, run: run("r"), generation: 1, revision, r#do: act }
}

// ----- The view itself -----------------------------------------------------------------------

#[test]
fn nothing_a_stranger_typed_and_no_link_shows_itself() {
    let name = |start: &str| Name { start: start.into(), number: " (2)".into() };
    let secret = "Secretive";
    let link = "https://nexus.invalid/jam/000102030405060708090a0b0c0d0e0f1011121314151617".to_owned();
    let row = Row { entry: SongId::from_bytes([1; 16]), title: secret.into(), artist: secret.into(), by: Some(By::Guest(name(secret))), take_back: Can::Yes, going: false };
    let controls = Controls {
        play_pause: Can::Yes, sounding: true, skip: Can::Yes, back: Can::Yes, seek: Can::Yes, shuffle: Can::Grey, shuffle_on: false, repeat: Can::Grey,
        repeat_is: Repeat::Off, clear: Can::Yes, rows: Can::Yes, add: Can::Yes, next: Can::Hidden,
    };
    let jam = Jam {
        strip: words::strip(2), line: Line::Steady, steering: true, rule: words::YOU_CHOOSE.into(), me: name(secret), people: vec![Person::Host, Person::You(name(secret)), Person::Guest(name(secret))],
        song: Some(Song {
            song: SongId::from_bytes([2; 16]), title: secret.into(), artist: secret.into(), by: Some(By::Gone), duration_ms: 1, position: Position::default(), picture: Some(Arc::new([0; 3])),
        }),
        instead: String::new(), controls, queue: vec![row.clone()], more: 0, later: vec![row], working: String::new(), room: String::new(),
        find: Find { text: secret.into(), set: 1, note: String::new(), again: false, results: vec![Found { handle: Handle::from_bytes([3; 16]), title: secret.into(), artist: secret.into(), stands: Stands::Ready }] },
        own: Some(Own { n: 1, is: Looked::Looking }),
    };
    let shown = Shown {
        stage: Stage::In,
        door: Door { link: link.clone(), name: secret.into(), browser: Some(link.clone()), ..Door::default() },
        jam: Some(jam.clone()),
        ended: Some(Ended { why: End::Lost, words: words::ended(End::Lost).into(), again: true, browser: Some(link.clone()) }),
        message: Some(Message { n: 1, words: words::added(secret) }),
    };
    let presses = [
        Press::Join { link: link.clone(), name: secret.into() }, Press::Type(secret.into()), Press::Own { title: secret.into(), artist: secret.into(), when: When::Now },
        Press::Choose(Handle::from_bytes([0xab; 16])),
    ];
    let parts = format!("{:?} {:?} {:?} {:?} {:?} {:?}", jam.queue, jam.song, jam.find, jam.people, shown.door, shown.message);
    let all = format!("{shown:?} {shown:#?} {jam:?} {presses:?} {parts}");
    for not in [secret, "jam/", "nexus.invalid", "abab"] {
        assert!(!all.contains(not), "{not}: {all}");
    }
}

#[test]
fn a_position_goes_on_by_itself_and_never_past_the_end() {
    let at = Position { ms: 10_000, at: 500, runs: true };
    assert_eq!([500, 1_500, 900_000].map(|now| at.now(now, 60_000)), [10_000, 11_000, 60_000]);
    // An app's clock read a moment before the machine's.
    assert_eq!(at.now(400, 60_000), 10_000);
    assert_eq!(at.now(900_500, 0), 910_000, "no length is known");
    assert_eq!(Position { runs: false, ..at }.now(900_000, 60_000), 10_000);
}

/// What the phone is given by name, and what the page has too.
#[test]
fn the_words_a_screen_paints_for_itself_are_one_table() {
    let names: std::collections::HashSet<&str> = words::FIXED.iter().map(|(name, _)| *name).collect();
    assert_eq!(names.len(), words::FIXED.len());
    assert!(words::FIXED.contains(&("PICKED_BY", "Picked by")) && words::FIXED.iter().all(|(_, words)| !words.is_empty()));
    assert_eq!(words::IN_AS.replace("{}", "Sam"), words::in_as("Sam"));
    assert_eq!(words::MORE_AFTER.replace("{}", "7"), words::more_after(7));
}
