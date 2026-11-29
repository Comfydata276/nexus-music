//! One ordered Saver owns these files. The small queue and writer file commits
//! both the shared number and the record snapshot and log prefix it belongs to.
//! A crash before replacing that file leaves the old record and number current.

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, Read as _, Seek, Write as _};

use super::*;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    storage: u8,
}

#[derive(Clone, Serialize)]
pub(in crate::sync) struct Writer {
    #[serde(skip)]
    root: PathBuf,
    epoch: u64,
    through: u64,
    split_rows: bool,
    pub(in crate::sync) enabled: bool,
    #[serde(flatten)]
    pub(in crate::sync) queue: QueueWriter,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadWriter {
    epoch: u64,
    through: u64,
    #[serde(default)]
    split_rows: bool,
    enabled: bool,
    stream: Box<RawValue>,
    queue: ReadQueueState,
}

impl Writer {
    pub(in crate::sync) fn open(path: &Path) -> io::Result<Self> {
        let root = path.with_extension("store");
        let state: ReadWriter = serde_json::from_reader(BufReader::new(File::open(root.join("queue.json"))?))?;
        let stream = wire::read::<Stream>(state.stream.get().as_bytes()).map_err(invalid)?;
        let queue = state.queue.restore(stream)?;
        Ok(Self { root, epoch: state.epoch, through: state.through, split_rows: state.split_rows,
            enabled: state.enabled, queue: QueueWriter { stream, queue } })
    }

    pub(in crate::sync) fn keep(&self) -> io::Result<()> {
        replace(&self.root.join("queue.json"), self)
    }

    fn snapshot(&self) -> PathBuf {
        self.root.join(format!("record-{}.json", self.epoch))
    }

    fn answers(&self) -> PathBuf {
        self.root.join(format!("answers-{}.jsonl", self.epoch))
    }

    fn rows(&self) -> PathBuf {
        self.root.join(format!("replica-{}.json", self.epoch))
    }

    #[cfg(test)]
    pub(in crate::sync) fn epoch(&self) -> u64 {
        self.epoch
    }

    #[cfg(test)]
    pub(in crate::sync) fn test_files(&self) -> (PathBuf, PathBuf) {
        (self.snapshot(), self.answers())
    }

    #[cfg(test)]
    pub(in crate::sync) fn test_replica(&self) -> PathBuf {
        self.rows()
    }
}

pub(in crate::sync) struct Store {
    pub(in crate::sync) profile: Profile,
    writer: Writer,
}

thread_local! {
    // Only the Saver uses this in the player. The header is always read again:
    // a queue turn can change the stream without touching the record files.
    static CACHED: RefCell<Option<Store>> = const { RefCell::new(None) };
}

#[derive(Serialize)]
struct Answer<'a> {
    reserved: Stream,
    checked: &'a record::WriteAnswer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadAnswer {
    reserved: Box<RawValue>,
    checked: Box<RawValue>,
}

#[derive(Serialize)]
struct Local<'a> {
    pending: Vec<&'a Edit>,
    enabled: bool,
    import: &'a Import,
    added: &'a notes::Kept,
    choices: &'a step::Choices,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadLocal {
    pending: Vec<Box<RawValue>>,
    enabled: bool,
    import: Import,
    added: notes::Kept,
    choices: step::Choices,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadEdit {
    local: ReadLocal,
}

impl Store {
    pub(in crate::sync) fn initialize(path: &Path, profile: Profile) -> io::Result<()> {
        let writer = Writer {
            root: path.with_extension("store"), epoch: fastrand::u64(1..), through: 0, split_rows: true,
            enabled: profile.enabled, queue: profile.writer.clone(),
        };
        fs::create_dir_all(&writer.root)?;
        Self::snapshot(&profile, &writer)?;
        writer.keep()?;
        replace(path, &Marker { storage: 1 })?;
        CACHED.set(Some(Self { profile, writer }));
        Ok(())
    }

    fn read_writer(path: &Path) -> io::Result<Writer> {
        let marker = serde_json::from_reader::<_, Marker>(BufReader::new(File::open(path)?));
        match marker {
            Ok(Marker { storage: 1 }) => {},
            Ok(_) => return Err(invalid("unknown sharing storage")),
            Err(_) => Self::initialize(path, Profile::read(path)?)?,
        }
        Writer::open(path)
    }

    pub(in crate::sync) fn with<T>(path: &Path, edit: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        let writer = Self::read_writer(path)?;
        let profile = match CACHED.take() {
            Some(store) if store.writer.root == writer.root && store.writer.epoch == writer.epoch
                && store.writer.through == writer.through => store.profile,
            _ => Self::replay(&writer)?,
        };
        let mut store = Self { profile, writer };
        store.apply_writer()?;
        let result = edit(&mut store)?;
        CACHED.set(Some(store));
        Ok(result)
    }

    pub(in crate::sync) fn queue_scrub_marker(path: &Path) -> PathBuf {
        path.with_extension("queue-scrub")
    }

    pub(in crate::sync) fn queue_scrub_owed(path: &Path) -> bool {
        !matches!(fs::symlink_metadata(Self::queue_scrub_marker(path)), Err(error) if error.kind() == io::ErrorKind::NotFound)
    }

    pub(in crate::sync) fn finish_queue_scrub(path: &Path) -> io::Result<()> {
        Self::forget_queue(path)?;
        match fs::remove_file(Self::queue_scrub_marker(path)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    /// Forget the captured queue, including a copy in the record snapshot.
    /// The same transaction keeps the stream floor and pending record edits.
    pub(in crate::sync) fn forget_queue(path: &Path) -> io::Result<()> {
        if path.try_exists()? {
            Self::with(path, |store| {
                store.profile.writer.clear_queue_choice();
                store.keep()
            })?;
        }
        let draft = path.with_extension("local.json");
        if draft.try_exists()? {
            let mut profile = Profile::read(&draft)?;
            profile.writer.clear_queue_choice();
            profile.keep(&draft)?;
        }
        Ok(())
    }

    fn replay(writer: &Writer) -> io::Result<Profile> {
        let mut profile = Profile::read(&writer.snapshot())?;
        if writer.split_rows {
            let disk = serde_json::from_reader(BufReader::new(File::open(writer.rows())?))?;
            profile.replica.items = Profile::rows(disk, profile.writer.stream.scope())?;
        }
        if writer.through == 0 {
            return Ok(profile);
        }
        let mut reader = BufReader::new(File::open(writer.answers())?).take(writer.through);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? != 0 {
            if line.last() != Some(&b'\n') {
                return Err(invalid("partial committed record answer"));
            }
            if let Ok(answer) = serde_json::from_slice::<ReadAnswer>(&line) {
                Self::replay_answer(&mut profile, answer)?;
            } else {
                let edit: ReadEdit = serde_json::from_slice(&line)?;
                Self::replay_edit(&mut profile, edit.local)?;
            }
            line.clear();
        }
        if reader.limit() != 0 {
            return Err(invalid("committed record answers are missing"));
        }
        Ok(profile)
    }

    fn replay_answer(profile: &mut Profile, answer: ReadAnswer) -> io::Result<()> {
        let reserved: Stream = wire::read(answer.reserved.get().as_bytes()).map_err(invalid)?;
        let current = profile.writer.stream;
        if reserved.scope() != current.scope() || reserved.high() < current.high()
            || reserved.high() == current.high() && reserved != current
        {
            return Err(invalid("record answer number went back"));
        }
        profile.writer.stream = reserved;
        let checked = wire::read(answer.checked.get().as_bytes()).map_err(invalid)?;
        profile.finish_record(checked).map_err(invalid)?;
        Ok(())
    }

    fn replay_edit(profile: &mut Profile, edit: ReadLocal) -> io::Result<()> {
        for pending in edit.pending {
            profile.outbox.push(wire::read(pending.get().as_bytes()).map_err(invalid)?);
        }
        if edit.import.left > profile.outbox.pending().len() {
            return Err(invalid("local seed count"));
        }
        profile.enabled = edit.enabled;
        profile.import = edit.import;
        profile.added = edit.added;
        profile.choices = edit.choices;
        Ok(())
    }

    fn apply_writer(&mut self) -> io::Result<()> {
        let stream = self.writer.queue.stream;
        let prior = self.profile.writer.stream;
        if stream.scope() != prior.scope() || stream.high() < prior.high() || self.profile.enabled != self.writer.enabled {
            return Err(invalid("writer does not match the record"));
        }
        if let Some(id) = stream.unresolved().filter(|id| id.operation == Operation::Record) {
            let mut check = stream;
            if self.profile.outbox.prepare(&mut check).ok().flatten().and_then(|issued| issued.identity().ok()) != Some(id) {
                return Err(invalid("the reservation does not name the pending edit"));
            }
        }
        self.profile.writer = self.writer.queue.clone();
        Ok(())
    }

    /// Replace both the visible record and its writer reference, as one commit.
    pub(in crate::sync) fn keep(&mut self) -> io::Result<()> {
        let next = Writer {
            epoch: fastrand::u64(1..), through: 0, split_rows: true, enabled: self.profile.enabled,
            queue: self.profile.writer.clone(), root: self.writer.root.clone(),
        };
        Self::snapshot(&self.profile, &next)?;
        next.keep()?;
        let _ = fs::remove_file(self.writer.snapshot());
        let _ = fs::remove_file(self.writer.answers());
        let _ = fs::remove_file(self.writer.rows());
        self.writer = next;
        Ok(())
    }

    fn snapshot(profile: &Profile, writer: &Writer) -> io::Result<()> {
        replace(&writer.rows(), &profile.replica.items.values().collect::<Vec<_>>())?;
        replace(&writer.snapshot(), &profile.saved(Vec::new()))
    }

    /// Store just the new local FIFO suffix and local preferences. The core
    /// replica and previously pending intents stay in their committed files.
    pub(in crate::sync) fn keep_local(&mut self, prior: usize) -> io::Result<()> {
        let pending = self.profile.outbox.pending();
        if pending.len() < prior {
            return Err(invalid("a local turn removed a pending edit"));
        }
        let local = Local {
            pending: pending.iter().skip(prior).collect(),
            enabled: self.profile.enabled, import: &self.profile.import,
            added: &self.profile.added, choices: &self.profile.choices,
        };
        #[derive(Serialize)]
        struct Entry<'a> { local: Local<'a> }
        let mut line = serde_json::to_vec(&Entry { local })?;
        line.push(b'\n');
        self.append(&line)?;
        self.writer.enabled = self.profile.enabled;
        self.writer.keep()
    }

    pub(in crate::sync) fn reserve_record(&mut self) -> io::Result<Option<Numbered<Edit>>> {
        if !self.profile.enabled {
            return Ok(None);
        }
        let write = self.profile.reserve_record().ok().flatten();
        if self.writer.queue != self.profile.writer {
            self.writer.queue = self.profile.writer.clone();
            self.writer.keep()?;
        }
        Ok(write)
    }

    pub(in crate::sync) fn apply_page(
        &mut self, mut catch_up: record::CatchUp, last: record::Page,
    ) -> io::Result<Option<(Option<u64>, Option<Projection>)>> {
        let before = self.profile.replica.revision;
        let unchanged = before.is_some() && last.window.since == before
            && Some(last.window.through) == before && last.rows.is_empty();
        if !matches!(catch_up.take(last, &mut self.profile.replica), Ok(true)) {
            return Ok(None);
        }
        let revision = self.profile.replica.revision;
        if unchanged {
            return Ok(Some((revision, None)));
        }
        self.keep()?;
        Ok(Some((revision, Some(self.profile.projection()))))
    }

    pub(in crate::sync) fn finish_record(&mut self, checked: record::WriteAnswer) -> io::Result<record::Disposition> {
        let reserved = self.profile.writer.stream;
        let mut line = serde_json::to_vec(&Answer { reserved, checked: &checked })?;
        let seeding = self.profile.import.left != 0;
        let result = self.profile.finish_record(checked).map_err(invalid)?;
        if seeding && self.profile.import.left == 0 {
            self.keep()?;
        } else {
            line.push(b'\n');
            self.append(&line)?;
            self.writer.queue = self.profile.writer.clone();
            self.writer.keep()?;
        }
        Ok(result)
    }

    fn append(&mut self, line: &[u8]) -> io::Result<()> {
        let path = self.writer.answers();
        if self.writer.through == 0 {
            crate::config::write_surely(&path, line)?;
        } else {
            let mut file = OpenOptions::new().write(true).open(path)?;
            if file.metadata()?.len() < self.writer.through {
                return Err(invalid("committed record answers are missing"));
            }
            // Bytes after the committed prefix are a turn interrupted before
            // the header was replaced. Do not retain any of that turn.
            file.set_len(self.writer.through)?;
            file.seek(io::SeekFrom::Start(self.writer.through))?;
            file.write_all(line)?;
            file.sync_all()?;
        }
        counted(line.len());
        self.writer.through += line.len() as u64;
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::sync) fn forget() {
        CACHED.take();
    }

    #[cfg(test)]
    pub(in crate::sync) fn remove_test_files(path: &Path) {
        fs::remove_file(path).unwrap();
        fs::remove_dir_all(path.with_extension("store")).unwrap();
    }
}

pub(super) fn replace(path: &Path, data: &impl Serialize) -> io::Result<()> {
    let data = serde_json::to_vec(data)?;
    crate::config::write_surely(path, &data)?;
    counted(data.len());
    Ok(())
}

#[cfg(test)]
thread_local! {
    pub(super) static WRITTEN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn counted(_bytes: usize) {
    #[cfg(test)]
    WRITTEN.set(WRITTEN.get().saturating_add(_bytes));
}
