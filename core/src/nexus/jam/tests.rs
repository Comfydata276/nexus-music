//! The deciding code of a Jam, on a held clock and counted random bytes.

mod forms;
mod guests;
mod history;
mod host;
mod joined;
mod limits;
mod panel;
mod player;
mod runs;
mod steered_edges;
mod steering;
mod steering_off;

use super::app::{self, Apply, Change, FromHost, HostView, Mode, Pick, Playing, Song, ToHost, Unsent, WhyNot};
use super::form::Upto;
use super::guest::{self, Closing, FromGuest, Outcome, State, ToGuest, View, Welcome};
use super::hall::{ConnId, Effect, Hall, Reach, Who};
use super::history::Entry;
use super::ids::{DraftId, Handle, Link, Pixels, Proof, RunId, SongId};
use super::limits::*;
use super::seat::{Fact, Seat};
use super::text::{Label, Query, Shown, Typed};
use super::Time;
use crate::nexus::account::{AccountId, DeviceId, SessionId};
use crate::nexus::line::{Act, PlaceId};

const ORIGIN: &str = "https://jams.example.org";

/// Random bytes that do not repeat in a test, and frames a test says are still unsent.
#[derive(Default)]
struct World {
    drawn: u64,
    dry: bool,
    unsent: Vec<Unsent>,
}

impl Reach for World {
    fn random(&mut self, bytes: &mut [u8]) -> bool {
        self.drawn += 1;
        bytes.iter_mut().zip(self.drawn.to_le_bytes().iter().cycle()).for_each(|(byte, drawn)| *byte = *drawn);
        !self.dry
    }

    fn take_back(&mut self, _: AccountId, _: PlaceId, what: Unsent) -> bool {
        let before = self.unsent.len();
        self.unsent.retain(|unsent| *unsent != what);
        self.unsent.len() < before
    }
}

/// A host that says what a real one would, and the guests it lets in.
struct Rig {
    hall: Hall,
    world: World,
    now: Time,
    who: Who,
    run: RunId,
    proof: Proof,
    link: Link,
    view: HostView,
    grant: u64,
    next_conn: u64,
    /// Every effect since it was last looked at.
    seen: Vec<Effect>,
    /// Everything there was to write in a history.
    kept: Vec<Entry>,
    /// What Start says of one.
    record: Option<u64>,
}

fn shown(text: &str) -> Shown {
    Shown::new(text)
}

fn song(number: u8) -> SongId {
    SongId::from_bytes([number; 16])
}

fn handle(number: u8) -> Handle {
    Handle::from_bytes([number; 16])
}

fn place(number: u8) -> PlaceId {
    PlaceId::from_bytes([number; 16])
}

fn seat(device: u64, act: u64, sounding: bool) -> Seat {
    Seat { device: DeviceId::new(device).unwrap(), act: Act::new(act).unwrap(), away: false, sounding, car: false, quiet_since: None }
}

fn waiting_view() -> HostView {
    HostView {
        revision: 1, clock: 1_000, library: 1, search: true, state: Playing::Waiting, now: None, picks: Upto::none(),
        queue: Upto::none(), more: 0, shuffle: false, repeat: app::Repeat::Off, steer: true,
    }
}

fn playing(number: u8) -> Option<app::Now> {
    Some(app::Now { song: song(number), title: shown("A song"), artist: shown("A band"), duration_ms: 200_000, position_ms: 1_000, age_ms: 5, sounding: true, by: None })
}

fn who(account: u64) -> Who {
    Who { account: AccountId::new(account).unwrap(), device: DeviceId::new(1).unwrap(), session: SessionId::new(1).unwrap(), place: place(1), judged: true, seat: None }
}

impl Rig {
    /// A Jam started in silence.
    fn new() -> Self {
        Self::starting(who(1), waiting_view())
    }

    fn starting(who: Who, view: HostView) -> Self {
        Self::begun(who, view, None)
    }

    fn begun(who: Who, view: HostView, record: Option<u64>) -> Self {
        let mut rig = Self {
            hall: Hall::new(ORIGIN).unwrap(), world: World::default(), now: 1_000_000, who,
            run: RunId::from_bytes([0; 16]), proof: Proof::from_bytes([0; 32]), link: Link::parse(&format!("{ORIGIN}/jam/{}", "0".repeat(48))).unwrap(),
            view, grant: 1, next_conn: 0, seen: Vec::new(), kept: Vec::new(), record,
        };
        let started = rig.start(who, rig.view.clone()).expect("started");
        (rig.run, rig.proof, rig.link, rig.grant) = (started.run, started.proof, started.link, started.grant);
        rig.seen.clear();
        rig
    }

    fn start(&mut self, who: Who, view: HostView) -> Result<app::Started, app::Why> {
        match self.ask(who, FromHost::Prepare(app::Ask { ask: 1 })) {
            ToHost::Prepared(prepared) => match self.ask(who, FromHost::Start(app::Start { ask: 2, draft: prepared.draft, view, record: self.record })) {
                ToHost::Started(started) => Ok(started),
                ToHost::No(no) => Err(no.why),
                other => panic!("an answer to start, not {other:?}"),
            },
            ToHost::No(no) => Err(no.why),
            other => panic!("an answer to prepare, not {other:?}"),
        }
    }

    fn saw(&mut self, effects: Vec<Effect>) {
        self.kept.extend(effects.iter().filter_map(|effect| if let Effect::Keep { entry, .. } = effect { Some(entry.clone()) } else { None }));
        self.seen.extend(effects);
    }

    /// Say something, and take the one answer it gets.
    fn ask(&mut self, who: Who, said: FromHost) -> ToHost {
        let effects = self.hall.host(who, said, self.now, &mut self.world);
        let answer = effects.iter().filter_map(|effect| match effect {
            Effect::Host { say, .. } if say.unsent().is_none() && !matches!(say, ToHost::Show(_)) => Some(say.clone()),
            _ => None,
        }).next().expect("an answer");
        self.saw(effects);
        answer
    }

    fn host(&mut self, said: FromHost) {
        let effects = self.hall.host(self.who, said, self.now, &mut self.world);
        self.saw(effects);
    }

    fn publish(&mut self, change: impl FnOnce(&mut HostView)) {
        self.view.revision += 1;
        self.view.clock = self.now;
        change(&mut self.view);
        let view = self.view.clone();
        self.host(FromHost::Publish(app::Publish { run: self.run, grant: self.grant, view }));
    }

    fn fact(&mut self, fact: Fact) {
        if let Fact::Seat(seat) = fact {
            self.who.seat = seat;
        }
        let effects = self.hall.happened(self.who.account, fact, self.now, &mut self.world);
        for effect in &effects {
            if let Effect::Host { say: ToHost::Show(show), .. } = effect {
                self.grant = show.grant;
            }
        }
        self.saw(effects);
    }

    /// Time passes, with each deadline met as it comes and the host pulsing, or not.
    fn pass(&mut self, ms: Time, pulsing: bool) {
        let until = self.now + ms;
        let mut pulse = self.now + PULSE_MS;
        loop {
            let due = self.hall.due(self.now).unwrap_or(Time::MAX).max(self.now);
            let next = if pulsing { due.min(pulse) } else { due };
            if next > until {
                break;
            }
            self.now = next;
            if pulsing && next == pulse {
                pulse += PULSE_MS;
                self.pulse();
            } else {
                let effects = self.hall.tick(self.now, &mut self.world);
                self.saw(effects);
            }
        }
        self.now = until;
    }

    fn pulse(&mut self) {
        self.host(FromHost::Pulse(app::Pulse { run: self.run, grant: self.grant, revision: self.view.revision, clock: self.now }));
    }

    fn open(&mut self) -> Result<ConnId, guest::Why> {
        self.next_conn += 1;
        let conn = ConnId(self.next_conn);
        let invitation = self.link.invitation();
        let effects = self.hall.open(conn, &invitation, self.now)?;
        self.saw(effects);
        Ok(conn)
    }

    fn say(&mut self, conn: ConnId, said: FromGuest) -> Vec<ToGuest> {
        let effects = self.hall.guest(conn, said, self.now, &mut self.world);
        let told = told(&effects, conn);
        self.saw(effects);
        told
    }

    fn try_join(&mut self, name: &str) -> Result<Guest, guest::Why> {
        let conn = self.open()?;
        let told = self.say(conn, FromGuest::Join(guest::Join { name: Typed::new(name), terms: guest::TERMS }));
        match &told[0] {
            ToGuest::Welcome(welcome) => Ok(Guest { conn, welcome: welcome.clone(), n: 0, search: 0 }),
            ToGuest::No(no) => {
                self.hall.gone(conn, self.now, &mut self.world);
                Err(no.why)
            }
            other => panic!("an answer to join, not {other:?}"),
        }
    }

    fn join(&mut self, name: &str) -> Guest {
        self.try_join(name).expect("joined")
    }

    /// Search, and have the host answer with these handles. It takes a moment, as all that a
    /// person does: the host is asked only so much in a second.
    fn found(&mut self, guest: &mut Guest, handles: &[u8]) -> Vec<ToGuest> {
        self.now += 400;
        let query = self.search(guest, "anything").expect("a search at the host");
        let found = Upto::new(handles.iter().map(|number| Song { handle: handle(*number), title: shown("Found"), artist: shown("Band") }).collect());
        let library = self.view.library;
        let effects = self.hall.host(self.who, FromHost::Matches(app::Matches { run: self.run, query, library, found }), self.now, &mut self.world);
        let told = told(&effects, guest.conn);
        self.saw(effects);
        told
    }

    fn search(&mut self, guest: &mut Guest, text: &str) -> Option<u64> {
        guest.search += 1;
        let before = self.seen.len();
        self.say(guest.conn, FromGuest::Search(guest::Ask { n: guest.search, text: Typed::new(text) }));
        self.seen[before..].iter().find_map(|effect| match effect {
            Effect::Host { say: ToHost::Search(search), .. } => Some(search.query),
            _ => None,
        })
    }

    fn add(&mut self, guest: &mut Guest, number: u8) -> Vec<ToGuest> {
        guest.n += 1;
        let (run, generation) = (guest.welcome.run, guest.welcome.generation);
        self.say(guest.conn, FromGuest::Add(guest::Add { n: guest.n, run, generation, handle: handle(number), next: false }))
    }

    fn withdraw(&mut self, guest: &mut Guest, pick: SongId) -> Vec<ToGuest> {
        guest.n += 1;
        let (run, generation) = (guest.welcome.run, guest.welcome.generation);
        self.say(guest.conn, FromGuest::Withdraw(guest::TakeBack { n: guest.n, run, generation, pick }))
    }

    /// Every change sent to the host and not looked at yet.
    fn applies(&mut self) -> Vec<Apply> {
        let applies = self.seen.iter().filter_map(|effect| match effect {
            Effect::Host { say: ToHost::Apply(apply), .. } => Some(apply.clone()),
            _ => None,
        }).collect();
        self.seen.clear();
        applies
    }

    /// The host does as it was asked, at its player, and says so.
    fn do_it(&mut self, apply: &Apply) {
        let pick = match &apply.change {
            Change::Add(add) => {
                let pick = SongId::from_bytes([add.handle.to_hex().as_bytes()[0]; 16].map(|byte| byte ^ apply.op as u8));
                let mut picks = self.view.picks.to_vec();
                picks.push(Pick { pick, by: apply.participant, title: shown("Found"), artist: shown("Band") });
                self.view.picks = Upto::new(picks).unwrap();
                Some(pick)
            }
            Change::Withdraw(gone) => {
                self.view.picks = Upto::new(self.view.picks.iter().filter(|pick| pick.pick != gone.pick).cloned().collect()).unwrap();
                Some(gone.pick)
            }
            // A guest's steering: done, and nothing of it shown here but a new state.
            _ => None,
        };
        self.view.revision += 1;
        self.view.clock = self.now;
        let view = self.view.clone();
        self.host(FromHost::Applied(app::Applied { run: self.run, op: apply.op, pick, view }));
    }

    /// One song from search to list.
    fn pick(&mut self, guest: &mut Guest, number: u8) -> SongId {
        self.found(guest, &[number]);
        self.now += 400;
        assert!(matches!(self.add(guest, number)[0], ToGuest::Pending(_)));
        let applies = self.applies();
        self.do_it(applies.last().expect("sent to the host"));
        self.view.picks.last().unwrap().pick
    }

    fn views(&mut self, conn: ConnId) -> Vec<View> {
        let views = told(&self.seen, conn).into_iter().filter_map(|told| match told {
            ToGuest::View(view) => Some(view),
            _ => None,
        }).collect();
        self.seen.clear();
        views
    }

    fn closes(&self) -> Vec<(ConnId, Closing)> {
        self.seen.iter().filter_map(|effect| match effect {
            Effect::Close { conn, why } => Some((*conn, *why)),
            _ => None,
        }).collect()
    }

    fn over(&self) -> Option<app::Ending> {
        self.seen.iter().find_map(|effect| match effect {
            Effect::Host { say: ToHost::Over(over), .. } => Some(over.why),
            _ => None,
        })
    }

    fn live(&self) -> bool {
        self.hall.watches(self.who.account)
    }
}

struct Guest {
    conn: ConnId,
    welcome: Welcome,
    n: u64,
    search: u64,
}

fn told(effects: &[Effect], conn: ConnId) -> Vec<ToGuest> {
    effects.iter().filter_map(|effect| match effect {
        Effect::Guests { to, say } if to.contains(&conn) => Some(say.clone()),
        _ => None,
    }).collect()
}

fn outcomes(told: &[ToGuest]) -> Vec<Outcome> {
    told.iter().filter_map(|told| match told {
        ToGuest::Result(result) => Some(result.outcome),
        _ => None,
    }).collect()
}
