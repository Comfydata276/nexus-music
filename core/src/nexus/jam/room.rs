//! One Jam: its members and their credits, its link's generation, its changes and searches,
//! and the state each guest is shown.

use super::app::{self, Change, Ending, HostView, Mode, Playing, ToHost, Unsent};
use super::form::Upto;
use super::guest::{self, Closing, Outcome, State, ToGuest};
use super::hall::{ConnId, Counters, Effect, Reach};
use super::history::{Entry, Gone, History};
use super::ids::{Digest, Handle, Pixels, RunId, SongId};
use super::life::Life;
use super::limits::*;
use super::ops::{Changes, From, Numbers, Taken, Waiting};
use super::search::{Searches, Sets};
use super::seat::{Fact, Grant, Moved, Seat};
use super::text::{Label, Query};
use super::Time;
use crate::nexus::account::AccountId;
use std::collections::{BTreeMap, HashSet};

pub(super) struct Member {
    pub proof: Digest,
    /// The one it came back by, good until it is heard from with the new: the answer that
    /// carries that may be lost with its connection.
    before: Option<Digest>,
    pub conn: Option<ConnId>,
    /// Since when it has had no connection. Its place and its way back are held while the Jam
    /// lasts (a phone in a pocket is the most ordinary of guests): they go when it leaves, is
    /// removed, the link is replaced, the Jam ends, or a full room needs the place of the one
    /// away the longest ([`Room::away_longest`]).
    pub away: Option<Time>,
    numbers: Numbers,
    last_search: u64,
    changes: Bucket,
    /// Play, pause, skip, back, jump and seek.
    steers: Bucket,
    searches: Window,
    sets: Sets,
    read_at: Option<Time>,
}

impl Member {
    fn new(proof: Digest, conn: ConnId, now: Time) -> Self {
        Self {
            proof,
            before: None,
            conn: Some(conn),
            away: None,
            numbers: Numbers::default(),
            last_search: 0,
            changes: Bucket::new(MEMBER_CHANGES_PER_MINUTE, MEMBER_CHANGES_AT_ONCE, now),
            steers: Bucket::new(MEMBER_STEERS_PER_MINUTE, MEMBER_STEERS_AT_ONCE, now),
            searches: Window::new(MEMBER_SEARCHES_PER_MINUTE, MINUTE),
            sets: Sets::default(),
            read_at: None,
        }
    }

    /// Whether `shown` is its way back.
    pub fn holds(&self, shown: Digest) -> bool {
        self.proof == shown || self.before == Some(shown)
    }
}

pub(super) struct Room {
    pub account: AccountId,
    pub run: RunId,
    pub proof: Digest,
    pub link: Digest,
    pub generation: u64,
    pub grant: Grant,
    pub life: Life,
    pub joins: Window,
    pub members: BTreeMap<u64, Member>,
    last_participant: u64,
    credits: BTreeMap<u64, Label>,
    view: HostView,
    view_at: Time,
    /// The host's own clock as it last said it, and when that came.
    clock: (u64, Time),
    cover: Option<(SongId, Pixels)>,
    changes: Changes,
    searches: Searches,
    changes_rate: Window,
    /// Skip, back and jump over all the guests, and clears.
    skips_rate: Window,
    clears_rate: Window,
    searches_rate: Window,
    /// What the host has been asked in the last second.
    asked: Window,
    shown: u64,
    shown_as: (State, bool),
    show: bool,
    people: u64,
    tell_people: bool,
    cover_to: Vec<ConnId>,
    /// None: this Jam keeps no history, and never will.
    pub history: Option<History>,
}

/// What every step is given: the time, what it may ask of the caller, and where what is to be
/// done goes, in order.
pub(super) struct Turn<'a> {
    pub now: Time,
    pub reach: &'a mut dyn Reach,
    pub out: &'a mut Vec<Effect>,
}

impl Turn<'_> {
    pub fn guest(&mut self, conn: ConnId, say: ToGuest) {
        self.out.push(Effect::Guests { to: vec![conn], say });
    }

    pub fn close(&mut self, conn: ConnId, why: Closing) {
        self.out.push(Effect::Close { conn, why });
    }
}

impl Room {
    /// `view` has been found to fit the seat, and to credit nobody.
    #[allow(clippy::too_many_arguments)]
    pub fn new(account: AccountId, run: RunId, proof: Digest, link: Digest, grant: Grant, life: Life, view: HostView, history: Option<History>, now: Time) -> Self {
        Self {
            account,
            run,
            proof,
            link,
            generation: 1,
            grant,
            life,
            joins: Window::new(JOINS_PER_MINUTE, MINUTE),
            members: BTreeMap::new(),
            last_participant: 0,
            credits: BTreeMap::new(),
            clock: (view.clock, now),
            view,
            view_at: now,
            cover: None,
            changes: Changes::default(),
            searches: Searches::default(),
            changes_rate: Window::new(CHANGES_PER_MINUTE, MINUTE),
            skips_rate: Window::new(SKIPS_PER_MINUTE, MINUTE),
            clears_rate: Window::new(CLEARS_PER_MINUTE, MINUTE),
            searches_rate: Window::new(SEARCHES_PER_MINUTE, MINUTE),
            asked: Window::new(HOST_ASKED_PER_SECOND, 1_000),
            shown: 0,
            shown_as: (State::Changing, false),
            show: false,
            people: 0,
            tell_people: false,
            cover_to: Vec::new(),
            history,
        }
    }

    pub fn host(&self, turn: &mut Turn<'_>, say: ToHost) {
        if !self.life.lost() {
            turn.out.push(Effect::Host { account: self.account, place: self.grant.place, say });
        }
    }

    /// Have this written, if there is anything to write.
    fn keep(&mut self, turn: &mut Turn<'_>, what: impl FnOnce(&mut History) -> Option<Entry>) {
        if let Some(history) = &mut self.history
            && let Some(entry) = what(history)
        {
            turn.out.push(Effect::Keep { account: self.account, jam: history.jam, entry });
        }
    }

    fn take_back(&self, turn: &mut Turn<'_>, what: Unsent) -> bool {
        turn.reach.take_back(self.account, self.grant.place, what)
    }

    // ----- What is shown -------------------------------------------------------------------

    /// What a guest may be told the host is doing, and whether a change may be asked for.
    fn showing(&self, now: Time) -> (State, bool) {
        if self.life.frozen(now) {
            (State::HostAway, false)
        } else if self.grant.holds(self.view.state) {
            (self.view.state.into(), true)
        } else {
            (State::Changing, false)
        }
    }

    fn guest_view(&self, now: Time) -> guest::View {
        let (state, open) = self.showing(now);
        let name = |by: u64| self.credits.get(&by).cloned();
        let playing = self.view.now.as_ref().filter(|_| state == State::Playing);
        let queue = self.view.queue.iter().map(|entry| guest::Entry {
            entry: entry.entry,
            title: entry.title.clone(),
            artist: entry.artist.clone(),
            by: entry.by,
            name: entry.by.and_then(name),
        }).collect();
        // The requests that wait past the stretch shown, in the order the host gives them.
        let shown: HashSet<SongId> = self.view.queue.iter().map(|entry| entry.entry).chain(self.view.now.iter().map(|now| now.song)).collect();
        let later = self.view.picks.iter().filter(|pick| !shown.contains(&pick.pick)).map(|pick| guest::Entry {
            entry: pick.pick,
            title: pick.title.clone(),
            artist: pick.artist.clone(),
            by: Some(pick.by),
            name: name(pick.by),
        }).collect();
        guest::View {
            run: self.run,
            generation: self.generation,
            n: self.shown,
            revision: self.view.revision,
            state,
            open,
            search: self.view.search,
            steer: self.view.steer,
            here: self.members.values().filter(|member| member.conn.is_some()).count() as u64,
            people: Upto::new(self.members.iter().filter(|(_, member)| member.conn.is_some()).filter_map(|(participant, _)| {
                Some(guest::Person { participant: *participant, name: name(*participant)? })
            }).collect()).unwrap_or_else(Upto::none),
            now: playing.map(|song| guest::Now {
                song: song.song,
                title: song.title.clone(),
                artist: song.artist.clone(),
                duration_ms: song.duration_ms,
                position_ms: song.position_ms,
                ago_ms: (song.age_ms + now.saturating_sub(self.view_at)).min(WHOLE_MAX),
                sounding: song.sounding,
                by: song.by,
                name: song.by.and_then(name),
            }),
            queue: Upto::new(queue).unwrap_or_else(Upto::none),
            more: self.view.more,
            later: Upto::new(later).unwrap_or_else(Upto::none),
            shuffle: self.view.shuffle,
            repeat: self.view.repeat,
        }.fitted()
    }

    fn conns(&self) -> Vec<ConnId> {
        self.members.values().filter_map(|member| member.conn).collect()
    }

    /// Show everyone the state as it is now.
    fn publish(&mut self, turn: &mut Turn<'_>) {
        self.show = false;
        self.shown += 1;
        self.shown_as = self.showing(turn.now);
        let to = self.conns();
        if !to.is_empty() {
            turn.out.push(Effect::Guests { to, say: ToGuest::View(self.guest_view(turn.now)) });
        }
    }

    /// The end of a turn: changes are dropped or moved on, then what differs is shown.
    pub fn settle(&mut self, turn: &mut Turn<'_>) {
        let (state, open) = self.showing(turn.now);
        if open {
            self.pump(turn);
        } else {
            // Nothing waits for a host that may never come back, or for other music.
            for waiting in self.changes.drop_waiting(|_| true) {
                self.tell(turn, waiting.from, closed(state));
            }
        }
        if self.show || self.shown_as != (state, open) {
            self.publish(turn);
        }
        // The picture tells of its song as the title does: it waits until that is shown.
        let here = self.conns();
        self.cover_to.retain(|conn| here.contains(conn));
        if state == State::Playing
            && let to = std::mem::take(&mut self.cover_to)
            && let Some((song, pixels)) = &self.cover
            && !to.is_empty()
        {
            turn.out.push(Effect::Guests { to, say: ToGuest::Cover(guest::Cover { song: *song, pixels: pixels.clone() }) });
        }
        if std::mem::take(&mut self.tell_people) {
            self.people += 1;
            self.host(turn, ToHost::People(app::People { run: self.run, n: self.people, people: self.roster() }));
        }
        if !self.life.lost()
            && let Some(history) = self.history.as_mut().filter(|history| history.holed && !history.told)
        {
            history.told = true;
            self.host(turn, ToHost::Incomplete(app::Incomplete { run: self.run }));
        }
    }

    pub fn due(&self, now: Time) -> Time {
        let next = self.asked.opens().filter(|_| self.changes.ready());
        [Some(self.life.due(now)), self.changes.due(), self.searches.due(), next].into_iter().flatten().min().unwrap_or(Time::MAX)
    }

    pub fn mine(&self, now: Time) -> app::Mine {
        app::Mine {
            run: self.run,
            grant: self.grant.number(),
            generation: self.generation,
            revision: self.view.revision,
            lasts_ms: self.life.lasts_ms(now),
            quiet_ms: self.life.quiet_ms(now),
            people: self.roster(),
        }
    }

    fn roster(&self) -> Upto<app::Person, PLACES> {
        let people = self.members.iter().filter_map(|(participant, member)| Some(app::Person {
            participant: *participant,
            name: self.credits.get(participant)?.clone(),
            here: member.conn.is_some(),
        })).collect();
        Upto::new(people).unwrap_or_else(Upto::none)
    }

    // ----- The host ------------------------------------------------------------------------

    /// Whether every credit in `view` is somebody's who has been here. The name of one long
    /// gone may have been let go; the song is still its own, and is shown without one.
    pub fn credited(&self, view: &HostView) -> bool {
        credits(view).all(|by| (1..=self.last_participant).contains(&by))
    }

    /// Take the host's newer state, which [`Room::credited`] has been asked about. One out of
    /// order is dropped.
    fn absorb(&mut self, turn: &mut Turn<'_>, view: HostView) -> bool {
        let now = turn.now;
        self.life.heard(now);
        if view.revision <= self.view.revision || !self.credited(&view) {
            return false;
        }
        if self.cover.as_ref().is_some_and(|(song, _)| view.now.as_ref().is_none_or(|now| now.song != *song)) {
            self.cover = None;
        }
        self.clock = (view.clock, now);
        // What a guest asked for is seen in the state, whichever message brought it and however
        // often the line was lost on the way.
        if let Some(now) = &view.now && let Some(by) = now.by {
            self.keep(turn, |history| history.added(now.song, by, &now.title, &now.artist, None));
        }
        for (place, pick) in (1..).zip(view.picks.iter()) {
            self.keep(turn, |history| history.added(pick.pick, pick.by, &pick.title, &pick.artist, Some(place)));
        }
        self.view = view;
        self.view_at = now;
        self.show = true;
        self.forget_names();
        true
    }

    fn forget_names(&mut self) {
        if self.credits.len() > NAMES_KEPT {
            let wanted: Vec<u64> = credits(&self.view).chain(self.changes.participants()).chain(self.members.keys().copied()).collect();
            self.credits.retain(|participant, _| wanted.contains(participant));
        }
    }

    #[cfg(test)]
    pub fn names_kept(&self) -> usize {
        self.credits.len()
    }

    pub fn published(&mut self, turn: &mut Turn<'_>, grant: u64, view: HostView) {
        // Made before the last change of line, seat or music, it says nothing of now: a fresh
        // one has been asked for.
        if grant != self.grant.number() {
            self.life.heard(turn.now);
            return;
        }
        // The same revision again is the same state, said to be so under this grant.
        let same = view.revision == self.view.revision;
        if self.absorb(turn, view) || same {
            self.grant.prove(grant);
        }
    }

    pub fn pulsed(&mut self, turn: &mut Turn<'_>, pulse: &app::Pulse) {
        self.life.heard(turn.now);
        if pulse.grant == self.grant.number() && pulse.revision == self.view.revision {
            self.clock = (pulse.clock, turn.now);
            self.grant.prove(pulse.grant);
        } else {
            // An update was missed: the whole state again, from the player.
            self.ask_view(turn);
        }
    }

    pub fn ask_view(&self, turn: &mut Turn<'_>) {
        self.host(turn, ToHost::Show(app::Show { run: self.run, grant: self.grant.number() }));
    }

    pub fn covered(&mut self, cover: app::Cover) {
        let current = self.view.now.as_ref().is_some_and(|now| now.song == cover.song);
        if current && self.cover.is_none() {
            self.cover = Some((cover.song, cover.pixels));
            self.cover_to = self.conns();
        }
    }

    pub fn applied(&mut self, turn: &mut Turn<'_>, applied: app::Applied) {
        self.life.heard(turn.now);
        let Some((out, _)) = self.changes.answered(applied.op) else { return };
        let from = out.waiting.from;
        let view = &applied.view;
        let pick = applied.pick;
        let there = pick.is_some_and(|pick| view.picks.iter().any(|waiting| waiting.pick == pick && waiting.by == from.participant));
        let outcome = match &out.waiting.change {
            Change::Add(_) if there || pick.is_some_and(|pick| view.now.as_ref().is_some_and(|now| now.song == pick)) => Outcome::Added,
            Change::Withdraw(gone) if pick == Some(gone.pick) && !view.picks.iter().any(|waiting| waiting.pick == gone.pick) => Outcome::Withdrawn,
            Change::Add(_) | Change::Withdraw(_) => Outcome::Unknown,
            // What the player did is the host's to say: the state shows it.
            _ if pick.is_some() => Outcome::Unknown,
            Change::Move(_) => Outcome::Moved,
            Change::Remove(_) => Outcome::Removed,
            Change::Clear(_) => Outcome::Cleared,
            Change::Skip(_) => Outcome::Skipped,
            _ => Outcome::Done,
        };
        if outcome == Outcome::Withdrawn && let Some(pick) = pick {
            let gone = self.view.picks.iter().find(|waiting| waiting.pick == pick).map(|waiting| (waiting.title.clone(), waiting.artist.clone()));
            self.keep(turn, |history| history.withdrawn(pick, from.participant, gone));
        }
        // The state first, so that the guest's list already has it when it is told.
        if self.absorb(turn, applied.view) {
            self.publish(turn);
        }
        self.tell(turn, from, outcome);
    }

    pub fn refused(&mut self, turn: &mut Turn<'_>, refused: app::Refused) {
        self.life.heard(turn.now);
        let Some((out, _)) = self.changes.answered(refused.op) else { return };
        if let Some(view) = refused.view
            && self.absorb(turn, view)
        {
            self.publish(turn);
        }
        self.tell(turn, out.waiting.from, refused.why.into());
    }

    /// The host's line came back while the Jam waited for it.
    pub fn attach(&mut self, turn: &mut Turn<'_>, place: crate::nexus::line::PlaceId, seat: Option<Seat>, view: HostView) {
        self.life.line_back(turn.now);
        self.grant.attach(place, seat);
        self.absorb(turn, view);
        self.grant.prove(self.grant.number());
        (self.show, self.tell_people) = (true, true);
        // It may have been told on the line that went.
        self.history.as_mut().map(|history| history.told = false);
    }

    /// What only the host knows, for the history.
    pub fn noted(&mut self, turn: &mut Turn<'_>, record: app::Record) {
        self.life.heard(turn.now);
        let last = self.last_participant;
        let Some(history) = &mut self.history else { return };
        let (account, jam) = (self.account, history.jam);
        turn.out.extend(history.noted(record, |by| by <= last).into_iter().map(|entry| Effect::Keep { account, jam, entry }));
    }

    /// The host's own end, and the number of the last it had for the history.
    pub fn ended(&mut self, last: Option<u64>) {
        if let Some(history) = &mut self.history {
            history.ended(last);
        }
    }

    /// Something happened to the host's line or seat. `Some` ends the run.
    pub fn happened(&mut self, turn: &mut Turn<'_>, fact: Fact) -> Option<Ending> {
        if let Fact::Seat(seat) = fact {
            let sounding = seat.is_some_and(|seat| seat.device == self.grant.device && seat.sounding && !seat.away);
            self.life.sound(sounding, turn.now);
        }
        match self.grant.happened(fact) {
            Moved::Nothing => {}
            Moved::Grant => {
                self.recall(turn, Outcome::Changed, |_| true);
                self.ask_view(turn);
            }
            Moved::LineLost => {
                self.recall(turn, Outcome::HostAway, |_| true);
                self.life.line_lost(turn.now);
            }
            Moved::Over(why) => return Some(why),
        }
        None
    }

    // ----- Members -------------------------------------------------------------------------

    pub fn join(&mut self, turn: &mut Turn<'_>, conn: ConnId, name: Label, proof: super::ids::Proof) -> u64 {
        self.last_participant += 1;
        let participant = self.last_participant;
        // A credited name stays its first owner's for as long as a pick shows it.
        let shown: Vec<u64> = credits(&self.view).collect();
        let name = name.free(self.credits.iter().filter(|(by, _)| self.members.contains_key(by) || shown.contains(by)).map(|(_, name)| name));
        self.credits.insert(participant, name.clone());
        self.keep(turn, |history| history.joined(participant, name));
        self.members.insert(participant, Member::new(proof.digest(), conn, turn.now));
        self.forget_names();
        self.welcome(turn, conn, participant, proof);
        participant
    }

    /// The member whose proof this is, on a new connection. Its old one, if still open, is
    /// closed in the same step. The proof shown is used up once the member is heard from
    /// ([`Room::heard`]), and any other of its is at once.
    pub fn resume(&mut self, turn: &mut Turn<'_>, conn: ConnId, shown: Digest, proof: super::ids::Proof) -> Option<(u64, Option<ConnId>)> {
        let (participant, member) = self.members.iter_mut().find(|(_, member)| member.holds(shown))?;
        let participant = *participant;
        (member.proof, member.before) = (proof.digest(), Some(shown));
        member.away = None;
        let old = member.conn.replace(conn);
        if let Some(old) = old {
            turn.close(old, Closing::Replaced);
        }
        self.welcome(turn, conn, participant, proof);
        Some((participant, old))
    }

    /// The member said something on the connection it has: it has its newest proof.
    pub fn heard(&mut self, participant: u64) {
        if let Some(member) = self.members.get_mut(&participant) {
            member.before = None;
        }
    }

    fn welcome(&mut self, turn: &mut Turn<'_>, conn: ConnId, participant: u64, proof: super::ids::Proof) {
        let (Some(member), Some(name)) = (self.members.get(&participant), self.credits.get(&participant)) else { return };
        turn.guest(conn, ToGuest::Welcome(guest::Welcome {
            participant,
            name: name.clone(),
            proof,
            run: self.run,
            generation: self.generation,
            next: member.numbers.next(),
            next_search: member.last_search + 1,
            picks_max: MEMBER_PICKS as u64,
            terms: guest::TERMS,
        }));
        self.cover_to.push(conn);
        (self.show, self.tell_people) = (true, true);
    }

    /// The connection went without a word: its place is held for the way back.
    pub fn gone(&mut self, participant: u64, now: Time) {
        if let Some(member) = self.members.get_mut(&participant) {
            member.conn = None;
            member.away = Some(now);
            (self.show, self.tell_people) = (true, true);
        }
    }

    /// The member away the longest, whose place goes first when the room is full.
    pub fn away_longest(&self) -> Option<u64> {
        self.members.iter().filter(|(_, member)| member.conn.is_none()).filter_map(|(participant, member)| Some((member.away?, *participant))).min().map(|(_, participant)| participant)
    }

    /// No longer a member, by any connection or proof. What it asked for and is not yet sent
    /// is dropped; picks already in the list stay, with its name.
    pub fn remove(&mut self, turn: &mut Turn<'_>, participant: u64, why: Gone) -> Option<Option<ConnId>> {
        self.recall(turn, Outcome::Changed, |from| from.participant == participant);
        self.changes.drop_waiting(|waiting| waiting.from.participant == participant);
        if let Some(search) = self.searches.newer(participant) {
            self.take_back(turn, Unsent::Search(search.query));
        }
        let member = self.members.remove(&participant)?;
        if let Some(conn) = member.conn {
            turn.close(conn, match why {
                Gone::Left | Gone::NotBack => Closing::Left,
                Gone::Removed => Closing::Removed,
                Gone::LinkReplaced => Closing::LinkReplaced,
                Gone::Ended | Gone::Other => Closing::Ended,
            });
        }
        self.keep(turn, |history| history.gone(participant, why));
        (self.show, self.tell_people) = (true, true);
        Some(member.conn)
    }

    /// Every member goes, and the old link with them.
    pub fn replace_link(&mut self, turn: &mut Turn<'_>, link: Digest) -> Vec<ConnId> {
        self.generation += 1;
        self.link = link;
        self.keep(turn, History::link_replaced);
        let members: Vec<u64> = self.members.keys().copied().collect();
        members.into_iter().filter_map(|participant| self.remove(turn, participant, Gone::LinkReplaced).flatten()).collect()
    }

    /// The run is over: nothing of it is to be sent on.
    pub fn over(&mut self, turn: &mut Turn<'_>, why: Ending) -> Vec<ConnId> {
        // A history that was deleted has no end. Those who are there are gone with it; one whose
        // place was only held for them went before.
        if why != Ending::Erased {
            let away: Vec<u64> = self.members.iter().filter(|(_, member)| member.conn.is_none()).map(|(&participant, _)| participant).collect();
            for participant in away {
                self.keep(turn, |history| history.gone(participant, Gone::NotBack));
            }
        }
        self.keep(turn, |history| history.over(why).filter(|_| why != Ending::Erased));
        if let Some(out) = self.changes.out() {
            self.take_back(turn, Unsent::Change(out.op));
        }
        for search in self.searches.clear() {
            self.take_back(turn, Unsent::Search(search.query));
        }
        self.take_back(turn, Unsent::People);
        let conns = self.conns();
        for conn in &conns {
            turn.close(*conn, Closing::Ended);
        }
        conns
    }

    // ----- Changes -------------------------------------------------------------------------

    fn tell(&mut self, turn: &mut Turn<'_>, from: From, outcome: Outcome) {
        let Some(member) = self.members.get_mut(&from.participant) else { return };
        member.numbers.settle(from.n, outcome, turn.now);
        if let Some(conn) = member.conn {
            turn.guest(conn, ToGuest::Result(guest::Told { n: from.n, outcome }));
        }
    }

    /// Take back the change out at the host if it is one of `whose` and is still unsent. One
    /// already sent is left to its answer, or its deadline.
    fn recall(&mut self, turn: &mut Turn<'_>, outcome: Outcome, whose: impl Fn(From) -> bool) {
        let Some(out) = self.changes.out().filter(|out| whose(out.waiting.from)) else { return };
        let op = out.op;
        if self.take_back(turn, Unsent::Change(op))
            && let Some(out) = self.changes.give_up(false)
        {
            self.tell(turn, out.waiting.from, outcome);
        }
    }

    /// What a member's number is worth. `None`: it has been answered, and nothing is to be done.
    fn number(&mut self, turn: &mut Turn<'_>, conn: ConnId, participant: u64, n: u64) -> Option<From> {
        let taken = self.members.get_mut(&participant)?.numbers.take(n, turn.now);
        self.said(turn, conn, n, taken);
        (taken == Taken::Fresh).then_some(From { participant, n })
    }

    fn said(&self, turn: &mut Turn<'_>, conn: ConnId, n: u64, taken: Taken) {
        let no = |why| ToGuest::No(guest::No { why, n: Some(n) });
        turn.guest(conn, match taken {
            Taken::Fresh => return,
            Taken::Was(outcome) => ToGuest::Result(guest::Told { n, outcome }),
            Taken::Pending => ToGuest::Pending(guest::Number { n }),
            Taken::Old => no(guest::Why::ReadAgain),
            Taken::OutOfOrder | Taken::End => no(guest::Why::OutOfOrder),
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn change(&mut self, turn: &mut Turn<'_>, counters: &mut Counters, conn: ConnId, participant: u64, n: u64, run: RunId, generation: u64, asked: Asked) {
        let Some(from) = self.number(turn, conn, participant, n) else { return };
        let now = turn.now;
        let (state, open) = self.showing(now);
        let (transport, revision) = (asked.transport(), asked.revision());
        // A clear is in no guest's share, only in the Jam's own below: a page never makes one
        // again by itself, so one pressed after two quick changes would be lost.
        let clears = matches!(asked, Asked::Steer(Change::Clear(_), _));
        let refuse = 'checks: {
            let Some(member) = self.members.get_mut(&participant) else { return };
            if !clears && !if transport { member.steers.open(now) } else { member.changes.open(now) } {
                break 'checks Outcome::TooFast;
            }
            if run != self.run || generation != self.generation {
                break 'checks Outcome::Changed;
            }
            if !open {
                break 'checks closed(state);
            }
            if member.numbers.pending() || self.changes.full() {
                break 'checks Outcome::Busy;
            }
            let change = match self.fit_change(participant, asked, now) {
                Ok(change) => change,
                Err(outcome) => break 'checks outcome,
            };
            // A Jam's own shares of skips and clears, whoever presses: ten skips a second are not
            // ten skips.
            let skips = matches!(change, Change::Skip(_) | Change::Back(_) | Change::Jump(_));
            if skips && !self.skips_rate.open(now) || clears && !self.clears_rate.open(now) {
                break 'checks Outcome::TooFast;
            }
            // Counted last, so that what is refused spends nobody's share, its own included.
            if !self.changes_rate.open(now) || !counters.changes.take(now) {
                break 'checks Outcome::Busy;
            }
            self.changes_rate.take(now);
            if skips {
                self.skips_rate.take(now);
            }
            if clears {
                self.clears_rate.take(now);
            }
            self.changes.ask(from, change, revision, now);
            if let Some(member) = self.members.get_mut(&participant) {
                if transport {
                    member.steers.take(now);
                } else if !clears {
                    member.changes.take(now);
                }
                member.numbers.wait(n);
            }
            turn.guest(conn, ToGuest::Pending(guest::Number { n }));
            return;
        };
        self.tell(turn, from, refuse);
    }

    /// Whether the change can still be made, as far as the server can know.
    fn fit_change(&mut self, participant: u64, asked: Asked, now: Time) -> Result<Change, Outcome> {
        if asked.steers() && !self.view.steer {
            return Err(Outcome::NotAllowed);
        }
        match asked {
            Asked::Steer(change, revision) => self.fit_steer(change, revision),
            Asked::Add(handle, next) => {
                let library = self.view.library;
                let set = self.members.get_mut(&participant).and_then(|member| member.sets.with(handle, library, now)).ok_or(Outcome::SearchAgain)?;
                let query = set.query;
                // Its own waiting one is its only pending change, so it is not counted twice.
                if self.view.picks.iter().filter(|pick| pick.by == participant).count() >= MEMBER_PICKS {
                    return Err(Outcome::FiveWaiting);
                }
                if self.view.picks.len() + self.changes.adds() >= PICKS {
                    return Err(Outcome::Full);
                }
                // To play next is to steer the queue, and a station has none.
                if next && self.view.state == Playing::Radio {
                    return Err(Outcome::Radio);
                }
                Ok(Change::Add(app::AddSong { handle, query, library, next }))
            }
            Asked::Withdraw(pick) => {
                if self.view.now.as_ref().is_some_and(|now| now.song == pick) {
                    return Err(Outcome::Playing);
                }
                match self.view.picks.iter().find(|waiting| waiting.pick == pick) {
                    None => Err(Outcome::Gone),
                    Some(waiting) if waiting.by != participant => Err(Outcome::NotYours),
                    Some(_) => Ok(Change::Withdraw(app::Withdraw { pick })),
                }
            }
        }
    }

    /// Whether steering can be done, as far as the server can know: what it names is shown still.
    /// The host asks again of its player, which alone knows for sure.
    fn fit_steer(&self, change: Change, revision: u64) -> Result<Change, Outcome> {
        let view = &self.view;
        // Pressed on a state the host never sent.
        if revision > view.revision {
            return Err(Outcome::Changed);
        }
        let playing = view.now.as_ref().map(|now| now.song);
        // (In the stretch shown, or among the requests shown after it.)
        let ahead = |entry: SongId| view.queue.iter().any(|shown| shown.entry == entry) || view.picks.iter().any(|pick| pick.pick == entry);
        let radio = view.state == Playing::Radio;
        match &change {
            // A station plays and pauses as any song; nothing else of it can be steered.
            Change::Play(on) | Change::Pause(on) => {
                let fits = match on.song {
                    None => radio || view.state == Playing::Waiting,
                    Some(song) => playing == Some(song),
                };
                if !fits {
                    return Err(Outcome::Changed);
                }
            }
            _ if radio => return Err(Outcome::Radio),
            Change::Skip(on) | Change::Back(on) => if on.song.is_none() || on.song != playing {
                return Err(Outcome::Already);
            },
            // Past its end is the PC's to clamp: the song may be longer than it says.
            Change::Seek(seek) => if Some(seek.song) != playing {
                return Err(Outcome::Changed);
            },
            Change::Remove(gone) if Some(gone.entry) == playing => return Err(Outcome::Playing),
            Change::Jump(on) | Change::Remove(on) => if !ahead(on.entry) {
                return Err(Outcome::Gone);
            },
            Change::Move(to) => if !ahead(to.entry) || to.after.is_some_and(|after| !ahead(after)) {
                return Err(Outcome::Gone);
            },
            // While nothing plays the host's stopped queue is its own: its order and its repeat too.
            Change::Shuffle(_) | Change::Repeat(_) if view.state == Playing::Waiting => return Err(Outcome::Changed),
            Change::Clear(_) | Change::Shuffle(_) | Change::Repeat(_) => {}
            Change::Add(_) | Change::Withdraw(_) => return Err(Outcome::Changed),
        }
        Ok(change)
    }

    /// Send the next change that can still be made, if none is out and the host has been asked
    /// little enough.
    fn pump(&mut self, turn: &mut Turn<'_>) {
        while self.asked.open(turn.now) && let Some(Waiting { from, change, revision, until }) = self.changes.next() {
            let asked = match (&change, revision) {
                (Change::Add(add), _) => Asked::Add(add.handle, add.next),
                (Change::Withdraw(withdraw), _) => Asked::Withdraw(withdraw.pick),
                (steer, revision) => Asked::Steer(steer.clone(), revision.unwrap_or(self.view.revision)),
            };
            let name = self.credits.get(&from.participant).cloned();
            match (self.fit_change(from.participant, asked, turn.now), name) {
                (Ok(_), Some(name)) if turn.now < until => {
                    self.asked.take(turn.now);
                    let op = self.changes.send(Waiting { from, change: change.clone(), revision, until });
                    self.host(turn, ToHost::Apply(app::Apply {
                        run: self.run,
                        op,
                        grant: self.grant.number(),
                        generation: self.generation,
                        participant: from.participant,
                        name,
                        mode: if self.view.state == Playing::Waiting { Mode::Waiting } else { Mode::Playing },
                        change,
                        // A steer's own; an add's or a take back's, the newest the server has.
                        revision: revision.unwrap_or(self.view.revision),
                        clock: self.clock.0,
                        since_ms: turn.now.saturating_sub(self.clock.1),
                        within_ms: until.saturating_sub(turn.now),
                    }));
                    return;
                }
                (Err(outcome), _) => self.tell(turn, from, outcome),
                (Ok(_), _) => self.tell(turn, from, Outcome::Busy),
            }
        }
    }

    // ----- Searches ------------------------------------------------------------------------

    pub fn search(&mut self, turn: &mut Turn<'_>, counters: &mut Counters, conn: ConnId, participant: u64, n: u64, text: &str) {
        let now = turn.now;
        let frozen = self.life.frozen(now);
        let Some(member) = self.members.get_mut(&participant) else { return };
        let refuse = 'checks: {
            if n <= member.last_search {
                break 'checks guest::Why::ReadAgain;
            }
            if n >= NUMBERS_END {
                break 'checks guest::Why::OutOfOrder;
            }
            member.last_search = n;
            if !member.searches.open(now) {
                break 'checks guest::Why::TooFast;
            }
            let Some(text) = Query::typed(text) else { break 'checks guest::Why::Text };
            if frozen || !self.view.search {
                break 'checks guest::Why::SearchUnavailable;
            }
            // A change that waits for the host goes before any search.
            let asked = self.asked.left(now) <= usize::from(self.changes.ready());
            if self.searches.full(participant) || asked || !self.searches_rate.open(now) || !counters.searches.take(now) {
                break 'checks guest::Why::Busy;
            }
            // Only now, when it is sure to go, does it take the place of the member's older
            // one, which is answered no more, and count.
            member.searches.take(now);
            if let Some(older) = self.searches.newer(participant) {
                self.take_back(turn, Unsent::Search(older.query));
            }
            self.searches_rate.take(now);
            self.asked.take(now);
            let query = self.searches.send(participant, n, self.generation, now);
            self.host(turn, ToHost::Search(app::Search {
                run: self.run, query, generation: self.generation, participant, text, within_ms: SEARCH_WITHIN_MS,
            }));
            return;
        };
        turn.guest(conn, ToGuest::No(guest::No { why: refuse, n: Some(n) }));
    }

    pub fn matched(&mut self, turn: &mut Turn<'_>, matches: app::Matches) {
        self.life.heard(turn.now);
        let Some(search) = self.searches.answered(matches.query) else { return };
        // Asked again now, not only when the search was taken: still a member, by this link.
        let Some(member) = self.members.get_mut(&search.participant).filter(|_| search.generation == self.generation) else { return };
        let Some(conn) = member.conn else { return };
        // This answer took the search out, so nothing else will say that it came too late.
        let why = if turn.now >= search.until { guest::Why::SearchSlow } else { guest::Why::SearchUnavailable };
        let Some(found) = matches.found.filter(|_| why != guest::Why::SearchSlow) else {
            turn.guest(conn, ToGuest::No(guest::No { why, n: Some(search.n) }));
            return;
        };
        member.sets.keep(search.query, matches.library, found.iter().map(|song| song.handle).collect(), turn.now);
        turn.guest(conn, ToGuest::Matches(guest::Matches { n: search.n, found }));
    }

    pub fn read(&mut self, turn: &mut Turn<'_>, conn: ConnId, participant: u64, n: Option<u64>) {
        let now = turn.now;
        let Some(member) = self.members.get_mut(&participant) else { return };
        if member.read_at.is_some_and(|at| now < at + READ_EVERY_MS) {
            turn.guest(conn, ToGuest::No(guest::No { why: guest::Why::TooFast, n }));
            return;
        }
        member.read_at = Some(now);
        let was = n.map(|n| (n, member.numbers.look(n, now)));
        turn.guest(conn, ToGuest::View(self.guest_view(now)));
        if let Some((n, taken)) = was {
            self.said(turn, conn, n, taken);
        }
    }

    // ----- Time ----------------------------------------------------------------------------

    /// What has run out, the run itself aside.
    pub fn tick(&mut self, turn: &mut Turn<'_>) {
        let now = turn.now;
        for waiting in self.changes.late(now) {
            self.tell(turn, waiting.from, Outcome::Busy);
        }
        if let Some(out) = self.changes.out().filter(|out| now >= out.waiting.until) {
            let op = out.op;
            let sent = !self.take_back(turn, Unsent::Change(op));
            if let Some(out) = self.changes.give_up(sent) {
                self.tell(turn, out.waiting.from, if sent { Outcome::Unknown } else { Outcome::Busy });
            }
        }
        for search in self.searches.late(now) {
            self.take_back(turn, Unsent::Search(search.query));
            if let Some(conn) = self.members.get(&search.participant).and_then(|member| member.conn) {
                turn.guest(conn, ToGuest::No(guest::No { why: guest::Why::SearchSlow, n: Some(search.n) }));
            }
        }
    }
}

/// What a guest asked for, before it is matched to anything.
#[derive(Clone)]
pub(super) enum Asked {
    /// `next`: before everything ahead.
    Add(Handle, bool),
    Withdraw(SongId),
    /// As it will be sent, but for whether it still fits; and the state the guest pressed on.
    Steer(Change, u64),
}

impl Asked {
    pub fn of(act: guest::Act, revision: u64) -> Self {
        use guest::Act;
        let change = match act {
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
        };
        Self::Steer(change, revision)
    }

    /// A steer's state, which goes with it to the host.
    fn revision(&self) -> Option<u64> {
        if let Self::Steer(_, revision) = self { Some(*revision) } else { None }
    }

    fn steers(&self) -> bool {
        match self {
            Self::Add(_, next) => *next,
            Self::Withdraw(_) => false,
            Self::Steer(..) => true,
        }
    }

    fn transport(&self) -> bool {
        matches!(self, Self::Steer(change, _) if change.transport())
    }
}

fn closed(state: State) -> Outcome {
    if state == State::HostAway { Outcome::HostAway } else { Outcome::Changed }
}

fn credits(view: &HostView) -> impl Iterator<Item = u64> + '_ {
    view.now.iter().filter_map(|now| now.by).chain(view.picks.iter().map(|pick| pick.by)).chain(view.queue.iter().filter_map(|entry| entry.by))
}
