//! The hosting app's rules against the server's own, over the wire's real forms, with a player
//! that keeps its queue as the Windows app does.

use super::*;
use crate::model::Song as Track;
use crate::nexus::jam::host::ends::{Event, ends};
use crate::nexus::jam::host::finds::may_be_found;
use crate::nexus::jam::host::pace::{HELD_BACK_AT, JAM_IN_ALL, Kind, Pace};
use crate::nexus::jam::host::{Ahead, Blocked, Carry, Current, Do, Host, Measure, NotStarted, Queue, Ready, Seat as Place, Steering};
use crate::nexus::line::MAX_MESSAGES_PER_SECOND;

pub(super) fn track(id: &str) -> Track {
    Track {
        id: format!("id-{id}"), title: format!("Title {id}"), artist: format!("Artist {id}"), album: format!("Private album {id}"), cover_art: format!("art-{id}"),
        duration: 200, ..Track::default()
    }
}

/// The host's player: its queue from the beginning, and the place in it.
#[derive(Default)]
pub(super) struct Deck {
    pub(super) entries: Vec<Track>,
    pub(super) at: usize,
    turn: u64,
    /// The next edit it is asked for cannot be made.
    pub(super) stuck: bool,
    /// The app hears of the queue without a song before it hears that the song was taken out.
    pub(super) tells_first: bool,
    /// It says that it made the next, and did not.
    lies: bool,
    /// The last number given to an entry, as the app gives them.
    numbered: u64,
}

impl Deck {
    fn queued(&self) -> usize {
        self.entries.iter().skip(self.at + 1).take_while(|entry| entry.queued).count()
    }

    pub(super) fn facts(&mut self) -> Queue {
        // Every entry has its number, given once, as the app gives them.
        for song in &mut self.entries {
            if song.entry == 0 {
                self.numbered += 1;
                song.entry = self.numbered;
            }
        }
        Queue {
            now: self.entries.get(self.at).map(|song| Current { turn: self.turn, song: song.clone() }),
            ahead: self.entries.iter().skip(self.at + 1).map(|song| Ahead {
                mark: song.request, entry: song.entry, id: song.id.clone(), title: song.title.clone(), artist: song.artist.clone(), queued: song.queued,
            }).collect(),
            newest: self.numbered,
            ..Queue::default()
        }
    }

    fn queue_up(&mut self, songs: Vec<Track>) {
        self.put_in(songs, self.queued());
    }

    /// So many songs ahead of them.
    fn put_in(&mut self, songs: Vec<Track>, behind: usize) {
        let at = (self.at + 1 + behind).min(self.entries.len());
        self.entries.splice(at..at, songs.into_iter().map(|song| Track { queued: true, ..song }));
    }

    pub(super) fn turn_to(&mut self, at: usize) {
        (self.at, self.turn) = (at, self.turn + 1);
        self.entries[at].queued = false;
    }

    /// Without the one it is on it stands on the next, and past the last on the first.
    pub(super) fn take_out(&mut self, at: usize) {
        self.entries.remove(at);
        if at == self.at {
            self.at = if self.at < self.entries.len() { self.at } else { 0 };
            self.turn += 1;
        }
    }

    pub(super) fn order(&self) -> String {
        self.entries.iter().skip(self.at).map(|song| song.id.trim_start_matches("id-")).collect::<Vec<_>>().join(" ")
    }
}

pub(super) struct Party {
    pub(super) rig: Rig,
    pub(super) host: Host,
    pub(super) deck: Deck,
    library: Vec<Track>,
    index: u64,
    /// When each message of any kind went on the host's line.
    pub(super) line: Vec<Time>,
    /// Every Jam message the host sent, as text.
    pub(super) sent: Vec<String>,
    /// What the host's screen was told.
    pub(super) news: Vec<Do>,
    /// The server's answers are lost on the way.
    pub(super) deaf: bool,
    /// What the server says to a new seat is here before the host says anything more, as it is
    /// where a player takes a moment to be heard.
    pub(super) prompt: bool,
    /// What it begins is not heard yet, nor has it the seat.
    pub(super) slow: bool,
    /// Its Jams keep a history.
    pub(super) recorded: bool,
    act: u64,
    /// Every change the server sent on to the host.
    pub(super) applies: Vec<Apply>,
}

fn random() -> impl FnMut(&mut [u8]) -> bool {
    let mut drawn = 1u64 << 40;
    move |bytes| {
        drawn += 1;
        bytes.iter_mut().zip(drawn.to_le_bytes().iter().cycle()).for_each(|(byte, drawn)| *byte = *drawn);
        true
    }
}

impl Party {
    pub(super) fn idle() -> Self {
        let nowhere = || Link::parse(&format!("{ORIGIN}/jam/{}", "0".repeat(48))).unwrap();
        let rig = Rig {
            hall: Hall::new(ORIGIN).unwrap(), world: World::default(), now: 1_000_000, who: who(1), run: RunId::from_bytes([0; 16]),
            proof: Proof::from_bytes([0; 32]), link: nowhere(), view: waiting_view(), grant: 0, next_conn: 0, seen: Vec::new(), kept: Vec::new(), record: None,
        };
        let mut party = Self {
            rig, host: Host::new(random()), deck: Deck::default(), library: Vec::new(), index: 7, line: Vec::new(), sent: Vec::new(), news: Vec::new(), deaf: false, prompt: false, slow: false, act: 0, recorded: false, applies: Vec::new(),
        };
        party.library = ["A", "B", "C", "D", "E", "F", "G", "H", "X1", "X2"].map(track).into();
        party.host.indexed(Some(7));
        party.host.connected(party.rig.now);
        party
    }

    /// A Jam begun in silence.
    pub(super) fn new() -> Self {
        let mut party = Self::idle();
        party.start();
        party
    }

    /// One begun while A plays, with C next on the album and B queued by hand.
    pub(super) fn playing() -> Self {
        let mut party = Self::idle();
        party.play(&["A", "C"]);
        party.queue("B");
        party.start();
        party
    }

    pub(super) fn start(&mut self) {
        self.host.start(self.recorded, self.rig.now);
        self.pass(4_000);
        self.rig.link = self.host.link().expect("started").clone();
        self.settle();
    }

    /// Everything said is heard and answered, until nothing more may go at this moment.
    pub(super) fn pump(&mut self) {
        loop {
            let mut still = true;
            while let Some(said) = self.host.next(self.rig.now) {
                still = false;
                let body = said.encode().expect("a message that fits");
                self.sent.push(String::from_utf8(body.bytes().to_vec()).unwrap());
                self.line.push(self.rig.now);
                self.rig.host(FromHost::read(body.bytes()).expect("one the server reads"));
            }
            let told: Vec<Effect> = self.rig.seen.extract_if(.., |effect| matches!(effect, Effect::Host { .. })).collect();
            for effect in told {
                let Effect::Host { say: said, .. } = effect else { continue };
                if self.deaf {
                    continue;
                }
                still = false;
                let said = ToHost::read(said.encode().unwrap().bytes()).expect("one the host reads");
                if let ToHost::Apply(apply) = &said {
                    self.applies.push(apply.clone());
                }
                let todo = self.host.told(said, self.rig.now);
                self.perform(todo);
            }
            if still {
                return;
            }
        }
    }

    /// Time passes, with each deadline met as it comes on both sides.
    pub(super) fn pass(&mut self, ms: Time) {
        let until = self.rig.now + ms;
        loop {
            self.pump();
            let due = [self.rig.hall.due(self.rig.now), self.host.due(self.rig.now)].into_iter().flatten().min().unwrap_or(Time::MAX);
            if due > until {
                break;
            }
            self.rig.now = due.max(self.rig.now + 1);
            let effects = self.rig.hall.tick(self.rig.now, &mut self.rig.world);
            self.rig.saw(effects);
            let todo = self.host.tick(self.rig.now);
            self.perform(todo);
        }
        self.rig.now = until;
        self.pump();
    }

    pub(super) fn settle(&mut self) {
        self.pass(2_000);
    }

    pub(super) fn perform(&mut self, todo: Vec<Do>) {
        for what in todo {
            let now = self.rig.now;
            let more = match what {
                // Asked at the moment it is made, as the window asks it.
                Do::Queue { edit, .. } | Do::Take { edit, .. } | Do::Steer { edit, .. } | Do::Play(_, Some(edit)) | Do::Jump(_, Some(edit), _)
                    if let Err(why) = self.host.checks(edit, now) => self.host.edited(edit, Err(why), self.deck.facts(), now),
                Do::Queue { edit, songs, next } => {
                    let did = if std::mem::take(&mut self.deck.stuck) { Err(WhyNot::Unavailable) } else { Ok(()) };
                    if did.is_ok() && !std::mem::take(&mut self.deck.lies) {
                        self.deck.put_in(songs, if next { 0 } else { self.deck.queued() });
                    }
                    self.host.edited(edit, did, self.deck.facts(), now)
                }
                Do::Take { edit, mark } => {
                    let at = self.deck.entries.iter().position(|entry| entry.request == mark);
                    at.map(|at| self.deck.take_out(at));
                    if self.deck.tells_first {
                        let todo = self.host.player(self.deck.facts(), false, false, now);
                        self.perform(todo);
                    }
                    self.host.edited(edit, at.map(|_| ()).ok_or(WhyNot::Gone), self.deck.facts(), now)
                }
                // The player's steering as the app's queue would do it. (Play, pause, seek, back,
                // shuffle and repeat change nothing these tests look at.)
                Do::Steer { edit, steering } => {
                    let at = |deck: &Deck, entry: u64| deck.entries.iter().position(|song| song.entry == entry);
                    let did = match steering {
                        Steering::Clear { upto, also } => {
                            // The one it stands on goes too if it is named: a request the stopped
                            // queue is on, as the app takes one not begun.
                            let current = self.deck.entries.get(self.deck.at).is_some_and(|song| also.contains(&song.entry));
                            let (before, after) = self.deck.entries.split_at(self.deck.at + 1);
                            let kept: Vec<Track> = after.iter().filter(|song| song.entry > upto && !also.contains(&song.entry)).cloned().collect();
                            self.deck.entries = before.iter().cloned().chain(kept).collect();
                            if current {
                                self.deck.take_out(self.deck.at);
                            }
                            Ok(())
                        }
                        Steering::Skip => {
                            self.deck.turn_to(self.deck.at + 1);
                            Ok(())
                        }
                        Steering::Back if self.deck.at > 0 => {
                            self.deck.turn_to(self.deck.at - 1);
                            Ok(())
                        }
                        Steering::Remove { entry } => at(&self.deck, entry).map(|at| { self.deck.entries.remove(at); }).ok_or(WhyNot::Gone),
                        Steering::Move { entry, after } => match (at(&self.deck, entry), after.map(|after| at(&self.deck, after))) {
                            (Some(from), None) => {
                                let song = self.deck.entries.remove(from);
                                self.deck.entries.insert(self.deck.at + 1, Track { queued: true, ..song });
                                Ok(())
                            }
                            // After another it is queued by hand if that one is, as in the app.
                            (Some(from), Some(Some(to))) => {
                                let queued = self.deck.entries[to].queued;
                                let song = self.deck.entries.remove(from);
                                let to = if from < to { to } else { to + 1 };
                                self.deck.entries.insert(to, Track { queued, ..song });
                                Ok(())
                            }
                            _ => Err(WhyNot::Gone),
                        },
                        Steering::Jump { entry } => match at(&self.deck, entry) {
                            Some(at) => {
                                let song = self.deck.entries.remove(at);
                                self.deck.entries.insert(self.deck.at + 1, song);
                                self.deck.turn_to(self.deck.at + 1);
                                Ok(())
                            }
                            None => Err(WhyNot::Gone),
                        },
                        _ => Ok(()),
                    };
                    self.host.edited(edit, did, self.deck.facts(), now)
                }
                Do::Search { query, text } => {
                    let words = text.as_str().to_lowercase();
                    let found = self.library.iter().filter(|song| song.title.to_lowercase().contains(&words)).cloned().collect();
                    self.host.found(query, self.index, Some(found), now);
                    Vec::new()
                }
                Do::Cover { song, .. } => {
                    self.host.pixels(song, Pixels::new(&[7; Pixels::BYTES]));
                    Vec::new()
                }
                Do::Play(song, _) => {
                    self.put(vec![*song]);
                    Vec::new()
                }
                Do::Jump(mark, _, before) => {
                    let silent = self.host.state() == crate::nexus::jam::app::Playing::Waiting;
                    self.jump_or_put_before(mark, before && silent);
                    Vec::new()
                }
                news => {
                    self.news.push(news);
                    Vec::new()
                }
            };
            self.perform(more);
        }
    }

    // ----- What the host does at the player ---

    /// The host plays this list from its first song.
    pub(super) fn play(&mut self, ids: &[&str]) {
        self.put(ids.iter().map(|id| track(id)).collect());
    }

    pub(super) fn put(&mut self, mut songs: Vec<Track>) {
        let Carry { first, songs: carried } = self.host.carry(&songs[0]);
        songs[0].request = first;
        songs.splice(1..1, carried);
        (self.deck.entries, self.deck.at) = (songs, 0);
        self.deck.turn_to(0);
        let todo = self.host.carried(self.deck.facts(), true, self.rig.now);
        self.perform(todo);
        self.sounds();
    }

    /// It sounds, and the judge says so.
    pub(super) fn sounds(&mut self) {
        self.act += 1;
        let todo = self.host.player(self.deck.facts(), true, false, self.rig.now);
        self.perform(todo);
        if self.slow {
            return;
        }
        self.rig.fact(Fact::Seat(Some(seat(1, self.act, true))));
        if self.prompt {
            let shows: Vec<Effect> = self.rig.seen.extract_if(.., |effect| matches!(effect, Effect::Host { say: ToHost::Show(_), .. })).collect();
            for show in shows {
                let Effect::Host { say, .. } = show else { continue };
                let todo = self.host.told(say, self.rig.now);
                self.perform(todo);
            }
        }
        let todo = self.host.seated(Place::Mine, self.rig.now);
        self.perform(todo);
        let todo = self.host.measured(Measure { position_ms: 0, sounding: true, at: self.rig.now }, self.rig.now);
        self.perform(todo);
        self.settle();
    }

    pub(super) fn queue(&mut self, id: &str) {
        self.deck.queue_up(vec![track(id)]);
        self.changed();
    }

    /// The queue was changed by hand.
    pub(super) fn changed(&mut self) {
        let todo = self.host.player(self.deck.facts(), true, false, self.rig.now);
        self.perform(todo);
        self.settle();
    }

    pub(super) fn next(&mut self) {
        self.deck.turn_to(self.deck.at + 1);
        self.sounds();
    }

    /// As the app does with [`Do::Jump`]: a jump goes to it; a Play while nothing plays puts it
    /// before the song the player stands on, which then comes after it.
    fn jump_or_put_before(&mut self, mark: u64, before: bool) {
        let at = self.deck.entries.iter().position(|entry| entry.request == mark).expect("in the queue");
        let entry = self.deck.entries.remove(at);
        let to = if at == self.deck.at || before && at > self.deck.at { self.deck.at } else { self.deck.at + 1 };
        self.deck.entries.insert(to, entry);
        self.deck.turn_to(to);
        self.sounds();
    }

    /// Nobody plays any more.
    pub(super) fn falls_silent(&mut self) {
        self.rig.fact(Fact::Seat(None));
        for todo in [self.host.player(self.deck.facts(), false, false, self.rig.now), self.host.seated(Place::Nobody, self.rig.now)] {
            self.perform(todo);
        }
        self.settle();
    }

    // ----- What a guest does ---

    pub(super) fn join(&mut self, name: &str) -> Guest {
        let guest = self.rig.join(name);
        self.settle();
        guest
    }

    pub(super) fn look(&mut self, guest: &mut Guest, text: &str) -> Vec<guest::Matches> {
        self.rig.seen.clear();
        guest.search += 1;
        self.rig.say(guest.conn, FromGuest::Search(guest::Ask { n: guest.search, text: Typed::new(text) }));
        self.pass(700);
        told(&self.rig.seen, guest.conn).into_iter().filter_map(|told| if let ToGuest::Matches(it) = told { Some(it) } else { None }).collect()
    }

    pub(super) fn handle(&mut self, guest: &mut Guest, id: &str) -> Handle {
        let found = self.look(guest, &format!("Title {id}"));
        found[0].found.iter().find(|song| song.title == shown(&format!("Title {id}"))).expect("found").handle
    }

    pub(super) fn ask(&mut self, guest: &mut Guest, said: impl FnOnce(u64, &Welcome) -> FromGuest) -> Outcome {
        self.rig.seen.clear();
        guest.n += 1;
        let said = said(guest.n, &guest.welcome);
        self.rig.say(guest.conn, said);
        self.pass(6_500);
        *outcomes(&told(&self.rig.seen, guest.conn)).last().expect("an outcome")
    }

    pub(super) fn take(&mut self, guest: &mut Guest, handle: Handle) -> Outcome {
        self.ask(guest, |n, it| FromGuest::Add(guest::Add { n, run: it.run, generation: it.generation, handle, next: false }))
    }

    pub(super) fn add(&mut self, guest: &mut Guest, id: &str) -> Outcome {
        let handle = self.handle(guest, id);
        self.take(guest, handle)
    }

    pub(super) fn take_back(&mut self, guest: &mut Guest, pick: SongId) -> Outcome {
        self.ask(guest, |n, it| FromGuest::Withdraw(guest::TakeBack { n, run: it.run, generation: it.generation, pick }))
    }

    /// What everybody is shown now.
    pub(super) fn view(&mut self, guest: &Guest) -> View {
        self.pass(1_100);
        self.rig.seen.clear();
        self.rig.say(guest.conn, FromGuest::Read(guest::Read { n: None })).into_iter()
            .find_map(|told| if let ToGuest::View(view) = told { Some(view) } else { None }).expect("the state")
    }

    /// The song and the requests as a guest reads them, with who asked.
    pub(super) fn board(&mut self, guest: &Guest) -> String {
        let view = self.view(guest);
        let short = |title: &Shown, name: &Option<Label>| {
            format!("{}{}", title.as_str().trim_start_matches("Title "), name.as_ref().map_or(String::new(), |name| format!("({})", name.as_str())))
        };
        let now = view.now.as_ref().map_or_else(|| format!("{:?}", view.state), |now| short(&now.title, &now.name));
        // The requests are the entries that name who asked, in the stretch shown or after it.
        let picks = view.queue.iter().chain(view.later.iter()).filter(|entry| entry.by.is_some());
        format!("{now}: {}", picks.map(|entry| short(&entry.title, &entry.name)).collect::<Vec<_>>().join(" "))
    }

    pub(super) fn pick(&mut self, guest: &Guest, title: &str) -> SongId {
        let view = self.view(guest);
        view.queue.iter().chain(view.later.iter()).find(|entry| entry.by.is_some() && entry.title == shown(&format!("Title {title}"))).expect("waiting").entry
    }
}

// ----- The music changes ---------------------------------------------------------------------

/// The plan's own example: A plays, B is queued by hand, C is next on the album.
#[test]
fn requests_follow_the_host_from_one_album_to_another() {
    let mut party = Party::playing();
    let (mut jo, mut lee) = (party.join("Jo"), party.join("Lee"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    assert_eq!(party.add(&mut lee, "E"), Outcome::Added);
    assert_eq!(party.deck.order(), "A B D E C");
    assert_eq!(party.board(&jo), "A: D(Jo) E(Lee)", "and nothing of B or C");
    let d = party.pick(&lee, "D");
    assert_eq!(party.take_back(&mut lee, d), Outcome::NotYours);

    party.play(&["X1", "X2"]);
    assert_eq!(party.deck.order(), "X1 D E X2");
    assert_eq!(party.board(&jo), "X1: D(Jo) E(Lee)");
    assert_eq!(party.pick(&jo, "D"), d, "the same request");
    assert!(matches!(party.host.requests()[..], [ref d, ref e] if d.participant == 1 && e.participant == 2));
    assert_eq!(party.take_back(&mut jo, d), Outcome::Withdrawn);
    assert_eq!(party.deck.order(), "X1 E X2");
    // Played, it is Lee's still, and no list of what waits has it again.
    party.next();
    assert_eq!(party.board(&jo), "E(Lee): ");
    party.play(&["G"]);
    assert_eq!(party.deck.order(), "G");
}

#[test]
fn a_new_queue_that_begins_with_a_request_is_that_request_once() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    for id in ["D", "E"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    // Its album holds it again further on: that copy is the album's.
    party.play(&["E", "F", "E"]);
    assert_eq!(party.deck.order(), "E D F E");
    assert_eq!(party.board(&jo), "E(Jo): D(Jo)");
    // A station is nobody's request, and shows no name; what waits goes on waiting.
    let mut station = vec![Track { radio_url: "https://radio.example.org/live".into(), ..track("Station") }];
    station[0].id = "id-D".into();
    party.put(station);
    assert_eq!(party.board(&jo), "Radio: D(Jo)");
    party.play(&["D"]);
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("D", "D(Jo): "));
}

/// A choice that comes to nothing has asked what to carry, and changed nothing.
#[test]
fn a_refused_choice_leaves_the_requests_as_they_were() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    let carry = party.host.carry(&track("X1"));
    assert_eq!(carry.songs.iter().map(|song| song.id.as_str()).collect::<Vec<_>>(), ["id-D"]);
    party.changed();
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("A B D C", "A: D(Jo)"));
}

/// What the host does to a request by hand: moved among those queued it keeps its place there,
/// moved out of them it waits no more, and if it plays it is still whose it was.
#[test]
fn the_hosts_own_edits_are_the_hosts_to_make() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    for id in ["D", "E", "F"] {
        party.add(&mut jo, id);
    }
    assert_eq!(party.deck.order(), "A B D E F C");
    party.deck.entries.swap(2, 4);
    party.changed();
    assert_eq!(party.board(&jo), "A: F(Jo) E(Jo) D(Jo)");
    // Out of "Next in queue", to the end of the album.
    let d = party.pick(&jo, "D");
    let mut moved = party.deck.entries.remove(4);
    moved.queued = false;
    party.deck.entries.push(moved);
    party.changed();
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("A B F E C D", "A: F(Jo) E(Jo)"));
    assert_eq!(party.take_back(&mut jo, d), Outcome::Gone);
    party.play(&["G", "H"]);
    assert_eq!(party.deck.order(), "G F E H", "and it is carried nowhere");

    // Cleared is cleared; and undone, they are the requests they were.
    let before = party.deck.entries.clone();
    party.deck.entries.retain(|song| !song.queued);
    party.changed();
    assert_eq!(party.board(&jo), "G: ");
    let cleared = std::mem::replace(&mut party.deck.entries, before);
    party.changed();
    assert_eq!(party.board(&jo), "G: F(Jo) E(Jo)");
    party.deck.entries = cleared;
    party.changed();
    party.play(&["A", "C"]);
    assert_eq!(party.deck.order(), "A C");

    // One moved out and then come to by itself.
    party.add(&mut jo, "B");
    party.deck.entries[1].queued = false;
    party.changed();
    party.next();
    assert_eq!(party.board(&jo), "B(Jo): ");
}

/// Shuffle and repeat are the host's: what was asked for stays next, and one that has played is
/// not waiting because it comes round again.
#[test]
fn shuffle_and_repeat_leave_what_waits_where_it_is() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.deck.entries.insert(0, track("H"));
    party.deck.at = 1;
    party.deck.entries.push(track("G"));
    party.deck.entries.swap(4, 5);
    party.changed();
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("A B D G C", "A: D(Jo)"));
    party.next();
    party.next();
    assert_eq!(party.board(&jo), "D(Jo): ");
    // The same one again, and then the whole list from the top: D is ahead, and has played.
    party.sounds();
    party.deck.turn_to(0);
    party.sounds();
    assert_eq!(party.board(&jo), "H: ");
    party.play(&["X1"]);
    assert_eq!(party.deck.order(), "X1");
}

/// Titles are nothing to go by: the mark alone says which entry is which.
#[test]
fn a_request_whose_entry_cannot_be_told_is_nobodys() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.add(&mut jo, "E");
    let d = party.pick(&jo, "D");
    // The host queues the same song too. Only Jo's is taken back.
    party.queue("D");
    assert_eq!(party.deck.order(), "A B D E D C");
    assert_eq!(party.take_back(&mut jo, d), Outcome::Withdrawn);
    assert_eq!(party.deck.order(), "A B E D C");
    // Two entries with one mark, however that came about: neither is touched.
    let copy = party.deck.entries[2].clone();
    let e = party.pick(&jo, "E");
    party.deck.entries.insert(4, copy);
    party.changed();
    assert_eq!(party.board(&jo), "A: ");
    assert_eq!(party.take_back(&mut jo, e), Outcome::Gone);
    assert_eq!(party.deck.order(), "A B E D E C");
}

// ----- While nothing plays ---------------------------------------------------------------------

#[test]
fn a_jam_begun_in_silence_plays_what_the_host_chooses_and_then_the_requests() {
    let mut party = Party::new();
    let (mut jo, mut lee) = (party.join("Jo"), party.join("Lee"));
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    assert_eq!(party.add(&mut lee, "E"), Outcome::Added);
    assert_eq!(party.add(&mut jo, "F"), Outcome::Added);
    assert_eq!(party.board(&lee), "Waiting: D(Jo) E(Lee) F(Jo)");
    assert_eq!(party.deck.order(), "", "no guest begins anything");
    assert_eq!(party.add(&mut lee, "D"), Outcome::AlreadyWaiting);
    let (d, e) = (party.pick(&jo, "D"), party.pick(&jo, "E"));
    assert_eq!(party.take_back(&mut jo, e), Outcome::NotYours);

    // The host looks at D and presses, and Jo has just taken it back: no other is played.
    assert_eq!(party.take_back(&mut jo, d), Outcome::Withdrawn);
    assert!(party.host.play(d).is_none());
    assert_eq!(party.board(&lee), "Waiting: E(Lee) F(Jo)");
    let play = party.host.play(e).expect("waiting");
    party.perform(vec![play]);
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("E F", "E(Lee): F(Jo)"));
}

#[test]
fn the_host_may_choose_any_song_or_go_on_with_its_own_queue() {
    // Something else altogether.
    let mut party = Party::new();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.play(&["X1", "X2"]);
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("X1 D X2", "X1: D(Jo)"));

    // A queue that was paused when the Jam began: nothing of it is told, not even that a song
    // asked for is in it, and played on it has the requests behind what was queued by hand.
    let mut party = Party::idle();
    party.deck.entries = vec![track("A"), Track { queued: true, ..track("B") }, track("C")];
    let todo = party.host.player(party.deck.facts(), false, false, party.rig.now);
    party.perform(todo);
    party.start();
    let mut jo = party.join("Jo");
    for id in ["A", "B", "D"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    assert_eq!(party.board(&jo), "Waiting: A(Jo) B(Jo) D(Jo)");
    assert!(!party.sent.concat().contains("Title C") && party.deck.order() == "A B C");
    party.sounds();
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("A B A B D C", "A: A(Jo) B(Jo) D(Jo)"));
}

/// A start that came to nothing leaves the list; and one that was pressed for and never heard
/// is still waiting.
#[test]
fn a_start_that_makes_no_sound_loses_no_request() {
    let mut party = Party::new();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.add(&mut jo, "E");
    // The player would not begin it.
    let d = party.pick(&jo, "D");
    assert!(matches!(party.host.play(d), Some(Do::Play(song, None)) if song.id == "id-D"));
    party.changed();
    assert_eq!(party.board(&jo), "Waiting: D(Jo) E(Jo)");

    // In the queue, and the song would not be had: no sound, no seat.
    let Carry { first, songs } = party.host.carry(&track("D"));
    party.deck.entries = vec![Track { request: first, ..track("D") }];
    party.deck.entries.extend(songs);
    party.deck.turn_to(0);
    let todo = party.host.carried(party.deck.facts(), true, party.rig.now);
    party.perform(todo);
    assert_eq!(party.board(&jo), "Changing: D(Jo) E(Jo)");
    party.falls_silent();
    assert_eq!(party.board(&jo), "Waiting: D(Jo) E(Jo)");
    // It is the one the player stands on: played on, or left behind for another album.
    let Some(Do::Jump(mark, None, true)) = party.host.play(d) else { panic!("it is in the queue") };
    assert_eq!(mark, first);
    party.play(&["X1"]);
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("X1 D E", "X1: D(Jo) E(Jo)"));

    // Heard, and then silence: what has played does not wait again, what has not does, and
    // what is added meanwhile goes in with it once.
    party.next();
    party.falls_silent();
    assert_eq!(party.board(&jo), "Waiting: E(Jo)");
    party.add(&mut jo, "F");
    let e = party.pick(&jo, "E");
    assert_eq!(party.take_back(&mut jo, e), Outcome::Withdrawn);
    assert_eq!(party.deck.order(), "D", "out of the queue at once, so that it cannot come back");
    party.sounds();
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("D F", "D(Jo): F(Jo)"));
}

/// The player stands on a request it could not begin: it waits, first in the list, and may be
/// taken back or cleared as any that waits. While it is being begun, or plays, it may not.
#[test]
fn a_request_that_could_not_be_begun_can_be_taken_back_and_cleared() {
    for cleared in [false, true] {
        let mut party = Party::new();
        let mut jo = party.join("Jo");
        for id in ["D", "E"] {
            party.add(&mut jo, id);
        }
        let Carry { first, songs } = party.host.carry(&track("D"));
        party.deck.entries = vec![Track { request: first, ..track("D") }];
        party.deck.entries.extend(songs);
        party.deck.turn_to(0);
        let todo = party.host.carried(party.deck.facts(), true, party.rig.now);
        party.perform(todo);
        assert_eq!(party.board(&jo), "Changing: D(Jo) E(Jo)");
        let d = party.pick(&jo, "D");
        party.falls_silent();
        for (pick, left) in [(d, "E(Jo)"), (party.pick(&jo, "E"), "")] {
            if cleared {
                let todo = party.host.clear(pick, party.rig.now);
                assert!(matches!(todo[..], [Do::Take { .. }]));
                party.perform(todo);
            } else {
                assert_eq!(party.take_back(&mut jo, pick), Outcome::Withdrawn);
            }
            assert_eq!(party.board(&jo), format!("Waiting: {left}"));
        }
        assert_eq!(party.deck.order(), "", "nor is it in the player, to be played after all");
        // One that plays is neither.
        party.add(&mut jo, "F");
        let f = party.pick(&jo, "F");
        let play = party.host.play(f).expect("waiting");
        party.perform(vec![play]);
        assert_eq!(party.take_back(&mut jo, f), Outcome::Playing);
        assert!(matches!(party.host.play(f), Some(Do::Begun)), "pressed once more");
        assert!(party.host.clear(f, party.rig.now).is_empty());
        assert_eq!(party.board(&jo), "F(Jo): ");
    }
}

/// One the player went past without being able to play it does not wait again, also when the
/// player comes to stand on it once more because the one after it was taken back.
#[test]
fn a_request_that_was_skipped_never_waits_again() {
    let mut party = Party::new();
    let mut jo = party.join("Jo");
    for id in ["D", "E"] {
        party.add(&mut jo, id);
    }
    let Carry { first, songs } = party.host.carry(&track("D"));
    party.deck.entries = vec![Track { request: first, ..track("D") }];
    party.deck.entries.extend(songs);
    party.deck.turn_to(0);
    let todo = party.host.carried(party.deck.facts(), true, party.rig.now);
    party.perform(todo);
    let d = party.pick(&jo, "D");
    party.deck.turn_to(1);   // (skipped, unheard)
    party.falls_silent();
    assert_eq!(party.board(&jo), "Waiting: E(Jo)");
    let e = party.pick(&jo, "E");
    assert_eq!(party.take_back(&mut jo, e), Outcome::Withdrawn);
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("D", "Waiting: "));
    assert!(party.host.play(d).is_none());
    // Asked for again it is a request again, and the host's own going back to it is its own.
    party.add(&mut jo, "D");
    assert_eq!(party.board(&jo), "Waiting: D(Jo)");
}

#[test]
fn a_list_the_player_will_not_take_is_asked_of_it_once() {
    let mut party = Party::new();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.deck.entries = vec![track("A")];
    party.deck.stuck = true;
    party.sounds();
    party.sounds();
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("A", "A: D(Jo)"), "shown as waiting, as it is");
    party.play(&["X1"]);
    assert_eq!(party.deck.order(), "X1 D");
}

// ----- How many, and whose -----------------------------------------------------------------------

#[test]
fn five_each_and_forty_in_all_and_a_sixth_is_not_kept_for_later() {
    let mut party = Party::playing();
    party.library = (0..60).map(|number| track(&format!("{number:02}"))).collect();
    let mut guests: Vec<Guest> = (0..9).map(|number| party.join(&format!("Guest {number}"))).collect();
    for (number, guest) in guests.iter_mut().take(8).enumerate() {
        for own in 0..5 {
            assert_eq!(party.add(guest, &format!("{:02}", number * 5 + own)), Outcome::Added);
            party.pass(6_000);
        }
    }
    assert_eq!(party.host.requests().len(), PICKS);
    assert_eq!(party.add(&mut guests[8], "50"), Outcome::Full);
    let first = party.pick(&guests[0], "05");
    assert_eq!(party.take_back(&mut guests[1], first), Outcome::Withdrawn);
    // There is room in the Jam, and none for this one: the host counts them too.
    assert_eq!(party.add(&mut guests[0], "51"), Outcome::FiveWaiting);
    party.pass(10_000);
    assert_eq!(party.host.requests().len(), PICKS - 1);
    assert!(!party.deck.order().contains("51"));
}

// ----- At Apply ----------------------------------------------------------------------------------

/// Every one of the conditions, each wrong by itself, and then the same change right.
#[test]
fn a_change_is_made_only_for_what_it_was_asked_for_and_only_once() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    let handle = party.handle(&mut jo, "D");
    let query = 1;
    party.rig.seen.clear();
    jo.n += 1;
    let (run, generation) = (jo.welcome.run, jo.welcome.generation);
    party.rig.say(jo.conn, FromGuest::Add(guest::Add { n: jo.n, run, generation, handle, next: false }));
    let right = party.rig.applies().remove(0);
    let now = party.rig.now;
    assert!(matches!(&right.change, Change::Add(add) if add.query == query));
    let add = |change: fn(&mut app::AddSong)| move |it: &mut Apply| if let Change::Add(add) = &mut it.change { change(add) };
    type Wrong = Box<dyn Fn(&mut Apply)>;
    let wrong: Vec<(Wrong, Time, Option<WhyNot>)> = vec![
        (Box::new(|it| it.run = RunId::from_bytes([9; 16])), 0, None),
        (Box::new(|it| it.grant += 1), 0, Some(WhyNot::Changed)),
        (Box::new(|it| it.generation += 1), 0, Some(WhyNot::Changed)),
        (Box::new(|it| it.mode = Mode::Waiting), 0, Some(WhyNot::Changed)),
        (Box::new(|_| {}), right.within_ms + 1, Some(WhyNot::Expired)),
        (Box::new(|it| it.clock += 60_000), 0, Some(WhyNot::Expired)),
        (Box::new(add(|add| add.handle = Handle::from_bytes([1; 16]))), 0, Some(WhyNot::SearchAgain)),
        (Box::new(add(|add| add.query += 1)), 0, Some(WhyNot::SearchAgain)),
        (Box::new(add(|add| add.library += 1)), 0, Some(WhyNot::SearchAgain)),
        (Box::new(|it| it.participant += 1), 0, Some(WhyNot::SearchAgain)),
        (Box::new(|it| it.change = Change::Withdraw(app::Withdraw { pick: song(9) })), 0, Some(WhyNot::Gone)),
    ];
    for (op, (change, late, why)) in wrong.into_iter().enumerate() {
        let mut it = Apply { op: right.op + op as u64, ..right.clone() };
        change(&mut it);
        let op = it.op;
        assert!(party.host.told(ToHost::Apply(it), now + late).is_empty());
        party.pace_off();
        let said = party.host.next(party.rig.now);
        match why {
            None => assert!(said.is_none(), "another Jam's: {said:?}"),
            Some(why) => assert!(matches!(&said, Some(FromHost::Refused(no)) if (no.op, no.why) == (op, why)), "{why:?}, not {said:?}"),
        }
    }
    assert_eq!(party.deck.order(), "A B C");
    // One of a number gone by, though there is nothing else wrong with it.
    assert!(party.host.told(ToHost::Apply(right.clone()), now).is_empty());
    let late = party.rig.now - now;
    let now = party.rig.now;
    let it = Apply { op: right.op + 100, clock: right.clock + late, ..right.clone() };
    let todo = party.host.told(ToHost::Apply(it.clone()), now);
    assert!(matches!(&todo[..], [Do::Queue { songs, .. }] if songs.len() == 1 && songs[0].id == "id-D" && songs[0].queued));
    party.perform(todo);
    assert_eq!(party.deck.order(), "A B D C");
    // Again, and again after the line was lost and found.
    assert!(party.host.told(ToHost::Apply(it.clone()), now).is_empty());
    party.pace_off();
    assert!(matches!(party.host.next(party.rig.now), Some(FromHost::Applied(did)) if did.op == it.op && did.view.picks.len() == 1));
    assert!(party.host.next(party.rig.now).is_none(), "one answer");
}

impl Party {
    /// Enough time for the next message, and none for anything else to happen in.
    fn pace_off(&mut self) {
        self.rig.now += 1_300;
    }
}

/// What was asked for while one queue played is not done to the next.
#[test]
fn a_change_on_its_way_while_the_music_changes_is_refused() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    let handle = party.handle(&mut jo, "D");
    party.rig.seen.clear();
    jo.n += 1;
    let (run, generation) = (jo.welcome.run, jo.welcome.generation);
    party.rig.say(jo.conn, FromGuest::Add(guest::Add { n: jo.n, run, generation, handle, next: false }));
    let late = party.rig.applies().remove(0);
    let now = party.rig.now;
    // The new queue is in place; its first state has not gone out yet.
    party.deck.entries = vec![track("X1")];
    party.deck.turn_to(0);
    party.host.carried(party.deck.facts(), true, now);
    assert!(party.host.told(ToHost::Apply(late.clone()), now).is_empty());
    party.pace_off();
    assert!(matches!(party.host.next(party.rig.now), Some(FromHost::Refused(no)) if no.why == WhyNot::Changed && no.view.is_some()));

    // And while it is being changed.
    let todo = party.host.player(party.deck.facts(), true, true, party.rig.now);
    party.perform(todo);
    assert!(party.host.told(ToHost::Apply(Apply { op: late.op + 1, revision: late.revision + 50, clock: party.rig.now, ..late }), party.rig.now).is_empty());
    assert_eq!(party.deck.order(), "X1");
}

/// The app says what it did, and the queue says whether it did.
#[test]
fn an_edit_the_player_did_not_make_is_no_request() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    let handle = party.handle(&mut jo, "D");
    party.deck.stuck = true;
    assert_eq!(party.take(&mut jo, handle), Outcome::Unavailable);
    assert_eq!(party.board(&jo), "A: ");
    assert_eq!(party.take(&mut jo, handle), Outcome::Added, "it can be asked for again");
    assert_eq!(party.add(&mut jo, "A"), Outcome::Playing);
    assert_eq!(party.add(&mut jo, "B"), Outcome::AlreadyWaiting, "the host queued it");
    assert_eq!(party.add(&mut jo, "C"), Outcome::Added, "only further on in the album, which is not said");
}

// ----- What is shown -----------------------------------------------------------------------------

/// The host's own paused queue, all of it, stays the host's while nothing plays: not its song,
/// nor what follows it. Once the music plays, the queue ahead is the guests' to see (J6).
#[test]
fn nothing_private_is_in_anything_the_host_sends() {
    let mut party = Party::idle();
    party.deck.entries = vec![track("Paused"), track("Paused Two"), track("Paused Three")];
    let todo = party.host.player(party.deck.facts(), false, false, party.rig.now);
    party.perform(todo);
    party.start();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.play(&["A", "C"]);
    party.queue("B");
    party.add(&mut jo, "E");
    let radio = Track { radio_url: "https://radio.example.org/live".into(), ..track("Station") };
    party.put(vec![radio]);
    party.next();
    party.pass(30_000);
    let all = party.sent.concat();
    for private in ["id-", "Paused", "Private album", "art-", "Station", "radio.example", "queued", "volume", "device"] {
        assert!(!all.contains(private), "{private}");
    }
    for public in ["Title A", "Artist A", "Title B", "Title C", "Title D", "Title E", r#""state":"radio""#, r#""cover""#] {
        assert!(all.contains(public), "{public}");
    }
}

/// Progress is drawn on by the guests; only what they could not know is told.
#[test]
fn the_state_goes_out_when_it_changes_and_a_pulse_when_it_does_not() {
    let mut party = Party::playing();
    let jo = party.join("Jo");
    party.pass(5_000);
    let from = party.rig.now - 7_000;
    party.host.measured(Measure { position_ms: 7_000, sounding: true, at: party.rig.now }, party.rig.now);
    party.pass(1_000);
    let said = |party: &Party, word: &str| party.sent.iter().filter(|text| text.contains(&format!(r#"{{"v":1,"{word}":"#))).count();
    let before = (said(&party, "publish"), said(&party, "pulse"), said(&party, "cover"));
    assert_eq!(before.2, 1, "one picture for one song");
    // A minute of a song that plays on, measured four times a second.
    for _ in 0..240 {
        party.pass(250);
        let at = party.rig.now;
        let todo = party.host.measured(Measure { position_ms: at - from, sounding: true, at }, at);
        party.perform(todo);
    }
    assert_eq!(said(&party, "publish"), before.0);
    assert!((5..=7).contains(&(said(&party, "pulse") - before.1)), "one each ten seconds");
    // Moved on in the song; paused; and a hundred things in one second are told as one or two.
    let at = party.rig.now;
    party.host.measured(Measure { position_ms: 150_000, sounding: true, at }, at);
    party.pass(1_000);
    assert_eq!(said(&party, "publish"), before.0 + 1);
    let shown = party.view(&jo).now.unwrap();
    assert!((150_000..153_500).contains(&(shown.position_ms + shown.ago_ms)), "{shown:?}");
    let at = party.rig.now;
    party.host.measured(Measure { position_ms: 153_000, sounding: false, at }, at);
    party.pass(1_000);
    assert!(!party.view(&jo).now.unwrap().sounding);
    // The next song begins where it begins, and not where the last one was left.
    party.deck.turn_to(1);
    let at = party.rig.now;
    party.host.player(party.deck.facts(), true, false, at);
    party.pass(1_000);
    let shown = party.view(&jo).now.unwrap();
    assert_eq!((shown.title.as_str(), shown.position_ms, shown.sounding), ("Title B", 0, false));
    let before = said(&party, "publish");
    for number in 0..100 {
        let at = party.rig.now;
        party.host.measured(Measure { position_ms: number * 900, sounding: number % 2 == 0, at }, at);
        party.pass(10);
    }
    party.pass(1_000);
    assert!(said(&party, "publish") - before <= 5);
    assert_eq!(party.view(&jo).now.unwrap().position_ms, 99 * 900, "the last is the one they have");
}

// ----- Searches ------------------------------------------------------------------------------------

#[test]
fn a_search_finds_songs_and_nothing_else() {
    let song = track("A");
    assert!(may_be_found(&song));
    for (wrong, why) in [
        (Track { radio_url: "https://radio.example.org/".into(), ..song.clone() }, "a station"),
        (Track { id: String::new(), ..song.clone() }, "one the library does not know"),
        (Track { title: " ".into(), ..song.clone() }, "no title"),
        (Track { title: "01 - Track One.FLAC".into(), ..song.clone() }, "a file"),
        (Track { title: "/music/a/b".into(), ..song.clone() }, "a path"),
        (Track { title: r"C:\music\b".into(), ..song.clone() }, "a path"),
        (Track { title: "see https://example.org".into(), ..song.clone() }, "an address"),
        (Track { artist: "www.example.org".into(), ..song.clone() }, "an address"),
    ] {
        assert!(!may_be_found(&wrong), "{why}");
    }
    for fine in ["AC/DC", "Mr. Blue", "9.15", "N.W.A", "Either/Or", "...Ready"] {
        assert!(may_be_found(&Track { title: fine.into(), ..song.clone() }), "{fine}");
    }

    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.library = (0..30).map(|number| track(&format!("{number:02}"))).collect();
    party.library.insert(3, Track { radio_url: "https://radio.example.org/".into(), ..track("station") });
    party.library.push(Track { title: "Q".into(), ..track("one letter") });
    let found = party.look(&mut jo, "title");
    assert_eq!(found[0].found.len(), FOUND_MAX);
    assert!(found[0].found.iter().all(|song| song.title != shown("Title station")));
    party.pass(6_000);
    let found = party.look(&mut jo, "q");
    assert_eq!(found[0].found.iter().map(|song| song.title.as_str()).collect::<Vec<_>>(), ["Q"]);
    party.pass(6_000);
    assert!(party.look(&mut jo, "t")[0].found.is_empty(), "no title is exactly that");
}

/// A song on two albums is one answer to a search, and one song however it came to wait.
#[test]
fn a_song_on_two_albums_is_one_song_to_the_guests() {
    use crate::ids::samples::{SONG, SONG_COPY};
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    let on = |id: &str, title: &str| Track { id: id.into(), ..track(title) };
    party.library = vec![on(SONG_COPY, "Low tide"), on("b", "High tide"), on(SONG, "Low tide")];
    let found = party.look(&mut jo, "tide");
    assert_eq!(found[0].found.iter().map(|song| song.title.as_str()).collect::<Vec<_>>(), ["Title Low tide", "Title High tide"]);
    // The host has it waiting from its other album.
    party.deck.entries.insert(party.deck.at + 1, Track { queued: true, ..on(SONG_COPY, "Low tide") });
    party.changed();
    assert_eq!(party.take(&mut jo, found[0].found[0].handle), Outcome::AlreadyWaiting);
}

/// A guest asks for it from one album, and the host then presses it on the other's page.
#[test]
fn a_request_played_from_its_other_album_plays_once() {
    use crate::ids::samples::{SONG, SONG_COPY};
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    let on = |id: &str| Track { id: id.into(), ..track("Low tide") };
    party.library = vec![on(SONG), track("D")];
    for title in ["Low tide", "D"] {
        assert_eq!(party.add(&mut jo, title), Outcome::Added);
    }
    party.put(vec![on(SONG_COPY), track("X1")]);
    assert_eq!(party.deck.entries.iter().map(|song| song.id.as_str()).collect::<Vec<_>>(), [SONG_COPY, "id-D", "id-X1"]);
    assert_eq!(party.board(&jo), "Low tide(Jo): D(Jo)");
}

/// Ten titles of the longest, of the characters that take most to write, are still one answer.
#[test]
fn an_answer_is_never_over_its_size() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.library = (0..12).map(|number| Track { artist: "\"\\".repeat(200), ..track(&format!("{number:02} {}", "\\\"".repeat(200))) }).collect();
    party.look(&mut jo, "title");
    let answer = party.sent.iter().rfind(|text| text.contains(r#""matches":"#)).unwrap();
    assert!(answer.len() <= FOUND_BYTES && answer.len() > FOUND_BYTES / 2, "{}", answer.len());
    assert_eq!(answer.matches("handle").count(), FOUND_MAX);
}

#[test]
fn what_was_found_is_good_for_a_minute_for_that_guest_and_that_library() {
    let mut party = Party::playing();
    let (mut jo, mut lee) = (party.join("Jo"), party.join("Lee"));
    let old = party.handle(&mut jo, "D");
    assert_eq!(party.take(&mut lee, old), Outcome::SearchAgain);
    party.pass(SET_FOR_MS);
    assert_eq!(party.take(&mut jo, old), Outcome::SearchAgain);
    // The library changed between the search and the press.
    let found = party.handle(&mut jo, "D");
    party.host.indexed(Some(8));
    party.index = 8;
    party.settle();
    assert_eq!(party.take(&mut jo, found), Outcome::SearchAgain);
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    // And between the search and its answer.
    party.index = 7;
    let words: Vec<_> = { party.look(&mut jo, "Title E"); told(&party.rig.seen, jo.conn) };
    assert!(words.iter().any(|told| matches!(told, ToGuest::No(no) if no.why == guest::Why::SearchUnavailable)), "{words:?}");
    // With none at all, the guests are told before they ask.
    party.host.indexed(None);
    assert!(!party.view(&jo).search);
}

// ----- The line --------------------------------------------------------------------------------------

/// Never over `most` in any second, wherever it begins.
fn busiest(times: &[Time], span: Time) -> usize {
    times.iter().map(|from| times.iter().filter(|at| (*from..*from + span).contains(at)).count()).max().unwrap_or(0)
}

/// The sequence the server cannot space for the host: four searches and a change, all answered
/// late and in the same moment as the song changes, with so many of the line's own in each
/// fifth of a second from `held` milliseconds after that moment on, a sign of life and a report
/// of the sound among the first. What went in all, what of the Jam's, and how many of the five
/// answers.
fn late_and_at_once(of_its_own: usize, held: i64) -> (Vec<Time>, Vec<Time>, usize) {
    let mut party = Party::playing();
    let mut guests: Vec<Guest> = (0..5).map(|number| party.join(&format!("Guest {number}"))).collect();
    let handle = party.handle(&mut guests[4], "D");
    party.pass(5_000);
    party.line.clear();
    let begins = party.rig.now;
    // As the server sends them when it has not asked anything for a while, and not held to its
    // three a second: the host keeps within the line by itself.
    let run = guests[4].welcome.run;
    let mut slow = Vec::new();
    for query in 101..105 {
        let search = app::Search { run, query, generation: 1, participant: query - 100, text: Query::typed("Title").unwrap(), within_ms: SEARCH_WITHIN_MS };
        slow.extend(party.host.told(ToHost::Search(search), begins));
    }
    guests[4].n += 1;
    party.rig.say(guests[4].conn, FromGuest::Add(guest::Add { n: 1, run, generation: 1, handle, next: false }));
    let change = party.rig.applies().remove(0);
    assert_eq!(slow.len(), 4);
    let (mut own, mut answered) = (Vec::new(), 0);
    for step in 0..6_000u64 {
        party.rig.now = begins + step;
        let of_the_keys = step.checked_sub((1_000 + held) as u64);
        let of_its_own = match of_the_keys {
            Some(0) if of_its_own > 0 => of_its_own + 2,
            Some(on) if on % 200 == 0 => of_its_own,
            _ => 0,
        };
        let keys = |party: &mut Party, own: &mut Vec<Time>| for _ in 0..of_its_own {
            party.host.line_sent(party.rig.now);
            own.push(party.rig.now);
        };
        // The same moment has two orders: here the keys come after it.
        if held < 0 {
            keys(&mut party, &mut own);
        }
        if step == 1_000 {
            party.deck.entries.insert(1, track("H"));
            party.deck.turn_to(1);
            slow.extend(party.host.player(party.deck.facts(), true, false, party.rig.now));
            slow.extend(party.host.told(ToHost::Apply(change.clone()), party.rig.now));
            party.perform(std::mem::take(&mut slow));
        }
        while let Some(said) = party.host.next(party.rig.now) {
            answered += usize::from(matches!(said, FromHost::Matches(_) | FromHost::Applied(_)));
            party.line.push(party.rig.now);
        }
        if held >= 0 {
            keys(&mut party, &mut own);
        }
    }
    assert_eq!(party.deck.order(), "H B D C");
    (own.iter().chain(&party.line).copied().collect(), party.line, answered)
}

#[test]
fn answers_that_are_late_and_come_at_once_never_close_the_line() {
    // A search that nobody waits for any more is not answered; the change always is.
    for (own, held, least) in [(0, 0, 3), (2, -1_000, 2), (3, -1_000, 1), (3, 0, 2), (3, 100, 2), (3, 300, 2), (3, 500, 2)] {
        let (all, jam, answered) = late_and_at_once(own, held);
        assert!(answered >= least, "{answered} answered beside {own} from {held}");
        assert!(busiest(&all, 1_000) < MAX_MESSAGES_PER_SECOND, "{} beside {own} from {held}", busiest(&all, 1_000));
        assert!(busiest(&jam, 1_000) <= JAM_IN_ALL);
    }
}

/// The order that closes a line: the Jam's go first, on a line that was idle, and then the keys
/// are held, with a sign of life and a report of the sound beside them. Whenever that begins,
/// and however unevenly, the line stays.
#[test]
fn keys_held_after_a_burst_of_the_jams_own_never_close_the_line() {
    for begins in (0..2_500).step_by(10) {
        for (each, every) in [(1, 67), (3, 200), (15, 1_000)] {
            let (mut pace, mut all, mut jam, mut waiting) = (Pace::default(), Vec::new(), 0, 12);
            for now in 10_000..15_000u64 {
                while waiting > 0 && pace.opens(Kind::Answer, now) <= now {
                    pace.sent(Kind::Answer, now);
                    all.push(now);
                    (waiting, jam) = (waiting - 1, jam + 1);
                }
                let Some(on) = now.checked_sub(10_000 + begins) else { continue };
                let others = usize::from(on == 1) * 2;
                for _ in 0..others + if on % every == 0 { each } else { 0 } {
                    pace.sent(Kind::Line, now);
                    all.push(now);
                }
            }
            // One to spare for a key held, as what is sent evenly may arrive closer together.
            let most = if each == 1 { MAX_MESSAGES_PER_SECOND - 1 } else { MAX_MESSAGES_PER_SECOND };
            assert!(busiest(&all, 1_000) <= most, "{} with {each} every {every} from {begins}", busiest(&all, 1_000));
            assert!(jam >= 4, "{jam} of the Jam's got through with {each} every {every} from {begins}");
        }
    }
}

/// The word that the Jam is over goes past the Jam's own three, and still never closes a line
/// that holds itself to eighteen in any second, as the Windows app's does (`live_line.rs`), the
/// Jam's among them: it waits for nothing but room.
#[test]
fn the_last_word_goes_past_the_jams_own_and_waits_for_room() {
    let mut pace = Pace::default();
    for at in [0, 10, 400] {
        assert_eq!(pace.opens(Kind::Answer, at), at);
        pace.sent(Kind::Answer, at);
    }
    assert_eq!((pace.opens(Kind::Answer, 410), pace.opens(Kind::Last, 410)), (1_250, 410));
    for _ in 0..HELD_BACK_AT - 3 {
        pace.sent(Kind::Line, 420);
    }
    assert_eq!(pace.opens(Kind::Last, 430), 1_000);
}

#[test]
fn a_jam_message_waits_for_room_and_the_lines_own_never_do() {
    let mut pace = Pace::default();
    for _ in 0..HELD_BACK_AT - 1 {
        pace.sent(Kind::Line, 10_000);
    }
    assert_eq!(pace.opens(Kind::Answer, 10_000), 10_000);
    pace.sent(Kind::Answer, 10_000);
    assert_eq!(pace.opens(Kind::Answer, 10_100), 11_000);
    assert_eq!(pace.opens(Kind::Line, 10_100), 10_100);
    assert_eq!(pace.opens(Kind::Answer, 11_000), 11_000);

    // Two a second of the host's own, two of any of the Jam's together, and three in all.
    let mut pace = Pace::default();
    for at in [0, 100] {
        assert_eq!(pace.opens(Kind::Own, at), at);
        pace.sent(Kind::Own, at);
    }
    assert_eq!((pace.opens(Kind::Own, 200), pace.opens(Kind::Answer, 200)), (1_000, 400));
    pace.sent(Kind::Answer, 400);
    assert_eq!(pace.opens(Kind::Answer, 800), 1_250);
    // And two beside a line in use, however long ago the first of that was.
    let mut pace = Pace::default();
    for at in [0, 500] {
        pace.sent(Kind::Answer, at);
    }
    for at in 600..605 {
        pace.sent(Kind::Line, at);
    }
    assert_eq!(pace.opens(Kind::Answer, 1_000), 1_000);
    pace.sent(Kind::Line, 1_000);
    assert_eq!(pace.opens(Kind::Answer, 1_000), 1_250);
}

#[test]
fn a_line_that_comes_back_in_ten_seconds_finds_the_jam_where_it_was() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    let handle = party.handle(&mut jo, "E");
    let lost = |party: &mut Party| {
        party.rig.fact(Fact::Closed { device: party.rig.who.device, place: party.rig.who.place, grace: true });
        party.host.disconnected(party.rig.now);
    };
    lost(&mut party);
    assert!(party.host.is_away());
    // Who plays is the server's word, and there is none to be had: that is not silence.
    let _ = party.host.seated(Place::Nobody, party.rig.now);
    assert!(party.host.left(party.rig.now).is_some_and(|(_, quiet)| quiet.is_none()));
    party.pass(4_000);
    // The music goes on, and is changed, meanwhile.
    party.next();
    let sent = party.sent.len();
    assert!(party.host.next(party.rig.now).is_none());
    party.rig.who.place = place(2);
    party.host.connected(party.rig.now);
    party.pass(3_000);
    assert!(party.sent[sent].contains(r#""attach""#) && !party.host.is_away());
    assert_eq!(party.board(&jo), "B: D(Jo)");
    assert!(party.host.link().is_some());
    assert_eq!(party.take(&mut jo, handle), Outcome::Added);
    assert_eq!(party.deck.order(), "B D E C");

    // Too long, and it is over: what comes after is nobody's.
    lost(&mut party);
    party.pass(GRACE_MS);
    assert!(matches!(party.news[..], [Do::Over(app::Ending::HostLost)]) && !party.host.is_on());
    assert_eq!(party.deck.order(), "B D E C", "and plays on");
}

/// The server knows that the line has gone, and so does the app.
fn lose_the_line(party: &mut Party) {
    party.rig.fact(Fact::Closed { device: party.rig.who.device, place: party.rig.who.place, grace: true });
    party.host.disconnected(party.rig.now);
}

/// The device's next line, judged.
fn new_line(party: &mut Party) {
    party.rig.who.place = place(2);
    let todo = party.host.connected(party.rig.now);
    party.perform(todo);
}

#[test]
fn a_line_that_comes_back_after_a_minute_finds_the_jam_where_it_was() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    let (link, sent) = (party.host.link().unwrap().clone(), party.sent.len());
    lose_the_line(&mut party);
    let _ = party.host.seated(Place::Nobody, party.rig.now);
    party.pass(60_000);
    assert!(party.host.is_on() && party.host.is_away() && party.news.is_empty());
    party.next();
    new_line(&mut party);
    party.pass(3_000);
    assert!(party.sent[sent].contains(r#""attach""#) && !party.host.is_away());
    assert_eq!((party.board(&jo).as_str(), party.host.requests().len()), ("B: D(Jo)", 1));
    assert!(party.host.link() == Some(&link) && party.rig.hall.live(&link.invitation(), party.rig.now));

    lose_the_line(&mut party);
    party.pass(69_999);
    assert!(party.host.is_on() && party.news.is_empty());
    party.pass(1);
    assert!(matches!(party.news[..], [Do::Over(app::Ending::HostLost)]) && !party.host.is_on() && !party.rig.live());
}

/// "Everyone leaves it and the link stops working": as soon as there is a line to say it on.
#[test]
fn an_end_pressed_with_no_line_is_told_when_there_is_one() {
    // Once with the first answers on the new line lost: it is asked about again.
    for lost_ms in [0, 6_000] {
        let mut party = Party::playing();
        let jo = party.join("Jo");
        lose_the_line(&mut party);
        party.pass(5_000);
        let todo = party.host.happened(Event::Pressed, party.rig.now);
        party.perform(todo);
        assert!(matches!(party.news[..], [Do::Over(app::Ending::Ended)]) && !party.host.is_on());
        party.pass(15_000);
        assert!(party.rig.live(), "nobody could tell the server");
        party.rig.seen.clear();
        new_line(&mut party);
        if lost_ms > 0 {
            party.deaf = true;
            party.pass(lost_ms);
            party.deaf = false;
        }
        party.pass(7_000);
        assert_eq!((party.rig.live(), party.rig.closes()), (false, vec![(jo.conn, Closing::Ended)]), "{lost_ms}");
        assert_eq!(party.news.len(), 1, "nothing more is said of it here");
        let sent = party.sent.len();
        party.pass(30_000);
        assert_eq!(party.sent.len(), sent, "and it is told once");
        party.news.clear();
        party.start();
        assert!(party.host.is_on() && party.news.is_empty());
    }
}

/// The line is back, and the server's word that the Jam is on it is not here yet.
#[test]
fn an_end_pressed_as_the_line_comes_back_is_told_too() {
    for heard in [false, true] {
        let mut party = Party::playing();
        party.join("Jo");
        lose_the_line(&mut party);
        party.pass(5_000);
        new_line(&mut party);
        if heard {
            // The server has it attached, and its answer is lost.
            party.deaf = true;
            party.pump();
            party.deaf = false;
        }
        assert!(party.host.is_on() && party.host.is_away() && party.rig.live());
        let todo = party.host.happened(Event::Pressed, party.rig.now);
        party.perform(todo);
        party.pass(3_000);
        assert!(!party.rig.live() && !party.host.is_on(), "heard: {heard}");
        assert!(matches!(party.news[..], [Do::Over(app::Ending::Ended)]));
    }
}

/// A line can look alive for a while after it has died, and what is written to it is lost.
#[test]
fn an_end_said_on_a_line_that_had_died_is_said_again() {
    let mut party = Party::playing();
    party.join("Jo");
    let todo = party.host.happened(Event::Pressed, party.rig.now);
    party.perform(todo);
    assert!(matches!(party.host.next(party.rig.now), Some(FromHost::End(_))), "into nothing");
    party.pass(3_000);
    lose_the_line(&mut party);
    party.pass(20_000);
    assert!(party.rig.live());
    new_line(&mut party);
    party.pass(3_000);
    assert!(!party.rig.live() && !party.host.is_on());
    assert!(matches!(party.news[..], [Do::Over(app::Ending::Ended)]));
}

/// The old one is out of the way of a new one, and what is owed to it is not said of that.
#[test]
fn a_start_right_after_an_end_nobody_was_told_of_is_no_failure() {
    // At once, before the line has said a thing; and a little later.
    for wait in [None, Some(0), Some(450), Some(1_100)] {
        let mut party = Party::playing();
        let jo = party.join("Jo");
        lose_the_line(&mut party);
        let todo = party.host.happened(Event::Pressed, party.rig.now);
        party.perform(todo);
        party.news.clear();
        party.pass(5_000);
        party.rig.seen.clear();
        new_line(&mut party);
        if let Some(ms) = wait {
            party.pass(ms);
        }
        party.start();
        assert!(party.host.is_on() && party.news.is_empty(), "{wait:?}");
        assert_eq!(party.rig.closes(), [(jo.conn, Closing::Ended)], "{wait:?}");
        party.pass(30_000);
        assert!(party.host.is_on() && party.rig.live() && party.news.is_empty(), "{wait:?}");
    }
}

/// By then the server has ended it by itself.
#[test]
fn an_end_owed_for_too_long_is_not_told() {
    let mut party = Party::playing();
    lose_the_line(&mut party);
    let todo = party.host.happened(Event::Pressed, party.rig.now);
    party.perform(todo);
    party.pass(80_000);
    assert!(!party.rig.live());
    let sent = party.sent.len();
    new_line(&mut party);
    party.pass(10_000);
    assert_eq!(party.sent.len(), sent);
}

/// The server takes no state that credits a guest it never had, and attaches nothing with it.
#[test]
fn a_credit_the_server_refuses_is_left_out_and_the_jam_attached() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    let run = party.host.told(ToHost::Over(app::Over { run: RunId::from_bytes([1; 16]), why: app::Ending::Ended }), party.rig.now);
    assert!(run.is_empty(), "another Jam's end");
    party.host.disconnected(party.rig.now);
    party.host.connected(party.rig.now);
    let mut credits = Vec::new();
    for _ in 0..3 {
        let Some(FromHost::Attach(attach)) = party.host.next(party.rig.now) else { panic!("an attach") };
        credits.push(attach.view.picks.len());
        assert!(party.host.told(ToHost::No(app::No { ask: Some(attach.ask), why: app::Why::NoOne }), party.rig.now).is_empty() || credits.len() == 3);
        party.pace_off();
    }
    assert_eq!(credits, [1, 1, 0], "those the server has told of, and then nobody");
    assert_eq!(party.deck.order(), "A B D C");

    // In a state, the next is sent without it at once.
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.host.told(ToHost::No(app::No { ask: None, why: app::Why::NoOne }), party.rig.now);
    party.host.told(ToHost::No(app::No { ask: None, why: app::Why::NoOne }), party.rig.now);
    party.pace_off();
    assert!(matches!(party.host.next(party.rig.now), Some(FromHost::Publish(it)) if it.view.picks.is_empty() && it.view.now.is_some()));
}

// ----- Start, and managing --------------------------------------------------------------------------

#[test]
fn start_says_what_is_in_its_way() {
    let ready = Ready { offered: true, signed_in: true, line: true, offline: false, car: false, library: true, seat: Place::Nobody };
    assert_eq!(ready.blocked(), None);
    assert_eq!(Ready { seat: Place::Mine, ..ready }.blocked(), None);
    for (not, why) in [
        (Ready { signed_in: false, ..ready }, Blocked::SignedOut),
        (Ready { offline: true, line: false, ..ready }, Blocked::Offline),
        (Ready { car: true, ..ready }, Blocked::Car),
        (Ready { line: false, ..ready }, Blocked::NoLine),
        (Ready { library: false, ..ready }, Blocked::NoLibrary),
        (Ready { seat: Place::Other, ..ready }, Blocked::OtherDevice),
        (Ready { offered: false, signed_in: false, seat: Place::Other, ..ready }, Blocked::NotOffered),
    ] {
        assert_eq!(not.blocked(), Some(why));
    }
}

#[test]
fn a_start_is_never_asked_twice_and_one_with_no_answer_leaves_no_jam() {
    // Its answer is lost. What was made is found and ended, and the host is told once.
    let mut party = Party::idle();
    party.host.start(false, party.rig.now);
    party.host.start(false, party.rig.now);
    let Some(FromHost::Prepare(prepare)) = party.host.next(party.rig.now) else { panic!() };
    assert!(party.host.next(party.rig.now).is_none());
    party.rig.host(FromHost::Prepare(prepare));
    party.pump();
    assert!(party.rig.live());
    let mut party = Party::idle();
    party.host.start(false, party.rig.now);
    while !party.rig.hall.host_of(party.rig.who.account).is_some() {
        let said = party.host.next(party.rig.now).expect("prepare, then start");
        let is_start = matches!(said, FromHost::Start(_));
        party.rig.host(said);
        for effect in std::mem::take(&mut party.rig.seen) {
            if let Effect::Host { say, .. } = effect && !is_start {
                party.host.told(say, party.rig.now);
            }
        }
    }
    party.pass(20_000);
    assert!(!party.rig.live() && !party.host.is_on() && !party.host.is_starting());
    assert!(matches!(party.news[..], [Do::NotStarted(NotStarted::NoAnswer)]));
    let starts = |party: &Party| party.sent.iter().filter(|text| text.contains(r#""start""#)).count();
    assert_eq!(starts(&party), 0, "it was sent by hand above, and never again");
    // Pressed again, it starts as if nothing had been.
    party.start();
    assert!(party.host.is_on() && starts(&party) == 1);

    // The app came back so soon that its last Jam is there still.
    party.host = Host::new(random());
    party.host.indexed(Some(7));
    party.host.connected(party.rig.now);
    let before = party.rig.link.clone();
    party.start();
    assert!(party.host.is_on() && party.rig.link != before);
    assert!(party.rig.hall.live(&party.rig.link.invitation(), party.rig.now) && !party.rig.hall.live(&before.invitation(), party.rig.now));
}

#[test]
fn a_start_the_server_refuses_or_never_hears_comes_to_nothing() {
    let mut party = Party::idle();
    party.rig.fact(Fact::Seat(Some(seat(2, 1, true))));
    party.host.start(false, party.rig.now);
    party.pump();
    assert!(matches!(party.news[..], [Do::NotStarted(NotStarted::Refused(app::Why::OtherDevice))]));
    let mut party = Party::idle();
    party.deaf = true;
    party.host.start(false, party.rig.now);
    party.pass(30_000);
    assert!(matches!(party.news[..], [Do::NotStarted(NotStarted::NoAnswer)]) && !party.host.is_starting());
    // The line went with it.
    let mut party = Party::idle();
    party.host.start(false, party.rig.now);
    let todo = party.host.disconnected(party.rig.now);
    assert!(matches!(todo[..], [Do::NotStarted(NotStarted::NoAnswer)]));
}

#[test]
fn the_host_removes_a_guest_replaces_the_link_and_clears_a_request() {
    let mut party = Party::playing();
    let (mut jo, mut lee) = (party.join("Jo"), party.join("Lee"));
    party.add(&mut jo, "D");
    party.add(&mut lee, "E");
    party.rig.seen.clear();
    party.host.remove(jo.welcome.participant, party.rig.now);
    party.pass(1_000);
    assert_eq!(party.rig.closes(), [(jo.conn, Closing::Removed)]);
    assert_eq!(party.host.people().iter().map(|person| person.name.as_str()).collect::<Vec<_>>(), ["Lee"]);
    assert_eq!(party.board(&lee), "A: D(Jo) E(Lee)", "what Jo asked for stays, as Jo's");
    let d = party.pick(&lee, "D");
    let todo = party.host.clear(d, party.rig.now);
    party.perform(todo);
    assert_eq!((party.deck.order().as_str(), party.board(&lee).as_str()), ("A B E C", "A: E(Lee)"));

    party.rig.seen.clear();
    let before = party.host.link().unwrap().clone();
    party.host.replace_link(party.rig.now);
    party.host.replace_link(party.rig.now);
    party.pass(1_000);
    assert_eq!(party.rig.closes(), [(lee.conn, Closing::LinkReplaced)]);
    let after = party.host.link().unwrap().clone();
    assert!(after != before && party.host.people().is_empty() && party.host.requests().len() == 1);
    party.rig.link = after;
    let sam = party.join("Sam");
    assert_eq!(party.board(&sam), "A: E(Lee)");

    // Replaced once more, and the answer lost: nobody has the new link, and the host is told
    // that there is none to show.
    party.deaf = true;
    party.host.replace_link(party.rig.now);
    party.pass(5_000);
    party.deaf = false;
    party.pass(8_000);
    assert!(party.host.is_on() && party.host.link().is_none());
    assert!(matches!(party.news[..], [Do::Unconfirmed]));
    party.host.replace_link(party.rig.now);
    party.pass(1_000);
    assert!(party.host.link().is_some());
}

// ----- The end ---------------------------------------------------------------------------------------

#[test]
fn what_ends_a_jam_and_what_does_not() {
    use app::Ending;
    for (event, why, tell) in [
        (Event::Pressed, Ending::Ended, true),
        (Event::SignedOut, Ending::SignedOut, true),
        (Event::AccountChanged, Ending::SignedOut, true),
        (Event::Restored, Ending::Restored, false),
        (Event::Quit, Ending::Left, true),
        (Event::Offline, Ending::Left, true),
        (Event::Car, Ending::Car, true),
        (Event::OtherDevice, Ending::OtherDevice, true),
        (Event::LineGone, Ending::HostLost, false),
        (Event::NotOffered, Ending::HostLost, false),
        (Event::Told(Ending::Quiet), Ending::Quiet, false),
        (Event::Told(Ending::TwelveHours), Ending::TwelveHours, false),
    ] {
        let mut party = Party::playing();
        let mut jo = party.join("Jo");
        party.add(&mut jo, "D");
        let todo = party.host.happened(event, party.rig.now);
        assert!(matches!(todo[..], [Do::Over(is)] if is == why), "{event:?}");
        assert!(party.host.happened(event, party.rig.now).is_empty() && party.host.happened(Event::Quit, party.rig.now).is_empty(), "once");
        // Nothing more of the Jam is said, but that it is over.
        let sent = party.sent.len();
        party.settle();
        assert_eq!(party.sent[sent..].iter().filter(|text| text.contains(r#""end""#)).count(), usize::from(tell), "{event:?}");
        assert_eq!(party.sent.len() - sent, usize::from(tell), "{event:?}");
        assert_eq!(party.rig.live(), !tell, "{event:?}");
        assert_eq!(party.deck.order(), "A B D C", "the queue is the host's, and plays on");
        assert!(party.host.requests().is_empty() && party.host.carry(&track("X1")).songs.is_empty());
    }
    for event in [
        Event::LineDown, Event::QueueReplaced, Event::SongChanged, Event::Paused, Event::RanOut, Event::MusicRefused, Event::LibraryChanged, Event::LinkReplaced,
    ] {
        assert_eq!(ends(event), None);
        let mut party = Party::playing();
        assert!(party.host.happened(event, party.rig.now).is_empty() && party.host.is_on());
    }
}

/// A guest of the last Jam has no say in the next, though what it asked for is in the queue yet.
#[test]
fn a_new_jam_knows_nothing_of_the_last() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.host.happened(Event::Pressed, party.rig.now);
    party.settle();
    party.news.clear();
    party.start();
    let mut sam = party.join("Sam");
    assert_eq!((party.board(&sam).as_str(), party.deck.order().as_str()), ("A: ", "A B D C"));
    assert_eq!(party.add(&mut sam, "D"), Outcome::AlreadyWaiting, "it is the host's own now");
    assert_eq!(party.add(&mut sam, "E"), Outcome::Added);
    party.play(&["X1"]);
    assert_eq!(party.deck.order(), "X1 E");
}

#[test]
fn another_device_taking_the_music_ends_it_and_no_word_of_the_judge_merely_stops_it() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    // The judge has nobody for a moment, though the player goes on.
    party.rig.fact(Fact::Seat(None));
    let todo = party.host.seated(Place::Nobody, party.rig.now);
    party.perform(todo);
    assert_eq!(party.board(&jo), "Changing: D(Jo)");
    party.sounds();
    assert_eq!(party.board(&jo), "A: D(Jo)");
    let todo = party.host.seated(Place::Other, party.rig.now);
    assert!(matches!(todo[..], [Do::Over(app::Ending::OtherDevice)]));
}

#[test]
fn nothing_of_a_jam_is_shown_by_a_stranger_to_it() {
    // With no Jam the player is asked to do nothing, and nothing is sent.
    let mut party = Party::idle();
    party.play(&["A", "C"]);
    party.queue("B");
    party.pass(60_000);
    assert!(party.sent.is_empty() && party.news.is_empty() && party.deck.order() == "A B C");
    assert!(party.deck.entries.iter().all(|song| song.request == 0));
    let saved = serde_json::to_string(&Track { request: 5, ..track("A") }).unwrap();
    assert!(!saved.contains("request"), "{saved}");
}

// ----- What is on its way to the player ------------------------------------------------------------

impl Party {
    /// The server has sent this guest's change on and the host has agreed to it: what the player
    /// is to do, and has not come to yet.
    fn sent_on(&mut self, guest: &mut Guest, said: impl FnOnce(u64, &Welcome) -> FromGuest) -> Vec<Do> {
        self.rig.seen.clear();
        guest.n += 1;
        let said = said(guest.n, &guest.welcome);
        self.rig.say(guest.conn, said);
        let apply = self.rig.applies().remove(0);
        self.host.told(ToHost::Apply(apply), self.rig.now)
    }

    fn adding(&mut self, guest: &mut Guest, id: &str) -> Vec<Do> {
        let handle = self.handle(guest, id);
        self.sent_on(guest, |n, it| FromGuest::Add(guest::Add { n, run: it.run, generation: it.generation, handle, next: false }))
    }

    /// What became of the last change of this guest's.
    fn outcome(&mut self, guest: &Guest) -> Option<Outcome> {
        self.pass(6_500);
        outcomes(&told(&self.rig.seen, guest.conn)).last().copied()
    }
}

/// The host puts on an album while a guest's song is on its way to the player, whose window is
/// busy with just that: the song goes along with the new queue, and is not put in again.
#[test]
fn a_song_on_its_way_while_the_music_changes_goes_in_once() {
    for begins_with_it in [false, true] {
        let mut party = Party::playing();
        let (mut jo, mut lee) = (party.join("Jo"), party.join("Lee"));
        let handle = party.handle(&mut lee, "E");
        let late = party.adding(&mut jo, "D");
        assert!(matches!(late[..], [Do::Queue { .. }]));
        party.play(if begins_with_it { &["D", "X2"] } else { &["X1", "X2"] });
        let order = if begins_with_it { "D X2" } else { "X1 D X2" };
        assert_eq!(party.deck.order(), order);
        // Another's has been agreed to by the time the player comes to the first.
        let next = party.sent_on(&mut lee, |n, it| FromGuest::Add(guest::Add { n, run: it.run, generation: it.generation, handle, next: false }));
        party.perform(late);
        assert_eq!(party.deck.order(), order, "it is in already");
        party.perform(next);
        assert_eq!(party.outcome(&lee), Some(Outcome::Added));
        let (order, board) = if begins_with_it { ("D E X2", "D(Jo): E(Lee)") } else { ("X1 D E X2", "X1: D(Jo) E(Lee)") };
        assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), (order, board));
        if !begins_with_it {
            let d = party.pick(&jo, "D");
            assert_eq!(party.take_back(&mut jo, d), Outcome::Withdrawn);
        }
    }
}

/// And who asked is told that it was added, once.
#[test]
fn a_song_that_went_along_with_a_new_queue_is_said_to_be_added() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    let late = party.adding(&mut jo, "D");
    party.rig.seen.clear();
    party.play(&["X1", "X2"]);
    party.perform(late);
    party.pass(6_500);
    assert_eq!(outcomes(&told(&party.rig.seen, jo.conn)), [Outcome::Added]);
}

/// The same for the whole list that waited while nothing played.
#[test]
fn a_list_on_its_way_while_the_music_changes_goes_in_once() {
    let mut party = Party::new();
    let mut jo = party.join("Jo");
    for id in ["D", "E"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    // The host plays its own queue, which the list is to go into, and then an album at once.
    party.deck.entries = vec![track("A")];
    party.deck.turn_to(0);
    let now = party.rig.now;
    party.rig.fact(Fact::Seat(Some(seat(1, 1, true))));
    let mut late = party.host.player(party.deck.facts(), true, false, now);
    late.extend(party.host.seated(Place::Mine, now));
    late.extend(party.host.measured(Measure { position_ms: 0, sounding: true, at: now }, now));
    assert!(late.iter().any(|what| matches!(what, Do::Queue { songs, .. } if songs.len() == 2)));
    party.play(&["X1", "X2"]);
    assert_eq!(party.deck.order(), "X1 D E X2");
    party.perform(late);
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("X1 D E X2", "X1: D(Jo) E(Jo)"));
    assert_eq!(party.add(&mut jo, "F"), Outcome::Added, "nothing is left half done");
}

/// Remove and Replace link hold here from the press, whatever the server has still to say.
#[test]
fn the_door_is_shut_here_at_the_press() {
    for replaced in [false, true] {
        let shut = |party: &mut Party, jo: &Guest| if replaced { party.host.replace_link(party.rig.now) } else { party.host.remove(jo.welcome.participant, party.rig.now) };
        // The server had sent Jo's song on before the press, and it comes after it.
        let mut party = Party::playing();
        let mut jo = party.join("Jo");
        let handle = party.handle(&mut jo, "D");
        shut(&mut party, &jo);
        let todo = party.sent_on(&mut jo, |n, it| FromGuest::Add(guest::Add { n, run: it.run, generation: it.generation, handle, next: false }));
        assert!(todo.is_empty());
        party.settle();
        assert_eq!(party.deck.order(), "A B C");
        assert!(party.host.requests().is_empty());

        // It was on its way to the player.
        let mut party = Party::playing();
        let mut jo = party.join("Jo");
        let todo = party.adding(&mut jo, "D");
        assert!(matches!(todo[..], [Do::Queue { .. }]));
        shut(&mut party, &jo);
        party.perform(todo);
        party.settle();
        assert_eq!(party.deck.order(), "A B C");
        assert!(party.host.requests().is_empty());
        // And only what it was meant for is shut.
        if !replaced {
            let mut lee = party.join("Lee");
            assert_eq!(party.add(&mut lee, "E"), Outcome::Added);
        }
    }
}

/// If the server says that nothing came of it, they are in as they were.
#[test]
fn a_door_the_server_did_not_shut_is_opened_again() {
    for replaced in [false, true] {
        let mut party = Party::alone();
        let finds = party.finds(1, 1);
        let people = || Upto::new(vec![app::Person { participant: 1, name: Label::typed("Sam").unwrap(), here: true }]).unwrap();
        party.host.told(ToHost::People(app::People { run: RunId::from_bytes(ALONE), n: 1, people: people() }), party.rig.now);
        while party.host.due(party.rig.now).is_some_and(|due| due <= party.rig.now + 1_300) {
            party.host.next(party.rig.now);
            party.rig.now += 100;
        }
        if replaced { party.host.replace_link(party.rig.now) } else { party.host.remove(1, party.rig.now) }
        let ask = match party.host.next(party.rig.now) {
            Some(FromHost::Remove(it)) => it.ask,
            Some(FromHost::Replace(it)) => it.ask,
            other => panic!("{other:?}"),
        };
        assert_eq!(party.change(1, 1, &finds[0]), Err(WhyNot::Changed));
        party.host.told(ToHost::No(app::No { ask: Some(ask), why: app::Why::Busy }), party.rig.now);
        party.rig.now += 1_300;
        let read = std::iter::from_fn(|| party.host.next(party.rig.now)).find_map(|said| if let FromHost::Read(it) = said { Some(it.ask) } else { None }).expect("read again");
        assert_eq!(party.change(2, 1, &finds[0]), Err(WhyNot::Changed), "not before it is known");
        let jam = app::Mine { run: RunId::from_bytes(ALONE), grant: 1, generation: 1, revision: 1, lasts_ms: LASTS_MS, quiet_ms: None, people: people() };
        party.host.told(ToHost::Mine(app::ReadBack { ask: read, jam: Some(jam) }), party.rig.now);
        assert!(party.change(3, 1, &finds[1]).is_ok());
    }
}

/// A Jam begun beside music that is paused, the account's place to play this device's or
/// nobody's: what is paused is not told, until there is a sound.
#[test]
fn a_paused_song_is_told_to_nobody_until_the_host_makes_a_sound() {
    for mine in [true, false] {
        let mut party = Party::idle();
        party.play(&["A", "C"]);
        let paused = |party: &mut Party| {
            let now = party.rig.now;
            party.rig.fact(Fact::Seat(mine.then(|| seat(1, party.act, false))));
            party.host.seated(if mine { Place::Mine } else { Place::Nobody }, now);
            party.host.measured(Measure { position_ms: 7_000, sounding: false, at: now }, now);
            let todo = party.host.player(party.deck.facts(), false, false, now);
            party.perform(todo);
            party.settle();
        };
        paused(&mut party);
        party.start();
        let mut jo = party.join("Jo");
        assert_eq!(party.host.state(), app::Playing::Waiting);
        assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
        assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("A C", "Waiting: D(Jo)"));
        // Pressed, and not heard yet; and given up again.
        for (wants, board) in [(true, "Changing: D(Jo)"), (false, "Waiting: D(Jo)")] {
            let todo = party.host.player(party.deck.facts(), wants, false, party.rig.now);
            party.perform(todo);
            assert_eq!(party.board(&jo), board);
        }
        assert!(!party.sent.concat().contains("Title A") && party.deck.order() == "A C");
        party.sounds();
        assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("A D C", "A: D(Jo)"));
        // Paused now it is a song they have heard.
        paused(&mut party);
        assert_eq!(party.board(&jo), if mine { "A: D(Jo)" } else { "Waiting: D(Jo)" });
    }
}

/// The host's press on a request's cross waits for what is being done to the queue, and is done.
#[test]
fn a_request_cleared_while_another_is_on_its_way_is_cleared() {
    let mut party = Party::playing();
    let (mut jo, mut lee) = (party.join("Jo"), party.join("Lee"));
    party.add(&mut jo, "D");
    party.add(&mut jo, "F");
    let (d, f) = (party.pick(&jo, "D"), party.pick(&jo, "F"));
    let todo = party.adding(&mut lee, "E");
    for pick in [d, f, d] {
        assert!(party.host.clear(pick, party.rig.now).is_empty(), "one edit at a time");
    }
    party.perform(todo);
    assert_eq!(party.deck.order(), "A B E C");
    assert_eq!(party.board(&jo), "A: E(Lee)");
}

/// Pressed while the song is being begun: done if it comes to nothing, and said if it plays.
#[test]
fn a_request_cleared_while_it_is_begun_is_cleared_or_the_host_is_told() {
    for plays in [false, true] {
        let mut party = Party::new();
        let mut jo = party.join("Jo");
        for id in ["D", "E"] {
            party.add(&mut jo, id);
        }
        let Carry { first, songs } = party.host.carry(&track("D"));
        party.deck.entries = vec![Track { request: first, ..track("D") }];
        party.deck.entries.extend(songs);
        party.deck.turn_to(0);
        let todo = party.host.carried(party.deck.facts(), true, party.rig.now);
        party.perform(todo);
        let d = party.pick(&jo, "D");
        assert!(party.host.clear(d, party.rig.now).is_empty());
        if plays { party.sounds() } else { party.falls_silent() }
        assert_eq!(party.board(&jo), if plays { "D(Jo): E(Jo)" } else { "Waiting: E(Jo)" });
        assert!(if plays { matches!(party.news[..], [Do::Begun]) } else { party.news.is_empty() });
    }
}

// ----- With a server that checks nothing ---------------------------------------------------------

const ALONE: [u8; 16] = [5; 16];

impl Party {
    /// A Jam while A plays, with B queued and C next, whose server is the test's own words.
    fn alone() -> Self {
        let mut party = Self::idle();
        party.play(&["A", "C"]);
        party.queue("B");
        party.library = (0..60).map(|number| track(&format!("{number:02}"))).collect();
        party.host.start(false, party.rig.now);
        let Some(FromHost::Prepare(it)) = party.host.next(party.rig.now) else { panic!("prepare") };
        party.host.told(ToHost::Prepared(app::Prepared { ask: it.ask, draft: DraftId::from_bytes([1; 16]), mode: Mode::Playing, within_ms: 30_000 }), party.rig.now);
        let Some(FromHost::Start(it)) = party.host.next(party.rig.now) else { panic!("start") };
        let started = app::Started {
            ask: it.ask, run: RunId::from_bytes(ALONE), proof: Proof::from_bytes([5; 32]), grant: 1, generation: 1, link: party.rig.link.clone(), lasts_ms: LASTS_MS,
            quiet_ms: None,
        };
        let todo = party.host.told(ToHost::Started(started), party.rig.now);
        party.perform(todo);
        party
    }

    /// The host is told this, and once its state has gone, the one answer it gives.
    fn tell(&mut self, said: ToHost, late: Time) -> Option<FromHost> {
        while self.host.next(self.rig.now).is_some() || self.host.due(self.rig.now).is_some_and(|due| due <= self.rig.now + 1_300) {
            self.rig.now += 100;
        }
        self.rig.now += 1_300;
        let todo = self.host.told(said, self.rig.now);
        self.rig.now += late;
        self.perform(todo);
        self.host.next(self.rig.now)
    }

    /// Ten songs, from the tens given, as this participant was told of them.
    fn finds(&mut self, participant: u64, query: u64) -> Vec<Change> {
        self.library.rotate_left(10);
        let search = app::Search { run: RunId::from_bytes(ALONE), query, generation: 1, participant, text: Query::typed("Title").unwrap(), within_ms: SEARCH_WITHIN_MS };
        let Some(FromHost::Matches(it)) = self.tell(ToHost::Search(search), 0) else { panic!("matches") };
        it.found.expect("searched").iter().map(|song| Change::Add(app::AddSong { handle: song.handle, query, library: it.library, next: false })).collect()
    }

    fn change(&mut self, op: u64, participant: u64, change: &Change) -> Result<SongId, WhyNot> {
        let apply = Apply {
            run: RunId::from_bytes(ALONE), op, grant: 1, generation: 1, participant, name: Label::typed("Sam").unwrap(), mode: Mode::Playing, change: change.clone(),
            revision: 1 << 30, clock: 0, since_ms: 1 << 40, within_ms: CHANGE_WITHIN_MS,
        };
        match self.tell(ToHost::Apply(apply), 0) {
            Some(FromHost::Applied(did)) if did.op == op => Ok(did.pick.expect("a request's answer names it")),
            Some(FromHost::Refused(no)) if no.op == op => Err(no.why),
            other => panic!("an answer to {op}, not {other:?}"),
        }
    }
}

/// A well-made server asks all of this first. The host asks it again by itself: how many, whose,
/// of which search, and what its own library and player say.
#[test]
fn the_host_leans_on_the_server_for_none_of_it() {
    let mut party = Party::alone();
    let (mut op, mut picks) = (0, Vec::new());
    let mut next = || { op += 1; op };
    for participant in 1..=4 {
        let finds = party.finds(participant, participant);
        for add in &finds[..MEMBER_PICKS] {
            picks.push(party.change(next(), participant, add).expect("added"));
        }
        assert_eq!(party.change(next(), participant, &finds[MEMBER_PICKS]), Err(WhyNot::Full), "a sixth");
        assert_eq!(party.change(next(), participant, &finds[0]), Err(WhyNot::AlreadyWaiting));
        assert_eq!(party.change(next(), participant + 1, &finds[7]), Err(WhyNot::SearchAgain), "found by another");
    }
    let take = |pick| Change::Withdraw(app::Withdraw { pick });
    assert_eq!(party.change(next(), 2, &take(picks[0])), Err(WhyNot::Gone), "another's");
    assert_eq!(party.change(next(), 1, &take(picks[0])), Ok(picks[0]));
    assert_eq!(party.change(next(), 1, &take(picks[0])), Err(WhyNot::Gone));

    // The index it was found in is not the one there is now; and a minute is a minute.
    let finds = party.finds(9, 9);
    party.host.indexed(Some(8));
    assert_eq!(party.change(next(), 9, &finds[0]), Err(WhyNot::SearchAgain));
    party.index = 8;
    let finds = party.finds(9, 10);
    party.rig.now += SET_FOR_MS;
    assert_eq!(party.change(next(), 9, &finds[0]), Err(WhyNot::SearchAgain));
    // A search that took its two seconds is answered no more.
    let search = app::Search { run: RunId::from_bytes(ALONE), query: 11, generation: 1, participant: 9, text: Query::typed("Title").unwrap(), within_ms: SEARCH_WITHIN_MS };
    assert!(!matches!(party.tell(ToHost::Search(search), SEARCH_WITHIN_MS), Some(FromHost::Matches(_))));

    // An app that says it has queued what it has not.
    let finds = party.finds(9, 12);
    let Change::Add(_) = &finds[0] else { panic!() };
    let before = party.deck.order();
    party.deck.lies = true;
    assert_eq!(party.change(next(), 9, &finds[0]), Err(WhyNot::Unavailable));
    assert_eq!((party.deck.order(), party.host.requests().len()), (before, 19));
}

/// The app's window may have been busy while the time a guest's change had went by.
#[test]
fn an_edit_the_app_comes_to_too_late_is_not_made() {
    let mut party = Party::alone();
    let finds = party.finds(1, 1);
    party.settle();
    assert!(!party.host.edits(0, party.rig.now), "none is asked for");
    let apply = Apply {
        run: RunId::from_bytes(ALONE), op: 1, grant: 1, generation: 1, participant: 1, name: Label::typed("Sam").unwrap(), mode: Mode::Playing,
        change: finds[0].clone(), revision: 1 << 30, clock: 0, since_ms: party.rig.now - 100, within_ms: CHANGE_WITHIN_MS,
    };
    let todo = party.host.told(ToHost::Apply(apply), party.rig.now);
    let [Do::Queue { edit, .. }] = todo[..] else { panic!("an edit") };
    let last = party.rig.now - 100 + CHANGE_WITHIN_MS;
    assert!(party.host.edits(edit, party.rig.now) && party.host.edits(edit, last - 1) && !party.host.edits(edit, last));
    party.rig.now = last;
    let before = party.deck.facts();
    let more = party.host.edited(edit, Err(WhyNot::Expired), before, party.rig.now);
    party.perform(more);
    assert!(matches!(party.host.next(party.rig.now), Some(FromHost::Refused(no)) if no.why == WhyNot::Expired));
    assert!(party.host.requests().is_empty() && !party.host.edits(edit, 0));
}

#[test]
fn no_forty_first_waits_whoever_asks() {
    let mut party = Party::alone();
    party.library = (0..120).map(|number| track(&format!("{number:03}"))).collect();
    let mut op = 0;
    for participant in 1..=9 {
        let finds = party.finds(participant, participant);
        for add in &finds[..MEMBER_PICKS] {
            op += 1;
            let did = party.change(op, participant, add);
            assert_eq!(did.is_ok(), participant <= 8, "{did:?}");
            assert!(did.is_ok() || did == Err(WhyNot::Full));
        }
    }
    assert_eq!(party.host.requests().len(), PICKS);
}

/// The line may be closed the moment after: a sign-out, or the app put down.
#[test]
fn the_word_that_it_is_over_waits_for_nothing_of_the_jams_own() {
    let mut party = Party::playing();
    let run = party.join("Jo").welcome.run;
    party.host.remove(1, party.rig.now);
    party.host.remove(2, party.rig.now);
    while party.host.next(party.rig.now).is_some() {}
    party.rig.now += 400;
    let search = app::Search { run, query: 1, generation: 1, participant: 7, text: Query::typed("Title").unwrap(), within_ms: SEARCH_WITHIN_MS };
    let todo = party.host.told(ToHost::Search(search), party.rig.now);
    party.perform(todo);
    assert!(party.host.next(party.rig.now).is_some(), "the third");
    party.host.replace_link(party.rig.now);
    assert!(party.host.next(party.rig.now).is_none(), "the Jam's own wait their turn");
    party.host.happened(Event::Quit, party.rig.now);
    assert_eq!(party.host.due(party.rig.now), Some(party.rig.now));
    assert!(matches!(party.host.next(party.rig.now), Some(FromHost::End(_))));
}

#[test]
fn only_the_judges_own_word_gives_the_place_to_play_to_anybody() {
    use crate::link::host::{Heard, Rule};
    use crate::nexus::client::LineId;
    use crate::nexus::line::{Act, Word};
    let on = LineId { account_generation: 1, line_generation: 1 };
    let device = |id| DeviceId::new(id).unwrap();
    let mut rule = Rule::new(device(1));
    assert_eq!(Place::of(&rule), Place::Nobody);
    rule.activate(Act::new(5).unwrap(), 10, true, false);
    rule.sounding(true);
    assert_eq!(Place::of(&rule), Place::Nobody, "begun here, and not judged");
    rule.heard(Heard::Ready(on), 11);
    for (n, host, seat) in [(1, None, Place::Nobody), (2, Some(1), Place::Mine), (3, Some(2), Place::Other), (4, None, Place::Nobody)] {
        let word = Word { n, device: host.map(device), act: host.and_then(Act::new), away: false, car: false, seen: 0 };
        rule.heard(Heard::Word { line: on, word }, 12 + n);
        assert_eq!(Place::of(&rule), seat, "word {n}");
    }
    rule.heard(Heard::Closed(on), 20);
    assert_eq!(Place::of(&rule), Place::Nobody);
}

/// A queue put in the player's place in silence looks the same to the guests: a state goes all the
/// same, as what they ask for is meant for one after it.
#[test]
fn a_queue_replaced_in_silence_shuts_nobody_out() {
    let mut party = Party::new();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.deck.entries = vec![track("X1")];
    party.deck.turn_to(0);
    let todo = party.host.carried(party.deck.facts(), false, party.rig.now);
    party.perform(todo);
    party.settle();
    assert_eq!(party.add(&mut jo, "E"), Outcome::Added);
    assert_eq!(party.board(&jo), "Waiting: D(Jo) E(Jo)");
}

/// Whatever the player leaves of its own marks on an entry, one that has been heard has had its
/// turn: the list coming round again, or a step back, makes it no request that waits.
#[test]
fn a_request_that_has_played_never_waits_again() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.add(&mut jo, "D");
    party.next();
    party.next();
    assert_eq!(party.board(&jo), "D(Jo): ");
    party.deck.entries[2].queued = true;
    party.deck.turn_to(1);
    party.deck.entries[1].queued = true;
    party.sounds();
    assert_eq!((party.deck.order().as_str(), party.board(&jo).as_str()), ("B D C", "B: "));
    assert!(party.host.requests().is_empty());
    party.play(&["X1", "X2"]);
    assert_eq!(party.deck.order(), "X1 X2");
}

/// A server that would not take the credits it was given takes those of whoever it then names.
#[test]
fn a_guest_the_server_names_is_credited_whatever_it_refused_before() {
    let mut party = Party::alone();
    let finds = party.finds(1, 1);
    let d = party.change(1, 1, &finds[0]).expect("added");
    for _ in 0..2 {
        party.host.told(ToHost::No(app::No { ask: None, why: app::Why::NoOne }), party.rig.now);
    }
    party.pace_off();
    assert!(matches!(party.host.next(party.rig.now), Some(FromHost::Publish(it)) if it.view.picks.is_empty()));
    // Another's change comes from the server with its name.
    let finds = party.finds(2, 2);
    let pick = party.change(2, 2, &finds[0]).expect("added");
    assert_eq!(party.host.shown_picks(), [pick], "and the first's are still left out");
    // And so does a list of who is there.
    let people = Upto::new(vec![app::Person { participant: 1, name: Label::typed("Jo").unwrap(), here: true }]).unwrap();
    party.host.told(ToHost::People(app::People { run: RunId::from_bytes(ALONE), n: 1, people }), party.rig.now);
    assert_eq!(party.host.shown_picks(), [d, pick]);
}

/// The app's first turn may be number nought, and the device may have no randomness to give: no
/// song is ever shown as another.
#[test]
fn every_song_has_a_number_of_its_own() {
    let (asked, dry) = (std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)), std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0)));
    let (count, how) = (asked.clone(), dry.clone());
    let mut host = Host::new(move |bytes| {
        use std::sync::atomic::Ordering::Relaxed;
        // 1: it says that it could not. 2: it says that it could, and did nothing.
        match how.load(Relaxed) {
            0 => bytes.fill(count.fetch_add(1, Relaxed) as u8 + 1),
            1 => return false,
            _ => {}
        }
        true
    });
    host.connected(0);
    host.seated(Place::Mine, 0);
    let on = |turn: u64, id: &str| Queue { now: Some(Current { turn, song: track(id) }), ..Queue::default() };
    host.player(on(0, "A"), true, false, 0);
    host.measured(Measure { position_ms: 0, sounding: true, at: 0 }, 0);
    host.start(false, 0);
    let Some(FromHost::Prepare(it)) = host.next(0) else { panic!("prepare") };
    host.told(ToHost::Prepared(app::Prepared { ask: it.ask, draft: DraftId::from_bytes([1; 16]), mode: Mode::Playing, within_ms: 30_000 }), 0);
    let Some(FromHost::Start(it)) = host.next(0) else { panic!("start") };
    let first = it.view.now.expect("it plays").song;
    assert_ne!(first, SongId::from_bytes([0; 16]));
    host.told(ToHost::Started(app::Started {
        ask: it.ask, run: RunId::from_bytes(ALONE), proof: Proof::from_bytes([5; 32]), grant: 1, generation: 1,
        link: Link::parse(&format!("{ORIGIN}/jam/{}", "a1".repeat(24))).unwrap(), lasts_ms: LASTS_MS, quiet_ms: None,
    }), 0);
    let mut seen = vec![first];
    let mut now = 10_000;
    for (turn, how) in [(1, 1), (2, 2)] {
        dry.store(how, std::sync::atomic::Ordering::Relaxed);
        host.player(on(turn, "B"), true, false, now);
        // Until there is a number it is being changed, as a guest sees it, and no picture is made.
        assert_eq!(host.state(), app::Playing::Changing);
        let Some(FromHost::Publish(it)) = host.next(now) else { panic!("a state") };
        assert!(it.view.now.is_none() && it.view.state == app::Playing::Changing);
        dry.store(0, std::sync::atomic::Ordering::Relaxed);
        now += 5_000;
        host.measured(Measure { position_ms: 5_000, sounding: true, at: now }, now);
        let Some(FromHost::Publish(it)) = host.next(now) else { panic!("a state") };
        let song = it.view.now.expect("it plays").song;
        assert!(!seen.contains(&song) && song != SongId::from_bytes([0; 16]));
        seen.push(song);
        now += 5_000;
    }
}

/// The line went while the player was at a guest's change, and came back before that was done.
#[test]
fn what_is_said_on_a_new_line_is_first_that_the_jam_is_on_it() {
    let mut party = Party::alone();
    let finds = party.finds(1, 1);
    while party.host.next(party.rig.now).is_some() {}
    party.pace_off();
    let apply = Apply {
        run: RunId::from_bytes(ALONE), op: 1, grant: 1, generation: 1, participant: 1, name: Label::typed("Jo").unwrap(), mode: Mode::Playing, change: finds[0].clone(),
        revision: 1 << 30, clock: 0, since_ms: 1 << 40, within_ms: CHANGE_WITHIN_MS,
    };
    let todo = party.host.told(ToHost::Apply(apply), party.rig.now);
    assert!(matches!(todo[..], [Do::Queue { .. }]));
    party.host.disconnected(party.rig.now);
    party.host.connected(party.rig.now);
    party.perform(todo);
    let Some(FromHost::Attach(attach)) = party.host.next(party.rig.now) else { panic!("an attach before all else") };
    assert_eq!(attach.view.picks.len(), 1, "the change was made, and the state says so");
    party.rig.now += 3_000;
    assert!(party.host.next(party.rig.now).is_none());
}

/// Whatever ends a Jam ends one that is being begun, and the app is told that it was not.
#[test]
fn what_ends_a_start_is_said() {
    for (event, why) in [
        (Event::Pressed, app::Ending::Ended), (Event::SignedOut, app::Ending::SignedOut), (Event::Offline, app::Ending::Left), (Event::Car, app::Ending::Car),
        (Event::OtherDevice, app::Ending::OtherDevice), (Event::NotOffered, app::Ending::HostLost),
    ] {
        let mut party = Party::idle();
        assert!(party.host.happened(event, party.rig.now).is_empty(), "nothing was being begun");
        party.host.start(false, party.rig.now);
        let todo = party.host.happened(event, party.rig.now);
        assert!(matches!(todo[..], [Do::NotStarted(NotStarted::Over(it))] if it == why));
        assert!(!party.host.is_starting() && party.host.happened(event, party.rig.now).is_empty());
    }
}

/// Nothing that comes from outside is added to without end, whoever says it and however often.
#[test]
fn what_the_host_keeps_is_bounded() {
    let mut party = Party::alone();
    let finds = party.finds(1, 1);
    party.change(1, 1, &finds[0]).expect("added");
    let now = party.rig.now;
    for number in 2..2_000u64 {
        // Many at one moment, none of whom the server ever says is there.
        let search = app::Search { run: RunId::from_bytes(ALONE), query: number, generation: 1, participant: number, text: Query::typed("Title").unwrap(), within_ms: SEARCH_WITHIN_MS };
        let todo = party.host.told(ToHost::Search(search), now);
        if number % 2 == 0 {
            party.perform(todo);
        }
        let apply = Apply {
            run: RunId::from_bytes(ALONE), op: number, grant: 1, generation: 1, participant: number, name: Label::typed("Sam").unwrap(), mode: Mode::Playing,
            change: Change::Withdraw(app::Withdraw { pick: SongId::from_bytes([9; 16]) }), revision: 1 << 30, clock: 0, since_ms: 1 << 40, within_ms: CHANGE_WITHIN_MS,
        };
        party.host.told(ToHost::Apply(apply), now);
        // And a player that marks whatever it likes, twice.
        let mut queue = party.deck.facts();
        queue.ahead.extend([Ahead { mark: number << 20, id: "x".into(), queued: true, ..Ahead::default() }, Ahead { mark: number << 20, id: "y".into(), queued: true, ..Ahead::default() }]);
        party.host.player(queue, true, false, now);
    }
    let kept = party.host.kept();
    assert!(kept.iter().all(|(_, held, most)| held <= most), "{kept:?}");
    party.host.player(party.deck.facts(), true, false, now);
    assert_eq!(party.host.requests().first().and_then(|row| row.name.clone()).expect("the name of who waits").as_str(), "Sam");
}

/// Every number a clock, a player or a server may hand over.
#[test]
fn no_number_is_too_large_for_the_host() {
    for now in [0, 1, Time::MAX - 1, Time::MAX] {
        let mut party = Party::alone();
        let finds = party.finds(1, 1);
        for at in [now, 0, now] {
            let all = u64::MAX;
            let mut queue = party.deck.facts();
            queue.now.as_mut().unwrap().turn = now;
            queue.now.as_mut().unwrap().song.duration = u32::MAX;
            party.host.player(queue.clone(), true, false, at);
            party.host.measured(Measure { position_ms: all, sounding: true, at: 0 }, at);
            party.host.line_sent(at);
            let search = app::Search { run: RunId::from_bytes(ALONE), query: 9, generation: 1, participant: 1, text: Query::typed("Title").unwrap(), within_ms: all };
            party.host.told(ToHost::Search(search), at);
            party.host.found(9, 7, Some(vec![track("A")]), at);
            let apply = Apply {
                run: RunId::from_bytes(ALONE), op: all, grant: 1, generation: 1, participant: all, name: Label::typed("Sam").unwrap(), mode: Mode::Playing,
                change: finds[0].clone(), revision: all, clock: all, since_ms: all, within_ms: all,
            };
            party.host.told(ToHost::Apply(apply), at);
            party.host.replace_link(at);
            party.host.remove(all, at);
            let _ = (party.host.tick(at), party.host.due(at), party.host.left(at));
            for _ in 0..20 {
                let _ = party.host.next(at);
            }
            let mine = app::Mine { run: RunId::from_bytes(ALONE), grant: all, generation: 1, revision: all, people: Upto::none(), lasts_ms: all, quiet_ms: Some(all) };
            party.host.disconnected(at);
            party.host.connected(at);
            let Some(FromHost::Attach(attach)) = party.host.next(Time::MAX) else { continue };
            party.host.told(ToHost::Attached(app::Attached { ask: attach.ask, jam: mine }), at);
            party.host.carried(queue, true, at);
            for _ in 0..20 {
                let _ = party.host.next(Time::MAX);
            }
        }
    }
}

// ----- J6: a guest's Clear ------------------------------------------------------------------

pub(super) fn clear_at(revision: u64) -> impl FnOnce(u64, &Welcome) -> FromGuest {
    move |n, welcome| FromGuest::Steer(guest::Steer {
        n, run: welcome.run, generation: welcome.generation, revision, r#do: guest::Act::Clear(crate::nexus::jam::form::Nothing {}),
    })
}

/// What the guest saw last: the revision a Clear is said against.
pub(super) fn seen_revision(party: &mut Party, guest: &Guest) -> u64 {
    party.rig.views(guest.conn).pop().expect("a view").revision
}

/// Clear empties the whole queue ahead as it stood when the guest pressed; a song the host
/// queued after that, which the guest had not seen, stays.
#[test]
fn a_clear_empties_what_the_guest_saw_and_keeps_what_came_after() {
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let seen = seen_revision(&mut party, &sam);
    assert_eq!(party.deck.order(), "A B C");
    party.queue("D");
    assert_eq!(party.deck.order(), "A B D C");
    assert_eq!(party.ask(&mut sam, clear_at(seen)), Outcome::Cleared);
    assert_eq!(party.deck.order(), "A D");
}

/// A Clear meant for a queue the host has since replaced with another is refused, and clears
/// nothing of the new one: never "cleared" for nothing.
#[test]
fn a_clear_meant_for_a_replaced_queue_is_changed_and_clears_nothing() {
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let seen = seen_revision(&mut party, &sam);
    party.play(&["D", "E", "F"]);
    assert_eq!(party.deck.order(), "D E F");
    assert_eq!(party.ask(&mut sam, clear_at(seen)), Outcome::Changed);
    assert_eq!(party.deck.order(), "D E F");
    // Against what it now shows, it clears.
    let seen = shown_to(&mut party, &sam).revision;
    assert_eq!(party.ask(&mut sam, clear_at(seen)), Outcome::Cleared);
    assert_eq!(party.deck.order(), "D");
}

// ----- J6: the host's own rules for steering -------------------------------------------------

pub(super) fn steer(party: &mut Party, guest: &mut Guest, act: guest::Act) -> Outcome {
    let revision = party.rig.views(guest.conn).pop().map_or(0, |view| view.revision);
    party.ask(guest, move |n, welcome| FromGuest::Steer(guest::Steer { n, run: welcome.run, generation: welcome.generation, revision, r#do: act }))
}

/// The newest view a guest has: what it would press on. (Read afresh, as the page reads it.)
pub(super) fn shown_to(party: &mut Party, guest: &Guest) -> View {
    party.pass(1_100);
    let told = party.rig.say(guest.conn, FromGuest::Read(guest::Read { n: None }));
    told.into_iter().filter_map(|told| match told { ToGuest::View(view) => Some(view), _ => None }).next_back().expect("a view")
}

/// A guest's press as the server hands it to the host, held back from the host.
pub(super) fn pressed(party: &mut Party, guest: &mut Guest, revision: u64, act: guest::Act) -> Apply {
    party.rig.seen.clear();
    guest.n += 1;
    let (run, generation) = (guest.welcome.run, guest.welcome.generation);
    party.rig.say(guest.conn, FromGuest::Steer(guest::Steer { n: guest.n, run, generation, revision, r#do: act }));
    let mut applies = party.rig.applies();
    assert_eq!(applies.len(), 1, "the server let it through to the host");
    applies.remove(0)
}

/// A held press reaches the host now: what the host did with it at its player, and what it
/// answered the server for it (`Ok` once made, or why not).
pub(super) fn arrives(party: &mut Party, apply: Apply) -> (Vec<Do>, Option<Result<(), WhyNot>>) {
    let (op, from) = (apply.op, party.sent.len());
    let todo = party.host.told(ToHost::Apply(apply), party.rig.now);
    let did = todo.clone();
    party.perform(todo);
    party.settle();
    let answer = party.sent[from..].iter().find_map(|text| match FromHost::read(text.as_bytes()).expect("one the server reads") {
        FromHost::Applied(it) if it.op == op => Some(Ok(())),
        FromHost::Refused(it) if it.op == op => Some(Err(it.why)),
        _ => None,
    });
    (did, answer)
}

/// Two guests press Skip on the same song at once, both let through on the state they saw:
/// it is the host that skips it once and tells the second so.
#[test]
fn two_skips_of_one_song_skip_it_once() {
    let mut party = Party::playing();
    let (mut jo, sam) = (party.join("Jo"), party.join("Sam"));
    let view = shown_to(&mut party, &jo);
    let playing = view.now.expect("playing").song;
    let on = || guest::Act::Skip(crate::nexus::jam::app::OnSong { song: Some(playing) });
    let first = pressed(&mut party, &mut jo, view.revision, on());
    // Sam's, as the server sends it once it may: the same press on the same state. (The server
    // holds a second steer back while the first is out; this one is at the host already.)
    let name = Label::typed("Sam").expect("a name");
    let second = Apply { op: first.op + 1, participant: sam.welcome.participant, name, ..first.clone() };
    let (did, answer) = arrives(&mut party, first);
    assert!(matches!(&did[..], [Do::Steer { steering: Steering::Skip, .. }]), "a skip at the player");
    assert_eq!(answer, Some(Ok(())));
    // (The same player goes on: no new seat, so the grant both were let through under holds.)
    party.changed();
    assert_eq!(party.deck.order(), "B C");
    let (did, answer) = arrives(&mut party, second);
    assert!(did.is_empty(), "the song it named is gone: nothing more at the player");
    assert_eq!(answer, Some(Err(WhyNot::Already)));
    assert_eq!(party.deck.order(), "B C");
}

/// A guest moves and removes songs by their handles, whoever's they are; the host's own are
/// shown with no name, and a request taken out by another guest is gone from its owner's five.
#[test]
fn songs_are_steered_by_their_handles() {
    let mut party = Party::playing();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    party.add(&mut jo, "D");
    let view = shown_to(&mut party, &sam);
    let titles: Vec<_> = view.queue.iter().map(|entry| (entry.title.as_str().trim_start_matches("Title ").to_owned(), entry.name.as_ref().map(|name| name.as_str().to_owned()))).collect();
    assert_eq!(titles, [("B".into(), None), ("D".into(), Some("Jo".into())), ("C".into(), None)]);
    let handle = |view: &View, title: &str| view.queue.iter().find(|entry| entry.title == shown(&format!("Title {title}"))).expect("shown").entry;
    let (b, d, c) = (handle(&view, "B"), handle(&view, "D"), handle(&view, "C"));
    use crate::nexus::jam::app::{MoveTo, OnEntry};
    assert_eq!(steer(&mut party, &mut sam, guest::Act::Move(MoveTo { entry: c, after: None })), Outcome::Moved);
    assert_eq!(party.deck.order(), "A C B D");
    assert_eq!(steer(&mut party, &mut sam, guest::Act::Remove(OnEntry { entry: d })), Outcome::Removed);
    assert_eq!(party.deck.order(), "A C B");
    let view = shown_to(&mut party, &jo);
    assert!(view.queue.iter().chain(view.later.iter()).all(|entry| entry.by.is_none()), "Jo has nothing waiting");
    // A handle once shown stays its entry's, wherever it went.
    assert_eq!(handle(&view, "B"), b);
    assert_eq!(steer(&mut party, &mut sam, guest::Act::Remove(OnEntry { entry: d })), Outcome::Gone);
}

/// "Guests can steer" switched off while a press is on its way: the host, which has the
/// setting as it is now, refuses it; and what is sent after is refused, while adding goes on.
#[test]
fn steering_switched_off_is_refused_at_the_player() {
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let view = shown_to(&mut party, &sam);
    let playing = view.now.expect("playing").song;
    let pause = || guest::Act::Pause(crate::nexus::jam::app::OnSong { song: Some(playing) });
    let held = pressed(&mut party, &mut sam, view.revision, pause());
    let todo = party.host.let_steer(false, party.rig.now);
    party.perform(todo);
    party.rig.seen.clear();
    let (did, answer) = arrives(&mut party, held);
    assert!(did.is_empty(), "nothing is done at the player");
    assert_eq!(answer, Some(Err(WhyNot::NotAllowed)));
    assert_eq!(outcomes(&told(&party.rig.seen, sam.conn)).last(), Some(&Outcome::NotAllowed), "and the guest is told");
    party.settle();
    assert_eq!(steer(&mut party, &mut sam, pause()), Outcome::NotAllowed);
    assert_eq!(party.add(&mut sam, "D"), Outcome::Added);
}

// ----- J6: the lead's rulings of 16 Dec, at the PC ---------------------------------------------

/// A steer said against this state of what the guest was shown.
pub(super) fn steer_on(party: &mut Party, guest: &mut Guest, revision: u64, act: guest::Act) -> Outcome {
    party.ask(guest, move |n, welcome| FromGuest::Steer(guest::Steer { n, run: welcome.run, generation: welcome.generation, revision, r#do: act }))
}

/// The handle a guest knows an entry by, in the stretch shown or after it.
pub(super) fn entry_of(view: &View, title: &str) -> SongId {
    view.queue.iter().chain(view.later.iter()).find(|entry| entry.title == shown(&format!("Title {title}"))).expect("shown").entry
}

fn titles(entries: &[guest::Entry]) -> Vec<(String, Option<u64>)> {
    entries.iter().map(|entry| (entry.title.as_str().trim_start_matches("Title ").to_owned(), entry.by)).collect()
}

use crate::nexus::jam::app::{MoveTo, OnEntry, OnSong, SeekTo, Switch};

/// While nothing plays the requests are the queue the guests see, in order and each by its
/// pick, and the host's paused queue has no part in it. Jump on one begins that one, as the
/// host's own "Play first request" would, with the others after it.
#[test]
fn while_nothing_plays_the_requests_are_the_queue_and_jump_begins_one() {
    let mut party = Party::idle();
    party.deck.entries = vec![track("Paused"), track("Paused Two")];
    let todo = party.host.player(party.deck.facts(), false, false, party.rig.now);
    party.perform(todo);
    party.start();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    for id in ["D", "E", "F"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    let view = shown_to(&mut party, &sam);
    let by = Some(jo.welcome.participant);
    assert_eq!((view.state, view.now.is_none(), view.more, view.later.len()), (State::Waiting, true, 0, 0));
    assert_eq!(titles(&view.queue), [("D".into(), by), ("E".into(), by), ("F".into(), by)]);
    let e = entry_of(&view, "E");
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Jump(OnEntry { entry: e })), Outcome::Done);
    assert_eq!(party.deck.order(), "E D F");
    assert_eq!(party.board(&sam), "E(Jo): D(Jo) F(Jo)");
    assert_eq!(shown_to(&mut party, &sam).now.expect("playing").song, e, "a request plays by its pick");
}

/// While nothing plays, Play begins what waits from the first; with nothing waiting it is done
/// and nothing begins, and so is Pause.
#[test]
fn while_nothing_plays_play_begins_what_waits() {
    let mut party = Party::new();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    let view = shown_to(&mut party, &sam);
    for act in [guest::Act::Play(OnSong { song: None }), guest::Act::Pause(OnSong { song: None })] {
        assert_eq!(steer_on(&mut party, &mut sam, view.revision, act), Outcome::Done);
        assert_eq!(party.deck.order(), "", "nothing to begin");
    }
    for id in ["D", "E"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    let view = shown_to(&mut party, &sam);
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Pause(OnSong { song: None })), Outcome::Done);
    assert_eq!(party.deck.order(), "");
    let view = shown_to(&mut party, &sam);
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Play(OnSong { song: None })), Outcome::Done);
    assert_eq!(party.deck.order(), "D E");
    assert_eq!(party.board(&sam), "D(Jo): E(Jo)");
}

/// While nothing plays, what waits is moved, taken out and cleared by the guests; a clear takes
/// what was shown when it was pressed and keeps what came after; Skip and Back are `already`,
/// at the server and at the PC.
#[test]
fn while_nothing_plays_what_waits_is_steered() {
    let mut party = Party::new();
    let (mut jo, mut sam, mut lee) = (party.join("Jo"), party.join("Sam"), party.join("Lee"));
    for id in ["D", "E", "F"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    let view = shown_to(&mut party, &sam);
    let (d, e, f) = (entry_of(&view, "D"), entry_of(&view, "E"), entry_of(&view, "F"));
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Move(MoveTo { entry: f, after: None })), Outcome::Moved);
    assert_eq!(party.board(&sam), "Waiting: F(Jo) D(Jo) E(Jo)");
    let view = shown_to(&mut party, &sam);
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Move(MoveTo { entry: d, after: Some(e) })), Outcome::Moved);
    assert_eq!(party.board(&sam), "Waiting: F(Jo) E(Jo) D(Jo)");
    let view = shown_to(&mut party, &sam);
    assert_eq!(steer_on(&mut party, &mut sam, view.revision, guest::Act::Remove(OnEntry { entry: e })), Outcome::Removed);
    assert_eq!(party.board(&sam), "Waiting: F(Jo) D(Jo)");
    assert_eq!(party.take_back(&mut jo, e), Outcome::Gone, "Jo's is gone from the five");
    // Skip and Back name no song while nothing plays: the server says so, and so would the PC.
    let view = shown_to(&mut party, &sam);
    for act in [guest::Act::Skip(OnSong { song: None }), guest::Act::Back(OnSong { song: None })] {
        assert_eq!(steer_on(&mut party, &mut sam, view.revision, act), Outcome::Already);
    }
    for change in [Change::Skip(OnSong { song: None }), Change::Back(OnSong { song: None })] {
        // (A pause the server lets through, said to the PC as this.)
        let view = shown_to(&mut party, &sam);
        let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Pause(OnSong { song: None }));
        let (did, answer) = arrives(&mut party, Apply { change, ..held });
        assert!(did.is_empty());
        assert_eq!(answer, Some(Err(WhyNot::Already)));
    }
    // A clear takes what Sam saw, and keeps what Lee asked for after.
    let seen = shown_to(&mut party, &sam).revision;
    assert_eq!(party.add(&mut lee, "G"), Outcome::Added);
    assert_eq!(party.ask(&mut sam, clear_at(seen)), Outcome::Cleared);
    assert_eq!(party.board(&sam), "Waiting: G(Lee)");
    assert_eq!(party.deck.order(), "", "and nothing began");
}

/// A steer is for the state it was pressed on: none newer than the host has sent, and none
/// from before the queue was replaced, is made at the PC, whatever the server let through.
#[test]
fn a_steer_is_made_only_on_the_queue_it_was_pressed_on() {
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let shuffle = || guest::Act::Shuffle(Switch { on: true });
    let view = shown_to(&mut party, &sam);
    let held = pressed(&mut party, &mut sam, view.revision, shuffle());
    let (did, answer) = arrives(&mut party, Apply { revision: held.revision + 1_000, ..held.clone() });
    assert!(did.is_empty());
    assert_eq!(answer, Some(Err(WhyNot::Changed)));
    // Pressed on the queue before the host chose another.
    let seen = shown_to(&mut party, &sam).revision;
    party.play(&["D", "E", "F"]);
    assert_eq!(steer_on(&mut party, &mut sam, seen, shuffle()), Outcome::Changed);
    assert_eq!(steer_on(&mut party, &mut sam, seen, guest::Act::Repeat(crate::nexus::jam::app::RepeatTo { mode: app::Repeat::All })), Outcome::Changed);
    let now = shown_to(&mut party, &sam).revision;
    assert_eq!(steer_on(&mut party, &mut sam, now, shuffle()), Outcome::Done);
}

/// `by` names whose request an entry is exactly while it waits: once the host has moved it out
/// of what is queued, or once it has played and comes round again, it is the host's.
#[test]
fn a_request_is_named_only_while_it_waits() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    assert_eq!(party.deck.order(), "A B D C");
    let d = party.pick(&jo, "D");
    // The host drags it past the album's next song, out of what was queued.
    let at = party.deck.entries.iter().position(|song| song.id == "id-D").unwrap();
    let song = party.deck.entries.remove(at);
    party.deck.entries.push(Track { queued: false, ..song });
    party.changed();
    assert_eq!(party.deck.order(), "A B C D");
    let view = shown_to(&mut party, &jo);
    assert_eq!(titles(&view.queue), [("B".into(), None), ("C".into(), None), ("D".into(), None)]);
    assert_eq!(party.board(&jo), "A: ");
    assert_eq!(party.take_back(&mut jo, d), Outcome::Gone);

    // Played, and then put ahead again by the host: the host's.
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    party.next();
    party.next();
    assert_eq!(party.board(&jo), "D(Jo): ");
    party.next();
    let at = party.deck.entries.iter().position(|song| song.id == "id-D").unwrap();
    let song = party.deck.entries.remove(at);
    party.deck.at -= 1;
    party.deck.entries.insert(party.deck.at + 1, Track { queued: true, ..song });
    party.changed();
    assert_eq!(party.deck.order(), "C D");
    let view = shown_to(&mut party, &jo);
    assert_eq!(titles(&view.queue), [("D".into(), None)]);
    assert_eq!(party.board(&jo), "C: ");
}

/// A station has no queue to put a song first in, at the PC as at the server.
#[test]
fn a_station_has_nothing_to_play_next_at_the_pc_either() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    party.put(vec![Track { radio_url: "https://radio.example.org/live".into(), ..track("Station") }]);
    let handle = party.handle(&mut jo, "D");
    assert_eq!(party.ask(&mut jo, |n, it| FromGuest::Add(guest::Add { n, run: it.run, generation: it.generation, handle, next: true })), Outcome::Radio);
    // One the server let through to the end, said at the PC to play next.
    let handle = party.handle(&mut jo, "D");
    party.rig.seen.clear();
    jo.n += 1;
    party.rig.say(jo.conn, FromGuest::Add(guest::Add { n: jo.n, run: jo.welcome.run, generation: jo.welcome.generation, handle, next: false }));
    let mut held = party.rig.applies().remove(0);
    if let Change::Add(add) = &mut held.change {
        add.next = true;
    }
    let (did, answer) = arrives(&mut party, held);
    assert!(did.is_empty());
    assert_eq!(answer, Some(Err(WhyNot::Radio)));
    assert_eq!(party.board(&jo), "Radio: ");
}

/// A song of the host's keeps its handle as it begins: a Remove that lost the race to it is
/// answered `playing`, not `gone`.
#[test]
fn a_host_song_keeps_its_handle_as_it_begins() {
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let view = shown_to(&mut party, &sam);
    let b = entry_of(&view, "B");
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Remove(OnEntry { entry: b }));
    // B begins before the press is at the PC (the same player: the grant holds).
    party.deck.turn_to(party.deck.at + 1);
    party.changed();
    let (did, answer) = arrives(&mut party, held);
    assert!(did.is_empty());
    assert_eq!(answer, Some(Err(WhyNot::Playing)));
    assert_eq!(party.deck.order(), "B C");
    assert_eq!(shown_to(&mut party, &sam).now.expect("playing").song, b);
}

/// A seek past the end goes through the server, which cannot know the song's length for sure;
/// the PC ends it at the end, and it is done.
#[test]
fn a_seek_past_the_end_is_ended_at_the_end_by_the_pc() {
    let mut party = Party::playing();
    let mut sam = party.join("Sam");
    let view = shown_to(&mut party, &sam);
    let playing = view.now.expect("playing").song;
    let held = pressed(&mut party, &mut sam, view.revision, guest::Act::Seek(SeekTo { song: playing, to_ms: 10_000_000 }));
    assert!(matches!(&held.change, Change::Seek(seek) if seek.to_ms == 10_000_000), "sent on as it was said");
    let (did, answer) = arrives(&mut party, held);
    assert!(matches!(&did[..], [Do::Steer { steering: Steering::Seek { to_ms: 200_000 }, .. }]), "at the end of a song of 200 s");
    assert_eq!(answer, Some(Ok(())));
}

/// "Guests can steer" switched off before the app has begun an add to play next: it is not
/// made, and the guest is told `not_allowed`. An add to the end goes on.
#[test]
fn steering_switched_off_takes_back_an_unbegun_add_to_play_next() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    let handle = party.handle(&mut jo, "D");
    party.rig.seen.clear();
    jo.n += 1;
    party.rig.say(jo.conn, FromGuest::Add(guest::Add { n: jo.n, run: jo.welcome.run, generation: jo.welcome.generation, handle, next: true }));
    let held = party.rig.applies().remove(0);
    let (op, from) = (held.op, party.sent.len());
    let todo = party.host.told(ToHost::Apply(held), party.rig.now);
    assert!(matches!(&todo[..], [Do::Queue { next: true, .. }]));
    let off = party.host.let_steer(false, party.rig.now);
    party.perform(off);
    // The app comes to it now.
    party.perform(todo);
    party.settle();
    assert_eq!(party.deck.order(), "A B C");
    let answers: Vec<_> = party.sent[from..].iter().filter_map(|text| match FromHost::read(text.as_bytes()).unwrap() {
        FromHost::Refused(it) if it.op == op => Some(Err(it.why)),
        FromHost::Applied(it) if it.op == op => Some(Ok(())),
        _ => None,
    }).collect();
    assert_eq!(answers, [Err(WhyNot::NotAllowed)]);
    assert_eq!(outcomes(&told(&party.rig.seen, jo.conn)).last(), Some(&Outcome::NotAllowed));
    assert!(party.host.requests().is_empty());
    assert_eq!(party.add(&mut jo, "E"), Outcome::Added);
}

/// Five of a guest's wait at most, counted in the stretch shown and after it together; the
/// host's own songs in the stretch are nobody's five.
#[test]
fn five_waiting_are_counted_in_the_stretch_and_after_it() {
    let mut party = Party::idle();
    party.play(&["A"]);
    party.start();
    let (mut jo, mut sam) = (party.join("Jo"), party.join("Sam"));
    assert_eq!(jo.welcome.picks_max, MEMBER_PICKS as u64);
    for id in ["D", "E"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    // The host queues more than the stretch holds after them.
    party.deck.queue_up((0..QUEUE_SHOWN).map(|number| track(&format!("Host {number}"))).collect());
    party.changed();
    for id in ["F", "G", "H"] {
        assert_eq!(party.add(&mut jo, id), Outcome::Added);
    }
    let view = shown_to(&mut party, &jo);
    let by = Some(jo.welcome.participant);
    let (shown, later): (Vec<_>, Vec<_>) = (titles(&view.queue), titles(&view.later));
    assert_eq!(shown.iter().filter(|(_, who)| *who == by).count(), 2);
    assert_eq!(shown.iter().filter(|(_, who)| who.is_none()).count(), QUEUE_SHOWN - 2);
    assert_eq!(later, [("F".into(), by), ("G".into(), by), ("H".into(), by)]);
    assert_eq!(party.add(&mut jo, "X1"), Outcome::FiveWaiting);
    assert_eq!(party.add(&mut sam, "X1"), Outcome::Added);
}

/// Clear takes the whole queue as it stood at the state pressed on, shown or past the stretch;
/// a song the host queued after, past the stretch too, stays.
#[test]
fn a_clear_takes_what_stood_past_the_stretch_and_keeps_what_came_after() {
    let mut party = Party::playing();
    party.deck.queue_up((0..QUEUE_SHOWN + 5).map(|number| track(&format!("Host {number}"))).collect());
    party.changed();
    let mut sam = party.join("Sam");
    let view = shown_to(&mut party, &sam);
    assert_eq!((view.queue.len(), view.more), (QUEUE_SHOWN, 7));
    party.queue("D");
    assert!(party.deck.order().ends_with("Host 104 D C"));
    assert_eq!(party.ask(&mut sam, clear_at(view.revision)), Outcome::Cleared);
    assert_eq!(party.deck.order(), "A D");
}

/// What guests see of the host's own songs carries no name and no mark at all, playing or
/// ahead: no "Host", no "Picked by" (the owner, 21 Dec: no host label on the host's own picks).
/// Only a guest's request carries whose it is.
#[test]
fn the_host_s_own_songs_carry_no_name_for_the_guests() {
    let mut party = Party::playing();
    let mut jo = party.join("Jo");
    assert_eq!(party.add(&mut jo, "D"), Outcome::Added);
    let view = shown_to(&mut party, &jo);
    let now = view.now.as_ref().expect("the host's song plays");
    assert_eq!((now.title.as_str(), now.by, now.name.as_ref()), ("Title A", None, None));
    let ahead: Vec<_> = view.queue.iter().chain(view.later.iter())
        .map(|entry| (entry.title.as_str().trim_start_matches("Title ").to_owned(), entry.by, entry.name.as_ref().map(|name| name.as_str().to_owned())))
        .collect();
    let jo_s = (Some(jo.welcome.participant), Some("Jo".to_owned()));
    assert!(ahead.iter().any(|(title, by, name)| title == "D" && (*by, name.clone()) == jo_s), "{ahead:?}");
    let host_s: Vec<_> = ahead.iter().filter(|(title, ..)| title != "D").collect();
    assert!(!host_s.is_empty() && host_s.iter().all(|(_, by, name)| by.is_none() && name.is_none()), "{ahead:?}");
}
