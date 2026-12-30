//! Every Jam on a server, and who may start, join and manage one. Each thing that happens
//! goes in by one method, and what to do about it comes out as [`Effect`]s, in order. The
//! caller runs one at a time.

use super::app::{self, Ending, FromHost, Mode, Playing, ToHost, Unsent, Why};
use super::guest::{self, Closing, FromGuest, ToGuest};
use super::history::{Entry, Gone, History};
use super::ids::{Digest, DraftId, Invitation, JamId, Link, Proof, RunId};
use super::life::Life;
use super::limits::*;
use super::room::{Asked, Room, Turn};
use super::seat::{Fact, Grant, Seat};
use super::text::Label;
use super::Time;
use crate::nexus::account::{AccountId, DeviceId, SessionId};
use crate::nexus::line::PlaceId;
use std::collections::{BTreeMap, HashMap};

/// What is asked of the caller in the middle of a turn.
pub trait Reach {
    /// Fill `bytes` from the system's random source. False: there is none, and nothing that
    /// needed it is made.
    fn random(&mut self, bytes: &mut [u8]) -> bool;
    /// Take back a frame still waiting for that line. True: it was there, and will never be
    /// written.
    fn take_back(&mut self, account: AccountId, place: PlaceId, what: Unsent) -> bool;
}

/// One guest connection, numbered by the caller and never twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnId(pub u64);

/// The line a host's word came on, as the server's own registry knows it.
#[derive(Debug, Clone, Copy)]
pub struct Who {
    pub account: AccountId,
    pub device: DeviceId,
    pub session: SessionId,
    pub place: PlaceId,
    /// It asked for the judge's words, and has had its first.
    pub judged: bool,
    pub seat: Option<Seat>,
}

/// What is to be done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Host { account: AccountId, place: PlaceId, say: ToHost },
    /// One body for each of these. A view takes the place of any not yet written.
    Guests { to: Vec<ConnId>, say: ToGuest },
    /// Forget what waits for it, say why if that can be said at once, and close it.
    Close { conn: ConnId, why: Closing },
    /// Write this in the account's history, after all that came before it. Nothing waits for it;
    /// what becomes of it is said by [`Hall::unwritten`] if it could not be.
    Keep { account: AccountId, jam: JamId, entry: Entry },
}

/// The counts over all Jams. None of them is of the host's own management.
pub(super) struct Counters {
    /// Pages and sockets asked for by a link that is a Jam's, and by one that is nobody's: a
    /// flood of made-up links spends only the second.
    attempts: Window,
    strangers: Window,
    joins: Window,
    pub(super) changes: Window,
    pub(super) searches: Window,
}

struct Draft {
    id: DraftId,
    place: PlaceId,
    until: Time,
}

#[derive(Clone, Copy)]
enum Conn {
    /// Open, and not yet joined.
    Opening { link: Digest, until: Time },
    In { account: AccountId, participant: u64 },
}

pub struct Hall {
    origin: String,
    rooms: BTreeMap<AccountId, Room>,
    links: HashMap<Digest, AccountId>,
    drafts: BTreeMap<AccountId, Draft>,
    conns: HashMap<ConnId, Conn>,
    counters: Counters,
}

impl Hall {
    /// `origin` is the server's validated public origin. None if a link cannot be made of it.
    pub fn new(origin: &str) -> Option<Self> {
        Link::new(origin, Invitation::from_bytes([0; Invitation::SIZE]))?;
        Some(Self {
            origin: origin.to_owned(),
            rooms: BTreeMap::new(),
            links: HashMap::new(),
            drafts: BTreeMap::new(),
            conns: HashMap::new(),
            counters: Counters {
                attempts: Window::new(ATTEMPTS_PER_MINUTE, MINUTE),
                strangers: Window::new(ATTEMPTS_PER_MINUTE, MINUTE),
                joins: Window::new(ALL_JOINS_PER_MINUTE, MINUTE),
                changes: Window::new(ALL_CHANGES_PER_MINUTE, MINUTE),
                searches: Window::new(ALL_SEARCHES_PER_MINUTE, MINUTE),
            },
        })
    }

    /// Whether anything is bound to what happens to this account's lines.
    pub fn watches(&self, account: AccountId) -> bool {
        self.rooms.contains_key(&account) || self.drafts.contains_key(&account)
    }

    /// The device and session that host this account's Jam, and the line they are or were on.
    pub fn host_of(&self, account: AccountId) -> Option<(DeviceId, SessionId, PlaceId)> {
        self.rooms.get(&account).map(|room| (room.grant.device, room.grant.session, room.grant.place))
    }

    /// When [`Hall::tick`] must next be called if nothing else happens.
    pub fn due(&self, now: Time) -> Option<Time> {
        let rooms = self.rooms.values().map(|room| room.due(now));
        let drafts = self.drafts.values().map(|draft| draft.until);
        let openings = self.conns.values().filter_map(|conn| match conn {
            Conn::Opening { until, .. } => Some(*until),
            Conn::In { .. } => None,
        });
        rooms.chain(drafts).chain(openings).min()
    }

    fn turn(&mut self, now: Time, reach: &mut dyn Reach, act: impl FnOnce(&mut Self, &mut Turn<'_>)) -> Vec<Effect> {
        let mut out = Vec::new();
        let mut turn = Turn { now, reach, out: &mut out };
        // Nothing is done in a run whose time is up, however late its tick comes.
        self.expire(&mut turn);
        act(self, &mut turn);
        for room in self.rooms.values_mut() {
            room.settle(&mut turn);
        }
        out
    }

    fn expire(&mut self, turn: &mut Turn<'_>) {
        let now = turn.now;
        let over: Vec<_> = self.rooms.iter().filter_map(|(account, room)| room.life.ended(now).map(|why| (*account, why))).collect();
        for (account, why) in over {
            self.end(turn, account, why, true);
        }
        self.drafts.retain(|_, draft| now < draft.until);
    }

    pub fn tick(&mut self, now: Time, reach: &mut dyn Reach) -> Vec<Effect> {
        self.turn(now, reach, |hall, turn| {
            for room in hall.rooms.values_mut() {
                room.tick(turn);
            }
            let late: Vec<_> = hall.conns.iter().filter(|(_, conn)| matches!(conn, Conn::Opening { until, .. } if now >= *until)).map(|(conn, _)| *conn).collect();
            for conn in late {
                hall.conns.remove(&conn);
                turn.close(conn, Closing::TooSlow);
            }
        })
    }

    /// The link, the members, their proofs and every waiting change go in this one step;
    /// telling comes after.
    fn end(&mut self, turn: &mut Turn<'_>, account: AccountId, why: Ending, tell: bool) {
        let Some(mut room) = self.rooms.remove(&account) else { return };
        self.links.remove(&room.link);
        for conn in room.over(turn, why) {
            self.conns.remove(&conn);
        }
        if tell {
            room.host(turn, ToHost::Over(app::Over { run: room.run, why }));
        }
    }

    // ----- The host ------------------------------------------------------------------------

    /// Something happened to an account's lines.
    pub fn happened(&mut self, account: AccountId, fact: Fact, now: Time, reach: &mut dyn Reach) -> Vec<Effect> {
        self.turn(now, reach, |hall, turn| {
            // A draft is for one line, whose going is the end of it; the seat is asked about
            // again at Start.
            if matches!(fact, Fact::Restored | Fact::SignedOut(_))
                || matches!(fact, Fact::Closed { place, .. } if hall.drafts.get(&account).is_some_and(|draft| draft.place == place))
            {
                hall.drafts.remove(&account);
            }
            if let Some(why) = hall.rooms.get_mut(&account).and_then(|room| room.happened(turn, fact)) {
                hall.end(turn, account, why, true);
            }
        })
    }

    /// What was on `who`'s line could not be read as a Jam message.
    pub fn unreadable(&mut self, who: Who) -> Vec<Effect> {
        vec![Effect::Host { account: who.account, place: who.place, say: ToHost::No(app::No { ask: None, why: Why::Unreadable }) }]
    }

    pub fn host(&mut self, who: Who, said: FromHost, now: Time, reach: &mut dyn Reach) -> Vec<Effect> {
        self.turn(now, reach, |hall, turn| {
            let (ask, done) = match said {
                FromHost::Prepare(it) => (Some(it.ask), hall.prepare(turn, who, it.ask)),
                FromHost::Start(it) => (Some(it.ask), hall.start(turn, who, it)),
                FromHost::Read(it) => {
                    let jam = hall.rooms.get(&who.account).filter(|room| hosts(room, &who)).map(|room| room.mine(now));
                    (Some(it.ask), Ok(Some(ToHost::Mine(app::ReadBack { ask: it.ask, jam }))))
                }
                FromHost::Attach(it) => (Some(it.ask), hall.attach(turn, who, it)),
                FromHost::Remove(it) => (Some(it.ask), hall.remove(turn, who, it)),
                FromHost::Replace(it) => (Some(it.ask), hall.replace(turn, who, it)),
                FromHost::End(it) => (Some(it.ask), hall.ended(turn, who, it)),
                said => (None, hall.reported(turn, who, said).map(|()| None)),
            };
            let say = match done {
                Ok(Some(say)) => say,
                Ok(None) => return,
                Err(why) => ToHost::No(app::No { ask, why }),
            };
            turn.out.push(Effect::Host { account: who.account, place: who.place, say });
        })
    }

    /// The run `who` hosts, on the line it is attached to.
    fn mine(&mut self, who: &Who, run: RunId) -> Result<&mut Room, Why> {
        self.rooms.get_mut(&who.account).filter(|room| room.run == run && hosts(room, who) && room.grant.place == who.place && !room.life.lost()).ok_or(Why::NoJam)
    }

    /// Whether this line could host now, and as what.
    fn eligible(&self, who: &Who) -> Result<Mode, Why> {
        if !who.judged {
            return Err(Why::NotJudged);
        }
        if self.rooms.contains_key(&who.account) {
            return Err(Why::Already);
        }
        match who.seat {
            None => Ok(Mode::Waiting),
            Some(seat) if seat.device != who.device || seat.away => Err(Why::OtherDevice),
            Some(seat) if seat.car => Err(Why::Car),
            Some(seat) => Ok(if seat.sounding { Mode::Playing } else { Mode::Waiting }),
        }
    }

    fn prepare(&mut self, turn: &mut Turn<'_>, who: Who, ask: u64) -> Result<Option<ToHost>, Why> {
        let mode = self.eligible(&who)?;
        if self.rooms.len() >= JAMS {
            return Err(Why::Busy);
        }
        let id = DraftId::from_bytes(random(turn)?);
        self.drafts.insert(who.account, Draft { id, place: who.place, until: turn.now + DRAFT_FOR_MS });
        Ok(Some(ToHost::Prepared(app::Prepared { ask, draft: id, mode, within_ms: DRAFT_FOR_MS })))
    }

    fn start(&mut self, turn: &mut Turn<'_>, who: Who, start: app::Start) -> Result<Option<ToHost>, Why> {
        let now = turn.now;
        let draft = self.drafts.remove(&who.account).filter(|draft| draft.id == start.draft && draft.place == who.place);
        // A repeated Start finds the run it made, not a spent draft.
        self.eligible(&who)?;
        draft.ok_or(Why::DraftGone)?;
        if self.rooms.len() >= JAMS {
            return Err(Why::Busy);
        }
        let view = start.view;
        if view.now.as_ref().is_some_and(|now| now.by.is_some()) || !view.picks.is_empty() {
            return Err(Why::Unreadable);
        }
        if matches!(view.state, Playing::Playing | Playing::Radio) && who.seat.is_none() {
            return Err(Why::NoSeat);
        }
        let (run, proof, invitation) = (RunId::from_bytes(random(turn)?), Proof::from_bytes(random(turn)?), self.invitation(turn)?);
        let link = Link::new(&self.origin, invitation).ok_or(Why::Busy)?;
        let history = start.record.map(|_| random(turn)).transpose()?.map(|jam| History::new(JamId::from_bytes(jam)));
        let quiet = match who.seat {
            Some(seat) if seat.sounding => None,
            seat => Some(seat.and_then(|seat| seat.quiet_since).unwrap_or(now)),
        };
        let (grant, life) = (Grant::new(who.device, who.session, who.place, who.seat), Life::new(now, quiet));
        let started = app::Started {
            ask: start.ask,
            run,
            proof,
            grant: grant.number(),
            generation: 1,
            link,
            lasts_ms: life.lasts_ms(now),
            quiet_ms: life.quiet_ms(now),
        };
        let digest = invitation.digest();
        self.links.insert(digest, who.account);
        if let (Some(history), Some(notice)) = (&history, start.record) {
            turn.out.push(Effect::Keep { account: who.account, jam: history.jam, entry: Entry::Began { notice } });
        }
        self.rooms.insert(who.account, Room::new(who.account, run, proof.digest(), digest, grant, life, view, history, now));
        Ok(Some(ToHost::Started(started)))
    }

    /// A new invitation that is no other's.
    fn invitation(&self, turn: &mut Turn<'_>) -> Result<Invitation, Why> {
        let invitation = Invitation::from_bytes(random(turn)?);
        if self.links.contains_key(&invitation.digest()) { Err(Why::Busy) } else { Ok(invitation) }
    }

    fn attach(&mut self, turn: &mut Turn<'_>, who: Who, attach: app::Attach) -> Result<Option<ToHost>, Why> {
        let room = self.rooms.get_mut(&who.account)
            .filter(|room| hosts(room, &who) && who.judged && room.run == attach.run && room.proof == attach.proof.digest())
            .filter(|room| room.life.lost() || room.grant.place == who.place)
            .ok_or(Why::NoJam)?;
        if !room.credited(&attach.view) {
            return Err(Why::NoOne);
        }
        room.attach(turn, who.place, who.seat, attach.view);
        Ok(Some(ToHost::Attached(app::Attached { ask: attach.ask, jam: room.mine(turn.now) })))
    }

    /// The words that are answered by nothing.
    fn reported(&mut self, turn: &mut Turn<'_>, who: Who, said: FromHost) -> Result<(), Why> {
        // A state that credits nobody there was is never taken, and never dropped without a
        // word. Whatever else came with it counts all the same.
        let (run, view) = match &said {
            FromHost::Publish(it) => (it.run, Some(&it.view)),
            FromHost::Applied(it) => (it.run, Some(&it.view)),
            FromHost::Refused(it) => (it.run, it.view.as_ref()),
            FromHost::Pulse(app::Pulse { run, .. }) | FromHost::Cover(app::Cover { run, .. }) | FromHost::Matches(app::Matches { run, .. })
                | FromHost::Record(app::Record { run, .. }) => (*run, None),
            _ => return Ok(()),
        };
        let room = self.mine(&who, run)?;
        let credited = view.is_none_or(|view| room.credited(view));
        match said {
            FromHost::Publish(it) => room.published(turn, it.grant, it.view),
            FromHost::Pulse(it) => room.pulsed(turn, &it),
            FromHost::Cover(it) => room.covered(it),
            FromHost::Applied(it) => room.applied(turn, it),
            FromHost::Refused(it) => room.refused(turn, it),
            FromHost::Matches(it) => room.matched(turn, it),
            FromHost::Record(it) => room.noted(turn, it),
            _ => {}
        }
        if credited { Ok(()) } else { Err(Why::NoOne) }
    }

    fn remove(&mut self, turn: &mut Turn<'_>, who: Who, remove: app::Remove) -> Result<Option<ToHost>, Why> {
        let room = self.mine(&who, remove.run)?;
        let conn = room.remove(turn, remove.participant, Gone::Removed).ok_or(Why::NoOne)?;
        conn.and_then(|conn| self.conns.remove(&conn));
        Ok(Some(ToHost::Done(app::Done { ask: remove.ask, run: remove.run })))
    }

    fn replace(&mut self, turn: &mut Turn<'_>, who: Who, replace: app::Replace) -> Result<Option<ToHost>, Why> {
        if self.mine(&who, replace.run)?.generation != replace.generation {
            return Err(Why::Changed);
        }
        // Made before anything is undone: with no random source the old link stays.
        let invitation = self.invitation(turn)?;
        let link = Link::new(&self.origin, invitation).ok_or(Why::Busy)?;
        let room = self.mine(&who, replace.run)?;
        let (old, conns) = (room.link, room.replace_link(turn, invitation.digest()));
        let generation = room.generation;
        self.links.remove(&old);
        self.links.insert(invitation.digest(), who.account);
        for conn in conns {
            self.conns.remove(&conn);
        }
        Ok(Some(ToHost::Replaced(app::Replaced { ask: replace.ask, run: replace.run, generation, link })))
    }

    fn ended(&mut self, turn: &mut Turn<'_>, who: Who, end: app::EndRun) -> Result<Option<ToHost>, Why> {
        // One that waits for its host is on no line. Its own device and session end it from any:
        // an app that has given it up, or was opened again, cannot attach, and has this in the way
        // of its next. In the history it is what had happened to it.
        let waits = self.rooms.get(&who.account).is_some_and(|room| room.run == end.run && hosts(room, &who) && room.life.lost());
        let (room, why) = if waits {
            (self.rooms.get_mut(&who.account).ok_or(Why::NoJam)?, Ending::HostLost)
        } else {
            (self.mine(&who, end.run)?, Ending::Ended)
        };
        if let Some(record) = end.record {
            room.noted(turn, record);
        }
        room.ended(end.last);
        self.end(turn, who.account, why, false);
        Ok(Some(ToHost::Done(app::Done { ask: end.ask, run: end.run })))
    }

    // ----- Guests --------------------------------------------------------------------------

    /// One page or socket was asked for by this link. False: too many have been. Whose it is
    /// is looked up first, which is one digest and holds nothing; that a link is refused later
    /// than another gives nothing away, as none can be guessed.
    pub fn knock(&mut self, invitation: &Invitation, now: Time) -> bool {
        if self.live(invitation, now) { self.counters.attempts.take(now) } else { self.counters.strangers.take(now) }
    }

    /// Whether this link is a Jam's now. Looking takes no place and is told to nobody.
    pub fn live(&self, invitation: &Invitation, now: Time) -> bool {
        self.is_recorded(invitation, now).is_some()
    }

    /// Whether the Jam this link leads to now keeps a history, which was settled at its start.
    /// None: it leads to none.
    pub fn is_recorded(&self, invitation: &Invitation, now: Time) -> Option<bool> {
        let room = self.links.get(&invitation.digest()).and_then(|account| self.rooms.get(account))?;
        room.life.ended(now).is_none().then(|| room.history.is_some())
    }

    // ----- The history ---------------------------------------------------------------------

    /// Nothing more of this Jam can be written, and nothing more is given to write. `lost`:
    /// something is missing from what there is, which its host is told once.
    pub fn unwritten(&mut self, account: AccountId, jam: JamId, lost: bool, now: Time, reach: &mut dyn Reach) -> Vec<Effect> {
        self.turn(now, reach, |hall, _| {
            if let Some(history) = hall.rooms.get_mut(&account).and_then(|room| room.history.as_mut()).filter(|history| history.jam == jam) {
                history.stopped = true;
                history.holed |= lost;
            }
        })
    }

    /// The account's listening data has been deleted. A Jam that keeps a history is over with
    /// it: it was begun to be kept, and that cannot change while it is on.
    pub fn erased(&mut self, account: AccountId, now: Time, reach: &mut dyn Reach) -> Vec<Effect> {
        self.turn(now, reach, |hall, turn| {
            if hall.rooms.get(&account).is_some_and(|room| room.history.is_some()) {
                hall.end(turn, account, Ending::Erased, true);
            }
        })
    }

    /// A guest's socket is opening by this link. It has five seconds to join. When there are too
    /// many, the link with the most of them gives up its oldest: whoever comes to join, or to
    /// come back, says so at once, and those who only hold a place open keep nobody out. A link
    /// gives up none of its own for another of its own before that one has had its moment to
    /// speak, and none at all for a link that has as many.
    pub fn open(&mut self, conn: ConnId, invitation: &Invitation, now: Time) -> Result<Vec<Effect>, guest::Why> {
        if !self.live(invitation, now) {
            return Err(guest::Why::Unavailable);
        }
        let own = invitation.digest();
        let mut open: HashMap<Digest, Vec<(Time, ConnId)>> = HashMap::new();
        for (conn, is) in &self.conns {
            if let Conn::Opening { link, until } = is && now < *until {
                open.entry(*link).or_default().push((*until, *conn));
            }
        }
        let mut closed = Vec::new();
        if open.values().map(Vec::len).sum::<usize>() >= OPENINGS {
            let mine = open.remove(&own).unwrap_or_default();
            let most = open.into_values().filter(|held| held.len() > mine.len() + 1).max_by_key(|held| held.len());
            let (oldest, until) = match most {
                Some(held) => held.into_iter().min().map(|(_, conn)| (conn, 0)),
                None => mine.into_iter().min().map(|(until, conn)| (conn, until)),
            }.ok_or(guest::Why::Busy)?;
            if now + JOIN_WITHIN_MS < until.saturating_add(OPENING_KEPT_MS) {
                return Err(guest::Why::Busy);
            }
            self.conns.remove(&oldest);
            closed.push(Effect::Close { conn: oldest, why: Closing::TooSlow });
        }
        self.conns.insert(conn, Conn::Opening { link: own, until: now + JOIN_WITHIN_MS });
        Ok(closed)
    }

    /// Whether this connection is a guest's that is in its Jam.
    pub fn is_in(&self, conn: ConnId) -> bool {
        matches!(self.conns.get(&conn), Some(Conn::In { .. }))
    }

    pub fn guest(&mut self, conn: ConnId, said: FromGuest, now: Time, reach: &mut dyn Reach) -> Vec<Effect> {
        self.turn(now, reach, |hall, turn| {
            match hall.conns.get(&conn).copied() {
                // Closed already, with its frame on the way.
                None => {}
                Some(Conn::Opening { link, .. }) => {
                    let done = match said {
                        FromGuest::Join(join) => hall.join(turn, conn, link, &join),
                        FromGuest::Resume(resume) => hall.resume(turn, conn, link, &resume.proof),
                        FromGuest::Leave(_) => {
                            hall.conns.remove(&conn);
                            turn.close(conn, Closing::Left);
                            Ok(())
                        }
                        FromGuest::Beat(_) => Ok(()),
                        _ => Err(guest::Why::OutOfOrder),
                    };
                    if let Err(why) = done {
                        turn.guest(conn, ToGuest::No(guest::No { why, n: None }));
                    }
                }
                Some(Conn::In { account, participant }) => {
                    let Some(room) = hall.rooms.get_mut(&account) else { return };
                    room.heard(participant);
                    let counters = &mut hall.counters;
                    match said {
                        FromGuest::Join(_) | FromGuest::Resume(_) => turn.guest(conn, ToGuest::No(guest::No { why: guest::Why::OutOfOrder, n: None })),
                        FromGuest::Read(read) => room.read(turn, conn, participant, read.n),
                        FromGuest::Add(add) => room.change(turn, counters, conn, participant, add.n, add.run, add.generation, Asked::Add(add.handle, add.next)),
                        FromGuest::Steer(steer) => room.change(turn, counters, conn, participant, steer.n, steer.run, steer.generation, Asked::of(steer.r#do, steer.revision)),
                        FromGuest::Withdraw(back) => room.change(turn, counters, conn, participant, back.n, back.run, back.generation, Asked::Withdraw(back.pick)),
                        FromGuest::Search(ask) => room.search(turn, counters, conn, participant, ask.n, ask.text.as_str()),
                        FromGuest::Leave(_) => {
                            room.remove(turn, participant, Gone::Left);
                            hall.conns.remove(&conn);
                        }
                        // How the page knows, in seconds, that what it shows is still so.
                        FromGuest::Beat(_) => turn.guest(conn, ToGuest::Beat(Default::default())),
                    }
                }
            }
        })
    }

    /// Whether a join or a return by this link may be counted now, in its Jam and over all.
    /// One that would find no place is refused before it is counted.
    fn admit(&mut self, link: Digest, now: Time) -> Result<&mut Room, guest::Why> {
        let account = self.links.get(&link).copied().ok_or(guest::Why::Unavailable)?;
        let room = self.rooms.get_mut(&account).ok_or(guest::Why::Unavailable)?;
        if !room.joins.open(now) || !self.counters.joins.take(now) {
            return Err(guest::Why::Busy);
        }
        room.joins.take(now);
        Ok(room)
    }

    fn join(&mut self, turn: &mut Turn<'_>, conn: ConnId, link: Digest, join: &guest::Join) -> Result<(), guest::Why> {
        if join.terms != guest::TERMS {
            return Err(guest::Why::Terms);
        }
        let name = Label::typed(join.name.as_str()).ok_or(guest::Why::Name)?;
        let room = self.links.get(&link).and_then(|account| self.rooms.get(account)).ok_or(guest::Why::Unavailable)?;
        // Every place taken: the one away the longest gives theirs up, if anybody is away.
        let full = room.members.len() >= PLACES;
        let crowded = self.rooms.values().map(|room| room.members.len()).sum::<usize>() >= GUESTS;
        let making_room = (full || crowded).then(|| room.away_longest());
        match making_room {
            Some(None) if full => return Err(guest::Why::Full),
            Some(None) => return Err(guest::Why::Busy),
            _ => {}
        }
        let proof = Proof::from_bytes(random(turn).map_err(|_| guest::Why::Busy)?);
        let room = self.admit(link, turn.now)?;
        if let Some(Some(away)) = making_room {
            room.remove(turn, away, Gone::NotBack);
        }
        let participant = room.join(turn, conn, name, proof);
        let account = room.account;
        self.conns.insert(conn, Conn::In { account, participant });
        Ok(())
    }

    fn resume(&mut self, turn: &mut Turn<'_>, conn: ConnId, link: Digest, shown: &Proof) -> Result<(), guest::Why> {
        let now = turn.now;
        let shown = shown.digest();
        let room = self.links.get(&link).and_then(|account| self.rooms.get(account)).ok_or(guest::Why::Unavailable)?;
        if !room.members.values().any(|member| member.holds(shown)) {
            // Counted as the opening it came by was, over all Jams, and not among this Jam's
            // joins: whoever has the link could otherwise shut it to everyone by making proofs up.
            return Err(if self.counters.attempts.take(now) { guest::Why::PlaceGone } else { guest::Why::Busy });
        }
        let proof = Proof::from_bytes(random(turn).map_err(|_| guest::Why::Busy)?);
        let room = self.admit(link, now)?;
        let account = room.account;
        let (participant, old) = room.resume(turn, conn, shown, proof).ok_or(guest::Why::PlaceGone)?;
        old.and_then(|old| self.conns.remove(&old));
        self.conns.insert(conn, Conn::In { account, participant });
        Ok(())
    }

    /// A guest's connection has gone, for whatever reason.
    pub fn gone(&mut self, conn: ConnId, now: Time, reach: &mut dyn Reach) -> Vec<Effect> {
        self.turn(now, reach, |hall, _| {
            if let Some(Conn::In { account, participant }) = hall.conns.remove(&conn)
                && let Some(room) = hall.rooms.get_mut(&account)
            {
                room.gone(participant, now);
            }
        })
    }

    /// The Jams, and the places taken in them, held ones too.
    pub fn totals(&self) -> (usize, usize) {
        (self.rooms.len(), self.rooms.values().map(|room| room.members.len()).sum())
    }

    /// The Jam of this account that is on, if it keeps a history.
    pub fn jam_kept(&self, account: AccountId) -> Option<JamId> {
        self.rooms.get(&account)?.history.as_ref().map(|history| history.jam)
    }

    #[cfg(test)]
    pub(super) fn names_kept(&self) -> usize {
        self.rooms.values().map(Room::names_kept).sum()
    }
}

fn hosts(room: &Room, who: &Who) -> bool {
    room.grant.device == who.device && room.grant.session == who.session
}

fn random<const N: usize>(turn: &mut Turn<'_>) -> Result<[u8; N], Why> {
    let mut bytes = [0; N];
    // All zeros is what a source that did nothing leaves.
    if turn.reach.random(&mut bytes) && bytes != [0; N] { Ok(bytes) } else { Err(Why::Busy) }
}
