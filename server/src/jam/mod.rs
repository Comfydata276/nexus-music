//! The Jams a backend holds, in memory only (`docs/JAMS.md`). What is allowed is decided in
//! [`nexus_core::nexus::jam`]; here are its lock, its clock, and the way in and out of it.
//!
//! One thing is done at a time, under the Jams' own lock, and what it sends is put in each
//! line's and each guest's own queue before the next. Locks are taken in one order: the Jams',
//! then the account lines', then a queue's. The account lines never take the Jams': they write
//! what happens to them in a [`feed::Feed`]. Nothing is written to a socket or a disk here:
//! what a history keeps is put in its [`history::Book`], for the one thread that writes.

pub(crate) mod door;
pub(crate) mod feed;
pub(crate) mod history;
mod outbox;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use axum::body::Bytes;
use nexus_core::nexus::account::AccountId;
use nexus_core::nexus::jam::Time;
use nexus_core::nexus::jam::app::{FromHost, ToHost, Unsent};
use nexus_core::nexus::jam::guest::{self, Closing, FromGuest, ToGuest};
use nexus_core::nexus::jam::hall::{ConnId, Effect, Hall, Reach};
use nexus_core::nexus::jam::ids::Invitation;
use nexus_core::nexus::line::{Envelope, PlaceId, ServerFrame};
use tokio::time::{Instant, sleep_until};

use crate::live::{Clock, LineKey, Mailbox, Registry};
use feed::Feed;
use outbox::{Kind, Outbox};

pub struct Jams {
    inner: Mutex<Inner>,
    lines: Arc<Registry>,
    feed: Arc<Feed>,
    clock: Clock,
    /// A test's own time, in place of the clock's: none while it is nothing.
    stopped: AtomicU64,
    conns: AtomicU64,
    timer: AtomicBool,
    door: door::Door,
    book: Arc<history::Book>,
}

struct Inner {
    hall: Hall,
    /// The line each Jam's host is on.
    hosts: HashMap<AccountId, (PlaceId, Arc<Mailbox>)>,
    guests: HashMap<ConnId, Arc<Outbox>>,
    /// The deadline the timer last knew of.
    due: Option<Time>,
    book: Arc<history::Book>,
}

/// What a turn may ask for in its middle.
struct Hands<'a> {
    hosts: &'a HashMap<AccountId, (PlaceId, Arc<Mailbox>)>,
}

impl Reach for Hands<'_> {
    fn random(&mut self, bytes: &mut [u8]) -> bool {
        getrandom::fill(bytes).is_ok()
    }

    fn take_back(&mut self, account: AccountId, place: PlaceId, what: Unsent) -> bool {
        self.hosts.get(&account).is_some_and(|(host, output)| *host == place && output.take_back(what))
    }
}

impl Inner {
    fn run(&mut self, act: impl FnOnce(&mut Hall, &mut dyn Reach) -> Vec<Effect>) -> Vec<Effect> {
        act(&mut self.hall, &mut Hands { hosts: &self.hosts })
    }

    /// Put each effect where it is to go, in order. A guest with no room for its own is
    /// closed, which may in turn be something to tell the others.
    fn carry(&mut self, effects: Vec<Effect>, now: Time, line: Option<(PlaceId, &Arc<Mailbox>)>) {
        let mut effects = VecDeque::from(effects);
        while let Some(effect) = effects.pop_front() {
            match effect {
                Effect::Host { account, place, say } => {
                    let output = line.filter(|(here, _)| *here == place).map(|(_, output)| output)
                        .or_else(|| self.hosts.get(&account).filter(|(host, _)| *host == place).map(|(_, output)| output));
                    if let (Some(output), Some(text)) = (output, host_frame(&say)) {
                        output.jam(say.lane(), say.unsent(), text);
                    }
                }
                Effect::Guests { to, say } => {
                    let kind = Kind::of(&say);
                    let Some(text) = outbox::encode(&say) else { continue };
                    for conn in to {
                        if self.guests.get(&conn).is_some_and(|guest| !guest.push(kind, text.clone())) {
                            self.close(conn, Closing::TooSlow);
                            effects.extend(self.run(|hall, reach| hall.gone(conn, now, reach)));
                        }
                    }
                }
                Effect::Close { conn, why } => self.close(conn, why),
                Effect::Keep { account, jam, entry } => {
                    if !self.book.put(account, jam, entry) {
                        effects.extend(self.run(|hall, reach| hall.unwritten(account, jam, true, now, reach)));
                    }
                }
            }
        }
    }

    fn close(&mut self, conn: ConnId, why: Closing) {
        if let Some(guest) = self.guests.remove(&conn) {
            guest.close(why);
        }
    }
}

fn host_frame(say: &ToHost) -> Option<Bytes> {
    let envelope = Envelope::new(&say.encode().ok()?).ok()?;
    ServerFrame::Jam(envelope).encode().ok().map(|body| Bytes::copy_from_slice(body.bytes()))
}

impl Jams {
    /// None: no link can be made of `origin`. `opens_app`: whether the guests' page offers to
    /// open the phone's app.
    pub(crate) fn new(origin: &str, opens_app: bool, lines: Arc<Registry>, feed: Arc<Feed>, clock: Clock) -> Option<Self> {
        let book = Arc::new(history::Book::default());
        let inner = Inner { hall: Hall::new(origin)?, hosts: HashMap::new(), guests: HashMap::new(), due: None, book: book.clone() };
        Some(Self {
            inner: Mutex::new(inner), lines, feed, clock, stopped: AtomicU64::new(0), conns: AtomicU64::new(0), timer: AtomicBool::new(false),
            door: door::Door::new(origin, opens_app), book,
        })
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Time {
        match self.stopped.load(Ordering::Relaxed) {
            0 => Time::try_from(self.clock.at(Instant::now())).unwrap_or(0),
            stopped => stopped,
        }
    }

    /// For a test of what a moment's difference decides, on a machine that may stand still for
    /// seconds: from here on the Jams' time is only what [`Jams::later`] makes it.
    #[doc(hidden)]
    pub fn stop_the_clock(&self) {
        self.stopped.store(self.now().max(1), Ordering::Relaxed);
    }

    #[doc(hidden)]
    pub fn later(&self, ms: Time) {
        self.stopped.fetch_add(ms, Ordering::Relaxed);
        self.tick();
    }

    /// One turn: first all that has happened to the lines, then `act`.
    fn turn(&self, act: impl FnOnce(&mut Inner, Time)) {
        let mut inner = self.inner();
        let now = self.now();
        self.catch_up(&mut inner, self.feed.take(), now);
        act(&mut inner, now);
        self.settle(&mut inner, now);
    }

    fn catch_up(&self, inner: &mut Inner, facts: Vec<(AccountId, nexus_core::nexus::jam::seat::Fact)>, now: Time) {
        for (account, fact) in facts {
            let effects = inner.run(|hall, reach| hall.happened(account, fact, now, reach));
            inner.carry(effects, now, None);
        }
    }

    /// What is followed is what there is a Jam of.
    fn settle(&self, inner: &mut Inner, now: Time) {
        let Inner { hall, hosts, due, .. } = inner;
        self.feed.follow(|account| hall.watches(account).then(|| hall.host_of(account).map(|(device, session, _)| (device, session))));
        hosts.retain(|account, (place, _)| hall.host_of(*account).is_some_and(|(.., host)| host == *place));
        let next = hall.due(now);
        if std::mem::replace(due, next) != next {
            self.feed.wake.notify_one();
        }
    }

    /// A Jam message read on an account's line. What cannot be read is answered, and costs
    /// nothing else.
    /// What came on a line that asked for Jams; none, if it could not even be read that far.
    pub(crate) fn host(&self, key: LineKey, message: Option<&Envelope>) {
        let said = message.and_then(|message| FromHost::read(message.bytes()).ok());
        let mut inner = self.inner();
        // The line as it is now, with all that led to it, in one look at the lines.
        let Some((who, output, facts)) = self.lines.jam_line(key, &self.feed) else { return };
        let now = self.now();
        self.catch_up(&mut inner, facts, now);
        let effects = match said {
            Some(said) => inner.run(|hall, reach| hall.host(who, said, now, reach)),
            None => inner.hall.unreadable(who),
        };
        inner.carry(effects, now, Some((who.place, &output)));
        if inner.hall.host_of(who.account).is_some_and(|(.., place)| place == who.place) {
            inner.hosts.insert(who.account, (who.place, output));
        }
        self.settle(&mut inner, now);
    }

    /// Start, once, the task that keeps the Jams' deadlines and hears of the lines, and the one
    /// that has their histories written.
    pub(crate) fn keep_time(self: &Arc<Self>) {
        if !self.timer.swap(true, Ordering::AcqRel) {
            tokio::spawn(run_timer(Arc::downgrade(self), self.feed.clone()));
            tokio::spawn(history::run(Arc::downgrade(self), self.book.clone()));
        }
    }

    fn due(&self) -> Option<Instant> {
        if self.stopped.load(Ordering::Relaxed) != 0 {
            return None;
        }
        let due = self.inner().hall.due(self.now())?;
        Some(self.clock.instant(due.try_into().ok()?))
    }

    fn tick(&self) {
        self.turn(|inner, now| {
            let effects = inner.run(|hall, reach| hall.tick(now, reach));
            inner.carry(effects, now, None);
        });
    }

    /// A guest's connection by this link, until the handle is dropped.
    #[doc(hidden)]
    pub fn open(self: &Arc<Self>, invitation: &Invitation) -> Result<GuestLine, guest::Why> {
        let conn = ConnId(self.conns.fetch_add(1, Ordering::Relaxed));
        let outbox = Arc::new(Outbox::default());
        let mut done = Err(guest::Why::Unavailable);
        self.turn(|inner, now| {
            done = inner.hall.open(conn, invitation, now).map(|effects| {
                inner.guests.insert(conn, outbox.clone());
                inner.carry(effects, now, None);
            });
        });
        done.map(|()| GuestLine { jams: self.clone(), conn, outbox, came_in: AtomicBool::new(false) })
    }

    /// Count one page or socket asked for by this link. False: there have been too many.
    fn knock(&self, invitation: &Invitation) -> bool {
        let now = self.now();
        self.inner().hall.knock(invitation, now)
    }

    /// Whether the Jam behind this link keeps a history. None: there is no Jam behind it.
    fn recorded(&self, invitation: &Invitation) -> Option<bool> {
        let now = self.now();
        self.inner().hall.is_recorded(invitation, now)
    }

    /// How many guests are connected, over all Jams.
    #[doc(hidden)]
    pub fn here(&self) -> usize {
        self.inner().guests.len()
    }

    /// Every place at the guests' own door, held until this is dropped.
    #[doc(hidden)]
    pub fn fill_door(&self) -> impl Drop + use<> {
        self.door.fill()
    }

    /// The Jams there are, and the places taken in them.
    #[doc(hidden)]
    pub fn totals(&self) -> (usize, usize) {
        self.inner().hall.totals()
    }
}

/// One guest's side of the server, whatever carries it.
#[doc(hidden)]
pub struct GuestLine {
    jams: Arc<Jams>,
    conn: ConnId,
    outbox: Arc<Outbox>,
    came_in: AtomicBool,
}

impl GuestLine {
    pub fn say(&self, said: FromGuest) {
        self.jams.turn(|inner, now| {
            let effects = inner.run(|hall, reach| hall.guest(self.conn, said, now, reach));
            inner.carry(effects, now, None);
            if inner.hall.is_in(self.conn) {
                self.came_in.store(true, Ordering::Relaxed);
            }
        });
    }

    /// Whether it has ever been in the Jam, and was not only an opening.
    fn came_in(&self) -> bool {
        self.came_in.load(Ordering::Relaxed)
    }

    /// The next thing it is told, as it is written; or why it is closed.
    pub async fn next(&self) -> Result<ToGuest, Closing> {
        let text = self.outbox.next().await?;
        Ok(ToGuest::read(&text.text).expect("the server's own frame"))
    }

    pub fn closed(&self) -> Option<Closing> {
        self.outbox.closed()
    }
}

impl Drop for GuestLine {
    fn drop(&mut self) {
        self.jams.turn(|inner, now| {
            inner.guests.remove(&self.conn);
            let effects = inner.run(|hall, reach| hall.gone(self.conn, now, reach));
            inner.carry(effects, now, None);
        });
    }
}

async fn run_timer(jams: Weak<Jams>, feed: Arc<Feed>) {
    loop {
        let notified = feed.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let Some(due) = jams.upgrade().map(|jams| jams.due()) else { return };
        match due {
            Some(at) => {
                tokio::select! {
                    () = sleep_until(at) => {}
                    () = &mut notified => {}
                }
            }
            None => notified.await,
        }
        let Some(jams) = jams.upgrade() else { return };
        jams.tick();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the hall is told has been taken back never goes, and is the host's own line's.
    #[tokio::test]
    async fn a_message_taken_back_never_goes() {
        let (account, place, other) = (AccountId::new(1).unwrap(), PlaceId::from_bytes([2; 16]), PlaceId::from_bytes([3; 16]));
        let output = Arc::new(Mailbox::default());
        let hosts = HashMap::from([(account, (place, output.clone()))]);
        let mut hands = Hands { hosts: &hosts };
        assert!(output.jam(1, Some(Unsent::Change(4)), Bytes::from_static(b"change")));
        assert!(output.jam(0, None, Bytes::from_static(b"answer")));
        assert!(!hands.take_back(account, other, Unsent::Change(4)), "not that line's");
        assert!(!hands.take_back(account, place, Unsent::Change(5)), "not that change");
        assert!(hands.take_back(account, place, Unsent::Change(4)));
        assert!(!hands.take_back(account, place, Unsent::Change(4)), "once");
        assert_eq!(output.waiting_jam(), 1);
    }
}
