//! The format-2 files are outside the directory the shipped writer scans.
use super::*;
use events::recap::{self, JournalSegment, OffMarker, OnDisk, RecordingForm, Row, Switch, SwitchedOff};

pub(super) fn root_at(legacy: &Path) -> PathBuf {
    legacy.with_file_name(recap::JOURNAL_DIRECTORY)
}

pub(in crate::journal) fn directory(legacy: &Path, account: Account) -> JournalDirectory {
    JournalDirectory::new(&root_at(legacy), account)
}

#[cfg(test)]
pub(in crate::journal) fn claims(root: &Path, scope: Scope) -> PathBuf {
    directory(root, scope.account).0.join("action-claims").join(scope.life.to_string())
}

/// Whether a start of `scope` records in the recap form by what is kept (the window's first
/// turn): the switch file of the life and no off marker for it (core's [`recap::recap_form`]).
pub(in crate::journal) fn has_switch(legacy: &Path, scope: Scope) -> bool {
    let dir = directory(legacy, scope.account);
    let disk = OnDisk { recap_file_of_life: false, ..kept_files(&dir) };
    recap::recap_form(scope.life, disk, false) == RecordingForm::Recap
}

/// The switch file and the off marker as read. Unreadable or locked: no switch (C53), and an
/// off marker that counts (A2): both record less.
fn kept_files(dir: &JournalDirectory) -> OnDisk {
    let switch = read_json::<Switch>(&dir.0.join(recap::SWITCH_FILE)).ok().flatten();
    let off = match read_json::<SwitchedOff>(&dir.0.join(recap::OFF_FILE)) {
        Ok(None) => OffMarker::Absent,
        Ok(Some(marker)) => OffMarker::Kept(marker),
        Err(_) => OffMarker::Unreadable,
    };
    OnDisk { switch, off, recap_file_of_life: false }
}

pub(in crate::journal) fn read(dir: &JournalDirectory, number: u64) -> io::Result<(usize, Option<recap::JournalFile>)> {
    let mut bytes = Vec::new();
    match File::open(dir.journal(number)) {
        Ok(file) => file.take(events::FILE_BYTES as u64 + 1).read_to_end(&mut bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((0, None)),
        Err(error) => return Err(error),
    };
    Ok((bytes.len(), recap::read_journal(&bytes).ok()))
}

pub(super) fn high_water(legacy: &Path) -> io::Result<u64> {
    let root = root_at(legacy);
    let mut high = 0;
    for entry in list(&root)? {
        let entry = entry?;
        let Some(backend) = entry.file_name().to_str().and_then(nexus_core::nexus::proto::BackendId::from_hex) else { continue };
        for account in account_folders(&root, *backend.as_bytes())? {
            let dir = directory(legacy, account);
            if let Some(last) = dir.numbers()?.last() {
                high = high.max(*last);
                if let Some(file) = read(&dir, *last)?.1 {
                    high = high.max(file.rows.last().map_or(0, Row::sequence));
                }
            }
        }
    }
    Ok(high)
}

pub(super) struct Lane {
    dir: JournalDirectory,
    /// What decides the form, as on disk (A2: core's [`recap::recap_form`] decides from it).
    disk: OnDisk,
    files: Vec<Segment>,
    append_to: Option<u64>,
    actions: HashSet<EventId>,
    pub(super) continuation: Continuation,
    pub(super) latest_start_at: Option<u64>,
}

struct Segment {
    number: u64,
    oldest_at_ms: u64,
    first_waiting: Option<u64>,
    file: KeptFile,
}

impl Lane {
    pub(super) fn scan(root: &Path, scope: Scope, collect_rows: bool) -> io::Result<(Self, Vec<Row>)> {
        let dir = directory(root, scope.account);
        for entry in list(&dir.0.join("action-claims"))? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && entry.file_name().to_str().and_then(|name| name.parse::<u64>().ok()).is_some_and(|life| life < scope.life)
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        // Unreadable or locked counts as not switched (C53): plays go the old way, never the
        // new form on a life nobody confirmed, and the next confirmed status rewrites it.
        let mut disk = kept_files(&dir);
        let mut files = Vec::new();
        let mut rows = Vec::new();
        let mut continuation = dir.read_continuation().filter(|kept| kept.life == scope.life)
            .map(|kept| kept.play).unwrap_or_default();
        let mut latest_start_at = None;
        let mut actions = HashSet::new();
        for number in dir.numbers()? {
            let (mut bytes, file) = read(&dir, number)?;
            let Some(file) = file else {
                remove(&dir.journal(number))?;
                remove(&dir.outcomes(number))?;
                continue;
            };
            if file.life == scope.life {
                disk.recap_file_of_life = true;
            }
            if file.skipped_lines != 0 {
                let mut repaired = recap::journal_header(file.life).map_err(invalid)?;
                for row in &file.rows {
                    repaired.extend(recap::journal_line(row).map_err(invalid)?);
                }
                crate::config::write_surely(&dir.journal(number), &repaired)?;
                bytes = repaired.len();
            }
            let settled = dir.settled(number)?;
            let segment = Segment::of(number, bytes, &file, &settled);
            if file.life == scope.life {
                for row in &file.rows {
                    if let Some(placed) = row.ordinary() {
                        if matches!(placed.record().kind(), Kind::Start { .. }) {
                            latest_start_at = Some(row.at_ms());
                        }
                        continuation.observe(placed);
                    } else {
                        actions.insert(row.id());
                    }
                }
                if collect_rows { rows.extend(file.rows); }
            }
            files.push(segment);
        }
        Ok((Self { dir, disk, files, append_to: None, actions, continuation, latest_start_at }, rows))
    }

    pub(super) fn switched(&self, life: u64) -> bool {
        recap::recap_form(life, self.disk, false) == RecordingForm::Recap
    }

    /// Whether a row of `life` goes in the recap form now (installing the switch on the
    /// server's confirmed yes). Never while the off marker of the life is kept (A2).
    pub(super) fn choose(&mut self, life: u64, confirmed: bool) -> io::Result<bool> {
        match recap::recap_form(life, self.disk, confirmed) {
            RecordingForm::Legacy => Ok(false),
            RecordingForm::Recap => Ok(true),
            RecordingForm::InstallSwitch(marker) => {
                fs::create_dir_all(&self.dir.0)?;
                write_json(&self.dir.0.join(recap::SWITCH_FILE), &marker)?;
                self.disk.switch = Some(marker);
                Ok(true)
            }
        }
    }

    /// A2: core's `SwitchOn` (`on`) or `SwitchOff` for `life`, kept on disk before anything
    /// else is recorded. Off: the marker written first, then the switch removed; on: the switch
    /// written first, then the marker removed. A crash between leaves both, which reads as off.
    /// An off holds in memory from the start, so a marker that cannot be written still means
    /// the old form for the rest of this run (the write is tried again); an on holds only once
    /// both are done.
    pub(super) fn switch(&mut self, life: u64, on: bool) -> io::Result<()> {
        let (switch, off) = (self.dir.0.join(recap::SWITCH_FILE), self.dir.0.join(recap::OFF_FILE));
        if on {
            fs::create_dir_all(&self.dir.0)?;
            write_json(&switch, &Switch { life })?;
            remove(&off)?;
            self.disk.switch = Some(Switch { life });
            self.disk.off = OffMarker::Absent;
        } else {
            self.hold_off(life);
            fs::create_dir_all(&self.dir.0)?;
            write_json(&off, &SwitchedOff { life })?;
            remove(&switch)?;
        }
        Ok(())
    }

    /// A2: an off of `life` held in memory, whatever is on disk (the marker not written yet).
    pub(super) fn hold_off(&mut self, life: u64) {
        self.disk.off = OffMarker::Kept(SwitchedOff { life });
        self.disk.switch = None;
    }

    pub(super) fn append(&mut self, life: u64, row: &Row) -> io::Result<bool> {
        let tail = self.files.last_mut().filter(|file| Some(file.number) == self.append_to);
        let append = recap::append_journal(life, tail.as_ref().map(|file| FileTail {
            life: file.file.life, bytes: file.file.bytes as usize, last_byte: b'\n',
        }), row).map_err(invalid)?;
        let number = row.sequence();
        if append.new_file {
            crate::config::write_whole(
                &self.dir.journal(number), &append.bytes, crate::config::Durable::Flushed, &crate::config::ONCE,
            )?;
            self.files.push(Segment {
                number, oldest_at_ms: row.at_ms(), first_waiting: Some(number),
                file: KeptFile { life, bytes: append.bytes.len() as u64, events: 1, pending: 1, final_at_ms: None },
            });
            self.disk.recap_file_of_life = true;
            self.append_to = Some(number);
        } else if let Some(segment) = tail {
            if !append_flushed(&self.dir.journal(segment.number), &append.bytes, segment.file.bytes)? {
                return Ok(false);
            }
            segment.first_waiting.get_or_insert(number);
            segment.file.bytes += append.bytes.len() as u64;
            segment.file.events += 1;
            segment.file.pending += 1;
        }
        if let Some(placed) = row.ordinary() {
            if matches!(placed.record().kind(), Kind::Start { .. }) { self.latest_start_at = Some(row.at_ms()); }
            self.continuation.observe(placed);
        } else {
            self.actions.insert(row.id());
        }
        Ok(true)
    }

    pub(super) fn clear_leftovers(&self, life: u64) {
        self.dir.clear_leftovers();
        clear_leftovers(&self.claims(life), |name| EventId::from_hex(name).is_some(), &[]);
    }

    fn claims(&self, life: u64) -> PathBuf {
        self.dir.0.join("action-claims").join(life.to_string())
    }

    pub(super) fn contains_action(&self, id: EventId) -> bool {
        self.actions.contains(&id)
    }

    /// A queued action may be replayed after its original segment has been
    /// pruned. Keep the claim for the journal life, independently of retention.
    pub(super) fn claim_action(&self, life: u64, id: EventId) -> io::Result<bool> {
        let claims = self.claims(life);
        fs::create_dir_all(&claims)?;
        match crate::config::write_whole(&claims.join(id.to_hex()), &[], crate::config::Durable::Flushed, &crate::config::ONCE) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(super) fn waiting(&self, scope: Scope) -> Waiting {
        Waiting {
            scope,
            pending: self.files.iter().filter(|file| file.file.life == scope.life).map(|file| file.file.pending).sum(),
            from: self.files.iter().filter(|file| file.file.life == scope.life)
                .find_map(|file| file.first_waiting).unwrap_or(0),
            recap: true,
            switched: self.switched(scope.life),
        }
    }

    pub(super) fn seal_expired(&mut self, now: u64) {
        if self.files.last().is_some_and(|segment| segment.file.pending == 0
            && segment.file.final_at_ms.and_then(|at| now.checked_sub(at)).is_some_and(|age| age >= events::KEEP_MS))
        {
            self.append_to = None;
        }
    }

    pub(super) fn segments(&self) -> Vec<JournalSegment> {
        self.files.iter().map(|segment| JournalSegment {
            oldest_at_ms: segment.oldest_at_ms,
            file: segment.file,
            active: Some(segment.number) == self.append_to,
        }).collect()
    }

    pub(super) fn retire_old_lives(&mut self, life: u64) -> io::Result<()> {
        let remove = self.files.iter().enumerate().filter_map(|(index, segment)|
            (segment.file.life != life).then_some(index)
        ).collect();
        self.prune(life, remove)
    }

    pub(super) fn prune(&mut self, life: u64, mut indices: Vec<usize>) -> io::Result<()> {
        if indices.is_empty() { return Ok(()); }
        self.dir.keep_continuation(life, &self.continuation)?;
        indices.sort_unstable();
        for index in indices.into_iter().rev() {
            let number = self.files[index].number;
            debug_assert_ne!(self.append_to, Some(number));
            remove(&self.dir.journal(number))?;
            remove(&self.dir.outcomes(number))?;
            self.files.remove(index);
        }
        Ok(())
    }

    pub(super) fn checkpoint(&self) -> PathBuf {
        self.dir.checkpoint()
    }

    pub(super) fn settle(&mut self, scope: Scope, ids: &[EventId], outcome: Settlement) -> io::Result<u64> {
        let mut ids: HashSet<_> = ids.iter().copied().collect();
        let mut count = 0;
        for segment in self.files.iter_mut().filter(|segment| segment.file.life == scope.life) {
            if ids.is_empty() { break; }
            let (bytes, Some(file)) = read(&self.dir, segment.number)? else { continue; };
            let mut settled = self.dir.settled(segment.number)?;
            let old = settled.len();
            for row in &file.rows {
                if ids.remove(&row.id()) { settled.entry(row.sequence()).or_insert(outcome); }
            }
            if settled.len() != old {
                write_json(&self.dir.outcomes(segment.number), &settled)?;
                count += (settled.len() - old) as u64;
                *segment = Segment::of(segment.number, bytes, &file, &settled);
            }
        }
        Ok(count)
    }
}

impl Segment {
    fn of(number: u64, bytes: usize, file: &recap::JournalFile, settled: &Settled) -> Self {
        let mut pending = file.rows.iter().filter(|row| !settled.contains_key(&row.sequence()));
        let first_waiting = pending.next().map(Row::sequence);
        Self {
            number, oldest_at_ms: file.rows.first().map_or(0, Row::at_ms), first_waiting,
            file: KeptFile {
                life: file.life, bytes: bytes as u64, events: file.rows.len() as u64,
                pending: first_waiting.map_or(0, |_| 1 + pending.count() as u64),
                final_at_ms: settled.values().map(|settled| settled.at_ms()).max(),
            },
        }
    }
}

pub(super) fn resend(legacy: &Path, backend: [u8; 16]) -> io::Result<()> {
    for account in account_folders(&root_at(legacy), backend)? {
        let dir = directory(legacy, account);
        for file in dir.numbers()? {
            let mut settled = dir.settled(file)?;
            let old = settled.len();
            settled.retain(|_, status| !status.outcome().should_send(true));
            if settled.len() != old { write_json(&dir.outcomes(file), &settled)?; }
        }
    }
    Ok(())
}
