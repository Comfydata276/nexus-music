//! The journal's sole writer. This thread owns ordering, retention and recovery.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::config::clear_leftovers;

use super::{Account, ActionRows, Counters, Likes, Message, Observed, RecapObservation, Scope, events, new_id, now_ms, reader::{ChangeRequest, Update, Waiting}};
use events::{EventId, FileTail, JournalFile, KeptFile, Kind, Loss, LossCounts, Record, Stopped, continuation::Continuation};

pub(super) mod recap_lane;

const RESERVATION: u64 = 64;
const POLL: Duration = Duration::from_millis(150);
const FIRST_RETRY: Duration = Duration::from_millis(500);
const MAX_RETRY: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Retry {
    at: Option<Instant>,
    delay: Option<Duration>,
}

impl Retry {
    fn ready(&self, now: Instant) -> bool {
        self.at.is_none_or(|at| now >= at)
    }

    fn failed(&mut self, now: Instant) {
        let delay = self.delay.map_or(FIRST_RETRY, |delay| (delay * 2).min(MAX_RETRY));
        self.delay = Some(delay);
        self.at = Some(now + delay);
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct State {
    reserved: u64,
    loss: LossCounts,
    damaged: u64,
    unwritten: u64,
    pending: Option<Pending>,
    resending: Option<[u8; 16]>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Pending {
    account: Account,
    change: Change,
}

#[derive(Clone, Deserialize, Serialize)]
enum Change {
    Remove(Vec<u64>),
    Repair(u64),
    Settle(Vec<FilePositions>, Settlement),
}

#[derive(Clone, Deserialize, Serialize)]
struct FilePositions {
    file: u64,
    sequences: Vec<u64>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) enum Settlement {
    Taken(u64),
    Refused(u64),
}

impl Settlement {
    fn outcome(self) -> events::Outcome {
        match self {
            Self::Taken(_) => events::Outcome::Taken,
            Self::Refused(_) => events::Outcome::Refused,
        }
    }

    fn at_ms(self) -> u64 {
        match self { Self::Taken(at) | Self::Refused(at) => at }
    }
}

type Settled = BTreeMap<u64, Settlement>;

#[derive(Deserialize, Serialize)]
struct Checkpoint {
    life: u64,
    start: EventId,
    position: u32,
}

#[derive(Deserialize, Serialize)]
struct KeptContinuation {
    life: u64,
    play: Continuation,
}

struct Resumed {
    scope: Scope,
    offered: EventId,
    start: EventId,
}

struct QueuedAction {
    scope: Scope,
    rows: ActionRows,
    retry: Retry,
}

struct Writer {
    root: PathBuf,
    state: State,
    sequence: u64,
    persisted_drops: u64,
    prior_line_full: u64,
    current: Option<Current>,
    recovered: HashSet<Scope>,
    resumed: Option<Resumed>,
    /// A2: core's offs whose marker is not on disk yet (its write failed and waits to be tried
    /// again): each lane of these read from disk holds the off in memory (R-A2W should-know 5).
    offs_unwritten: HashSet<Scope>,
}

struct Current {
    scope: Scope,
    directory: JournalDirectory,
    numbers: Vec<u64>,
    files: Vec<KeptFile>,
    first_waiting: Vec<Option<u64>>,
    oldest_at_ms: Vec<u64>,
    latest_start_at: Option<u64>,
    recap: recap_lane::Lane,
    opened: Option<(EventId, u64)>,
    can_append: bool,
    continuation: Continuation,
}

pub(super) struct JournalDirectory(PathBuf);

fn backend_folder(root: &Path, id: [u8; 16]) -> PathBuf {
    let backend = nexus_core::nexus::proto::BackendId::from_bytes(id);
    root.join(backend.to_hex())
}

impl JournalDirectory {
    pub(super) fn new(root: &Path, account: Account) -> Self {
        Self(backend_folder(root, account.backend).join(account.number.to_string()))
    }

    fn journal(&self, number: u64) -> PathBuf {
        self.0.join(format!("{number:020}.journal"))
    }

    #[cfg(test)]
    pub(super) fn path(&self) -> &Path {
        &self.0
    }

    pub(super) fn exists(&self, number: u64) -> bool {
        self.journal(number).is_file()
    }

    fn outcomes(&self, number: u64) -> PathBuf {
        self.0.join(format!("{number:020}.settled"))
    }

    fn clear_leftovers(&self) {
        clear_leftovers(&self.0, |name| {
            matches!(name, "position.json" | "life.json" | "last-play.json") ||
                name.strip_suffix(".settled").or_else(|| name.strip_suffix(".journal"))
                    .is_some_and(|number| parse_number(number).is_some())
        }, &[]);
    }

    fn checkpoint(&self) -> PathBuf {
        self.0.join("position.json")
    }

    fn life(&self) -> PathBuf {
        self.0.join("life.json")
    }

    fn continuation(&self) -> PathBuf {
        self.0.join("last-play.json")
    }

    fn read_continuation(&self) -> Option<KeptContinuation> {
        read_json(&self.continuation()).ok().flatten()
    }

    fn keep_continuation(&self, life: u64, play: &Continuation) -> io::Result<()> {
        if play.through() != 0 {
            write_json(&self.continuation(), &KeptContinuation { life, play: play.clone() })?;
        }
        Ok(())
    }

    pub(super) fn numbers(&self) -> io::Result<Vec<u64>> {
        let mut numbers = Vec::new();
        for entry in list(&self.0)? {
            if let Some(number) = file_number(&entry?.path()) {
                numbers.push(number);
            }
        }
        numbers.sort_unstable();
        Ok(numbers)
    }

    pub(super) fn read(&self, number: u64) -> io::Result<(usize, Option<JournalFile>)> {
        let mut bytes = Vec::new();
        match File::open(self.journal(number)) {
            Ok(file) => file.take(events::FILE_BYTES as u64 + 1).read_to_end(&mut bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((0, None)),
            Err(error) => return Err(error),
        };
        Ok((bytes.len(), events::read_file(&bytes).ok()))
    }

    pub(super) fn settled(&self, number: u64) -> io::Result<Settled> {
        Ok(read_json(&self.outcomes(number))?.unwrap_or_default())
    }
}

fn invalid(_: impl core::fmt::Debug) -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let mut bytes = Vec::new();
    match File::open(path) {
        Ok(file) => file.take(events::FILE_BYTES as u64 + 1).read_to_end(&mut bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if bytes.len() > events::FILE_BYTES {
        return Err(invalid(()));
    }
    serde_json::from_slice(&bytes).map(Some).map_err(invalid)
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    crate::config::write_surely(path, &serde_json::to_vec(value).map_err(invalid)?)
}

fn read_recap_checkpoint(path: &Path) -> Option<events::recap::Checkpoint> {
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(events::EVENT_BYTES as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > events::EVENT_BYTES { return None; }
    events::recap::Checkpoint::read(&bytes)
}

fn list(path: &Path) -> io::Result<impl Iterator<Item = io::Result<fs::DirEntry>>> {
    match fs::read_dir(path) {
        Ok(entries) => Ok(Some(entries).into_iter().flatten()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None.into_iter().flatten()),
        Err(error) => Err(error),
    }
}

fn parse_number(stem: &str) -> Option<u64> {
    (stem.len() == 20 && stem.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| stem.parse().ok()).flatten().filter(|&number| number != 0)
}

fn file_number(path: &Path) -> Option<u64> {
    (path.extension()?.to_str()? == "journal").then_some(())?;
    parse_number(path.file_stem()?.to_str()?)
}

fn account_folders(path: &Path, backend: [u8; 16]) -> io::Result<Vec<Account>> {
    let mut accounts = Vec::new();
    for entry in list(&backend_folder(path, backend))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(number) = entry.file_name().to_str().and_then(|name| name.parse().ok()) else { continue };
        accounts.push(Account { backend, number });
    }
    Ok(accounts)
}

/// Recover if a course of writes left journal files but no device high water.
fn kept_high_water(root: &Path) -> io::Result<u64> {
    let mut high = 0;
    for entry in list(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(backend) = entry.file_name().to_str().and_then(nexus_core::nexus::proto::BackendId::from_hex) else { continue };
        for account in account_folders(root, *backend.as_bytes())? {
            let directory = JournalDirectory::new(root, account);
            if let Some(saved) = directory.read_continuation() {
                high = high.max(saved.play.through());
            }
            if let Some(last) = directory.numbers()?.last() {
                high = high.max(*last);
                if let Some(file) = directory.read(*last)?.1 {
                    if let Some(sequence) = file.events.iter().map(|row| row.sequence()).max() {
                        high = high.max(sequence);
                    }
                }
            }
        }
    }
    Ok(high)
}

fn remove(path: &Path) -> io::Result<()> {
    fs::remove_file(path).or_else(|error| {
        if error.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(error) }
    })
}

fn append_flushed(path: &Path, bytes: &[u8], previous: u64) -> io::Result<bool> {
    let started = Instant::now();
    let mut output = OpenOptions::new().append(true).open(path)?;
    if let Err(error) = output.write_all(bytes) {
        return if output.metadata().is_ok_and(|metadata| metadata.len() == previous) {
            Err(error)
        } else {
            Ok(false)
        };
    }
    if output.sync_data().is_err() { return Ok(false); }
    crate::config::flushed(path, started);
    Ok(true)
}

fn attach_local(value: &mut serde_json::Value, time: events::recap::LocalTime) {
    let mut local = serde_json::Map::new();
    if let Some(offset) = time.offset_min { local.insert("offset_min".into(), offset.into()); }
    if let Some(zone) = time.zone { local.insert("zone".into(), zone.into()); }
    if !local.is_empty() { value["local"] = local.into(); }
}

fn retention(directory: &JournalDirectory, life: u64) -> io::Result<events::RemoveFiles> {
    let mut files = Vec::new();
    for number in directory.numbers()? {
        let (bytes, file) = directory.read(number)?;
        let outcomes = directory.settled(number)?;
        let (life, count, pending) = file.map_or((life, 0, 0), |file| {
            let pending = file.events.iter().filter(|event| !outcomes.contains_key(&event.sequence())).count();
            (file.life, file.events.len(), pending)
        });
        files.push(KeptFile {
            life, bytes: bytes as u64, events: count as u64, pending: pending as u64,
            final_at_ms: outcomes.values().map(|settled| settled.at_ms()).max(),
        });
    }
    Ok(events::remove_files(&files, life, now_ms()))
}

impl Writer {
    fn open(root: PathBuf) -> io::Result<Self> {
        clear_leftovers(&root, |name| name == "state.json", &[]);
        let path = root.join("state.json");
        let mut state: State = match read_json(&path) {
            Ok(state) => state.unwrap_or_default(),
            Err(error) if error.kind() == io::ErrorKind::InvalidData && crate::config::set_aside(&path).is_some() => State::default(),
            Err(error) => return Err(error),
        };
        if state.reserved == 0 {
            state.reserved = kept_high_water(&root)?;
        }
        let mut writer = Self {
            sequence: state.reserved.max(recap_lane::high_water(&root)?),
            root, prior_line_full: state.loss.line_full, state, persisted_drops: 0,
            current: None, recovered: HashSet::new(), resumed: None, offs_unwritten: HashSet::new(),
        };
        writer.complete_change()?;
        writer.complete_resend()?;
        Ok(writer)
    }

    fn save(&mut self, state: State) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        write_json(&self.root.join("state.json"), &state)?;
        self.state = state;
        Ok(())
    }

    fn complete_change(&mut self) -> io::Result<()> {
        let Some(pending) = &self.state.pending else { return Ok(()) };
        let directory = JournalDirectory::new(&self.root, pending.account);
        match &pending.change {
            Change::Remove(files) => {
                for number in files {
                    remove(&directory.journal(*number))?;
                    remove(&directory.outcomes(*number))?;
                }
            }
            Change::Repair(number) => {
                let path = directory.journal(*number);
                if let Some(file) = directory.read(*number)?.1 {
                    if file.skipped_lines != 0 {
                        let mut bytes = events::file_header(file.life).map_err(invalid)?;
                        for event in file.events {
                            bytes.extend(event.line().map_err(invalid)?);
                        }
                        crate::config::write_surely(&path, &bytes)?;
                    }
                }
            }
            Change::Settle(files, settlement) => {
                for change in files {
                    let mut settled = directory.settled(change.file)?;
                    for sequence in &change.sequences {
                        settled.entry(*sequence).or_insert(*settlement);
                    }
                    write_json(&directory.outcomes(change.file), &settled)?;
                }
            }
        }
        self.save(State { pending: None, ..self.state.clone() })
    }

    fn change(&mut self, account: Account, change: Change, loss: Option<(Loss, u64)>, damaged: u64) -> io::Result<()> {
        self.complete_change()?;
        let mut state = self.state.clone();
        if let Some((kind, count)) = loss {
            state.loss.add(kind, count);
        }
        state.damaged = state.damaged.saturating_add(damaged);
        state.pending = Some(Pending { account, change });
        self.save(state)?;
        self.complete_change()
    }

    fn next_sequence(&mut self) -> io::Result<u64> {
        let sequence = events::recap::next_journal_sequence(Some(self.sequence), None)
            .ok_or_else(|| invalid(()))?;
        if sequence > self.state.reserved {
            // Reserve before using any number, even if the last event is later pruned.
            self.save(State {
                reserved: sequence.saturating_add(RESERVATION - 1),
                ..self.state.clone()
            })?;
        }
        self.sequence = sequence;
        Ok(sequence)
    }

    /// The recap lane of `scope` as on disk, with an off not yet written held (A2).
    fn scan_recap(&self, scope: Scope, collect_rows: bool) -> io::Result<(recap_lane::Lane, Vec<events::recap::Row>)> {
        let (mut lane, rows) = recap_lane::Lane::scan(&self.root, scope, collect_rows)?;
        if self.offs_unwritten.contains(&scope) {
            lane.hold_off(scope.life);
        }
        Ok((lane, rows))
    }

    fn activate(&mut self, scope: Scope) -> io::Result<()> {
        self.complete_change()?;
        let directory = JournalDirectory::new(&self.root, scope.account);
        fs::create_dir_all(&directory.0)?;
        let prior_life: Option<u64> = read_json(&directory.life())?;
        if prior_life.is_some_and(|life| life > scope.life) {
            return Err(invalid(()));
        }
        if prior_life != Some(scope.life) {
            if prior_life.is_some() {
                remove(&directory.checkpoint())?;
                remove(&directory.continuation())?;
            }
            write_json(&directory.life(), &scope.life)?;
        }
        let continuation = directory.read_continuation().filter(|saved| saved.life == scope.life)
            .map(|saved| saved.play).unwrap_or_default();
        let recover = !self.recovered.contains(&scope);
        let (recap, recap_rows) = self.scan_recap(scope, true)?;
        let mut current = Current {
            scope, directory, numbers: Vec::new(), files: Vec::new(),
            first_waiting: Vec::new(), oldest_at_ms: Vec::new(), recap,
            opened: None, can_append: false, continuation, latest_start_at: None,
        };
        if recover {
            current.directory.clear_leftovers();
            current.recap.clear_leftovers(scope.life);
        }
        let mut recover_files = Vec::new();
        for number in current.directory.numbers()? {
            let (mut bytes, file) = current.directory.read(number)?;
            let Some(file) = file else {
                self.change(scope.account, Change::Remove(vec![number]), None, 1)?;
                continue;
            };
            if file.skipped_lines != 0 {
                self.change(scope.account, Change::Repair(number), None, file.skipped_lines as u64)?;
                bytes = current.directory.journal(number).metadata()?.len() as usize;
            }
            let outcomes = current.directory.settled(number)?;
            let mut waiting = file.events.iter().filter(|event| !outcomes.contains_key(&event.sequence()));
            let first = waiting.next().map(|event| event.sequence());
            let pending = first.map_or(0, |_| 1 + waiting.count() as u64);
            let final_at_ms = outcomes.values().map(|settled| settled.at_ms()).max();
            current.numbers.push(number);
            current.first_waiting.push(first);
            current.oldest_at_ms.push(file.events.first().map_or(0, |row| row.record().at_ms()));
            current.files.push(KeptFile {
                life: file.life, bytes: bytes as u64, events: file.events.len() as u64,
                pending, final_at_ms,
            });
            if file.life == scope.life {
                for row in &file.events {
                    if matches!(row.record().kind(), Kind::Start { .. }) {
                        current.latest_start_at = Some(row.record().at_ms());
                    }
                    current.continuation.observe(row);
                }
                recover_files.push(file);
            }
        }
        let legacy: Vec<_> = recover_files.iter().flat_map(|file| &file.events).collect();
        let intervals = events::recap::open_intervals(legacy.iter().copied(), &recap_rows,
            [Some(&current.continuation), Some(&current.recap.continuation)]);
        current.opened = intervals.last().and_then(|&(start, opened)| Some((start, opened?)));
        // Compute recovery before pruning, so removing an old file containing a stop
        // cannot turn a previously closed start into an open one.
        if recover {
            // A2-OFFHOLD: under core's off, a play left open is closed in the ordinary form.
            let switched = current.recap.switched(scope.life) && !super::off_hold().held(scope);
            let open = if switched {
                intervals
            } else {
                let mut open = events::open_starts(legacy.iter().copied());
                if let Some(last) = current.continuation.latest() { open.retain(|start| *start != last); }
                open.extend(current.continuation.open());
                open.into_iter().map(|start| (start, None)).collect()
            };
            let position = read_json::<Checkpoint>(&current.directory.checkpoint()).ok().flatten()
                .filter(|saved| saved.life == scope.life).map(|saved| (saved.start, saved.position));
            let measured = read_recap_checkpoint(&current.recap.checkpoint());
            for (start, opened) in open {
                let id = new_id().ok_or_else(|| io::Error::other("journal id unavailable"))?;
                let at = now_ms();
                let result = if switched {
                    // A position from another opening of this same Start is
                    // stale, including one found in the shipped checkpoint.
                    let stop = events::recap::recovered_stop(start, scope.life, opened.unwrap_or_default(),
                        measured.filter(|_| opened.is_some()), id, at).map_err(invalid)?;
                    self.append_recap(&mut current, stop, Some(RecapObservation { local: crate::local_time::for_recap(at), start: None }))
                } else {
                    let stop = events::end_open_start(start, position, id, at).map_err(invalid)?;
                    self.append(&mut current, stop)
                }?;
                if !result {
                    return Err(io::Error::other("could not confirm the recovery append"));
                }
            }
        }
        self.prune(&mut current)?;
        self.recovered.insert(scope);
        self.current = Some(current);
        Ok(())
    }

    // An error before a line reaches the file is a loss. If an append reached the
    // file but could not be confirmed, the next scan counts a torn line or keeps
    // a whole one. Counting it here as well would double-count a torn write.
    fn append(&mut self, current: &mut Current, record: Record) -> io::Result<bool> {
        let sequence = self.next_sequence()?;
        let at = record.at_ms();
        let event = record.place(sequence).map_err(invalid)?;
        let tail = current.can_append.then(|| current.files.last()).flatten().map(|file| FileTail {
            life: file.life, bytes: file.bytes as usize, last_byte: b'\n',
        });
        let append = events::append(current.scope.life, tail, &event).map_err(invalid)?;
        if append.new_file {
            crate::config::write_whole(
                &current.directory.journal(sequence), &append.bytes,
                crate::config::Durable::Flushed, &crate::config::ONCE,
            )?;
            current.numbers.push(sequence);
            current.first_waiting.push(Some(sequence));
            current.oldest_at_ms.push(at);
            current.files.push(KeptFile {
                life: current.scope.life, bytes: append.bytes.len() as u64, events: 1,
                pending: 1, final_at_ms: Some(at),
            });
            current.can_append = true;
        } else if let (Some(&number), Some(file)) = (current.numbers.last(), current.files.last_mut()) {
            if !append_flushed(&current.directory.journal(number), &append.bytes, file.bytes)? {
                return Ok(false);
            }
            if let Some(first) = current.first_waiting.last_mut() {
                first.get_or_insert(sequence);
            }
            file.bytes += append.bytes.len() as u64;
            file.events += 1;
            file.pending += 1;
            file.final_at_ms = Some(at);
        }
        if matches!(event.record().kind(), Kind::Start { .. }) { current.latest_start_at = Some(at); }
        current.continuation.observe(&event);
        Self::opened(current, &event);
        Ok(true)
    }

    fn opened(current: &mut Current, event: &events::Placed) {
        match event.record().kind() {
            Kind::Start { .. } => current.opened = Some((event.record().id(), event.sequence())),
            Kind::Resume { start, .. } => current.opened = Some((*start, event.sequence())),
            Kind::Stop { start, .. } if current.opened.is_some_and(|(open, _)| open == *start) =>
                current.opened = None,
            _ => {}
        }
    }

    fn append_recap(&mut self, current: &mut Current, record: Record, observation: Option<RecapObservation>) -> io::Result<bool> {
        let sequence = self.next_sequence()?;
        let placed = record.place(sequence).map_err(invalid)?;
        let RecapObservation { local, start } = observation.unwrap_or(RecapObservation {
            local: events::recap::LocalTime::default(), start: None,
        });
        let row = if matches!(placed.record().kind(), Kind::Start { .. }) {
            let mut facts = start.map(|facts| *facts).unwrap_or_default();
            facts.local = local;
            events::recap::Row::start(&placed, facts).map_err(invalid)?
        } else {
            let mut value = serde_json::to_value(&placed).map_err(invalid)?;
            if matches!(placed.record().kind(), Kind::Stop { duration_ms: Some(0), .. }) {
                value["event"]["duration_ms"] = serde_json::Value::Null;
            }
            attach_local(&mut value, local);
            events::recap::Row::read(&serde_json::to_vec(&value).map_err(invalid)?).map_err(invalid)?
        };
        if !current.recap.append(current.scope.life, &row)? { return Ok(false); }
        Self::opened(current, &placed);
        if row.close_legacy_play(&mut current.continuation) {
            current.directory.keep_continuation(current.scope.life, &current.continuation)?;
        }
        if let Kind::Stop { start, .. } = placed.record().kind()
            && read_recap_checkpoint(&current.recap.checkpoint())
                .is_some_and(|point| point.start == *start)
        {
            remove(&current.recap.checkpoint())?;
        }
        Ok(true)
    }

    fn prune(&mut self, current: &mut Current) -> io::Result<()> {
        let now = now_ms();
        if current.files.last().is_some_and(|file| file.pending == 0
            && file.final_at_ms.and_then(|at| now.checked_sub(at)).is_some_and(|age| age >= events::KEEP_MS))
        {
            current.can_append = false;
        }
        current.recap.seal_expired(now);
        let legacy: Vec<_> = current.files.iter().zip(&current.oldest_at_ms).enumerate().map(|(index, (file, time))|
            events::recap::JournalSegment {
                file: *file, oldest_at_ms: *time, active: current.can_append && index + 1 == current.files.len(),
            }
        ).collect();
        let mut plan = events::recap::retention(&legacy, &current.recap.segments(), current.scope.life, now);
        if !plan.legacy.is_empty() || !plan.recap.is_empty() {
            current.directory.keep_continuation(current.scope.life, &current.continuation)?;
            let files = plan.legacy.iter().map(|&index| current.numbers[index]).collect();
            self.change(current.scope.account, Change::Remove(files), Some((Loss::FilesFull, plan.dropped)), 0)?;
            plan.legacy.sort_unstable();
            for index in plan.legacy.into_iter().rev() {
                current.files.remove(index);
                current.numbers.remove(index);
                current.first_waiting.remove(index);
                current.oldest_at_ms.remove(index);
            }
            current.recap.prune(current.scope.life, plan.recap)?;
        }
        Ok(())
    }

    fn resolved_start(&self, scope: Scope, offered: EventId) -> EventId {
        self.resumed.as_ref().filter(|play| play.scope == scope && play.offered == offered)
            .map_or(offered, |play| play.start)
    }

    fn event_kind(&mut self, current: &Current, id: EventId, observation: Observed) -> Option<Kind> {
        let play = if current.recap.continuation.latest().is_some()
            && (current.latest_start_at.is_none() || current.recap.latest_start_at >= current.latest_start_at)
        {
            &current.recap.continuation
        } else {
            &current.continuation
        };
        match observation {
            Observed::Event(mut kind) => {
                match &mut kind {
                    Kind::Stop { start, .. } | Kind::Pause { start, .. } | Kind::Resume { start, .. }
                    | Kind::Seek { start, .. } => *start = self.resolved_start(current.scope, *start),
                    _ => {}
                }
                Some(kind)
            }
            Observed::RestoredStart(kind) => {
                let Kind::Start { song_id, position_ms, .. } = &kind else { return None };
                let Some(start) = play.for_song(song_id) else { return Some(kind); };
                self.resumed = Some(Resumed { scope: current.scope, offered: id, start });
                Some(Kind::Resume { start, position_ms: *position_ms })
            }
            Observed::EndRestored(place) => play.for_song(&place.song_id).map(|start| Kind::Stop {
                start, position_ms: Some(place.position_ms), duration_ms: Some(place.duration_ms),
                heard_ms: Some(0), why: Stopped::Stopped,
            }),
        }
    }

    fn write_action(&mut self, scope: Scope, action: &mut ActionRows) -> io::Result<()> {
        self.write_action_with(scope, action, recap_lane::Lane::append)
    }

    fn write_action_with(
        &mut self, scope: Scope, action: &mut ActionRows,
        mut append: impl FnMut(&mut recap_lane::Lane, u64, &events::recap::Row) -> io::Result<bool>,
    ) -> io::Result<()> {
        if action.parts.is_empty() {
            return Ok(());
        }
        // A2-OFFHOLD: core decided off for this account and life: not recorded, not retried.
        if super::off_hold().held(scope) {
            action.parts.clear();
            return Ok(());
        }
        if !self.activate_current_life(scope)? {
            return Ok(());
        }
        let mut current = self.current.take().ok_or_else(|| invalid(()))?;
        let result = (|| {
            // A2: switched off (the off marker of the life): not recorded, and not retried.
            if !current.recap.choose(scope.life, true)? {
                action.parts.clear();
                return Ok(());
            }
            if action.claim_before_writing {
                let id = action.parts[0].0;
                if !current.recap.claim_action(scope.life, id)? {
                    return Ok(());
                }
                action.claim_before_writing = false;
            }
            while let Some((id, value)) = action.parts.front() {
                if !current.recap.contains_action(*id) {
                    let sequence = self.next_sequence()?;
                    let row = events::recap::action_row(*id, sequence, action.at, &action.local, value).map_err(invalid)?;
                    if !append(&mut current.recap, scope.life, &row)? {
                        return Err(io::Error::other("could not confirm the action append"));
                    }
                }
                action.parts.pop_front();
            }
            self.prune(&mut current)
        })();
        // After an uncertain append, activation reads the journal's complete
        // rows before retrying the same part, with the same id.
        if result.is_ok() {
            self.current = Some(current);
        }
        result
    }

    fn handle(&mut self, message: Message) -> io::Result<()> {
        self.complete_change()?;
        self.complete_resend()?;
        match message {
            Message::Event(scope, observation) => {
                let new_scope = self.current.as_ref().is_none_or(|current| current.scope != scope);
                if new_scope && !self.activate_current_life(scope)? {
                    return Ok(());
                }
                let Some(mut current) = self.current.take() else { return Err(invalid(())) };
                // A2-OFFHOLD: captured under core's off, or core's off held now: the ordinary
                // form, never the switch installed for it.
                let ordinary = observation.ordinary || super::off_hold().held(scope);
                let using_recap = !ordinary && current.recap.choose(scope.life, observation.recap.is_some())?;
                let Some(mut kind) = self.event_kind(&current, observation.id, observation.kind) else {
                    self.current = Some(current);
                    return Ok(());
                };
                // A start captured while on with no sound from its player (the recap form allows
                // unknown), written in the ordinary form: the ordinary capture's sound, as the
                // ordinary reader needs one.
                if !using_recap && let Kind::Start { sound, .. } = &mut kind && *sound == events::Sound::Unknown {
                    *sound = events::Sound::Streamed;
                }
                let result = Record::new(observation.id, observation.at, kind).map_err(invalid).and_then(|record| {
                    if using_recap { self.append_recap(&mut current, record, observation.recap) }
                    else { self.append(&mut current, record) }
                });
                // On an uncertain write, rescan rather than append after a torn line.
                if matches!(result, Ok(true)) && self.prune(&mut current).is_ok() {
                    self.current = Some(current);
                }
                result.map(drop)
            }
            Message::Wake => Ok(()),
            Message::Action(scope, mut action) => self.write_action(scope, &mut action),
            Message::RecapCheckpoint(scope, active) => {
                // A2-OFFHOLD: no recap place kept, and no switch installed, under core's off.
                if super::off_hold().held(scope) { return Ok(()); }
                if !self.activate_current_life(scope)? { return Ok(()); }
                let active = active.map(|(start, position, heard)| (self.resolved_start(scope, start), position, heard));
                let current = self.current.as_mut().ok_or_else(|| invalid(()))?;
                // Off on disk (the marker of the life): no recap place either.
                if !current.recap.choose(scope.life, true)? { return Ok(()); }
                if let (Some((start, position_ms, heard_ms)), Some((open, opened))) = (active, current.opened)
                    && start == open
                {
                    let checkpoint = events::recap::Checkpoint {
                        life: scope.life, start, opened, position_ms, heard_ms: Some(heard_ms),
                    };
                    crate::config::write_in_passing(&current.recap.checkpoint(),
                        &serde_json::to_vec(&checkpoint).map_err(invalid)?)?;
                }
                Ok(())
            }
            Message::Checkpoint(scope, start, position) => {
                if let Some(current) = self.current.as_ref().filter(|current| current.scope == scope) {
                    write_json(&current.directory.checkpoint(), &Checkpoint {
                        life: scope.life, start: self.resolved_start(scope, start), position,
                    })?;
                }
                Ok(())
            }
        }
    }

    fn activate_current_life(&mut self, scope: Scope) -> io::Result<bool> {
        if self.current.as_ref().is_some_and(|current| current.scope == scope) {
            return Ok(true);
        }
        let directory = JournalDirectory::new(&self.root, scope.account);
        let known_life: Option<u64> = read_json(&directory.life())?;
        if known_life.is_some_and(|life| life > scope.life) {
            return Ok(false);
        }
        self.activate(scope)?;
        Ok(true)
    }

    fn recovery_pending(&self) -> bool {
        self.state.pending.is_some() || self.state.resending.is_some()
    }

    fn waiting(&self) -> Option<Waiting> {
        let current = self.current.as_ref()?;
        Some(Waiting {
            scope: current.scope,
            pending: current.files.iter().map(|file| file.pending).sum(),
            from: current.first_waiting.iter().find_map(|first| *first).unwrap_or_default(),
            recap: false,
            switched: false,
        })
    }

    fn update(&mut self, update: &Update) -> io::Result<()> {
        self.complete_change()?;
        self.complete_resend()?;
        match *update {
            Update::ScopeChanged(_) => {}
            Update::LifeMoved(scope) => {
                let directory = JournalDirectory::new(&self.root, scope.account);
                let prior: Option<u64> = read_json(&directory.life())?;
                if prior.is_none_or(|life| life < scope.life) {
                    self.activate(scope)?;
                }
            }
            Update::Settle(scope, ref ids, outcome) => self.settle(scope, ids, outcome)?,
            Update::RecapSettle(scope, ref ids, outcome) => {
                let count = if let Some(current) = self.current.as_mut().filter(|current| current.scope == scope) {
                    current.recap.settle(scope, ids, outcome)?
                } else {
                    recap_lane::Lane::scan(&self.root, scope, false)?.0.settle(scope, ids, outcome)?
                };
                if count != 0 && outcome.outcome() == events::Outcome::Refused {
                    let mut state = self.state.clone();
                    state.loss.add(Loss::Refused, count);
                    self.save(state)?;
                }
            }
            Update::RecapLifeMoved(scope) => {
                // The legacy lifecycle effect has installed the new life first.
                let directory = JournalDirectory::new(&self.root, scope.account);
                if read_json::<u64>(&directory.life())? != Some(scope.life) { return Ok(()); }
                if self.current.as_ref().is_some_and(|current| current.scope == scope) {
                    let mut current = self.current.take().unwrap();
                    self.prune(&mut current)?;
                    self.current = Some(current);
                } else {
                    recap_lane::Lane::scan(&self.root, scope, false)?.0.retire_old_lives(scope.life)?;
                }
            }
            Update::RecapResendAll(backend) => {
                recap_lane::resend(&self.root, backend)?;
                if let Some(scope) = self.current.as_ref().map(|current| current.scope)
                    && scope.account.backend == backend
                {
                    let recap = self.scan_recap(scope, false)?.0;
                    if let Some(current) = self.current.as_mut() { current.recap = recap; }
                }
            }
            Update::RecapSwitch(scope, on) => {
                // Core tells only the current life; a late one for an older life is not kept.
                let directory = JournalDirectory::new(&self.root, scope.account);
                if read_json::<u64>(&directory.life())?.is_some_and(|life| life > scope.life) { return Ok(()); }
                // An off holds from now, also for a lane read from disk before its marker is
                // written; an on only once it is on disk.
                if !on { self.offs_unwritten.insert(scope); }
                if let Some(current) = self.current.as_mut().filter(|current| current.scope == scope) {
                    current.recap.switch(scope.life, on)?;
                } else {
                    recap_lane::Lane::scan(&self.root, scope, false)?.0.switch(scope.life, on)?;
                }
                self.offs_unwritten.remove(&scope);
            }
            Update::ResendAll(backend) => {
                self.complete_resend()?;
                self.save(State { resending: Some(backend), ..self.state.clone() })?;
                self.complete_resend()?;
            }
        }
        Ok(())
    }

    fn settle(&mut self, scope: Scope, ids: &[EventId], outcome: Settlement) -> io::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let directory = JournalDirectory::new(&self.root, scope.account);
        let kept_life: Option<u64> = read_json(&directory.life())?;
        if kept_life != Some(scope.life) {
            return Ok(());
        }
        let mut ids: HashSet<_> = ids.iter().copied().collect();
        let mut files = Vec::new();
        let mut summaries = Vec::new();
        let mut newly_settled = 0;
        for number in directory.numbers()? {
            let Some(file) = directory.read(number)?.1.filter(|file| file.life == scope.life) else { continue };
            let mut settled = directory.settled(number)?;
            let sequences: Vec<_> = file.events.iter().filter_map(|event| {
                if !ids.remove(&event.record().id()) || settled.contains_key(&event.sequence()) {
                    return None;
                }
                let sequence = event.sequence();
                settled.insert(sequence, outcome);
                Some(sequence)
            }).collect();
            if !sequences.is_empty() {
                newly_settled += sequences.len() as u64;
                files.push(FilePositions { file: number, sequences });
                let mut waiting = file.events.iter().filter(|event| !settled.contains_key(&event.sequence()));
                let first = waiting.next().map(|event| event.sequence());
                let pending = first.map_or(0, |_| 1 + waiting.count() as u64);
                let final_at = settled.values().map(|status| status.at_ms()).max();
                summaries.push((number, first, pending, final_at));
            }
            if ids.is_empty() {
                break;
            }
        }
        if newly_settled != 0 {
            let loss = (outcome.outcome() == events::Outcome::Refused).then_some((Loss::Refused, newly_settled));
            let mut prior = self.current.take();
            self.change(scope.account, Change::Settle(files, outcome), loss, 0)?;
            if let Some(current) = prior.as_mut().filter(|current| current.scope == scope) {
                for (number, first, pending, final_at) in summaries {
                    if let Ok(index) = current.numbers.binary_search(&number) {
                        current.first_waiting[index] = first;
                        current.files[index].pending = pending;
                        current.files[index].final_at_ms = final_at;
                    }
                }
                self.prune(current)?;
            } else {
                let plan = retention(&directory, scope.life)?;
                self.remove_files(scope, &directory, plan)?;
            }
            self.current = prior;
        }
        Ok(())
    }

    fn complete_resend(&mut self) -> io::Result<()> {
        let Some(backend) = self.state.resending else { return Ok(()) };
        let active = self.current.take().map(|current| current.scope);
        for account in account_folders(&self.root, backend)? {
            let directory = JournalDirectory::new(&self.root, account);
            for file in directory.numbers()? {
                let mut settled = directory.settled(file)?;
                let old = settled.len();
                settled.retain(|_, status| !status.outcome().should_send(true));
                if settled.len() != old {
                    write_json(&directory.outcomes(file), &settled)?;
                }
            }
            // Use core's cap for every account, including ones not signed in.
            if let Some(life) = read_json(&directory.life())? {
                let scope = Scope { account, life };
                let plan = retention(&directory, life)?;
                self.remove_files(scope, &directory, plan)?;
            }
        }
        self.save(State { resending: None, ..self.state.clone() })?;
        if let Some(scope) = active {
            self.activate(scope)?;
        }
        Ok(())
    }

    fn remove_files(
        &mut self, scope: Scope, directory: &JournalDirectory, plan: events::RemoveFiles,
    ) -> io::Result<()> {
        if !plan.remove.is_empty() {
            let numbers = directory.numbers()?;
            let mut play = directory.read_continuation().filter(|saved| saved.life == scope.life)
                .map(|saved| saved.play).unwrap_or_default();
            for number in &numbers {
                if let Some(file) = directory.read(*number)?.1.filter(|file| file.life == scope.life) {
                    for row in &file.events {
                        play.observe(row);
                    }
                }
            }
            directory.keep_continuation(scope.life, &play)?;
            let paths = plan.remove.iter().filter_map(|&index| numbers.get(index).copied()).collect();
            self.change(scope.account, Change::Remove(paths), Some((Loss::FilesFull, plan.dropped)), 0)?;
        }
        Ok(())
    }

    fn keep_losses(&mut self, counters: &Counters) -> io::Result<()> {
        let seen = counters.dropped.load(Ordering::Relaxed);
        let lost = seen.saturating_sub(self.persisted_drops);
        if lost != 0 {
            let mut state = self.state.clone();
            state.loss.add(Loss::LineFull, lost);
            self.save(state)?;
            self.persisted_drops = seen;
        }
        Ok(())
    }

    fn publish_losses(&self, counters: &Counters) {
        // dropped already includes losses made during this run, even if they have
        // since reached disk. Include the historical split-out write failures, too.
        counters.line_full.store(self.prior_line_full.saturating_add(self.state.unwritten)
            .saturating_add(self.state.damaged), Ordering::Relaxed);
        counters.files_full.store(self.state.loss.files_full, Ordering::Relaxed);
        counters.refused.store(self.state.loss.refused, Ordering::Relaxed);
    }
}

struct QueuedChange {
    request: ChangeRequest,
    retry: Retry,
}

/// What the window is told is waiting for `visible`: the old journal's rows, then the recap
/// journal's while it records this life.
fn waiting_for(writer: &Writer, visible: Option<Scope>) -> Vec<Waiting> {
    let mut found = Vec::new();
    if let Some(legacy) = writer.waiting().filter(|waiting| Some(waiting.scope) == visible) {
        let scope = legacy.scope;
        found.push(legacy);
        // Rows recorded while on still go after an off (A2): offered, not as switched.
        if let Some(recap) = writer.current.as_ref().map(|current| current.recap.waiting(scope))
            && (recap.switched || recap.pending > 0)
        {
            found.push(recap);
        }
    }
    found
}

fn changes_overlap(first: &Update, second: &Update) -> bool {
    fn target(update: &Update) -> Option<([u8; 16], Option<u64>)> {
        match *update {
            Update::Settle(scope, ..) | Update::LifeMoved(scope)
            | Update::RecapSettle(scope, ..) | Update::RecapLifeMoved(scope) | Update::RecapSwitch(scope, _) =>
                Some((scope.account.backend, Some(scope.account.number))),
            Update::ResendAll(backend) | Update::RecapResendAll(backend) => Some((backend, None)),
            Update::ScopeChanged(_) => None,
        }
    }

    match (target(first), target(second)) {
        (Some((a, first)), Some((b, second))) => {
            a == b && (first.is_none() || second.is_none() || first == second)
        }
        _ => false,
    }
}

/// A change is on disk: its sender is told, and for core's switch, the hold (A2-OFFHOLD: a newer
/// on kept lifts core's off; an off kept is no longer to be kept at quit).
fn kept(request: ChangeRequest) {
    if let (Update::RecapSwitch(scope, on), Some(decision)) = (&request.update, request.decision) {
        super::off_hold().applied(*scope, decision, *on);
    }
    if let Some(finished) = request.finished {
        let _ = finished.send(());
    }
}

fn apply_changes(writer: &mut Writer, queue: &mut VecDeque<QueuedChange>, now: Instant) -> bool {
    let mut blocked = VecDeque::<QueuedChange>::new();
    let mut changed = false;
    while let Some(mut next) = queue.pop_front() {
        if !writer.recovery_pending() && next.retry.ready(now) && !blocked.iter()
            .any(|earlier| changes_overlap(&earlier.request.update, &next.request.update))
        {
            if writer.update(&next.request.update).is_ok() {
                kept(next.request);
                changed = true;
                continue;
            }
            next.retry.failed(now);
        }
        blocked.push_back(next);
    }
    *queue = blocked;
    changed
}

fn retry_recording(recording: &mut Option<(Scope, Retry)>, scope: Scope) -> &mut (Scope, Retry) {
    if recording.as_ref().is_none_or(|(account, _)| *account != scope) {
        *recording = Some((scope, Retry::default()));
    }
    recording.as_mut().expect("the scope was just set")
}

pub(super) fn run(
    root: PathBuf,
    line: Receiver<Message>,
    likes: Likes,
    updates: Receiver<ChangeRequest>,
    current_waiting: Arc<Mutex<VecDeque<Waiting>>>,
    counters: &Counters,
) {
    let mut writer = Writer::open(root.clone()).ok();
    let mut opening = Retry::default();
    if writer.is_none() {
        opening.failed(Instant::now());
    }
    let mut recover = Retry::default();
    let mut recording = None::<(Scope, Retry)>;
    let mut totals = Retry::default();
    let mut last_retention = Instant::now();
    let mut last_notice = None::<Instant>;
    let mut visible = None::<Scope>;
    let mut dirty = false;
    let mut queued_updates = VecDeque::new();
    let mut actions = VecDeque::<QueuedAction>::new();
    let mut message = Ok(Message::Wake);

    loop {
        let now = Instant::now();
        let closing = counters.closing.load(Ordering::Acquire);
        let done = matches!(message, Err(RecvTimeoutError::Disconnected))
            || (closing && matches!(message, Err(RecvTimeoutError::Timeout)));
        if let Ok(Message::Action(scope, rows)) = message {
            message = Ok(Message::Wake);
            if actions.len() < super::QUEUE_LENGTH {
                actions.push_back(QueuedAction { scope, rows, retry: Retry::default() });
            } else {
                counters.drop_event();
            }
        }
        for request in updates.try_iter() {
            if let Update::ScopeChanged(scope) = request.update {
                visible = scope;
                dirty = true;
                if let Ok(mut waiting) = current_waiting.lock() {
                    waiting.clear();
                }
            } else {
                queued_updates.push_back(QueuedChange { request, retry: Retry::default() });
            }
        }

        let unkept = |writer: Option<&Writer>| {
            counters.dropped.load(Ordering::Relaxed) > writer.map_or(0, |writer| writer.persisted_drops)
        };
        if writer.is_none() && opening.ready(now) && (visible.is_some() || unkept(None)
            || !queued_updates.is_empty() || !actions.is_empty() || matches!(message, Ok(Message::Event(..))))
        {
            writer = Writer::open(root.clone()).ok();
            if writer.is_none() {
                opening.failed(Instant::now());
            }
        }

        let mut tried_action = false;
        if let Some(writer) = &mut writer {
            if writer.recovery_pending() && recover.ready(now) {
                if writer.complete_change().and_then(|_| writer.complete_resend()).is_ok() {
                    recover.clear();
                    dirty = true;
                } else {
                    recover.failed(Instant::now());
                }
            }
            if !writer.recovery_pending() {
                dirty |= apply_changes(writer, &mut queued_updates, now);
                if writer.recovery_pending() {
                    recover.failed(Instant::now());
                }
            }

            let mut blocked_actions = HashSet::new();
            for _ in 0..actions.len() {
                let Some(mut action) = actions.pop_front() else { break };
                if tried_action || writer.recovery_pending() || blocked_actions.contains(&action.scope) || !action.retry.ready(now) {
                    blocked_actions.insert(action.scope);
                    actions.push_back(action);
                    continue;
                }
                tried_action = true;
                match writer.write_action(action.scope, &mut action.rows) {
                    Ok(()) => dirty = true,
                    Err(_) => {
                        action.retry.failed(Instant::now());
                        blocked_actions.insert(action.scope);
                        actions.push_back(action);
                    }
                }
            }

            if let Ok(message @ (Message::Event(scope, _) | Message::Checkpoint(scope, ..) | Message::RecapCheckpoint(scope, ..))) = message {
                let event = matches!(message, Message::Event(..));
                let changed_form = matches!(message, Message::RecapCheckpoint(..));
                let ready = recording.as_ref().is_none_or(|(account, retry)| *account != scope || retry.ready(now));
                if writer.recovery_pending() || !ready {
                    if event {
                        counters.drop_event();
                    }
                } else if writer.handle(message).is_err() {
                    if event {
                        counters.drop_event();
                    }
                    let (_, retry) = retry_recording(&mut recording, scope);
                    retry.failed(Instant::now());
                    if writer.recovery_pending() {
                        recover.failed(Instant::now());
                    }
                } else {
                    recording = recording.filter(|(account, _)| *account != scope);
                }
                dirty |= event || changed_form;
            }

            if !writer.recovery_pending() && visible.is_some() && last_retention.elapsed() >= Duration::from_secs(60) {
                if let Some(mut current) = writer.current.take()
                    && writer.prune(&mut current).is_ok()
                {
                    writer.current = Some(current);
                }
                if writer.recovery_pending() {
                    recover.failed(Instant::now());
                }
                last_retention = Instant::now();
                dirty = true;
            }
            if unkept(Some(writer)) && (done || totals.ready(now)) {
                if writer.keep_losses(counters).is_ok() {
                    totals.clear();
                } else {
                    totals.failed(Instant::now());
                }
            }

            let notice_due = dirty && (done || last_notice.is_none_or(|last| last.elapsed() >= Duration::from_secs(1)));
            if notice_due && !writer.recovery_pending() {
                if let Some(scope) = visible {
                    let ready = recording.as_ref().is_none_or(|(account, retry)| *account != scope || retry.ready(now));
                    if ready {
                        if writer.activate_current_life(scope).is_err() {
                            let (_, retry) = retry_recording(&mut recording, scope);
                            retry.failed(Instant::now());
                            if writer.recovery_pending() {
                                recover.failed(Instant::now());
                            }
                        } else {
                            recording = recording.filter(|(account, _)| *account != scope);
                            dirty = false;
                        }
                    }
                } else {
                    dirty = false;
                }
                if let Ok(mut waiting) = current_waiting.lock() {
                    waiting.clear();
                    waiting.extend(waiting_for(writer, visible));
                }
                last_notice = Some(Instant::now());
            }
            writer.publish_losses(counters);
        } else if matches!(message, Ok(Message::Event(..))) {
            counters.drop_event();
        }

        if let Ok(next) = line.try_recv() {
            message = Ok(next);
            continue;
        }
        // Check the observation line again between attempts, including when
        // backoff releases a batch of likes after a disk failure.
        if tried_action && !actions.is_empty() {
            message = Ok(Message::Wake);
            continue;
        }
        if actions.len() < super::QUEUE_LENGTH && !writer.as_ref().is_some_and(Writer::recovery_pending)
            && let Some((scope, rows)) = likes.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).pop_front()
        {
            actions.push_back(QueuedAction { scope, rows, retry: Retry::default() });
            message = Ok(Message::Wake);
            continue;
        }
        if done {
            break;
        }
        message = if closing {
            line.try_recv().map_err(|_| RecvTimeoutError::Timeout)
        } else if visible.is_some() || !queued_updates.is_empty() || !actions.is_empty() || unkept(writer.as_ref())
            || writer.as_ref().is_some_and(Writer::recovery_pending)
        {
            line.recv_timeout(POLL)
        } else {
            line.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
    }
}

/// The tests' writer turn: the changes given, each acknowledged as its loop does, then the
/// messages.
#[cfg(test)]
pub(super) fn drain_probe(root: &Path, updates: Vec<ChangeRequest>, messages: impl IntoIterator<Item = Message>) {
    let mut writer = Writer::open(root.to_owned()).unwrap();
    for request in updates {
        writer.update(&request.update).unwrap();
        kept(request);
    }
    for message in messages {
        writer.handle(message).unwrap();
    }
}

#[cfg(test)]
pub(super) fn write_probe(root: &Path, messages: impl IntoIterator<Item = Message>) {
    let mut writer = Writer::open(root.to_owned()).unwrap();
    for message in messages {
        writer.handle(message).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::{Observation, try_observe};
    use crate::journal::reader::Read;
    use events::{Began, Kind, PlayedFrom, Sound, Stopped, DeviceKind};
    use std::sync::mpsc;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            Self(std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-listening"))))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn scope(backend: u8, number: u64, life: u64) -> Scope {
        Scope { account: Account { backend: [backend; 16], number }, life }
    }

    fn observation(id: u8, kind: Kind) -> Observation {
        Observation { id: EventId::from_bytes([id; 16]), at: 100, kind: Observed::Event(kind), recap: None, ordinary: false }
    }

    fn recorded(observation: Observed) -> Kind {
        match observation {
            Observed::Event(kind) | Observed::RestoredStart(kind) => kind,
            Observed::EndRestored(_) => panic!("expected an observation with a journal event"),
        }
    }

    fn open(id: u8) -> Observation {
        observation(id, Kind::Open {
            version: nexus_core::nexus::proto::Version::parse("0.40.13").unwrap(),
            device: DeviceKind::Pc,
        })
    }

    fn start(id: u8) -> Observation {
        observation(id, Kind::Start {
            genres: Vec::new(),
            song_id: format!("fictional-song-{id}"), title: "Paper Moons".into(),
            artist: "The Quiet Satellites".into(), album: "Gold Telescope".into(),
            from: PlayedFrom::Playlist { id: "fictional-list".into() },
            began: Began::PressedHere, sound: Sound::Download, position_ms: 0,
        })
    }

    fn read(root: &Path, scope: Scope, from: u64, max_events: usize, max_bytes: usize) -> Vec<events::Placed> {
        let (send, receive) = mpsc::channel();
        Read {
            scope, from, max_events, max_bytes, answered: Box::new(move |rows| send.send(rows).unwrap()),
        }.run(root);
        receive.recv().unwrap()
    }

    #[test]
    fn a_full_line_skips_without_a_reader_and_persists_the_exact_count() {
        let folder = Folder::new();
        let (line, receive) = mpsc::sync_channel(1);
        let counters = Counters::default();
        let scope = scope(7, 1, 1);
        crate::config::mark_window_thread();
        let before = crate::config::window_flushes();
        assert!(try_observe(&line, &counters, scope, open(1)));
        // The receiver never runs. A blocking send would hang on the first overflow.
        assert!(!try_observe(&line, &counters, scope, open(2)));
        assert!(!try_observe(&line, &counters, scope, open(3)));
        assert_eq!(crate::config::window_flushes(), before);
        assert_eq!(counters.losses().line_full, 2);
        let root = folder.0.clone();
        std::thread::spawn(move || {
            let mut writer = Writer::open(root.clone()).unwrap();
            writer.handle(receive.try_recv().unwrap()).unwrap();
            writer.keep_losses(&counters).unwrap();
            writer.keep_losses(&counters).unwrap();
            writer.publish_losses(&counters);
            assert_eq!(counters.losses().line_full, 2);
            assert_eq!(Writer::open(root).unwrap().state.loss.line_full, 2);
        }).join().unwrap();
    }

    #[test]
    fn a_dead_writer_counts_each_later_event_once() {
        let (line, receive) = mpsc::sync_channel(1);
        let counters = Counters::default();
        drop(receive);
        for id in 1..=3 {
            assert!(!try_observe(&line, &counters, scope(7, 1, 1), open(id)));
            assert_eq!(counters.losses().line_full, u64::from(id));
        }
    }

    fn run_three_events(root: PathBuf) -> LossCounts {
        let (send, line) = mpsc::sync_channel(3);
        let (_update, updates) = mpsc::channel();
        let counters = Counters::default();
        for id in 1..=3 {
            assert!(try_observe(&send, &counters, scope(7, 1, 1), open(id)));
        }
        drop(send);
        run(root, line, Likes::default(), updates, Arc::default(), &counters);
        counters.losses()
    }

    #[test]
    fn a_journal_that_never_opens_still_counts_losses() {
        let folder = Folder::new();
        fs::create_dir_all(&folder.0).unwrap();
        let root = folder.0.join("this-is-a-file");
        fs::write(&root, "").unwrap();
        assert!(Writer::open(root.clone()).is_err());
        assert_eq!(run_three_events(root), LossCounts { line_full: 3, ..LossCounts::default() });
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_profile_counts_each_failed_write() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new();
        fs::create_dir_all(&folder.0).unwrap();
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o555)).unwrap();
        // A privileged test runner can bypass the permission bits. In that case
        // make the account directory impossible to create for the same write path.
        let probe = folder.0.join("permission-check");
        if fs::write(&probe, "").is_ok() {
            fs::remove_file(probe).unwrap();
            let account = JournalDirectory::new(&folder.0, scope(7, 1, 1).account);
            fs::create_dir_all(account.0.parent().unwrap()).unwrap();
            fs::write(account.0, "").unwrap();
        }
        assert!(Writer::open(folder.0.clone()).is_ok());
        let losses = run_three_events(folder.0.clone());
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(losses, LossCounts { line_full: 3, ..LossCounts::default() });
    }

    #[test]
    fn a_torn_line_is_counted_once_and_only_the_matching_play_gets_a_position() {
        let folder = Folder::new();
        let scope = scope(7, 1, 1);
        let first = start(1);
        let first_id = first.id;
        let second = start(2);
        let second_id = second.id;
        let mut writer = Writer::open(folder.0.clone()).unwrap();
        writer.handle(Message::Event(scope, first)).unwrap();
        writer.handle(Message::Event(scope, second)).unwrap();
        writer.handle(Message::Checkpoint(scope, second_id, 42_000)).unwrap();
        drop(writer);
        let directory = JournalDirectory::new(&folder.0, scope.account);
        let path = directory.journal(1);
        let valid = fs::read(&path).unwrap();
        // Even a correctly encoded record without the trailing LF is a torn write.
        let tail = open(3);
        let tail_id = tail.id;
        let event = Record::new(tail.id, tail.at, recorded(tail.kind)).unwrap().place(3).unwrap().line().unwrap();
        OpenOptions::new().append(true).open(&path).unwrap().write_all(&event[..event.len() - 1]).unwrap();

        let mut writer = Writer::open(folder.0.clone()).unwrap();
        writer.activate(scope).unwrap();
        assert_eq!(fs::read(&path).unwrap(), valid);
        let rows = read(&folder.0, scope, 0, events::BATCH_EVENTS, events::BATCH_BYTES);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].record().id(), first_id);
        assert_eq!(rows[1].record().id(), second_id);
        assert!(rows.iter().all(|row| row.record().id() != tail_id));
        assert!(matches!(rows[2].record().kind(), Kind::Stop { start, position_ms: None, why: Stopped::Unknown, .. } if *start == first_id));
        assert!(matches!(rows[3].record().kind(), Kind::Stop { start, position_ms: Some(42_000), why: Stopped::Unknown, .. } if *start == second_id));
        assert!(rows[2].sequence() > 3);
        assert_eq!(writer.state.damaged, 1);
        let counters = Counters::default();
        writer.publish_losses(&counters);
        assert_eq!(counters.losses().line_full, 1);
        let mut again = Writer::open(folder.0.clone()).unwrap();
        again.activate(scope).unwrap();
        assert_eq!(read(&folder.0, scope, 0, 10, usize::MAX).len(), 4);
        assert_eq!(again.state.damaged, 1);
        again.publish_losses(&counters);
        assert_eq!(counters.losses().line_full, 1);
    }

    #[test]
    fn folders_and_lives_are_fenced_and_sequences_are_device_wide() {
        let folder = Folder::new();
        let first = scope(7, 1, 1);
        let new_life = scope(7, 1, 2);
        let another_account = scope(7, 2, 1);
        let another_backend = scope(8, 1, 1);
        let mut writer = Writer::open(folder.0.clone()).unwrap();
        for (id, scope) in [first, another_account, another_backend].into_iter().enumerate() {
            writer.handle(Message::Event(scope, open(id as u8 + 1))).unwrap();
        }
        for (at, scope) in [first, another_account, another_backend].into_iter().enumerate() {
            let rows = read(&folder.0, scope, 0, 8, usize::MAX);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].sequence(), at as u64 + 1);
        }
        writer.update(&Update::LifeMoved(new_life)).unwrap();
        writer.handle(Message::Event(first, open(4))).unwrap();
        writer.handle(Message::Event(new_life, open(5))).unwrap();
        assert!(read(&folder.0, first, 0, 8, usize::MAX).is_empty());
        let rows = read(&folder.0, new_life, 0, 8, usize::MAX);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].sequence(), 4);
        assert_eq!(writer.state.loss, LossCounts::default());
    }

    #[test]
    fn reader_bounds_and_terminal_outcomes_survive_restart_and_resend() {
        let folder = Folder::new();
        let scope = scope(7, 1, 1);
        let mut writer = Writer::open(folder.0.clone()).unwrap();
        let ids: Vec<_> = (1..=3).map(|id| {
            let event = open(id);
            let id = event.id;
            writer.handle(Message::Event(scope, event)).unwrap();
            id
        }).collect();
        let rows = read(&folder.0, scope, 2, 1, usize::MAX);
        assert_eq!(rows[0].record().id(), ids[1]);
        assert!(read(&folder.0, scope, 1, 3, 1).is_empty());
        writer.update(&Update::Settle(scope, vec![ids[0]], Settlement::Taken(now_ms()))).unwrap();
        for _ in 0..2 {
            writer.update(&Update::Settle(scope, vec![ids[1]], Settlement::Refused(now_ms()))).unwrap();
        }
        assert_eq!(writer.state.loss.refused, 1);
        assert_eq!(read(&folder.0, scope, 0, 3, usize::MAX)[0].record().id(), ids[2]);
        writer.update(&Update::ResendAll(scope.account.backend)).unwrap();
        let again = Writer::open(folder.0.clone()).unwrap();
        assert_eq!(again.state.loss.refused, 1);
        let rows = read(&folder.0, scope, 0, 3, usize::MAX);
        assert_eq!(rows.iter().map(|row| row.record().id()).collect::<Vec<_>>(), [ids[0], ids[2]]);
    }

    #[test]
    fn a_mutation_receipt_follows_its_persisted_result() {
        let folder = Folder::new();
        let scope = scope(7, 1, 1);
        let mut writer = Writer::open(folder.0.clone()).unwrap();
        let event = open(1);
        let id = event.id;
        writer.handle(Message::Event(scope, event)).unwrap();
        writer.update(&Update::Settle(scope, vec![id], Settlement::Taken(now_ms()))).unwrap();
        assert!(read(&folder.0, scope, 0, 1, usize::MAX).is_empty());
        drop(writer);

        let (sender, line) = mpsc::sync_channel(1);
        let (update, updates) = mpsc::channel();
        let (finished, receipt) = mpsc::channel();
        let root = folder.0.clone();
        let waiting = Arc::new(Mutex::new(VecDeque::new()));
        let counters = Arc::new(Counters::default());
        let worker = counters.clone();
        update.send(ChangeRequest {
            update: Update::ResendAll(scope.account.backend), finished: Some(finished), decision: None,
        }).unwrap();
        let thread = std::thread::spawn(move || run(root, line, Likes::default(), updates, waiting, &worker));
        let result = receipt.recv_timeout(Duration::from_secs(5));
        let rows = read(&folder.0, scope, 0, 1, usize::MAX);
        drop(sender);
        thread.join().unwrap();
        result.unwrap();
        assert_eq!(rows[0].record().id(), id);
    }

    fn restored_start(id: u8) -> Observation {
        let mut observation = start(id);
        observation.kind = Observed::RestoredStart(recorded(start(1).kind));
        observation
    }

    #[test]
    fn three_processes_reuse_the_start_for_sound_at_zero_and_at_a_saved_offset() {
        let root = Folder::new();
        let scope = scope(4, 1, 0);
        let original = start(1).id;
        {
            let mut writer = Writer::open(root.0.clone()).unwrap();
            writer.handle(Message::Event(scope, start(1))).unwrap();
            writer.handle(Message::Checkpoint(scope, original, 7_500)).unwrap();
        }

        for (number, offset) in [(2, 0), (4, 32_000)] {
            let mut writer = Writer::open(root.0.clone()).unwrap();
            let mut heard = restored_start(number);
            if let Observed::RestoredStart(Kind::Start { position_ms, .. }) = &mut heard.kind {
                *position_ms = offset;
            }
            let offered = heard.id;
            writer.handle(Message::Event(scope, heard)).unwrap();
            writer.handle(Message::Checkpoint(scope, offered, offset + 1_000)).unwrap();
            writer.handle(Message::Event(scope, observation(number + 1, Kind::Pause {
                start: offered, position_ms: offset + 1_000,
            }))).unwrap();
        }

        let mut reopened = Writer::open(root.0.clone()).unwrap();
        reopened.activate(scope).unwrap();
        let rows = read(&root.0, scope, 0, events::BATCH_EVENTS, events::BATCH_BYTES);
        assert_eq!(rows.iter().filter(|row| matches!(row.record().kind(), Kind::Start { .. })).count(), 1);
        let resumes: Vec<_> = rows.iter().filter_map(|row| match row.record().kind() {
            Kind::Resume { start, position_ms } => Some((*start, *position_ms)),
            _ => None,
        }).collect();
        assert_eq!(resumes, [(original, 0), (original, 32_000)]);
        let stops: Vec<_> = rows.iter().filter_map(|row| match row.record().kind() {
            Kind::Stop { start, why: Stopped::Unknown, position_ms, .. } => Some((*start, *position_ms)),
            _ => None,
        }).collect();
        assert_eq!(stops, [(original, Some(7_500)), (original, Some(1_000)), (original, Some(33_000))]);
        assert!(rows.iter().filter_map(|row| match row.record().kind() {
            Kind::Pause { start, .. } => Some(*start),
            _ => None,
        }).all(|start| start == original));
    }

    #[test]
    fn a_quit_stop_with_heard_time_can_resume_the_original_start() {
        let root = Folder::new();
        let scope = scope(4, 1, 0);
        let original = start(1).id;
        {
            let mut writer = Writer::open(root.0.clone()).unwrap();
            writer.handle(Message::Event(scope, start(1))).unwrap();
            writer.handle(Message::Event(scope, observation(2, Kind::Stop {
                start: original, why: Stopped::Unknown, position_ms: Some(12_000),
                duration_ms: Some(60_000), heard_ms: Some(12_000),
            }))).unwrap();
        }
        let mut writer = Writer::open(root.0.clone()).unwrap();
        writer.handle(Message::Event(scope, restored_start(3))).unwrap();
        let rows = read(&root.0, scope, 0, events::BATCH_EVENTS, events::BATCH_BYTES);
        assert_eq!(rows.len(), 3);
        assert!(matches!(rows[1].record().kind(), Kind::Stop { heard_ms: Some(12_000), .. }));
        assert!(matches!(rows[2].record().kind(), Kind::Resume { start, .. } if *start == original));
    }

    #[test]
    fn a_taken_start_can_resume_after_pruning_and_an_explicit_stop_ends_it() {
        let root = Folder::new();
        let scope = scope(5, 1, 2);
        let original = start(1).id;
        {
            let mut writer = Writer::open(root.0.clone()).unwrap();
            writer.handle(Message::Event(scope, start(1))).unwrap();
            writer.settle(scope, &[original], Settlement::Taken(1)).unwrap();
            assert!(JournalDirectory::new(&root.0, scope.account).numbers().unwrap().is_empty());
        }

        {
            let mut writer = Writer::open(root.0.clone()).unwrap();
            writer.handle(Message::Event(scope, restored_start(2))).unwrap();
            let rows = read(&root.0, scope, 0, events::BATCH_EVENTS, events::BATCH_BYTES);
            assert!(matches!(rows.last().unwrap().record().kind(), Kind::Resume { start, .. } if *start == original));
        }
        {
            let mut writer = Writer::open(root.0.clone()).unwrap();
            let mut stopped = open(3);
            let Kind::Start { song_id, .. } = recorded(start(1).kind) else { panic!("expected a start") };
            stopped.kind = Observed::EndRestored(super::super::RestorePlace { song_id, position_ms: 0, duration_ms: 185_000 });
            writer.handle(Message::Event(scope, stopped)).unwrap();
        }
        let mut writer = Writer::open(root.0.clone()).unwrap();
        writer.handle(Message::Event(scope, restored_start(4))).unwrap();
        let rows = read(&root.0, scope, 0, events::BATCH_EVENTS, events::BATCH_BYTES);
        assert!(matches!(rows.last().unwrap().record().kind(), Kind::Start { .. }));
        assert_eq!(rows.last().unwrap().record().id(), restored_start(4).id);
    }

    #[test]
    fn a_kill_keeps_flushed_events_and_discards_a_torn_append() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        const CHILD_HOME: &str = "NEXUS_W8_CRASH_TEST_CHILD_HOME";
        const READY: &str = "journal crash fixture ready";
        let scope = scope(7, 1, 1);
        let start_id = EventId::from_bytes([1; 16]);
        if let Some(root) = std::env::var_os(CHILD_HOME) {
            let root = PathBuf::from(root);
            let mut writer = Writer::open(root.clone()).unwrap();
            writer.handle(Message::Event(scope, start(1))).unwrap();
            writer.handle(Message::Checkpoint(scope, start_id, 1_250)).unwrap();
            let directory = JournalDirectory::new(&root, scope.account);
            let mut file = OpenOptions::new().append(true).open(directory.journal(1)).unwrap();
            file.write_all(b"{\"id\":").unwrap();
            eprintln!("{READY}");
            // Keep the file open at the point where a real append could have been cut.
            let _ = std::io::Read::read(&mut std::io::stdin(), &mut [0u8; 1]);
            return;
        }

        let folder = Folder::new();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "journal::writer::tests::a_kill_keeps_flushed_events_and_discards_a_torn_append", "--nocapture"])
            .env(CHILD_HOME, &folder.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn().unwrap();
        let ready = BufReader::new(child.stderr.take().unwrap()).lines()
            .map_while(Result::ok).any(|line| line == READY);
        let killed = child.kill();
        let status = child.wait().unwrap();
        assert!(ready);
        killed.unwrap();
        assert!(!status.success());
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(status.signal(), Some(9));
        }

        let mut writer = Writer::open(folder.0.clone()).unwrap();
        writer.activate(scope).unwrap();
        let events = read(&folder.0, scope, 0, 5, usize::MAX);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].record().id(), start_id);
        assert!(matches!(events[1].record().kind(), Kind::Stop { start, position_ms: Some(1_250), why: Stopped::Unknown, .. } if *start == start_id));
        assert_eq!(writer.state.damaged, 1);
    }

    #[test]
    fn a_failed_change_backs_off_without_blocking_another_account() {
        let folder = Folder::new();
        let first = scope(7, 1, 1);
        let other = scope(7, 2, 1);
        let mut writer = Writer::open(folder.0.clone()).unwrap();
        for (scope, id) in [(first, 1), (other, 2)] {
            writer.handle(Message::Event(scope, open(id))).unwrap();
        }
        let path = JournalDirectory::new(&folder.0, first.account).outcomes(1);
        fs::write(&path, b"bad sidecar").unwrap();
        let mut queue = VecDeque::new();
        let mut receipts = Vec::new();
        for (scope, id) in [(first, 1), (first, 1), (other, 2)] {
            let (finished, receipt) = mpsc::channel();
            let update = Update::Settle(scope, vec![open(id).id], Settlement::Taken(now_ms()));
            queue.push_back(QueuedChange {
                request: ChangeRequest { update, finished: Some(finished), decision: None }, retry: Retry::default(),
            });
            receipts.push(receipt);
        }
        let now = Instant::now();
        assert!(apply_changes(&mut writer, &mut queue, now));
        assert_eq!(queue.len(), 2);
        assert!(receipts[2].try_recv().is_ok());
        assert!(receipts[0].try_recv().is_err() && receipts[1].try_recv().is_err());

        fs::remove_file(path).unwrap();
        assert!(!apply_changes(&mut writer, &mut queue, now + FIRST_RETRY - Duration::from_millis(1)));
        assert!(apply_changes(&mut writer, &mut queue, now + FIRST_RETRY));
        assert!(queue.is_empty());
        assert!(receipts[0].try_recv().is_ok() && receipts[1].try_recv().is_ok());
    }

    #[test]
    fn an_old_scope_cannot_block_the_current_scope() {
        let folder = Folder::new();
        let old = scope(7, 1, 1);
        let current = scope(7, 1, 2);
        let mut writer = Writer::open(folder.0.clone()).unwrap();
        writer.activate(current).unwrap();
        assert!(!writer.activate_current_life(old).unwrap());
        assert!(writer.activate_current_life(current).unwrap());
        assert_eq!(writer.waiting().unwrap().scope.life, 2);
    }

    #[test]
    fn malformed_state_is_kept_aside_without_reusing_a_sequence() {
        let folder = Folder::new();
        let scope = scope(7, 1, 1);
        let mut writer = Writer::open(folder.0.clone()).unwrap();
        writer.handle(Message::Event(scope, open(1))).unwrap();
        drop(writer);
        fs::write(folder.0.join("state.json"), b"bad state").unwrap();
        let mut writer = Writer::open(folder.0.clone()).unwrap();
        writer.handle(Message::Event(scope, open(2))).unwrap();
        let rows = read(&folder.0, scope, 0, 5, usize::MAX);
        assert_eq!(rows.iter().map(events::Placed::sequence).collect::<Vec<_>>(), [1, 2]);
        assert!(fs::read_dir(&folder.0).unwrap().flatten()
            .any(|entry| fs::read(entry.path()).is_ok_and(|bytes| bytes == b"bad state")));
    }

    #[test]
    fn a_batch_skips_files_wholly_before_its_cursor() {
        let folder = Folder::new();
        let scope = scope(7, 1, 1);
        let directory = JournalDirectory::new(&folder.0, scope.account);
        fs::create_dir_all(directory.journal(1)).unwrap(); // fails if opened as a file
        let event = open(2);
        let mut contents = events::file_header(scope.life).unwrap();
        contents.extend(Record::new(event.id, event.at, recorded(event.kind)).unwrap().place(50).unwrap().line().unwrap());
        fs::write(directory.journal(50), contents).unwrap();
        let rows = read(&folder.0, scope, 50, 5, usize::MAX);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].sequence(), 50);
    }

    #[test]
    fn oversized_display_fields_still_keep_the_start() {
        let folder = Folder::new();
        let scope = scope(7, 1, 1);
        let mut writer = Writer::open(folder.0.clone()).unwrap();
        let mut observation = start(1);
        let Observed::Event(Kind::Start { title, artist, album, .. }) = &mut observation.kind else {
            panic!("expected a start");
        };
        for field in [title, artist, album] {
            *field = "🎷".repeat(events::TEXT_CHARS * 2);
        }
        let id = observation.id;
        writer.handle(Message::Event(scope, observation)).unwrap();
        let rows = read(&folder.0, scope, 0, 1, usize::MAX);
        assert_eq!(rows[0].record().id(), id);
        assert!(rows[0].line().unwrap().len() <= events::EVENT_BYTES + 1);
    }

    #[test]
    fn a_cut_after_recording_an_eviction_completes_it_without_double_counting() {
        let folder = Folder::new();
        let scope = scope(7, 1, 1);
        let mut writer = Writer::open(folder.0.clone()).unwrap();
        writer.handle(Message::Event(scope, open(1))).unwrap();
        let mut evidence = writer.state.clone();
        evidence.loss.add(Loss::FilesFull, 1);
        evidence.pending = Some(Pending { account: scope.account, change: Change::Remove(vec![1]) });
        writer.save(evidence).unwrap();
        for _ in 0..2 {
            let after = Writer::open(folder.0.clone()).unwrap();
            assert!(after.state.pending.is_none());
            assert_eq!(after.state.loss.files_full, 1);
            assert!(read(&folder.0, scope, 0, 8, usize::MAX).is_empty());
        }
    }
    fn recap_rows(root: &Path, scope: Scope) -> Vec<events::recap::Row> {
        let directory = recap_lane::directory(root, scope.account);
        directory.numbers().unwrap().into_iter()
            .filter_map(|file| recap_lane::read(&directory, file).unwrap().1)
            .filter(|file| file.life == scope.life)
            .flat_map(|file| file.rows).collect()
    }

    #[test]
    fn recap_switch_leaves_legacy_bytes_and_uses_the_next_number_for_a_new_start() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(42, 1, 1);
        let mut writer = Writer::open(root.clone()).unwrap();
        writer.handle(Message::Event(scope, open(1))).unwrap();
        assert!(!recap_lane::root_at(&root).exists());
        let directory = JournalDirectory::new(&root, scope.account);
        let old = fs::read(directory.journal(1)).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        let mut listening = start(2);
        listening.recap = Some(RecapObservation {
            local: events::recap::LocalTime { offset_min: Some(600), zone: Some("Windows: E. Australia Standard Time".into()) },
            start: Some(Box::new(events::recap::StartFacts {
                shuffle: Some(false), album_id: Some("fixture-album".into()), ..Default::default()
            })),
        });
        writer.handle(Message::Event(scope, listening)).unwrap();
        assert_eq!(fs::read(directory.journal(1)).unwrap(), old);
        let rows = recap_rows(&root, scope);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].sequence(), 2);
        let value = serde_json::from_str::<serde_json::Value>(rows[0].original()).unwrap();
        assert_eq!(value["local"]["offset_min"], 600);
        assert_eq!(value["event"]["album_id"], "fixture-album");
        assert_eq!(value["event"]["shuffle"], false);
        assert!(directory.read_continuation().is_none());
        assert_eq!(writer.current.as_ref().unwrap().continuation.latest(), None);
    }

    fn recap_start(id: u8) -> Observation {
        let mut listening = start(id);
        listening.recap = Some(RecapObservation {
            local: events::recap::LocalTime { offset_min: Some(600), zone: Some("Windows: E. Australia Standard Time".into()) },
            start: Some(Box::new(events::recap::StartFacts { shuffle: Some(false), ..Default::default() })),
        });
        listening
    }

    /// C53, rule 7: an unreadable recap `switch.json` counts as not switched; the next
    /// confirmed status rewrites it and the new form resumes. Red before: the scan failed on
    /// it, and every play after was lost to the error.
    #[test]
    fn an_unreadable_switch_file_is_rewritten_by_a_confirmed_status() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(44, 1, 1);
        let switch = recap_lane::directory(&root, scope.account).0.join("switch.json");
        fs::create_dir_all(switch.parent().unwrap()).unwrap();
        fs::write(&switch, b"{\"li").unwrap();
        let mut writer = Writer::open(root.clone()).unwrap();
        writer.handle(Message::Event(scope, open(1))).unwrap();
        assert_eq!(read(&root, scope, 1, 100, 1 << 20).len(), 1, "the old way meanwhile");
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        let kept = serde_json::from_slice::<serde_json::Value>(&fs::read(&switch).unwrap()).unwrap();
        assert_eq!(kept["life"], 1, "rewritten for this life");
        writer.handle(Message::Event(scope, recap_start(2))).unwrap();
        assert_eq!(recap_rows(&root, scope).len(), 1, "the new form resumes");
        assert_eq!(read(&root, scope, 1, 100, 1 << 20).len(), 1, "nothing more the old way");
    }

    /// C53, rule 7: an unreadable or locked (here: not a file) recap `switch.json` with no
    /// confirmed status: a play is recorded the old way, not lost, and never in the new form.
    #[test]
    fn an_unreadable_switch_file_without_a_confirmation_records_the_old_way() {
        for unreadable in [false, true] {
            let folder = Folder::new();
            let root = folder.0.join("listening-journal");
            let scope = scope(45, 1, 1);
            let switch = recap_lane::directory(&root, scope.account).0.join("switch.json");
            if unreadable {
                fs::create_dir_all(&switch).unwrap();
            } else {
                fs::create_dir_all(switch.parent().unwrap()).unwrap();
                fs::write(&switch, b"not json").unwrap();
            }
            let mut writer = Writer::open(root.clone()).unwrap();
            writer.handle(Message::Event(scope, open(1))).unwrap();
            writer.handle(Message::Event(scope, start(2))).unwrap();
            assert_eq!(read(&root, scope, 1, 100, 1 << 20).len(), 2, "recorded the old way (locked: {unreadable})");
            assert!(recap_rows(&root, scope).is_empty(), "never the new form unconfirmed");
        }
    }

    /// A2 (round 2, must fix 1): core's SwitchOff is kept on disk at once (the off marker
    /// written, then the switch removed). From then on nothing of the life goes in the recap
    /// form: not an observation made before the off reached the writer, not a stale yes, and
    /// not a later start, although a recap file of the life is still on disk. Only SwitchOn
    /// lifts it.
    #[test]
    fn a_switch_off_is_kept_and_no_later_start_records_the_recap_form() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(46, 1, 1);
        let dir = recap_lane::directory(&root, scope.account).0;
        let mut writer = Writer::open(root.clone()).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        writer.handle(Message::Event(scope, recap_start(1))).unwrap();
        assert_eq!(recap_rows(&root, scope).len(), 1, "on: the recap form");
        writer.update(&Update::RecapSwitch(scope, false)).unwrap();
        assert!(!dir.join("switch.json").exists(), "the switch removed at the answer");
        let off = serde_json::from_slice::<serde_json::Value>(&fs::read(dir.join("off.json")).unwrap()).unwrap();
        assert_eq!(off["life"], 1, "the off marker kept for this life");
        writer.handle(Message::Event(scope, recap_start(2))).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        assert!(!dir.join("switch.json").exists(), "a stale yes does not put it back");
        let mut like = ActionRows { at: now_ms(), local: Default::default(), claim_before_writing: false,
            parts: VecDeque::from([(EventId::from_bytes([46; 16]), serde_json::json!({"kind":"like","target_kind":"song","target_id":"late"}))]),
        };
        writer.write_action(scope, &mut like).unwrap();
        assert!(like.parts.is_empty(), "a like queued while on is not kept for a retry");
        assert_eq!(recap_rows(&root, scope).len(), 1, "nothing more in the recap form, likes included");
        drop(writer);
        assert!(!recap_lane::has_switch(&root, scope), "the next start is told: not switched");
        let mut next = Writer::open(root.clone()).unwrap();
        next.handle(Message::Event(scope, recap_start(3))).unwrap();
        assert_eq!(recap_rows(&root, scope).len(), 1, "a later start: the old form, the recap file of the life notwithstanding");
        let starts = read(&root, scope, 1, 100, 1 << 20).into_iter()
            .filter(|row| matches!(row.record().kind(), Kind::Start { .. })).count();
        assert_eq!(starts, 2, "both plays after the off kept the old way (beside the stop recovered for the first)");
        next.update(&Update::RecapSwitch(scope, true)).unwrap();
        assert!(dir.join("switch.json").exists() && !dir.join("off.json").exists(), "SwitchOn: the switch, then the marker gone");
        next.handle(Message::Event(scope, recap_start(4))).unwrap();
        assert_eq!(recap_rows(&root, scope).len(), 2, "on again: the recap form");
    }

    /// A2: a crash between writing the off marker and removing the switch leaves both: off
    /// wins. An off marker that cannot be read counts as there (records less).
    #[test]
    fn a_crash_between_the_off_marker_and_the_switch_comes_out_off() {
        for marker in [&b"{\"life\":1}"[..], b"{\"li"] {
            let folder = Folder::new();
            let root = folder.0.join("listening-journal");
            let scope = scope(47, 1, 1);
            let dir = recap_lane::directory(&root, scope.account).0;
            let mut writer = Writer::open(root.clone()).unwrap();
            writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
            writer.handle(Message::Event(scope, recap_start(1))).unwrap();
            drop(writer);
            fs::write(dir.join("off.json"), marker).unwrap();
            assert!(dir.join("switch.json").exists());
            assert!(!recap_lane::has_switch(&root, scope));
            let mut next = Writer::open(root.clone()).unwrap();
            next.handle(Message::Event(scope, recap_start(2))).unwrap();
            assert_eq!(recap_rows(&root, scope).len(), 1, "the old form: {:?}", String::from_utf8_lossy(marker));
        }
    }

    /// The lead's 21:45 (R-A2C round 2, should-know 4): an off marker that cannot be written
    /// still means the old form for the rest of this run, kept in memory; the write is tried
    /// again, and a later start reads what got to disk.
    #[test]
    fn an_off_marker_that_cannot_be_written_is_the_old_form_for_this_run() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(49, 1, 1);
        let dir = recap_lane::directory(&root, scope.account).0;
        let mut writer = Writer::open(root.clone()).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        writer.handle(Message::Event(scope, recap_start(1))).unwrap();
        assert_eq!(recap_rows(&root, scope).len(), 1, "on: the recap form");
        // Nothing can be written where the marker goes.
        fs::create_dir_all(dir.join("off.json").join("in-the-way")).unwrap();
        assert!(writer.update(&Update::RecapSwitch(scope, false)).is_err(), "the marker could not be written");
        assert!(dir.join("switch.json").exists(), "the switch is not removed without the marker");
        writer.handle(Message::Event(scope, recap_start(2))).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        writer.handle(Message::Event(scope, recap_start(3))).unwrap();
        assert_eq!(recap_rows(&root, scope).len(), 1, "the old form for the rest of the run, a stale yes included");
        // The way cleared: the retry keeps it.
        fs::remove_dir_all(dir.join("off.json")).unwrap();
        writer.update(&Update::RecapSwitch(scope, false)).unwrap();
        assert!(dir.join("off.json").is_file() && !dir.join("switch.json").exists());
        drop(writer);
        assert!(!recap_lane::has_switch(&root, scope));
    }

    /// R-A2W should-know 5: an off whose marker cannot be written holds for the rest of the run
    /// also when no lane of the account was open as it came (the lane opened later reads the
    /// old switch from disk) and when the open lane is read again from disk; the write is tried
    /// again and, once it lands, the next run reads it.
    #[cfg(unix)]
    #[test]
    fn an_off_not_written_holds_for_a_lane_read_again_from_disk() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(50, 1, 1);
        let dir = recap_lane::directory(&root, scope.account).0;
        let mut writer = Writer::open(root.clone()).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        writer.handle(Message::Event(scope, recap_start(1))).unwrap();
        assert_eq!(recap_rows(&root, scope).len(), 1, "on: the recap form");
        drop(writer);
        // A new run: the off comes before any lane of the account is open, and nothing can be
        // written in the account's folder just then (nothing is left in the marker's place).
        use std::os::unix::fs::PermissionsExt;
        let mut writer = Writer::open(root.clone()).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        let failed = writer.update(&Update::RecapSwitch(scope, false));
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(failed.is_err(), "the marker could not be written");
        assert!(dir.join("switch.json").exists() && !dir.join("off.json").exists());
        writer.handle(Message::Event(scope, recap_start(2))).unwrap();
        assert_eq!(recap_rows(&root, scope).len(), 1, "the lane opened after it: the old form");
        // The open lane read again from disk (a resend of everything) keeps it too.
        writer.update(&Update::RecapResendAll(scope.account.backend)).unwrap();
        writer.handle(Message::Event(scope, recap_start(3))).unwrap();
        assert_eq!(recap_rows(&root, scope).len(), 1, "read again from disk: the old form");
        writer.update(&Update::RecapSwitch(scope, false)).unwrap();
        assert!(dir.join("off.json").is_file() && !recap_lane::has_switch(&root, scope), "tried again, kept");
        // Written, it is no longer held over the disk: the server's on is the recap form again,
        // also for a lane read again from disk.
        writer.update(&Update::RecapSwitch(scope, true)).unwrap();
        writer.update(&Update::RecapResendAll(scope.account.backend)).unwrap();
        writer.handle(Message::Event(scope, recap_start(4))).unwrap();
        assert_eq!(recap_rows(&root, scope).len(), 2, "on again: the recap form");
    }

    /// A2 (ruling 5): rows recorded while on still go after an off: the window is told they
    /// wait, without being told the life records in the recap form.
    #[test]
    fn rows_recorded_while_on_are_still_offered_after_an_off() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(48, 1, 1);
        let mut writer = Writer::open(root.clone()).unwrap();
        writer.handle(Message::Event(scope, open(1))).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        writer.handle(Message::Event(scope, recap_start(2))).unwrap();
        let switched = |found: &[Waiting]| found.iter().map(|waiting| (waiting.recap, waiting.pending, waiting.switched)).collect::<Vec<_>>();
        assert_eq!(switched(&waiting_for(&writer, Some(scope))), [(false, 1, false), (true, 1, true)]);
        writer.update(&Update::RecapSwitch(scope, false)).unwrap();
        assert_eq!(switched(&waiting_for(&writer, Some(scope))), [(false, 1, false), (true, 1, false)],
            "still offered, and not as switched");
    }

    /// The recap rows a send would read now, as the reader reads them for core.
    fn recap_read(root: &Path, scope: Scope) -> Vec<events::recap::Row> {
        let (send, receive) = mpsc::channel();
        crate::journal::reader::ReadJob::Recap(crate::journal::reader::RecapRead {
            scope, from: 0, max_events: 500, max_bytes: 1 << 20,
            answered: Box::new(move |rows| { let _ = send.send(rows); }),
        }).run(root);
        receive.recv().unwrap()
    }

    /// A2 (the lead's 20:26 check): recap rows journalled while on, the off marker written,
    /// then the rows sent and answered (one taken, one refused): each is settled once, by id,
    /// whatever the marker says, and nothing is read or offered again, nor after a restart.
    #[test]
    fn rows_sent_after_an_off_are_settled_once_and_never_sent_again() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(49, 1, 1);
        let mut writer = Writer::open(root.clone()).unwrap();
        writer.handle(Message::Event(scope, open(1))).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        writer.handle(Message::Event(scope, recap_start(2))).unwrap();
        writer.handle(Message::Event(scope, recap_start(3))).unwrap();
        writer.update(&Update::RecapSwitch(scope, false)).unwrap();
        let rows = recap_read(&root, scope);
        assert_eq!(rows.len(), 2, "recorded while on: still sent after the off");
        writer.update(&Update::RecapSettle(scope, vec![rows[0].id()], Settlement::Taken(now_ms()))).unwrap();
        writer.update(&Update::RecapSettle(scope, vec![rows[1].id()], Settlement::Refused(now_ms()))).unwrap();
        assert!(recap_read(&root, scope).is_empty(), "both settled: nothing to send again");
        assert!(!waiting_for(&writer, Some(scope)).iter().any(|waiting| waiting.recap), "nothing offered");
        drop(writer);
        let mut next = Writer::open(root.clone()).unwrap();
        assert!(next.activate_current_life(scope).unwrap());
        assert!(recap_read(&root, scope).is_empty(), "after a restart too");
        assert!(!waiting_for(&next, Some(scope)).iter().any(|waiting| waiting.recap), "nothing offered after a restart");
    }

    #[test]
    fn a_mid_song_switch_recovers_heard_time_once_and_closes_the_shipped_snapshot() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(43, 1, 1);
        let mut writer = Writer::open(root.clone()).unwrap();
        let first = start(1);
        let id = first.id;
        writer.handle(Message::Event(scope, first)).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, Some((id, 4010, 3910)))).unwrap();
        drop(writer);

        for _ in 0..2 {
            let mut next = Writer::open(root.clone()).unwrap();
            next.activate_current_life(scope).unwrap();
            let rows = recap_rows(&root, scope);
            assert_eq!(rows.len(), 1);
            assert!(matches!(rows[0].ordinary().unwrap().record().kind(), Kind::Stop {
                start, position_ms: Some(4010), heard_ms: Some(3910), why: Stopped::Unknown, ..
            } if *start == id));
            let directory = JournalDirectory::new(&root, scope.account);
            let saved = directory.read_continuation().unwrap();
            assert_eq!(saved.play.latest(), Some(id));
            assert_eq!(saved.play.open(), None);
            assert_eq!(read(&root, scope, 0, usize::MAX, usize::MAX).len(), 1);
        }
    }

    #[test]
    fn late_failure_retries_only_unwritten_parts_with_their_original_ids() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(45, 1, 1);
        let mut writer = Writer::open(root.clone()).unwrap();
        let parts: VecDeque<_> = (1..=3).map(|number| (EventId::from_bytes([number; 16]), serde_json::json!({
            "kind": "playlist_songs_added", "playlist_id": "p", "song_ids": [number.to_string()],
            "action_id": "00000000000000000000000000000001", "part": number, "part_count": 3,
        }))).collect();
        let mut action = ActionRows { at: now_ms(), local: Default::default(), parts, claim_before_writing: false };
        let mut calls = 0;
        let result = writer.write_action_with(scope, &mut action, |lane, life, row| {
            calls += 1;
            if calls <= 2 { assert!(lane.append(life, row)?); }
            if calls == 2 { return Err(io::Error::other("lost flush confirmation")); }
            Ok(true)
        });
        assert!(result.is_err());
        assert_eq!(action.parts.len(), 2);
        assert_eq!(recap_rows(&root, scope).len(), 2);
        writer.write_action(scope, &mut action).unwrap();
        assert!(action.parts.is_empty());
        let rows = recap_rows(&root, scope);
        assert_eq!(rows.iter().map(|row| row.id()).collect::<Vec<_>>(),
            [1, 2, 3].map(|id| EventId::from_bytes([id; 16])));
    }

    #[test]
    fn an_action_row_is_written_byte_for_byte_as_the_shared_vector() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(48, 1, 1);
        let mut writer = Writer::open(root.clone()).unwrap();
        let press = EventId::from_hex("00112233445566778899aabbccddeeff").unwrap();
        let local = events::recap::LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
        let mut action = ActionRows { at: 1_700_000_000_000, local, claim_before_writing: false,
            parts: VecDeque::from([(press, serde_json::json!({"kind": "unlike", "target_kind": "album", "target_id": "al-1"}))]),
        };
        writer.write_action(scope, &mut action).unwrap();
        let rows = recap_rows(&root, scope);
        let row = rows.last().unwrap();
        assert_eq!(row.original(), format!(concat!(r#"{{"at_ms":1700000000000,"event":{{"kind":"unlike","target_id":"al-1","#,
            r#""target_kind":"album"}},"id":"00112233445566778899aabbccddeeff","#,
            r#""local":{{"offset_min":600,"zone":"Australia/Brisbane"}},"sequence":{}}}"#), row.sequence()));
    }

    #[test]
    fn open_interval_survives_switching_accounts_and_rescanning_the_writer() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let first_scope = scope(46, 1, 1);
        let other = scope(46, 2, 1);
        let mut writer = Writer::open(root.clone()).unwrap();
        let initial = start(1);
        let id = initial.id;
        writer.handle(Message::Event(first_scope, initial)).unwrap();
        writer.handle(Message::RecapCheckpoint(first_scope, None)).unwrap();
        crate::config::mark_window_thread();
        let flushes = crate::config::window_flushes();
        writer.handle(Message::RecapCheckpoint(first_scope, Some((id, 110, 100)))).unwrap();
        assert_eq!(crate::config::window_flushes(), flushes);
        writer.handle(Message::Event(other, open(2))).unwrap();
        writer.handle(Message::RecapCheckpoint(first_scope, Some((id, 220, 200)))).unwrap();
        writer.current = None;
        writer.handle(Message::RecapCheckpoint(first_scope, Some((id, 330, 300)))).unwrap();
        drop(writer);

        let mut next = Writer::open(root.clone()).unwrap();
        next.activate_current_life(first_scope).unwrap();
        let rows = recap_rows(&root, first_scope);
        assert_eq!(rows.len(), 1);
        assert!(matches!(rows[0].ordinary().unwrap().record().kind(), Kind::Stop {
            position_ms: Some(330), heard_ms: Some(300), ..
        }));
    }

    #[test]
    fn recovery_removes_only_its_temporary_checkpoints_and_claims() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(47, 1, 1);
        let mut writer = Writer::open(root.clone()).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        let first = start(1);
        let id = first.id;
        writer.handle(Message::Event(scope, first)).unwrap();
        let current = writer.current.as_ref().unwrap();
        let checkpoint = current.recap.checkpoint();
        let temporary = |path: &Path| path.with_file_name(crate::config::temp_for(path));
        let temp_point = temporary(&checkpoint);
        let contents = events::recap::Checkpoint { life: scope.life, start: id, opened: 1, position_ms: 800, heard_ms: Some(700) };
        fs::write(&temp_point, serde_json::to_vec(&contents).unwrap()).unwrap();

        let claims = recap_lane::claims(&root, scope);
        fs::create_dir_all(&claims).unwrap();
        let next_id = EventId::from_bytes([3; 16]);
        let next_claim = claims.join(next_id.to_hex());
        let temp_claim = temporary(&next_claim);
        fs::write(&temp_claim, []).unwrap();
        let prior_claim = claims.join(EventId::from_bytes([4; 16]).to_hex());
        fs::write(&prior_claim, []).unwrap();
        let other = claims.join("unrelated.1.1.tmp");
        fs::write(&other, []).unwrap();
        drop(writer);

        let mut writer = Writer::open(root.clone()).unwrap();
        writer.activate_current_life(scope).unwrap();
        assert!(!temp_point.exists());
        assert!(!temp_claim.exists());
        assert!(prior_claim.exists() && other.exists());
        let mut action = ActionRows { at: now_ms(), local: Default::default(), claim_before_writing: true,
            parts: VecDeque::from([(next_id, serde_json::json!({"kind":"like","target_kind":"song","target_id":"late"}))]),
        };
        writer.write_action(scope, &mut action).unwrap();
        assert!(next_claim.exists());
        let rows = recap_rows(&root, scope);
        assert_eq!(rows.len(), 3);
        assert!(matches!(rows[1].ordinary().unwrap().record().kind(), Kind::Stop {
            position_ms: None, heard_ms: None, ..
        }));
        assert_eq!(rows[2].id(), next_id);
    }

    #[test]
    fn an_unreadable_or_torn_checkpoint_means_an_unmeasured_stop() {
        for kind in ["missing", "empty", "truncated", "directory", "wrong-interval"] {
            let folder = Folder::new();
            let root = folder.0.join("listening-journal");
            let scope = scope(47, 1, 1);
            let mut writer = Writer::open(root.clone()).unwrap();
            let initial = start(1);
            let id = initial.id;
            writer.handle(Message::Event(scope, initial)).unwrap();
            writer.handle(Message::Checkpoint(scope, id, 12)).unwrap();
            writer.handle(Message::RecapCheckpoint(scope, Some((id, 220, 200)))).unwrap();
            let path = writer.current.as_ref().unwrap().recap.checkpoint();
            fs::remove_file(&path).unwrap();
            match kind {
                "missing" => {}
                "empty" => fs::write(&path, b"").unwrap(),
                "truncated" => fs::write(&path, b"{\"position_ms\":120").unwrap(),
                "directory" => fs::create_dir(&path).unwrap(),
                _ => write_json(&path, &events::recap::Checkpoint {
                    life: scope.life, start: id, opened: 99, position_ms: 220, heard_ms: Some(200),
                }).unwrap(),
            }
            drop(writer);
            Writer::open(root.clone()).unwrap().activate_current_life(scope).unwrap();
            let rows = recap_rows(&root, scope);
            assert_eq!(rows.len(), 1);
            assert!(matches!(rows[0].ordinary().unwrap().record().kind(), Kind::Stop {
                position_ms: None, heard_ms: None, ..
            }), "{kind}");
        }
    }

    #[test]
    fn a_settled_legacy_tail_is_sealed_before_the_retention_plan() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(48, 1, 1);
        let mut writer = Writer::open(root.clone()).unwrap();
        let observation = open(1);
        let id = observation.id;
        writer.handle(Message::Event(scope, observation)).unwrap();
        writer.update(&Update::Settle(scope, vec![id], Settlement::Taken(now_ms() - events::KEEP_MS - 1))).unwrap();
        assert!(!writer.current.as_ref().unwrap().can_append);
        writer.handle(Message::Event(scope, open(2))).unwrap();
        let directory = JournalDirectory::new(&root, scope.account);
        let numbers = directory.numbers().unwrap();
        assert_eq!(numbers, [2]);
        assert_eq!(directory.read(numbers[0]).unwrap().1.unwrap().events.len(), 1);
    }

    #[test]
    #[ignore = "filesystem measurement, run explicitly on the development machine"]
    fn recap_checkpoint_listening_hour() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(44, 1, 1);
        let mut writer = Writer::open(root).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        let mut observed = start(1);
        observed.at = now_ms();
        let id = observed.id;
        writer.handle(Message::Event(scope, observed)).unwrap();

        // This thread is the only writer during the sample. Use the existing
        // flush counter to count real calls to the durable write path.
        crate::config::mark_window_thread();
        let before = crate::config::window_flushes();
        let started = Instant::now();
        for index in 1..=1800 {
            let position = index * 2000;
            writer.handle(Message::RecapCheckpoint(scope, Some((id, position, position)))).unwrap();
        }
        let elapsed = started.elapsed();
        let flushed = crate::config::window_flushes() - before;
        let point = read_json::<events::recap::Checkpoint>(
            &writer.current.as_ref().unwrap().recap.checkpoint()
        ).unwrap().unwrap();
        assert_eq!(point.position_ms, 3_600_000);
        println!("checkpoint writes: 1800, flushed replacements: {flushed}, writer time: {:.3} ms",
            elapsed.as_secs_f64() * 1000.0);
    }

    #[test]
    fn recap_receipts_and_put_back_only_change_their_own_journal() {
        let folder = Folder::new();
        let root = folder.0.join("listening-journal");
        let scope = scope(44, 1, 1);
        let mut writer = Writer::open(root.clone()).unwrap();
        let legacy = Observation { at: now_ms(), ..open(1) };
        let legacy_id = legacy.id;
        writer.handle(Message::Event(scope, legacy)).unwrap();
        writer.handle(Message::RecapCheckpoint(scope, None)).unwrap();
        let recap = Observation { at: now_ms(), ..open(2) };
        let recap_id = recap.id;
        writer.handle(Message::Event(scope, recap)).unwrap();
        writer.update(&Update::Settle(scope, vec![legacy_id], Settlement::Taken(now_ms()))).unwrap();
        writer.update(&Update::RecapSettle(scope, vec![recap_id], Settlement::Taken(now_ms()))).unwrap();
        assert_eq!(writer.waiting().unwrap().pending, 0);
        assert_eq!(writer.current.as_ref().unwrap().recap.waiting(scope).pending, 0);
        writer.update(&Update::RecapResendAll(scope.account.backend)).unwrap();
        assert_eq!(writer.waiting().unwrap().pending, 0);
        assert_eq!(writer.current.as_ref().unwrap().recap.waiting(scope).pending, 1);
        writer.update(&Update::ResendAll(scope.account.backend)).unwrap();
        assert_eq!(writer.waiting().unwrap().pending, 1);
        assert_eq!(writer.current.as_ref().unwrap().recap.waiting(scope).pending, 1);
    }

}
