//! Joining, the line and its way back, being out of sight, and every way out.

use super::shown::{End, Stage, Stands};
use super::{AGAIN, BEAT, CLEAR_AGE, DEAD, Do, GAP, HELD, HIDDEN, InJam, Joined, LOADS, OneLine, PLAY_AGE, READ_EVERY, SEARCH_FROM, STALE, STOOD, Said, UNEVEN, Wrong, words};
use crate::nexus::jam::Time;
use crate::nexus::jam::form::Nothing;
use crate::nexus::jam::guest::{self, Closing, FromGuest, No, State, ToGuest, View, Welcome, Why};
use crate::nexus::jam::ids::Link;
use crate::nexus::jam::limits::{NAME_BYTES, NAME_CHARS};
use crate::nexus::jam::text::{Label, Typed};

fn fits(name: &str) -> bool {
    name.chars().count() <= NAME_CHARS && name.len() <= NAME_BYTES
}

/// An account's name as the name box may start with it, or nothing: never an address, never a
/// part of a name, and never one the server would refuse.
pub(super) fn usable(name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if !fits(&name) || name.contains('@') {
        return String::new();
    }
    Label::typed(&name).map_or(String::new(), |label| label.as_str().to_owned())
}

impl Joined {
    // ----- Joining ---------------------------------------------------------------------------

    pub(super) fn join(&mut self, link: &str, name: &str) {
        if !matches!(self.stage, Stage::Door | Stage::Over) {
            return;
        }
        let (parsed, name) = (Link::parse(link), name.trim());
        let door = &mut self.door;
        door.wrong = Wrong {
            link: parsed.is_none().then_some(words::NOT_A_LINK),
            name: if name.is_empty() {
                Some(words::NAME_NONE)
            } else if !fits(name) {
                Some(words::NAME_LONG)
            } else {
                Label::typed(name).is_none().then_some(words::NAME_REFUSED)
            },
            ..Wrong::default()
        };
        door.link_text = parsed.as_ref().map_or_else(|| link.trim().to_owned(), Link::text);
        door.name = name.to_owned();
        door.link = parsed;
        self.ended = None;
        self.say_nothing();
        self.stage = Stage::Door;
        if self.door.wrong.link.is_some() || self.door.wrong.name.is_some() {
            return;
        }
        (self.stage, self.stale, self.tries, self.lost, self.proof) = (Stage::Joining, false, 0, None, None);
        self.no_jam();
        self.open();
    }

    pub(super) fn leave(&mut self) {
        if !matches!(self.stage, Stage::Joining | Stage::In) {
            return;
        }
        // Whatever the line is doing, the person has left: nothing of it is heard any more. The
        // goodbye goes by itself, if the line takes it, before all else that waited.
        if let Some(line) = self.line.take_if(|line| line.open) {
            self.leaving.push((line.id, self.now.max(self.jam.gap)));
        }
        if self.stage == Stage::In {
            self.out(End::Left);
        } else {
            self.at_the_door(Wrong::default());
        }
        self.goodbye();
    }

    /// Every goodbye that is still owed, now: what the app does next cuts its lines or ends these
    /// rules. (A server that finds one word too many in a second drops the line, which gives the
    /// place back all the same, only later.)
    pub(super) fn goodbye_now(&mut self) {
        self.leaving.iter_mut().for_each(|(_, at)| *at = self.now);
        self.goodbye();
    }

    pub(super) fn goodbye(&mut self) {
        let now = self.now;
        let (due, wait) = self.leaving.drain(..).partition(|(_, at)| *at <= now);
        self.leaving = wait;
        let due: Vec<(u64, Time)> = due;
        for (line, _) in due {
            self.put(line, &FromGuest::Leave(Nothing {}));
            self.todo.push(Do::Close { line });
        }
    }

    // ----- Every way out ---------------------------------------------------------------------

    /// Out of the Jam. One who can join again by the same link has it still, with the name: back
    /// in is one press.
    pub(super) fn out(&mut self, why: End) {
        if self.stage != Stage::In {
            // It was never shown to have been in.
            return self.at_the_door(match why {
                End::LinkReplaced => Wrong { link: Some(words::DEAD_LINK), ..Wrong::default() },
                End::Unreadable => Wrong { other: Some(words::NEEDS_NEWER), browser: true, ..Wrong::default() },
                why => Wrong { other: Some(words::ended(why)), ..Wrong::default() },
            });
        }
        self.at_the_door(Wrong::default());
        if why == End::Left {
            // They did it themselves: there is nothing to press away.
            return self.say(words::ended(why));
        }
        (self.stage, self.ended) = (Stage::Over, Some(why));
        if !why.again() {
            self.door.link_text.clear();
        }
    }

    /// Nothing of the last Jam. How often its search box was filled is counted on: an app knows
    /// the next time by its number.
    fn no_jam(&mut self) {
        let set = self.jam.find.set;
        self.jam = InJam::default();
        self.jam.find.set = set;
    }

    fn at_the_door(&mut self, wrong: Wrong) {
        self.forget();
        (self.stage, self.proof, self.hiding, self.lost, self.tries, self.stale) = (Stage::Door, None, None, None, 0, false);
        self.door.wrong = wrong;
        self.no_jam();
        self.say_nothing();
    }

    // ----- The line --------------------------------------------------------------------------

    /// Nothing more of this line, nor of what waited to be said on it.
    fn forget(&mut self) {
        if let Some(line) = self.line.take() {
            self.todo.push(Do::Close { line: line.id });
        }
        // (Being out of sight has its own deadline, which no line's coming or going changes.)
        (self.inside, self.later) = (false, None);
        let jam = &mut self.jam;
        (jam.reading, jam.read_for, jam.find.later) = (None, None, None);
        jam.sending.clear();
        jam.jobs.iter_mut().for_each(|job| job.wait = None);
    }

    pub(super) fn open(&mut self) {
        self.forget();
        let Some(link) = self.door.link.clone() else { return };
        // Nobody looks: nothing is opened, and being seen again opens it.
        if self.hidden {
            return;
        }
        self.lines += 1;
        self.line = Some(OneLine { id: self.lines, open: false, slow: false, heard: self.now, beaten: self.now, unanswered: false });
        self.todo.push(Do::Open { line: self.lines, link });
    }

    pub(super) fn opened(&mut self) {
        // Hidden while it opened: nothing is said on it, and being seen again asks.
        if self.hidden {
            return self.forget();
        }
        let hello = match self.proof {
            Some(proof) => FromGuest::Resume(guest::Resume { proof }),
            None => FromGuest::Join(guest::Join { name: Typed::new(&self.door.name), terms: guest::TERMS }),
        };
        let Some(line) = &mut self.line else { return };
        line.open = true;
        let id = line.id;
        self.put(id, &hello);
        self.jam.gap = self.now + GAP;
    }

    fn put(&mut self, line: u64, said: &FromGuest) {
        if let Some(text) = said.encode().ok().and_then(|body| String::from_utf8(body.bytes().to_vec()).ok()) {
            self.todo.push(Do::Send { line, text });
        }
    }

    /// The line is gone and the place is held: it is asked for again, at first soon, and by each
    /// app at its own moment.
    pub(super) fn come_back(&mut self, soon: bool) {
        self.stood();
        self.stop();
        self.forget();
        if !matches!(self.stage, Stage::In | Stage::Joining) {
            return;
        }
        self.lost.get_or_insert(self.now);
        self.stale = true;
        self.say_nothing();
        self.no_more_playing();
        self.look_lost();
        if self.hidden {
            return;
        }
        let wait = if soon {
            100 + (self.luck() * 800.0) as Time
        } else {
            let wait = (1_000 << self.tries.min(4)).min(15_000);
            self.tries += 1;
            self.spread(wait)
        };
        self.later = Some(self.now + wait);
    }

    /// A line that has stood for a while is a good one: the next loss is tried again soon.
    fn stood(&mut self) {
        if self.inside && self.now.saturating_sub(self.came_at) > STOOD {
            self.tries = 0;
        }
    }

    /// What is shown is not live from here on.
    fn stop(&mut self) {
        if self.live() {
            self.stopped = self.now;
        }
    }

    /// One that comes due while nobody looks waits until somebody does.
    pub(super) fn retry(&mut self) {
        self.later = None;
        if !self.hidden {
            self.open();
        }
    }

    pub(super) fn line_gone(&mut self) {
        let (slow, opened) = self.line.take().map_or((false, false), |line| (line.slow, line.open));
        self.line_lost(slow, opened);
    }

    fn line_lost(&mut self, slow: bool, opened: bool) {
        if self.proof.is_some() {
            // For as long as its place can be held, which is as long as the Jam may last; and,
            // after a sleep, a few times whatever the clock says.
            if self.tries > 3 && self.lost.is_some_and(|lost| self.now - lost > HELD) {
                return self.out(End::Lost);
            }
            return self.come_back(false);
        }
        self.forget();
        // Another was let in to speak before this one had: it has joined nothing, and asks again.
        // Any other loss may have been a joining whose answer was lost, and is left to the person.
        if !slow {
            return self.refuse(if opened { words::LOST } else { words::UNREACHED });
        }
        self.tries += 1;
        if self.tries > 3 {
            return self.refuse(words::BUSY);
        }
        self.later = Some(self.now + self.spread_of_a_joining());
    }

    fn spread_of_a_joining(&mut self) -> Time {
        self.spread(1_000 << self.tries)
    }

    fn refuse(&mut self, words: &'static str) {
        self.at_the_door(Wrong { other: Some(words), ..Wrong::default() });
    }

    /// The door answered, and opened no socket.
    pub(super) fn turned_away(&mut self, status: u16) {
        self.line = None;
        if self.proof.is_some() {
            return self.line_lost(false, false);
        }
        self.at_the_door(match status {
            404 => Wrong { link: Some(words::DEAD_LINK), ..Wrong::default() },
            429 | 503 => Wrong { other: Some(words::BUSY), ..Wrong::default() },
            400 | 403 => Wrong { other: Some(words::NOT_FROM_THE_APP), browser: true, ..Wrong::default() },
            // What stands before the server answered: the server itself did not.
            502 | 504 => Wrong { other: Some(words::UNREACHED), ..Wrong::default() },
            _ => Wrong { other: Some(words::LOST), ..Wrong::default() },
        });
    }

    // ----- Whether it is there ---------------------------------------------------------------

    pub(super) fn clock(&self) -> Option<Time> {
        let line = self.line.as_ref()?;
        Some(match (self.inside, line.unanswered) {
            (false, _) => line.heard + DEAD,
            (true, true) => line.beaten + if self.stale { DEAD } else { STALE },
            (true, false) => line.beaten + BEAT,
        })
    }

    /// A line that does not answer is not shown as live, and soon is none.
    pub(super) fn ask_whether_it_is_there(&mut self) {
        let Some(line) = &self.line else { return };
        if !self.inside {
            return self.line_lost(false, line.open);
        }
        if !line.unanswered {
            return self.beat();
        }
        if self.now - line.beaten >= DEAD {
            return self.come_back(false);
        }
        self.stop();
        self.stale = true;
        self.say_nothing();
    }

    fn beat(&mut self) {
        if let Some(line) = &mut self.line {
            (line.beaten, line.unanswered) = (self.now, true);
        }
        self.send(Said::Frame(FromGuest::Beat(Nothing {})));
    }

    // ----- What is heard ---------------------------------------------------------------------

    pub(super) fn hear(&mut self, body: &[u8]) {
        let Some(line) = &mut self.line else { return };
        (line.heard, line.unanswered) = (self.now, false);
        // A server older or newer than this app: asking again would only bring the same.
        let Ok(told) = ToGuest::read(body) else { return self.out(End::Unreadable) };
        match told {
            ToGuest::Welcome(welcome) => return self.welcome(welcome),
            ToGuest::Over(over) => return self.over(over.why),
            ToGuest::No(no) if !self.inside => return self.refused(no.why),
            _ if !self.inside => return,
            _ => {}
        }
        if self.stale {
            // It was only slow. What waited goes, and what is out has its time again.
            self.stale = false;
            self.say_nothing();
            self.work();
            self.search_goes_on();
        }
        match told {
            ToGuest::View(view) => self.show(view),
            ToGuest::Cover(cover) => self.jam.art = Some((cover.song, cover.pixels.rgb().into())),
            ToGuest::Result(told) => self.changed(told.n, told.outcome),
            ToGuest::Matches(matches) => self.matched(matches),
            ToGuest::No(no) => self.no(no),
            ToGuest::Welcome(_) | ToGuest::Over(_) | ToGuest::Pending(_) | ToGuest::Beat(_) => {}
        }
    }

    fn over(&mut self, why: Closing) {
        let why = match why {
            Closing::Ended => End::Ended,
            Closing::LinkReplaced => End::LinkReplaced,
            Closing::Removed => End::Removed,
            Closing::Left => End::Left,
            // Only this app has the proof, and it has one line: whoever has it now, it is not
            // for this one to take it back.
            Closing::Replaced => End::PlaceGone,
            Closing::Unreadable => End::Unreadable,
            // The end of the line, which is said next, and not of the place.
            Closing::Silent | Closing::TooMany | Closing::TooSlow => {
                if let Some(line) = &mut self.line {
                    line.slow = why == Closing::TooSlow;
                }
                return;
            }
        };
        self.out(why);
    }

    /// The answer to joining, or to coming back, when it is no.
    fn refused(&mut self, why: Why) {
        if self.proof.is_some() {
            return match why {
                // Busy says nothing of a place already held: it is asked for again as after any loss.
                Why::Busy => self.line_lost(false, true),
                Why::Unavailable => self.out(End::EndedOrReplaced),
                _ => self.out(End::PlaceGone),
            };
        }
        self.at_the_door(match why {
            Why::Unavailable => Wrong { link: Some(words::DEAD_LINK), ..Wrong::default() },
            Why::Name => Wrong { name: Some(words::NAME_REFUSED), ..Wrong::default() },
            Why::Terms => Wrong { other: Some(words::NEEDS_NEWER), browser: true, ..Wrong::default() },
            Why::Full => Wrong { other: Some(words::FULL_JAM), ..Wrong::default() },
            Why::Busy => Wrong { other: Some(words::BUSY), ..Wrong::default() },
            _ => Wrong { other: Some(words::LOST), ..Wrong::default() },
        });
    }

    fn welcome(&mut self, told: Welcome) {
        self.proof = Some(told.proof);
        // An answer that comes while nobody looks: the new proof is kept, the line let go at
        // once, and nothing else is done with it. Seen again, the app asks for its place, once,
        // with that proof.
        if self.hidden {
            if self.stage == Stage::In {
                self.jam.me = Some(told);
            }
            (self.lost, self.tries) = (None, 0);
            return self.forget();
        }
        (self.inside, self.stale, self.lost, self.came_at) = (true, false, None, self.now);
        let next = told.next;
        let jam = &mut self.jam;
        (jam.seen, jam.read_tries, jam.next_change) = (None, 0, next);
        jam.find.next = told.next_search.max(SEARCH_FROM);
        jam.me = Some(told);
        // Being heard from says that the new proof has come, and ends the old one.
        self.beat();
        if self.stage == Stage::In {
            self.say(words::CONNECTED);
        }
        // A Clear, and the jump of a Play now, must never go off on return. Only one known to have
        // reached the server is kept, to ask what became of it. Other unheard changes keep their
        // targets.
        self.retire(|job| job.never_late() && !(job.n != 0 && job.n < next));
        self.jam.late.retain(|n, _| *n < next);
        if let Some(job) = self.jam.jobs.front_mut().filter(|job| job.n != 0) {
            let n = job.n;
            if next <= n {
                job.n = 0;
            } else {
                self.read(Some(n), 0);
            }
        }
        self.work();
        self.search_goes_on();
    }

    fn show(&mut self, told: View) {
        let jam = &mut self.jam;
        if jam.seen.is_some_and(|seen| told.n < seen) {
            return;
        }
        if told.state != State::Radio {
            jam.silenced = false;
        }
        jam.loading = jam.loads(&told, self.now);
        jam.hushed &= !told.now.as_ref().is_some_and(|now| now.sounding);
        (jam.seen, jam.since, jam.view) = (Some(told.n), self.now, Some(told));
        // In begins with something to show, and with what guests may do known.
        if self.stage == Stage::Joining {
            self.stage = Stage::In;
            if let Some(words) = self.jam.me.as_ref().map(|me| words::in_as(me.name.as_str())) {
                self.say(words);
            }
        }
        if std::mem::take(&mut self.jam.cleared) {
            self.say(words::CLEARED);
        }
        self.prune();
        // One that has been taken back, or has played, can be added again.
        let gone: Vec<_> = self.jam.find.found.iter().flatten().filter(|song| !self.has_own(song.title.as_str(), song.artist.as_str())).map(|song| song.handle).collect();
        for handle in gone {
            if self.jam.songs.get(&handle) == Some(&Stands::Added) {
                self.jam.songs.remove(&handle);
            }
        }
        self.work();
    }

    fn no(&mut self, No { why, n }: No) {
        let ours = n.is_some_and(|n| self.jam.jobs.front().is_some_and(|job| job.n == n && n != 0));
        if why == Why::OutOfOrder {
            // The numbers are not the server's. Coming back brings the right ones.
            if let (true, Some(n), Some(job)) = (ours, n, self.jam.jobs.front_mut()) {
                job.tries += 1;
                if job.tries > AGAIN.len() {
                    self.changed(n, guest::Outcome::Unknown);
                }
            }
            return self.come_back(false);
        }
        if why == Why::TooFast && (ours || n.is_none()) {
            // It was asked too soon for the list, or for what became of a change.
            if let Some(wait) = AGAIN.get(self.jam.read_tries) {
                self.jam.read_tries += 1;
                let wait = self.spread(*wait);
                return self.read(n, wait);
            }
            self.jam.read_tries = 0;
        }
        match n {
            // What became of it is no longer known, or not to be had.
            Some(n) if ours => self.changed(n, guest::Outcome::Unknown),
            Some(n) => self.not_searched(why, n),
            None => {}
        }
    }

    // ----- What is sent ----------------------------------------------------------------------

    /// No more than the server takes in a second, whatever is pressed.
    pub(super) fn send(&mut self, said: Said) {
        self.jam.sending.push_back(said);
        if self.now >= self.jam.gap {
            self.flush();
        }
    }

    pub(super) fn flush(&mut self) {
        let Some(line) = self.line.as_ref().filter(|line| line.open).map(|line| line.id) else { return };
        let Some(said) = self.jam.sending.pop_front() else { return };
        let frame = match said {
            Said::Frame(frame) => frame,
            Said::Job => {
                // A phone can wake on the same socket with this overdue. It is retired before it
                // takes a number, even after a brief hide.
                let (now, hidden) = (self.now, self.hidden);
                let old = |job: &super::Job| now - job.asked;
                let late = |job: &super::Job| job.is_clear() && (job.hidden || hidden || old(job) > CLEAR_AGE) || job.is_playing() && old(job) > PLAY_AGE;
                if self.jam.jobs.front().is_some_and(late) {
                    self.give_up(0);
                    return self.work();
                }
                match self.number() {
                    Some(frame) => frame,
                    None => return,
                }
            }
        };
        self.jam.gap = self.now + GAP;
        self.put(line, &frame);
    }

    /// The state again, and what became of one change: once a second at most.
    pub(super) fn read(&mut self, n: Option<u64>, wait: Time) {
        let jam = &mut self.jam;
        if n.is_some() {
            jam.read_for = n;
        }
        if jam.reading.is_none() {
            jam.reading = Some((self.now + wait).max(jam.read_at.map_or(0, |at| at + READ_EVERY)));
        }
    }

    pub(super) fn read_now(&mut self) {
        let jam = &mut self.jam;
        (jam.reading, jam.read_at) = (None, Some(self.now));
        let n = jam.read_for.take();
        self.send(Said::Frame(FromGuest::Read(guest::Read { n })));
    }

    // ----- In sight and out of it ------------------------------------------------------------

    /// Out of sight it lets go of the line after a little, and its place is held.
    pub(super) fn put_away(&mut self) {
        self.hiding = Some(self.now + HIDDEN).filter(|_| self.stage != Stage::Door && self.stage != Stage::Over);
        self.jam.jobs.iter_mut().filter(|job| job.is_clear() && job.n == 0).for_each(|job| job.hidden = true);
        self.no_more_playing();
        if let Some(look) = &mut self.jam.find.look {
            look.put_away = true;
        }
        self.retire(|job| job.is_playing() && job.n == 0);
        self.work();
    }

    /// In sight again, or on the network: it asks for its place, if the line it had is gone.
    pub(super) fn seen_again(&mut self) {
        // Out of sight still (the network came back, say): the half minute runs on.
        if self.hidden {
            return;
        }
        self.hiding = None;
        if !matches!(self.stage, Stage::In | Stage::Joining) {
            return;
        }
        // (One it still has is asked at once, by the clock.)
        if self.line.is_some() {
            return;
        }
        // A Join that never went out goes now, or when its wait is over.
        if self.proof.is_none() {
            if self.later.is_none() {
                self.retry();
            }
            return;
        }
        self.tries = 0;
        self.come_back(true);
    }
}

impl InJam {
    /// Until when what `told` shows as silent counts as playing: the host says a song is silent
    /// until its player has it, and that is no pause if the one before it played.
    fn loads(&self, told: &View, now: Time) -> Option<Time> {
        let song = told.now.as_ref().filter(|song| !song.sounding)?;
        // (What came while the line was gone is not known.)
        let was = self.view.as_ref().filter(|_| self.seen.is_some())?.now.as_ref()?;
        let played = was.sounding && !self.hushed;
        // One that is played over again keeps its number, and is at its beginning.
        if song.song != was.song || played && song.position_ms == 0 {
            return (played || self.loading.is_some()).then_some(now + LOADS);
        }
        // Further on, by no more than there was time to hear: it was played, and is paused. Otherwise it was
        // only put there (one that goes on from where it was left is said at 0 first), or is said once more.
        let heard = song.position_ms > was.position_ms && song.position_ms <= was.position_ms + (now - self.since) + UNEVEN;
        self.loading.filter(|_| !heard)
    }
}

impl End {
    pub(super) fn again(self) -> bool {
        matches!(self, Self::Left | Self::Lost | Self::PlaceGone)
    }
}
