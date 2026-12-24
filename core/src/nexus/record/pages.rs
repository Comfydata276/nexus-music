//! A cursor is an account's committed record revision. Rows carry the unique revision
//! of their last mutation. Read the watermark, horizon and matching rows in one store
//! snapshot. A continuation advances over intervening writes; a purge restarts the scan.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    /// None replaces the entire confirmed replica. Some applies changes to that revision.
    #[serde(deserialize_with = "Option::deserialize")]
    pub since: Option<u64>,
    pub through: u64,
    /// Exclusive revision within the window; zero at the start of a full scan.
    pub after: u64,
}
impl Window {
    fn start(since: Option<u64>, through: u64) -> Self {
        Self {
            since,
            through,
            after: since.unwrap_or(0),
        }
    }
    fn valid(self) -> bool {
        self.since.unwrap_or(0) <= self.after && self.after <= self.through
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Cursor {
    Start(Option<u64>),
    Continue(Window),
}

impl Value for Cursor {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let cursor = wire::plain_json(raw.get())?;
        if matches!(cursor, Self::Continue(w) if !w.valid() || w.after <= w.since.unwrap_or(0) || w.after >= w.through)
        {
            return Err(BadMessage::Form);
        }
        Ok(cursor)
    }
}

wire::object! { ReadRequest { head: RequestHead, cursor: Cursor } }
impl wire::Message for ReadRequest {
    const MAX_BYTES: usize = account::SMALL_REQUEST_MAX_BYTES;
}

pub fn window(cursor: Cursor, revision: u64, horizon: Horizon) -> Result<Window, BadMessage> {
    if horizon.revision > revision {
        return Err(BadMessage::Form);
    }
    let since = match cursor {
        Cursor::Start(since) => since,
        Cursor::Continue(w) if !w.valid() || w.after <= w.since.unwrap_or(0) || w.after >= w.through => {
            return Err(BadMessage::Form);
        }
        Cursor::Continue(w) if w.through > revision => return Ok(Window::start(None, revision)),
        // A changed row gets a fresh revision beyond the old watermark. It remains
        // reachable after this cursor. Only a purge can remove a row unseen.
        Cursor::Continue(w) if w.through >= horizon.revision && w.since.is_none_or(|s| s >= horizon.revision) => {
            return Ok(Window { through: revision, ..w });
        }
        Cursor::Continue(w) => w.since,
    };
    Ok(Window::start(
        since.filter(|s| (horizon.revision..=revision).contains(s)),
        revision,
    ))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    pub revision: NonZeroU64,
    pub version: Version,
}
impl Value for Row {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = Fields::read(raw)?;
        Ok(Self {
            revision: NonZeroU64::new(f.get("revision")?).ok_or(BadMessage::Form)?,
            version: f.get("version")?,
        })
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Page {
    pub window: Window,
    pub rows: Vec<Row>,
    pub more: bool,
}

impl Page {
    fn validate(&self) -> Result<(), BadMessage> {
        if !self.window.valid() || self.rows.len() > PAGE_ROWS {
            return Err(BadMessage::Form);
        }
        let mut last = self.window.after;
        let mut keys = BTreeSet::new();
        for row in &self.rows {
            let r = row.revision.get();
            if r <= last || r > self.window.through || !keys.insert(row.version.edit.item.key()) {
                return Err(BadMessage::Form);
            }
            last = r;
        }
        if self.more && (self.rows.is_empty() || last >= self.window.through) {
            return Err(BadMessage::Form);
        }
        Ok(())
    }
    /// S17 supplies *all* matching rows in ascending revision order (SQL LIMIT 501 is
    /// sufficient). Peek one beyond this page. The watermark never comes from a row count.
    /// Rows with long ids fill a page before there are so many of them.
    pub fn from_rows(window: Window, rows: impl IntoIterator<Item = Row>) -> Result<Self, BadMessage> {
        let mut page = Self { window, rows: Vec::new(), more: false };
        let mut size = 0;
        for row in rows {
            size += serde_json::to_vec(&row).map_err(|_| BadMessage::Form)?.len() + 1;
            if page.rows.len() == PAGE_ROWS || size > PAGE_BYTES {
                page.more = true;
                break;
            }
            page.rows.push(row);
        }
        page.validate()?;
        Ok(page)
    }
}

impl Value for Page {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = Fields::read(raw)?;
        let raws: Vec<&RawValue> = wire::plain_json(f.0.get("rows").ok_or(BadMessage::Form)?.get())?;
        if raws.len() > PAGE_ROWS {
            return Err(BadMessage::Form);
        }
        let page = Self {
            window: wire::plain_json(f.0.get("window").ok_or(BadMessage::Form)?.get())?,
            rows: raws.into_iter().map(Row::read).collect::<Result<_, _>>()?,
            more: f.get("more")?,
        };
        page.validate()?;
        Ok(page)
    }
}
impl account::ReplyResult for Page {
    const MAX_DONE_BYTES: usize = wire::BODY_MAX_BYTES;
    fn agrees(&self, _: &account::Receipt) -> bool {
        self.validate().is_ok()
    }
}

/// Confirmed state only. Pin a CatchUp to one app session/scope and discard it when that
/// changes. Publish the completed map and its revision in a single local transaction.
#[derive(Debug, PartialEq, Eq)]
pub struct Replica {
    pub(super) scope: Scope,
    pub revision: Option<u64>,
    pub items: BTreeMap<Key, Version>,
    /// Highest record watermark seen in an acknowledged write. Does not advance the
    /// read cursor; intervening changes to other keys still have to be fetched.
    pub observed: u64,
}

impl Replica {
    pub fn new(scope: Scope) -> Self {
        Self {
            scope,
            revision: None,
            observed: 0,
            items: BTreeMap::new(),
        }
    }
    pub fn scope(&self) -> Scope {
        self.scope
    }
    /// A verified change of scope. Another history, account or server invalidates all old
    /// confirmed rows and both watermarks. **Another device number alone does not:** they are the
    /// account's, and the reading goes on from them. Without them a choice made before
    /// the next reading would be made as if there were none, and a list's order lost everywhere.
    pub fn reset(&mut self, scope: Scope) {
        let history = |scope: Scope| (scope.backend, scope.account, scope.restore);
        if history(scope) == history(self.scope) {
            self.scope = scope;
        } else {
            *self = Self::new(scope);
        }
    }

    pub(super) fn acknowledge(&mut self, revision: u64, actual: Version) {
        if self.revision.is_some_and(|r| revision <= r) || revision < self.observed {
            return;
        }
        self.observed = revision;
        let key = actual.edit.item.key();
        // Purges may have freed space remotely. The next full snapshot reconciles that.
        if self.items.len() < MAX_ITEMS || self.items.contains_key(&key) {
            self.items.insert(key, actual);
        }
    }
}

pub struct CatchUp {
    scope: Scope,
    observed_at_start: u64,
    base: Option<u64>,
    cursor: Cursor,
    // Page watermark at which we last saw a key, and its winner.
    changes: BTreeMap<Key, (u64, Version)>,
}

impl CatchUp {
    pub fn new(replica: &Replica) -> Self {
        Self {
            scope: replica.scope,
            observed_at_start: replica.observed,
            base: replica.revision,
            cursor: Cursor::Start(replica.revision),
            changes: BTreeMap::new(),
        }
    }
    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    /// One in-flight read per CatchUp. Discard it on *any* error. The visible replica
    /// is unchanged until Complete. After Complete begin a fresh CatchUp for a new read.
    pub fn take(&mut self, page: Page, replica: &mut Replica) -> Result<bool, BadMessage> {
        page.validate()?;
        let w = page.window;
        // A cursor ahead of this history was explicitly answered with a full read.
        // An acknowledgement that arrived during the read still wins the race.
        let ahead = self.base.is_some_and(|old| old > w.through);
        let replacing_ahead = ahead && w.since.is_none() && replica.observed == self.observed_at_start;
        if self.scope != replica.scope
            || ((w.through < replica.observed || ahead) && !replacing_ahead)
            || replica.revision != self.base
            || w.since.is_some() && w.since != self.base
        {
            return Err(BadMessage::Form);
        }
        match self.cursor {
            Cursor::Continue(expected)
                if expected.after == w.after && expected.since == w.since && expected.through <= w.through => {}
            Cursor::Start(_) if w.after == w.since.unwrap_or(0) => self.changes.clear(),
            Cursor::Continue(old)
                if w.after == w.since.unwrap_or(0)
                    && (w.since == old.since || w.since.is_none())
                    && (w.through > old.through
                        || (old.since.is_some() && w.since.is_none() && w.through == old.through)) =>
            {
                self.changes.clear()
            }
            _ => return Err(BadMessage::Form),
        }
        let last = page.rows.last().map(|r| r.revision.get()).unwrap_or(w.after);
        for row in page.rows {
            let key = row.version.edit.item.key();
            if self
                .changes
                .get(&key)
                .is_some_and(|(as_of, _)| row.revision.get() <= *as_of)
            {
                return Err(BadMessage::Form);
            }
            self.changes.insert(key, (w.through, row.version));
            if self.changes.len() > MAX_ITEMS {
                return Err(BadMessage::Form);
            }
        }
        if page.more {
            self.cursor = Cursor::Continue(Window { after: last, ..w });
            return Ok(false);
        }
        if w.since.is_some() {
            let new = self.changes.keys().filter(|k| !replica.items.contains_key(*k)).count();
            if replica.items.len().saturating_add(new) > MAX_ITEMS {
                return Err(BadMessage::Form);
            }
        } else {
            replica.items.clear();
        }
        replica.items.extend(
            std::mem::take(&mut self.changes)
                .into_iter()
                .map(|(key, (_, v))| (key, v)),
        );
        replica.revision = Some(w.through);
        if replacing_ahead {
            replica.observed = w.through;
        }
        Ok(true)
    }
}
