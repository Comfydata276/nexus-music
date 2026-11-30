//! The checkpoint for one adopted Nexus profile. A reservation and its edit
//! survive together. The caller publishes a draft only after keeping it.

use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{self, BufReader};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use nexus_core::nexus::{
    account::DeviceId,
    queue::{self, AfterSave, Capture, PendingClaim, QueueClaim},
    record::{self, Edit, Outbox, Replica, Version},
    wire,
    write::{IssueError, Numbered, Operation, Scope, Stream},
};
use nexus_core::{notes, step};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

mod storage;
pub(super) use storage::{Store, Writer};

pub(super) fn path(settings: &Path, scope: Scope) -> PathBuf {
    account_path(settings, scope.backend, scope.account)
}

pub(super) fn account_path(
    settings: &Path, backend: crate::app_nexus_calls::BackendId, account: crate::app_nexus_calls::AccountId,
) -> PathBuf {
    let person = crate::config::person_folder(&backend.to_hex(), account.get());
    settings.with_file_name(format!("sharing-{person}.json"))
}

/// Whether the startup may use the released sync and queue schedules. A
/// checkpoint that cannot be read still blocks a return to released writers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Released,
    AwaitHello,
    Shared,
    Paused,
}

pub(super) fn mode(kept: bool, development: bool, capability: Option<bool>) -> Mode {
    match (kept, development, capability) {
        (_, true, Some(true)) => Mode::Shared,
        (true, _, _) | (false, true, Some(false)) => Mode::Paused,
        (false, true, None) => Mode::AwaitHello,
        _ => Mode::Released,
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Import {
    planned: bool,
    left: usize,
    refused: bool,
    // Old development checkpoints included the whole stamped receipt.
    #[serde(default, rename = "receipts", skip_serializing)]
    _receipts: Option<serde::de::IgnoredAny>,
}

impl Import {
    pub(super) fn complete(&self) -> bool {
        self.planned && self.left == 0 && !self.refused
    }

    pub(super) fn seeding(&self) -> bool {
        self.left != 0
    }
}

pub(super) struct Profile {
    pub(super) writer: QueueWriter,
    pub(super) outbox: Outbox,
    pub(super) replica: Replica,
    pub(super) choices: step::Choices,
    pub(super) added: notes::Kept,
    pub(super) enabled: bool,
    released_tag: Option<String>,
    pub(super) source_revision: Option<u64>,
    pub(super) import: Import,
    pub(super) holds: Vec<Held>,
}

pub(crate) struct Projection {
    pub(super) scope: Scope,
    pub(super) revision: Option<u64>,
    pub(super) choices: step::Shown,
    pub(super) added: notes::Kept,
    pub(super) enabled: bool,
    pub(super) record_waiting: bool,
    pub(super) queue_choice: Option<Choice>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub(super) struct Choice {
    pub(super) shape: u64,
    pub(super) generation: u64,
    pub(super) claim: PendingClaim,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
struct Prepared {
    generation: u64,
    capture: Capture,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize)]
struct QueueState {
    choice: Option<Choice>,
    prepared: Option<Prepared>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(super) struct QueueWriter {
    pub(super) stream: Stream,
    queue: QueueState,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadQueueState {
    choice: Option<ReadChoice>,
    prepared: Option<ReadPrepared>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadChoice {
    shape: u64,
    generation: u64,
    claim: Box<RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadPrepared {
    generation: u64,
    capture: Box<RawValue>,
}

impl ReadQueueState {
    fn restore(self, stream: Stream) -> io::Result<QueueState> {
        let choice = self.choice.map(|kept| {
            let claim = wire::read(kept.claim.get().as_bytes()).map_err(invalid)?;
            Ok::<_, io::Error>(Choice { shape: kept.shape, generation: kept.generation, claim })
        }).transpose()?;
        let prepared = self.prepared.map(|kept| {
            let capture = wire::read(kept.capture.get().as_bytes()).map_err(invalid)?;
            Ok::<_, io::Error>(Prepared { generation: kept.generation, capture })
        }).transpose()?;
        let mut checked = stream;
        match (stream.unresolved().filter(|id| id.operation == Operation::Queue), &prepared) {
            (Some(id), Some(prepared))
                if checked.reserve(prepared.capture.clone()).ok().and_then(|write| write.identity().ok()) == Some(id)
                    && choice.is_none_or(|choice| choice.generation == prepared.generation
                        && QueueClaim::resume(choice.claim).stored(&prepared.capture)) => {}
            (None, None) => {}
            _ => return Err(invalid("the reservation does not name the saved queue")),
        }
        Ok(QueueState { choice, prepared })
    }
}

#[derive(Clone, Serialize)]
pub(super) struct Held {
    edit: Edit,
    reason: record::Refused,
}

impl Clone for Profile {
    fn clone(&self) -> Self {
        let mut replica = Replica::new(self.replica.scope());
        replica.revision = self.replica.revision;
        replica.observed = self.replica.observed;
        replica.items = self.replica.items.clone();
        Self {
            writer: self.writer.clone(),
            outbox: self.outbox.clone(),
            replica,
            choices: self.choices.clone(),
            added: self.added.clone(),
            enabled: self.enabled,
            released_tag: self.released_tag.clone(),
            source_revision: self.source_revision,
            import: self.import.clone(),
            holds: self.holds.clone(),
        }
    }
}

#[derive(Serialize)]
struct Saved<'a> {
    stream: Stream,
    pending: &'a VecDeque<Edit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    confirmed: Vec<&'a Version>,
    revision: Option<u64>,
    observed: u64,
    choices: &'a step::Choices,
    added: &'a notes::Kept,
    enabled: bool,
    released_tag: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_revision: Option<u64>,
    import: &'a Import,
    complete: bool,
    holds: &'a [Held],
    queue: &'a QueueState,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    stream: Box<RawValue>,
    pending: VecDeque<Box<RawValue>>,
    #[serde(default)]
    confirmed: Vec<DiskVersion>,
    revision: Option<u64>,
    observed: u64,
    choices: step::Choices,
    added: notes::Kept,
    enabled: bool,
    released_tag: Option<String>,
    source_revision: Option<u64>,
    import: Import,
    complete: bool,
    holds: Vec<DiskHeld>,
    #[serde(default)]
    queue: ReadQueueState,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskVersion {
    edit: Box<RawValue>,
    device: u64,
    restore: u64,
    number: NonZeroU64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiskHeld {
    edit: Box<RawValue>,
    reason: record::Refused,
}

fn invalid(data: impl std::fmt::Debug) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("Invalid shared profile: {data:?}"))
}

impl Profile {
    fn new(scope: Scope, choices: step::Choices, added: notes::Kept, enabled: bool) -> Self {
        Self {
            writer: QueueWriter { stream: Stream::new(scope), queue: QueueState::default() },
            outbox: Outbox::new(scope),
            replica: Replica::new(scope),
            choices,
            added,
            enabled,
            released_tag: None,
            source_revision: None,
            import: Import::default(),
            holds: Vec::new(),
        }
    }

    pub(super) fn inherits(
        scope: Scope, folder: &str, decision: Option<&crate::config::Legacy>, released: &crate::config::Settings,
    ) -> bool {
        let who = crate::config::Legacy::who(&scope.backend.to_hex(), scope.account.get());
        decision.is_some_and(|legacy| {
            legacy.carried_to.as_deref() == Some(who.as_str()) && legacy.stem() == folder
                && legacy.server == released.server && legacy.username == released.username
        })
    }

    /// R1's kept decision proves ownership of the released files. The tag is
    /// from the settings before handing the player the current music login.
    pub(super) fn adopt(
        scope: Scope,
        folder: &str,
        decision: Option<&crate::config::Legacy>,
        released: &crate::config::Settings,
        added: notes::Kept,
    ) -> Self {
        let tag = released.account();
        if !Self::inherits(scope, folder, decision, released) {
            return Self::new(scope, step::Choices::default(), notes::Kept::default(), true);
        }
        let mut choices = released.choices.clone();
        choices.waiting.retain(|edit| edit.account == tag);
        let mut profile = Self::new(scope, choices, added, true);
        profile.released_tag = Some(tag);
        profile
    }

    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let disk: Read = serde_json::from_reader(BufReader::new(File::open(path)?))?;
        let stream: Stream = wire::read(disk.stream.get().as_bytes()).map_err(invalid)?;
        let scope = stream.scope();
        let pending = disk.pending.into_iter().map(|edit| wire::read(edit.get().as_bytes()))
            .collect::<Result<VecDeque<_>, _>>().map_err(invalid)?;
        let outbox = Outbox::restore(scope, pending);
        if let Some(id) = stream.unresolved().filter(|id| id.operation == Operation::Record) {
            let mut checked = stream;
            let same = outbox.prepare(&mut checked).ok().flatten()
                .and_then(|write| write.identity().ok()) == Some(id);
            if !same {
                return Err(invalid("the reservation does not name the pending edit"));
            }
        }
        let items = Self::rows(disk.confirmed, scope)?;
        if disk.import.left > outbox.pending().len() || disk.complete != disk.import.complete() {
            return Err(invalid("record or import count"));
        }
        let mut replica = Replica::new(scope);
        replica.revision = disk.revision;
        replica.observed = disk.observed;
        replica.items = items;
        let holds = disk.holds.into_iter().map(|held| {
            let edit = wire::read(held.edit.get().as_bytes()).map_err(invalid)?;
            Ok(Held { edit, reason: held.reason })
        }).collect::<io::Result<Vec<_>>>()?;
        let queue = disk.queue.restore(stream)?;
        Ok(Self { writer: QueueWriter { stream, queue }, outbox, replica, choices: disk.choices, added: disk.added,
            enabled: disk.enabled, released_tag: disk.released_tag, source_revision: disk.source_revision, import: disk.import, holds })
    }

    fn rows(confirmed: Vec<DiskVersion>, scope: Scope) -> io::Result<BTreeMap<record::Key, Version>> {
        if confirmed.len() > record::MAX_ITEMS {
            return Err(invalid("record row count"));
        }
        let mut items = BTreeMap::new();
        for found in confirmed {
            let edit: Edit = wire::read(found.edit.get().as_bytes()).map_err(invalid)?;
            let key = edit.item().key();
            let device = DeviceId::new(found.device).ok_or_else(|| invalid("zero device"))?;
            if found.restore > scope.restore
                || items.insert(key, Version { edit, device, restore: found.restore, number: found.number }).is_some()
            {
                return Err(invalid("a confirmed row has an inconsistent identity"));
            }
        }
        Ok(items)
    }

    pub(super) fn keep(&self, path: &Path) -> io::Result<()> {
        storage::replace(path, &self.saved(self.replica.items.values().collect()))
    }

    fn saved<'a>(&'a self, confirmed: Vec<&'a Version>) -> Saved<'a> {
        Saved {
            stream: self.writer.stream,
            pending: self.outbox.pending(),
            confirmed,
            revision: self.replica.revision,
            observed: self.replica.observed,
            choices: &self.choices,
            added: &self.added,
            enabled: self.enabled,
            released_tag: self.released_tag.as_deref(),
            source_revision: self.source_revision,
            import: &self.import,
            complete: self.import.complete(),
            holds: &self.holds,
            queue: &self.writer.queue,
        }
    }

    /// An already adopted profile can follow its own backend into a newer restore.
    pub(super) fn carry(&mut self, scope: Scope) -> Result<(), wire::BadMessage> {
        if scope != self.writer.stream.scope() {
            self.outbox.carry(scope)?;
            self.replica.reset(scope);
            self.writer.stream = Stream::new(scope);
            self.writer.queue = QueueState::default();
        }
        Ok(())
    }

    /// Plan the import once, separately from completion. The local sources are
    /// supplied only after adoption. Record their actual dates and pending edits.
    pub(super) fn plan(&mut self, now: i64) -> Result<bool, record::SeedError> {
        if self.import.planned || !self.enabled {
            return Ok(false);
        }
        let owner = self.writer.stream.scope().into();
        let added = self.added.shared(None);
        let source = record::LocalSeed {
            agreed_owner: Some(owner),
            added_owner: Some(owner),
            choices: &self.choices,
            added: &added,
            legacy_account: Some(record::AdoptedLogin { owner, tag: self.released_tag.as_deref().unwrap_or("local") }),
            now,
        };
        let Some(_) = self.outbox.bootstrap(None, self.enabled, Some(source))? else {
            return Ok(false);
        };
        self.import.planned = true;
        self.import.left = self.outbox.pending().len();
        self.choices = step::Choices::default();
        self.drop_duplicated_dates();
        Ok(true)
    }

    fn tag(&self) -> &str {
        self.released_tag.as_deref().unwrap_or("local")
    }

    fn visible_outbox(&self) -> Cow<'_, Outbox> {
        if self.holds.is_empty() {
            Cow::Borrowed(&self.outbox)
        } else {
            let edits = self.holds.iter().map(|held| &held.edit).chain(self.outbox.pending()).cloned().collect();
            Cow::Owned(Outbox::restore(self.writer.stream.scope(), edits))
        }
    }

    pub(super) fn projection(&self) -> Projection {
        Projection {
            scope: self.writer.stream.scope(),
            revision: self.replica.revision,
            choices: self.shown(),
            added: self.visible_added(),
            enabled: self.enabled,
            record_waiting: !self.outbox.pending().is_empty(),
            queue_choice: self.writer.waiting_choice(),
        }
    }

    pub(super) fn shown(&self) -> step::Shown {
        if !self.import.planned {
            return self.choices.shown(self.tag());
        }
        let outbox = self.visible_outbox();
        let items = outbox.visible_edits(&self.replica);
        let mut shown = step::Shown {
            pins: record::pin_order(items.iter().map(|edit| edit.item())).into_iter().map(str::to_owned).collect(),
            ..Default::default()
        };
        for edit in items {
            match edit.item() {
                record::Item::Theme { name } => shown.theme.clone_from(name),
                record::Item::List { key, shuffle, sort, descending, sort_chosen } => {
                    shown.lists.insert(key.clone(), nexus_core::sync::ListPrefs {
                        shuffle: *shuffle, sort: *sort as usize, descending: *descending, sort_chosen: *sort_chosen,
                        ..Default::default()
                    });
                }
                _ => {}
            }
        }
        shown
    }

    pub(super) fn choose(&mut self, change: step::Change, at: i64) -> Result<(), wire::BadMessage> {
        if !self.import.planned {
            let tag = self.tag().to_owned();
            self.choices.change(&tag, change);
        } else {
            let edit = self.visible_outbox().choice(&self.replica, change, at)?;
            if let Some(edit) = edit {
                self.outbox.push(edit);
            }
        }
        Ok(())
    }

    pub(super) fn visible_added(&self) -> notes::Kept {
        if !self.import.planned {
            return self.added.clone();
        }
        let mut added = self.added.clone();
        for notes in added.lists.values_mut() {
            notes.retain(|_, note| note.at == 0);
        }
        let outbox = self.visible_outbox();
        for edit in outbox.visible_edits(&self.replica) {
            if let record::Item::Dates { playlist, song, dates } = edit.item() {
                let at = edit.changed_at();
                added.seen.insert(playlist.clone());
                added.lists.entry(playlist.clone()).or_default()
                    .insert(song.clone(), notes::Note { times: dates.clone(), at });
            }
        }
        added
    }

    pub(super) fn edit_added(
        &mut self, change: impl FnOnce(&mut crate::added::Added),
    ) -> Result<bool, wire::BadMessage> {
        let before = self.visible_added();
        let mut added = crate::added::Added::detached(before.clone());
        change(&mut added);
        let after = added.into_kept();
        if before == after {
            return Ok(false);
        }
        if self.import.planned {
            for (playlist, songs) in &after.lists {
                for (song, note) in songs {
                    if note.at > 0 && before.lists.get(playlist).and_then(|list| list.get(song)) != Some(note) {
                        self.outbox.push(Edit::new(note.at, record::Item::Dates {
                            playlist: playlist.clone(), song: song.clone(), dates: note.times.clone(),
                        })?);
                    }
                }
            }
        }
        self.added = after;
        if self.import.planned {
            self.drop_duplicated_dates();
        }
        Ok(true)
    }

    fn drop_duplicated_dates(&mut self) {
        // Dated notes already live in the outbox, holds or replica. Keep the
        // undated observations as well, since they preserve local occurrences.
        for list in self.added.lists.values_mut() {
            list.retain(|_, note| note.at == 0);
        }
    }

    pub(super) fn reserve_record(&mut self) -> Result<Option<Numbered<Edit>>, IssueError> {
        self.outbox.prepare(&mut self.writer.stream)
    }

    /// Apply the checked result through core. The storage turn commits the
    /// result, outbox advancement and stream before another write can use them.
    pub(super) fn finish_record(
        &mut self, answer: record::WriteAnswer,
    ) -> Result<record::Disposition, wire::BadMessage> {
        use record::Disposition::{Confirmed, Hold};
        let result = self.outbox.finish(&mut self.writer.stream, &mut self.replica, answer)?;
        if self.import.left != 0 && matches!(result, Confirmed | Hold { .. }) {
            self.import.left -= 1;
            self.import.refused |= matches!(result, Hold { .. });
        }
        if let Hold { ref edit, reason } = result {
            self.holds.push(Held { edit: edit.clone(), reason });
        }
        Ok(result)
    }

}

impl QueueWriter {
    /// Pair the restart marker with the local queue file's shape. The caller
    /// durably keeps this turn before a save can use the claim.
    pub(super) fn choose_queue(&mut self, choice: Choice) {
        if self.queue.choice != Some(choice) {
            self.abandon_queue_capture();
            self.queue.choice = Some(choice);
        }
    }

    pub(super) fn resume_queue(&self, shape: u64) -> Option<(u64, QueueClaim)> {
        let choice = self.queue.choice.filter(|choice| choice.shape == shape)?;
        Some((choice.generation, QueueClaim::resume(choice.claim)))
    }

    pub(super) fn waiting_choice(&self) -> Option<Choice> {
        self.queue.choice
    }

    pub(super) fn clear_queue_choice(&mut self) {
        self.abandon_queue_capture();
        self.queue.choice = None;
    }

    pub(super) fn abandon_queue_capture(&mut self) {
        if let Some(id) = self.stream.unresolved().filter(|id| id.operation == Operation::Queue) {
            self.stream.retire(id);
        }
        self.queue.prepared = None;
    }

    pub(super) fn prepared_queue(&self, generation: u64) -> Option<Capture> {
        self.queue.prepared.as_ref().filter(|held| held.generation == generation).map(|held| held.capture.clone())
    }

    /// A retry uses the immutable capture and number already kept. After a
    /// deliberate abandon, a fresh capture takes the next number.
    pub(super) fn reserve_queue(&mut self, generation: u64, capture: Capture) -> Result<Numbered<Capture>, IssueError> {
        if self.queue.choice.is_some_and(|choice| choice.generation != generation)
            || self.queue.prepared.as_ref().is_some_and(|held| held.generation != generation)
        {
            return Err(IssueError::Occupied);
        }
        let capture = self.queue.prepared.as_ref().map_or(capture, |held| held.capture.clone());
        if self.queue.choice.is_some_and(|choice| !QueueClaim::resume(choice.claim).stored(&capture)) {
            return Err(IssueError::Occupied);
        }
        let write = self.stream.reserve(capture)?;
        self.queue.prepared = Some(Prepared { generation, capture: write.payload.clone() });
        Ok(write)
    }

    pub(super) fn finish_queue(&mut self, generation: u64, answer: &queue::SaveAnswer) -> Option<AfterSave> {
        let prepared = self.queue.prepared.as_ref().filter(|held| held.generation == generation)?;
        let after = answer.finish_reservation(&mut self.stream)?;
        if after != AfterSave::Refused && self.queue.choice.is_some_and(|choice| {
            choice.generation == generation && QueueClaim::resume(choice.claim).stored(&prepared.capture)
        }) {
            self.queue.choice = None;
        }
        self.queue.prepared = None;
        Some(after)
    }
}

#[cfg(test)]
mod tests;
