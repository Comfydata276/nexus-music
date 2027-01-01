//! The part of requests that goes on by itself: telling Aurral what was written down, and
//! looking how it is doing. One of each at a time, for everybody.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_core::nexus::admin::asks::Retry;
use nexus_core::nexus::asks::{Mbid, Refusal, RowId, State, What, Why};
use nexus_core::nexus::kept::Account;
use nexus_core::nexus::music::{OwnLogin, SealingKey, own_login};
use tokio::sync::Notify;

use super::Asks;
use super::aurral::{Aurral, Doing, End, Fetch, Told, Trouble, Who};
use super::held;
use super::rows::{self, Cancel, Job, Kept, Pace};
use crate::accounts::rows as account_rows;
use crate::music::aurral::Login;
use crate::store::keeper::Keeper;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
/// Looks at Aurral: while somebody has Requests open, while anything is on its way, and else. One
/// that failed is looked at when its time has come, and not at the last of these.
const LOOK_WATCHED: Duration = Duration::from_secs(10);
const LOOK_OFTEN: Duration = Duration::from_secs(60);
const LOOK_SELDOM: Duration = Duration::from_secs(60 * 60);
/// How long one question for the list counts as somebody having it open: a little over the
/// pace at which an open page asks.
const WATCHED_FOR: Duration = Duration::from_secs(15);
/// After an answer that may be better next time; then it is given up.
const AGAIN_AFTER: [u64; 3] = [MINUTE, 5 * MINUTE, 30 * MINUTE];
/// After a download that broke off, or that nobody would send: whatever went away has a while to
/// come back. Aurral itself tries such a thing again after a day at the soonest. Then it is the
/// person's to say, with "Try now".
///
/// A break that is only guessed (`End::Guessed`) may be a file that came and was refused, and a try
/// makes Aurral fetch that same file again. So a second guess ends the tries, whichever of these it
/// came after. A try that named no file fetched nothing: who sends it is away, and they go on.
const BROKE_OFF_AGAIN: [u64; 3] = [2 * MINUTE, 10 * MINUTE, HOUR];
/// While Aurral does not answer at all: nothing is given up for that.
const AWAY: [u64; 4] = [5, 15, 30, 60];
/// A song Aurral gave no job for is asked about this often.
const NO_JOB_EVERY: u64 = 10 * MINUTE;
/// And for so long, before it is said that we could not get it: with no job there is nothing in Aurral
/// that could say so.
const NO_JOB_FOR: u64 = 24 * HOUR;
/// How long Aurral may take to put a finished download in its library.
const PUT_AWAY_WITHIN: u64 = HOUR;
/// "Do we have it" is a call for each song: so many at one look, the rest at the next. With the
/// handful of others and a look every 10 seconds that is about half of the 5,000 calls Aurral
/// allows one account in 15 minutes.
const OWNED_AT_ONCE: usize = 20;
/// Between two things Aurral is told of: a long list leaves the person's own apps their share of
/// those 5,000.
const BETWEEN_SENDS: Duration = Duration::from_millis(250);
/// Seven wrong passwords and Aurral refuses even the right one for some 13 minutes, so that the
/// person's own apps stop too. One that was refused is therefore not tried again for this long,
/// or until they have another.
const TURNED_AWAY_FOR: u64 = 15 * MINUTE;
/// A song may go from one of Aurral's lists to another between two of our questions, so only
/// one that is in none of them twice running has gone.
const GONE_AFTER: u32 = 2;

pub(super) struct Shared {
    send: Notify,
    pub(super) look: Notify,
    watched: Mutex<Option<Instant>>,
    /// Held while Aurral is told something that depends on who else wants the same: a row that
    /// is just being told may be about to share the job another gives up.
    pub(super) turn: tokio::sync::Mutex<()>,
    pub(super) held: held::Shared,
    seen: Mutex<Seen>,
    /// Whose login Aurral refused: which one of theirs, and until when it is not tried.
    away: Mutex<HashMap<u64, (u64, u64)>>,
    /// No look until then, and how many have failed running: Aurral does not answer, has had
    /// enough of the admin's calls, or refuses the admin.
    quiet: Mutex<(u64, usize)>,
}

/// What a look remembers of those before it. Lost with a restart, which only starts the
/// counting again.
#[derive(Default)]
struct Seen {
    missing: HashMap<RowId, u32>,
    /// Since when all that was fetched for it has ended, and is not in the library.
    done: HashMap<RowId, u64>,
    /// How often running its download has broken off, and was tried again by itself.
    broke: HashMap<RowId, Tries>,
    /// The jobs of an album on its way that named the file they were downloading, by number.
    begun: HashMap<RowId, HashSet<String>>,
}

/// The tries a row has had by itself since its download first broke off.
#[derive(Clone, Copy, Default)]
struct Tries {
    times: usize,
    /// Aurral has said that it broke off.
    named: bool,
    /// It was guessed to have: the next guess is the last.
    guessed: bool,
}

impl Default for Shared {
    fn default() -> Self {
        Self { send: Notify::new(), look: Notify::new(), watched: Mutex::default(), turn: Default::default(), held: Default::default(), seen: Mutex::default(), away: Mutex::default(), quiet: Mutex::default() }
    }
}

impl Shared {
    pub(super) fn wake(&self) { self.send.notify_one(); }

    /// Somebody has the list open.
    pub(super) fn watch(&self) {
        let before = self.watched.lock().unwrap().replace(Instant::now() + WATCHED_FOR);
        if before.is_none_or(|until| until < Instant::now()) { self.look.notify_one(); }
    }

    fn is_watched(&self) -> bool { self.watched.lock().unwrap().is_some_and(|until| until >= Instant::now()) }

    pub(super) fn turn_away(&self, account: u64, login: u64, now: u64) {
        self.away.lock().unwrap().insert(account, (login, now + TURNED_AWAY_FOR));
    }

    /// Notes which jobs of these albums are being downloaded. When an album's folder ends early,
    /// Aurral lets the rest of its songs go, to be looked for singly, and wipes the file's name from
    /// each: once such a song has failed, only this tells it from one that nobody had.
    ///
    /// Not one whose file is `held` for a check, nor one whose file from the album's folder failed
    /// verification: neither download broke off.
    fn note_begun(
        &self, albums: &[(RowId, Mbid)], running: &HashMap<String, Fetch>,
        pending: Option<&HashMap<String, Fetch>>, held: &HashMap<String, Doing>,
    ) {
        let mut seen = self.seen.lock().unwrap();
        for (row, album) in albums {
            let begun = seen.begun.entry(*row).or_default();
            let wrong = |job: &str| running.get(job).is_some_and(|fetch| fetch.wrong_album_file)
                || pending.is_some_and(|pending| pending.get(job).is_some_and(|fetch| fetch.wrong_album_file));
            begun.retain(|job| !held.contains_key(job) && !wrong(job));
            begun.extend(running.iter().filter(|(_, job)| job.begun && job.album.as_ref() == Some(album)).map(|(id, _)| id.clone()));
        }
    }

    fn saw_begun(&self, row: RowId, job: &str) -> bool {
        self.seen.lock().unwrap().begun.get(&row).is_some_and(|begun| begun.contains(job))
    }

    /// Taken off, or asked for again by the person: what broke off before no longer counts.
    pub(super) fn start_anew(&self, row: RowId) {
        let mut seen = self.seen.lock().unwrap();
        seen.broke.remove(&row);
        seen.begun.remove(&row);
    }

    /// What this server knows of a row it is trying again by itself, for the admin's page.
    pub(super) fn retry_of(&self, row: &Kept, now: u64) -> Option<Retry> {
        if !row.state.open() || row.state == State::NotOut { return None; }
        let count = |n: usize, max: usize| (n > 0 && n <= max).then_some((n as u8, max as u8));
        let next_ms = (row.state == State::Asked && row.next_ms > now).then_some(row.next_ms);
        let broke = || self.seen.lock().unwrap().broke.get(&row.row).copied()
            .and_then(|tries| count(tries.times, BROKE_OFF_AGAIN.len()));
        let pair = if row.state == State::Asked && row.why != Some(Why::Interrupted) {
            count(row.tries as usize, AGAIN_AFTER.len()).or_else(|| next_ms.and_then(|_| broke()))
        } else {
            broke()
        };
        let (number, of) = match pair { Some((n, max)) => (Some(n), Some(max)), None => (None, None) };
        (number.is_some() || next_ms.is_some()).then_some(Retry { number, of, next_ms })
    }

    /// When a row that a look found so is to be tried again by itself, if it is. Only one that was
    /// on its way: what is over, and is looked at again now and then, is its owner's to ask for.
    ///
    /// A try that finds nobody right after a download broke off says only that whoever had it is
    /// still away: `how` goes on saying that it broke off. Not where its `ends` are files that were
    /// refused, or may have been for the second time: then it could not be got. Of an album one
    /// such song is enough, unless Aurral has said of another that it broke off.
    fn again_at(&self, row: &Kept, how: &mut Doing, ends: &[End], now: u64) -> Option<u64> {
        if how.state.open() { return None; }
        let mut seen = self.seen.lock().unwrap();
        seen.begun.remove(&row.row);
        let mut tries = seen.broke.remove(&row.row).unwrap_or_default();
        if !how.state.missing() { return None; }
        let open = row.state.open();
        let (named, guessed) = (ends.contains(&End::BrokeOff), ends.contains(&End::Guessed));
        if matches!(how.why, Some(Why::NotFound | Why::Interrupted)) {
            let known = if open { tries.times > 0 } else { row.why == Some(Why::Interrupted) };
            let spent = |end: &End| *end == End::Refused || *end == End::Guessed && tries.guessed;
            let over = if open && !tries.named { ends.iter().any(spent) } else { !ends.is_empty() && ends.iter().all(spent) };
            let broke = named || open && guessed && !tries.guessed || known && !over;
            how.why = Some(if broke { Why::Interrupted } else { Why::NotFound });
        }
        if !open || how.why != Some(Why::Interrupted) { return None; }
        let wait = BROKE_OFF_AGAIN.get(tries.times)?;
        tries = Tries { times: tries.times + 1, named: tries.named || named, guessed: tries.guessed || guessed };
        seen.broke.insert(row.row, tries);
        Some(now + wait)
    }

    pub(super) fn turned_away(&self, account: u64, login: u64, now: u64) -> bool {
        self.away.lock().unwrap().get(&account).is_some_and(|(refused, until)| *refused == login && now < *until)
    }
}

/// The person's own sign-in at Aurral, made for one call and let go after it. None: no login
/// yet, one that cannot be used now, or an account that is off.
pub(super) fn login_of(keeper: &Keeper, account: &Account, internal: &str) -> Option<OwnLogin> {
    let state = account.state();
    let install = account_rows::music_login(keeper.data().connection(), keeper.backend(), state.id.get()).ok()?;
    own_login(state, install.as_ref(), &SealingKey::new(keeper.seal_key()), internal)
}

/// A person, for as long as one call takes that they asked for.
pub(super) struct Own { account: u64, count: u64, login: OwnLogin }

/// Who takes a row back.
#[derive(Clone, Copy)]
pub(super) enum By { Person(u64), Admin }

/// One thing done to what Aurral has. `false` from it: there was nothing left to do it to.
#[derive(Clone, Copy)]
pub(super) enum Step<'a> { Keep(&'a str), Another(&'a str), Stop(&'a str), Again(&'a str), StopAlbum(&'a str), Unwatch(&'a str), Lacks(&'a str) }

/// What a look has found so far: kept also where a later question has no answer.
#[derive(Default)]
struct Looked {
    changes: Vec<(Kept, Doing)>,
    /// How the jobs of those that failed ended: a song's one, or all of an album's.
    ends: HashMap<RowId, Vec<End>>,
    arrived: Vec<(Kept, Option<Mbid>)>,
    /// Those of the failed ones that were looked at.
    still: Vec<RowId>,
}

/// What the row to be told next needs, from the thread that writes.
enum Next {
    /// Nothing to do until then, if at all.
    Wait(Option<u64>),
    /// Settled without asking.
    Settled(u64),
    Tell { row: Box<Kept>, jobs: Vec<String>, own: Own },
}

pub(super) enum Sent {
    /// One was told, or settled: there may be more.
    One(u64),
    Wait(Duration),
}

impl Asks {
    /// Starts both loops. They hold the server only while they work, so that neither keeps it,
    /// or the thread that writes, alive.
    pub(crate) fn start(self: &Arc<Self>) {
        let (asks, shared) = (Arc::downgrade(self), self.shared.clone());
        tokio::spawn(async move {
            let (mut after, mut away) = (0, 0);
            loop {
                let Some(asks) = asks.upgrade() else { break; };
                let sent = asks.send_one(after, &mut away).await;
                drop(asks);
                match sent {
                    Sent::One(account) => {
                        after = account;
                        tokio::time::sleep(BETWEEN_SENDS).await;
                    }
                    Sent::Wait(wait) => { let _ = tokio::time::timeout(wait, shared.send.notified()).await; }
                }
            }
        });
        let (asks, shared) = (Arc::downgrade(self), self.shared.clone());
        tokio::spawn(async move {
            let mut long: Option<Instant> = None;
            loop {
                let Some(asks) = asks.upgrade() else { break; };
                let is_long = long.is_none_or(|at| at.elapsed() >= LOOK_SELDOM);
                if is_long { long = Some(Instant::now()); }
                let pace = asks.look(is_long).await;
                let rest = asks.rest(pace).await;
                drop(asks);
                let looked = Instant::now();
                loop {
                    let wait = match pace {
                        Pace::Often if shared.is_watched() => LOOK_WATCHED,
                        _ => rest,
                    };
                    let left = wait.saturating_sub(looked.elapsed());
                    if left.is_zero() { break; }
                    // Woken by a page that was opened, or by a row Aurral has just been told of.
                    if tokio::time::timeout(left, shared.look.notified()).await.is_ok() && pace != Pace::Often {
                        tokio::time::sleep(LOOK_WATCHED.saturating_sub(looked.elapsed())).await;
                        break;
                    }
                }
            }
        });
    }

    pub(super) async fn write<T: Send + 'static>(
        &self, step: impl FnOnce(&rusqlite::Transaction<'_>, u64) -> rusqlite::Result<(T, bool)> + Send + 'static,
    ) -> Result<T, Refusal> {
        let clock = self.accounts.clock.clone();
        self.accounts.desk.ask(move |keeper| {
            let now = clock();
            keeper.write_data(now, |tx| step(tx, now)).map_err(|_| Refusal::NotDealtWith)
        }).await.map_err(|_| Refusal::Busy)?
    }

    pub(super) async fn read<T: Send + 'static>(
        &self, step: impl FnOnce(&rusqlite::Connection, u64) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, Refusal> {
        let clock = self.accounts.clock.clone();
        self.accounts.desk.ask(move |keeper| step(keeper.data().connection(), clock()).map_err(|_| Refusal::NotDealtWith))
            .await.map_err(|_| Refusal::Busy)?
    }

    pub(super) fn aurral(&self) -> Aurral<'_> {
        Aurral { client: &self.accounts.music.client, address: &self.accounts.music.internal }
    }

    pub(super) async fn admin(&self) -> Result<Login, Trouble> {
        use nexus_core::nexus::admin::MusicProblem;
        self.accounts.aurral_admin().await.map_err(|problem| match problem {
            MusicProblem::Unreachable => Trouble::Unreachable,
            MusicProblem::Busy => Trouble::TooMany(None),
            _ => Trouble::Login,
        })
    }

    /// Tells Aurral of one row, as the person who asked. `away` counts how often running it
    /// has not answered.
    pub(super) async fn send_one(&self, after: u64, away: &mut usize) -> Sent {
        let turn = self.shared.turn.lock().await;
        let next = {
            let (clock, internal) = (self.accounts.clock.clone(), self.accounts.music.internal.clone());
            let shared = self.shared.clone();
            self.accounts.desk.ask(move |keeper| next(keeper, &shared, after, &internal, clock())).await
        };
        // The thread that writes is busy, or the data could not be read or written.
        let Ok(Ok(next)) = next else { return Sent::Wait(Duration::from_secs(5)); };
        let (row, jobs, own) = match next {
            Next::Wait(None) => return Sent::Wait(LOOK_SELDOM),
            Next::Wait(Some(at)) => {
                let wait = at.saturating_sub((self.accounts.clock)()).clamp(1_000, HOUR);
                return Sent::Wait(Duration::from_millis(wait));
            }
            Next::Settled(account) => return Sent::One(account),
            Next::Tell { row, jobs, own } => (row, jobs, own),
        };
        let told = self.tell(&row, &jobs, &own).await;
        let (account, count) = (own.account, own.count);
        drop(own);
        if told == Err(Trouble::Unreachable) {
            let _ = self.write(|tx, _| Ok(((), rows::unreachable(tx)?))).await;
            let wait = AWAY[(*away).min(AWAY.len() - 1)];
            *away += 1;
            return Sent::Wait(Duration::from_secs(wait));
        }
        *away = 0;
        if told == Err(Trouble::Login) {
            // Tried once. The row fails at its next turn, unless they have another login by then.
            self.shared.turn_away(account, count, (self.accounts.clock)());
            return Sent::One(after);
        }
        let (result, asked) = (told.clone(), row.clone());
        let written = self.write(move |tx, now| {
            let changed = match &result {
                Ok(Told::Here(recording)) => {
                    rows::learned(tx, &row, recording.clone())?;
                    rows::told(tx, row.row, State::Here, &[], None, None, 0, now)?
                }
                Ok(Told::Under { jobs, album, group }) => {
                    let next = if jobs.is_empty() && album.is_none() { now + NO_JOB_EVERY } else { 0 };
                    rows::told(tx, row.row, State::Waiting, jobs, album.as_deref(), group.as_deref(), next, now)?
                }
                Err(Trouble::TooMany(wait)) => {
                    let wait = wait.map_or(MINUTE, |wait| wait.as_millis() as u64);
                    rows::hold(tx, row.account, now + wait)?
                }
                Err(trouble) => match after_trouble(*trouble, row.tries) {
                    // What Aurral took up once it goes on looking for by itself.
                    After::Failed(Why::NotTaken) if row.album.is_some() || !rows::jobs(tx, row.row)?.is_empty() =>
                        rows::step(tx, row.row, State::Asked, row.left(), Some(Why::NotFound), now)?,
                    After::Failed(why) => rows::step(tx, row.row, State::Asked, row.left(), Some(why), now)?,
                    After::Again(wait) => rows::later(tx, row.row, None, row.tries + 1, now + wait)?,
                },
            };
            Ok((changed, changed))
        }).await;
        match (written, told) {
            // Taken back while Aurral was being told, or its answer could not be kept: what
            // Aurral has now is wanted by nobody, unless another row follows it.
            (Ok(false), Ok(Told::Under { jobs, album, .. })) => self.not_wanted(*asked, jobs, album).await,
            // Kept as not told: the row is told again, which Aurral takes for the same.
            (Err(_), _) => return Sent::Wait(Duration::from_secs(5)),
            (Ok(true), Ok(Told::Under { .. })) => self.shared.look.notify_one(),
            _ => {}
        }
        drop(turn);
        Sent::One(account)
    }

    async fn tell(&self, row: &Kept, jobs: &[String], person: &Own) -> Result<Told, Trouble> {
        let (aurral, own) = (self.aurral(), Who::Own(&person.login));
        let song = match &row.what {
            What::Album(album) => return aurral.album(own, album).await,
            What::Song(song) => song,
        };
        if let Some(owned) = aurral.owned(own, song).await? { return Ok(Told::Here(owned.recording)); }
        // Asked for before, and it failed: the same job goes on.
        if let [job] = jobs {
            match self.as_person(person, Step::Again(job)).await {
                Ok(_) => return Ok(Told::Under { jobs: jobs.to_vec(), album: None, group: None }),
                Err(trouble @ (Trouble::Unreachable | Trouble::TooMany(_) | Trouble::Login | Trouble::NotAllowed)) => return Err(trouble),
                Err(_) => {}
            }
        }
        aurral.song(own, song).await
    }

    /// One thing done as the person who asked for it. Where Aurral says that it is in another
    /// person's name, and for nothing else it may refuse, the admin does it: the row is this
    /// person's, and a job is shared by all who want its song.
    pub(super) async fn as_person(&self, person: &Own, step: Step<'_>) -> Result<bool, Trouble> {
        match self.step(Who::Own(&person.login), step).await {
            Err(Trouble::NotYours) => {}
            Err(Trouble::Login) => {
                self.shared.turn_away(person.account, person.count, (self.accounts.clock)());
                return Err(Trouble::Login);
            }
            other => return other,
        }
        // What is wrong with the admin's sign-in is not said of the person's.
        self.as_admin(step).await.map_err(|trouble| if trouble == Trouble::Login { Trouble::Failed } else { trouble })
    }

    pub(super) async fn as_admin(&self, step: Step<'_>) -> Result<bool, Trouble> {
        let login = self.admin().await?;
        let done = self.step(Who::Admin(&login), step).await;
        if done == Err(Trouble::Login) { self.accounts.aurral_admin_ended(&login).await; }
        done
    }

    async fn step(&self, who: Who<'_>, step: Step<'_>) -> Result<bool, Trouble> {
        let aurral = self.aurral();
        let done = match step {
            Step::Again(job) => return aurral.retry_job(who, job).await.map(|()| true),
            Step::Keep(job) => return aurral.approve_job(who, job).await.map(|()| true),
            Step::Another(job) => return aurral.deny_job(who, job).await.map(|()| true),
            Step::Stop(job) => {
                let mut answer = aurral.cancel_job(who, job).await;
                // One that is held for somebody to look at is not stopped as it is.
                if answer == Err(Trouble::TooLate) && aurral.deny_job(who, job).await.is_ok() { answer = aurral.cancel_job(who, job).await; }
                answer.map(|()| true)
            }
            Step::StopAlbum(album) => aurral.cancel_album(who, album).await,
            Step::Unwatch(album) => aurral.unwatch_album(who, album).await.map(|()| true),
            Step::Lacks(album) => {
                let doing = aurral.albums(who, &[album.to_owned()]).await?;
                Ok(doing.get(album).is_none_or(|album| album.doing.state != State::Here))
            }
        };
        match done {
            Err(Trouble::Missing) => Ok(true),
            Err(Trouble::TooLate) => Ok(false),
            other => other,
        }
    }

    /// A person as they are now, for one thing they asked for. Not one whose login was refused.
    pub(super) async fn own(&self, account: u64) -> Result<Own, Trouble> {
        let (clock, internal, shared) = (self.accounts.clock.clone(), self.accounts.music.internal.clone(), self.shared.clone());
        self.accounts.desk.ask(move |keeper| {
            let kept = keeper.load(account).map_err(|_| Trouble::Failed)?;
            let count = kept.state().music_login;
            if shared.turned_away(account, count, clock()) { return Err(Trouble::Login); }
            login_of(keeper, &kept, &internal).map(|login| Own { account, count, login }).ok_or(Trouble::Login)
        }).await.unwrap_or(Err(Trouble::TooMany(None)))
    }

    /// What Aurral took up for a row that was taken back meanwhile.
    async fn not_wanted(&self, row: Kept, jobs: Vec<String>, album: Option<String>) {
        let by = By::Person(row.account);
        let row = Kept { state: State::Waiting, ..row };
        let Ok(cancel) = self.read(move |db, _| rows::cancel_of(db, &row, jobs, album)).await else { return; };
        let _ = self.cancel(&cancel, by).await;
    }

    /// `Ok(false)`: it had finished already, and there was nothing to stop.
    async fn cancel(&self, what: &Cancel, by: By) -> Result<bool, Trouble> {
        if *what == Cancel::Nothing { return Ok(true); }
        // Nobody but the admin may do this, whoever asked for the album.
        if let Cancel::Unwatch(album) = what { return self.as_admin(Step::Unwatch(album)).await; }
        let own = match by { By::Person(account) => Some(self.own(account).await?), By::Admin => None };
        let (album, jobs) = match what {
            Cancel::Album { album, jobs } => (album, jobs),
            Cancel::Jobs(jobs) => return self.stop(own.as_ref(), jobs).await,
            Cancel::Nothing | Cancel::Unwatch(_) => return Ok(true),
        };
        let shared: Vec<Job> = jobs.iter().filter(|job| job.shared).cloned().collect();
        let stopped = match &own {
            None => self.as_admin(Step::StopAlbum(album)).await?,
            Some(own) => match self.step(Who::Own(&own.login), Step::StopAlbum(album)).await {
                // Only what is in their name.
                Ok(stopped) => self.stop(Some(own), &shared).await? || stopped,
                // None of it is: what this row asked for is another's too, or has ended.
                Err(Trouble::NotYours) if !jobs.is_empty() => self.stop(Some(own), jobs).await?,
                // Aurral looked for it by itself, in nobody's name.
                Err(Trouble::NotYours) => self.as_admin(Step::StopAlbum(album)).await?,
                Err(trouble) => {
                    if trouble == Trouble::Login { self.shared.turn_away(own.account, own.count, (self.accounts.clock)()); }
                    return Err(trouble);
                }
            },
        };
        // Nothing of it was being fetched: it is all here, or none was to be had.
        Ok(stopped || self.as_admin(Step::Lacks(album)).await?)
    }

    /// Job by job. Whether any of them had not ended.
    async fn stop(&self, own: Option<&Own>, jobs: &[Job]) -> Result<bool, Trouble> {
        let mut stopped = false;
        for job in jobs {
            let step = Step::Stop(&job.id);
            stopped |= match own { Some(own) => self.as_person(own, step).await?, None => self.as_admin(step).await? };
        }
        Ok(stopped)
    }

    /// Takes a row back: here, and in Aurral where nobody else wants it.
    pub(super) async fn take_back(&self, row: Kept, by: By) -> Result<Kept, Refusal> {
        let _turn = self.shared.turn.lock().await;
        let id = row.row;
        // As it is now, and what that means in Aurral.
        let (row, cancel) = self.read(move |db, _| {
            let Some(row) = rows::one(db, id)? else { return Ok(None); };
            let cancel = rows::cancel_of(db, &row, rows::jobs(db, id)?, row.album.clone())?;
            Ok(Some((row, cancel)))
        }).await?.ok_or(Refusal::NoSuchRow)?;
        if !row.state.may_take_back() { return Err(Refusal::NotNow); }
        let stopped = self.cancel(&cancel, by).await;
        // It is no news that nothing was being fetched for a row that had failed.
        if !stopped.map_err(refused)? && row.under_way() {
            self.shared.look.notify_one();
            return Err(Refusal::NotNow);
        }
        let off = self.write(move |tx, now| {
            // A look may have written another state meanwhile: whichever it is, it is taken back.
            let row = rows::one(tx, id)?.unwrap_or(row);
            let done = row.state.may_take_back() && rows::step(tx, id, row.state, State::TakenBack, None, now)?;
            Ok((rows::one(tx, id)?.filter(|_| done), done))
        }).await?.ok_or(Refusal::NotNow)?;
        // Not before: a row that could not be taken off goes on as it was.
        self.shared.start_anew(id);
        Ok(off)
    }

    /// One look at how everything is doing, for everybody.
    pub(super) async fn look(&self, long: bool) -> Pace {
        let followed = self.read(rows::followed).await;
        let now = (self.accounts.clock)();
        let quiet = self.shared.quiet.lock().unwrap().0 > now;
        if let Ok(followed) = followed && !followed.is_empty() && !quiet {
            let looked = self.look_at(followed).await;
            let mut quiet = self.shared.quiet.lock().unwrap();
            let wait = match looked {
                Ok(()) => None,
                Err(Trouble::TooMany(wait)) => Some(wait.map_or(MINUTE, |wait| wait.as_millis() as u64)),
                Err(Trouble::Unreachable) => Some(AWAY[quiet.1.min(AWAY.len() - 1)] * 1000),
                Err(_) => Some(MINUTE),
            };
            *quiet = wait.map_or((0, 0), |wait| (now + wait, quiet.1 + 1));
        }
        if long { let _ = self.write(|tx, now| Ok(((), rows::forget(tx, now)?))).await; }
        self.read(rows::pace).await.unwrap_or(Pace::Often)
    }

    /// How long until the next look, while nobody has Requests open.
    pub(super) async fn rest(&self, pace: Pace) -> Duration {
        match pace {
            Pace::Often | Pace::Steady => LOOK_OFTEN,
            Pace::Seldom | Pace::Never => {
                let next = self.read(|db, now| Ok(rows::still_at(db)?.map(|at| at.saturating_sub(now)))).await.ok().flatten();
                next.map_or(LOOK_SELDOM, |wait| Duration::from_millis(wait).clamp(LOOK_OFTEN, LOOK_SELDOM))
            }
        }
    }

    pub(super) async fn look_at(&self, followed: Vec<(Kept, Vec<String>)>) -> Result<(), Trouble> {
        let login = self.admin().await?;
        let mut found = Looked::default();
        let looked = self.look_as(&login, followed, &mut found).await;
        if looked == Err(Trouble::Login) { self.accounts.aurral_admin_ended(&login).await; }
        let Looked { changes, ends, arrived, still } = found;
        let now = (self.accounts.clock)();
        let changes: Vec<_> = changes.into_iter().map(|(row, mut how)| {
            let ends = ends.get(&row.row).map(Vec::as_slice).unwrap_or_default();
            (self.shared.again_at(&row, &mut how, ends, now), row, how)
        }).collect();
        let again = changes.iter().any(|(again, _, _)| again.is_some());
        let _ = self.write(move |tx, now| {
            let mut any = false;
            for (row, recording) in arrived { rows::learned(tx, &row, recording)?; }
            for (again, row, how) in &changes {
                any |= match again {
                    Some(at) => rows::broke_off(tx, row, how, *at, now)?,
                    None => rows::doing(tx, row, how, now)?,
                };
            }
            rows::looked_at(tx, &still, now)?;
            Ok(((), any || !still.is_empty()))
        }).await;
        if again { self.shared.wake(); }
        looked
    }

    async fn look_as(&self, login: &Login, followed: Vec<(Kept, Vec<String>)>, found: &mut Looked) -> Result<(), Trouble> {
        let (aurral, admin) = (self.aurral(), Who::Admin(login));
        let now = (self.accounts.clock)();
        let (mut songs, mut albums) = (Vec::new(), Vec::new());
        // First, as an album's row and a song's both show what is held for them.
        let (blocked, waiting) = aurral.blocked_jobs(admin).await?;
        self.shared.held.found(blocked);
        for (row, jobs) in followed {
            match (&row.what, &row.album) {
                (What::Album(_), Some(_)) => albums.push(row),
                (What::Album(_), None) => {}
                (What::Song(_), _) => songs.push((row, jobs.into_iter().next())),
            }
        }

        // The albums that are still on their way.
        let mut going = Vec::new();
        let ids: Vec<String> = albums.iter().filter_map(|row| row.album.clone()).collect::<HashSet<_>>().into_iter().collect();
        if !ids.is_empty() {
            let doing = aurral.albums(admin, &ids).await?;
            // An album's status does not tell a song nobody has from one that broke off.
            let mut failed = None;
            for row in albums {
                if !row.state.open() { found.still.push(row.row); }
                let known = row.album.as_ref().and_then(|album| doing.get(album)).copied();
                let how = match known {
                    Some(album) if album.to_put_away => Some(self.put_away(&row, album.doing, now)),
                    Some(album) => {
                        self.known(row.row);
                        Some(album.doing)
                    }
                    None => self.gone(&row),
                };
                let Some(how) = how else { continue; };
                if how.state.missing() && how.why == Some(Why::NotFound) {
                    if failed.is_none() { failed = Some(aurral.jobs(admin, "failed").await?); }
                    let What::Album(album) = &row.what else { continue; };
                    let ends = failed.iter().flatten().filter(|(_, job)| job.album.as_ref() == Some(&album.album_id))
                        .map(|(id, job)| if self.shared.saw_begun(row.row, id) { job.end_if_begun } else { job.end }).collect();
                    found.ends.insert(row.row, ends);
                }
                if let What::Album(album) = &row.what && how.state.open() { going.push((row.row, album.album_id.clone())); }
                found.changes.push((row, how));
            }
        }

        // One of Aurral's states at a time, and no more of them than it takes to find all.
        let mut left: HashSet<&str> = songs.iter().filter_map(|(_, job)| job.as_deref()).collect();
        let (mut doing, mut ended) = (HashMap::new(), HashMap::new());
        for (job, how) in &waiting {
            if left.remove(job.as_str()) { doing.insert(job.clone(), *how); }
        }
        let mut pending = None;
        let mut running = None;
        for status in ["pending", "downloading", "saved", "cancel_requested", "failed", "cancelled"] {
            if left.is_empty() { break; }
            let jobs = aurral.jobs(admin, status).await?;
            for (job, fetch) in &jobs {
                if !left.remove(job.as_str()) { continue; }
                doing.insert(job.clone(), fetch.doing);
                if status == "failed" { ended.insert(job.clone(), fetch.end); }
            }
            if status == "pending" { pending = Some(jobs); }
            else if status == "downloading" { running = Some(jobs); }
        }
        if !going.is_empty() {
            let running = match running { Some(running) => running, None => aurral.jobs(admin, "downloading").await? };
            self.shared.note_begun(&going, &running, pending.as_ref(), &waiting);
        }
        // In none of them: it is there, or about to be, or Aurral has forgotten it.
        let mut finished = None;
        let mut asked = 0;
        for (row, job) in songs {
            let how = job.as_ref().and_then(|job| doing.get(job)).copied();
            if let Some(end) = job.as_ref().and_then(|job| ended.get(job)) { found.ends.insert(row.row, vec![*end]); }
            // What failed may have come another way since: the library is asked first.
            let open = row.state.open();
            if let (true, Some(how)) = (open, how) {
                self.known(row.row);
                found.changes.push((row, how));
                continue;
            }
            if (open && job.is_none() && row.next_ms > now) || asked == OWNED_AT_ONCE { continue; }
            asked += 1;
            let What::Song(song) = &row.what else { continue; };
            let owned = aurral.owned(admin, song).await?;
            if !open { found.still.push(row.row); }
            if let Some(owned) = owned {
                self.known(row.row);
                found.arrived.push((row.clone(), owned.recording));
                found.changes.push((row, Doing { state: State::Here, why: None, here: 1, of: 1 }));
                continue;
            }
            if let Some(how) = how {
                self.known(row.row);
                found.changes.push((row, how));
                continue;
            }
            let Some(job) = job else {
                if !open { continue; }
                // Aurral goes on looking for it with the rest of its album, and so do we, seldom.
                if now.saturating_sub(row.changed_ms) >= NO_JOB_FOR {
                    found.changes.push((row, Doing { state: State::Failed, why: Some(Why::NotFound), here: 0, of: 1 }));
                    continue;
                }
                let id = row.row;
                let _ = self.write(move |tx, now| Ok(((), rows::later(tx, id, None, 0, now + NO_JOB_EVERY)?))).await;
                continue;
            };
            if finished.is_none() { finished = Some(aurral.jobs(admin, "done").await?); }
            let how = if finished.as_ref().is_some_and(|finished| finished.contains_key(&job)) {
                Some(self.put_away(&row, Doing { state: State::Coming, why: None, here: 0, of: 1 }, now))
            } else {
                self.gone(&row)
            };
            if let Some(how) = how { found.changes.push((row, how)); }
        }
        Ok(())
    }

    fn known(&self, row: RowId) {
        let mut seen = self.shared.seen.lock().unwrap();
        seen.missing.remove(&row);
        seen.done.remove(&row);
    }

    /// Aurral has finished with it, and its library does not have it (yet): it is `coming` for an
    /// hour, and then it is not. One that was given up is not said to be coming again for this.
    fn put_away(&self, row: &Kept, coming: Doing, now: u64) -> Doing {
        let mut seen = self.shared.seen.lock().unwrap();
        seen.missing.remove(&row.row);
        let waits = row.state.open() && now.saturating_sub(*seen.done.entry(row.row).or_insert(now)) < PUT_AWAY_WITHIN;
        if waits { return coming; }
        seen.done.remove(&row.row);
        // What came of an album stays.
        Doing { state: if coming.here > 0 { State::Part } else { State::Failed }, why: Some(Why::NotFound), ..coming }
    }

    /// Aurral does not know of it. Said only when it is so twice running.
    fn gone(&self, row: &Kept) -> Option<Doing> {
        let mut seen = self.shared.seen.lock().unwrap();
        let times = seen.missing.entry(row.row).or_default();
        *times += 1;
        if *times < GONE_AFTER { return None; }
        seen.missing.remove(&row.row);
        seen.done.remove(&row.row);
        Some(Doing { state: State::Failed, why: Some(Why::Gone), here: row.here, of: row.of })
    }
}

fn next(keeper: &mut Keeper, shared: &Shared, after: u64, internal: &str, now: u64) -> Result<Next, ()> {
    let (row, jobs) = {
        let db = keeper.data().connection();
        match rows::next_unsent(db, after, now).map_err(drop)? {
            None => return rows::unsent_at(db).map(Next::Wait).map_err(drop),
            Some(row) => { let jobs = rows::jobs(db, row.row).map_err(drop)?; (row, jobs) }
        }
    };
    // Ours is asked first, and now: it may have been switched off since.
    let allowed = keeper.requests_switch(row.account).map_err(drop)?.enabled;
    let account = keeper.load(row.account).map_err(drop)?;
    let login = if allowed { login_of(keeper, &account, internal) } else { None };
    let count = account.state().music_login;
    let refused = shared.turned_away(row.account, count, now);
    if let Some(login) = login.filter(|_| !refused) { return Ok(Next::Tell { own: Own { account: row.account, count, login }, row: Box::new(row), jobs }); }
    let owner = row.account;
    keeper.write_data(now, |tx| {
        // A login may be on its way back (a new password): that is worth waiting for.
        let done = match after_trouble(Trouble::Login, row.tries) {
            After::Again(wait) if allowed && !refused => rows::later(tx, row.row, None, row.tries + 1, now + wait)?,
            _ => rows::step(tx, row.row, State::Asked, row.left(), Some(Why::NotAllowed), now)?,
        };
        Ok(((), done))
    }).map_err(drop)?;
    Ok(Next::Settled(owner))
}

#[derive(Debug, PartialEq, Eq)]
enum After { Failed(Why), Again(u64) }

/// What a refusal means for the row: some are Aurral's last word, others may pass.
fn after_trouble(trouble: Trouble, tries: u32) -> After {
    let last = match trouble {
        Trouble::NotAllowed | Trouble::NotYours => return After::Failed(Why::NotAllowed),
        Trouble::Unclear => return After::Failed(Why::Unclear),
        Trouble::Missing => return After::Failed(Why::NotTaken),
        Trouble::Login => Why::NotAllowed,
        // It never took it up, and will not look for it by itself.
        _ => Why::NotTaken,
    };
    AGAIN_AFTER.get(tries as usize).map_or(After::Failed(last), |wait| After::Again(*wait))
}

/// Why a call cannot be answered now, for the person who made it.
pub(super) fn refused(trouble: Trouble) -> Refusal {
    match trouble {
        Trouble::Unreachable | Trouble::NoCatalogue => Refusal::Unreachable,
        Trouble::TooMany(_) => Refusal::Busy,
        Trouble::Login => Refusal::NotSetUp,
        Trouble::TooLate => Refusal::NotNow,
        Trouble::Said(reason) => reason,
        _ => Refusal::NotDealtWith,
    }
}
