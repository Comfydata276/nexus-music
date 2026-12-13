//! Remember this PC's server batch numbers and original inputs in one file.
//! One coordinator thread owns the file, `VIEW`, and its own `active` flag; the
//! server remains the source of progress and owns every Lidarr change.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use nexus_core::bulk::Want;
use nexus_core::http::STOPPED;
use nexus_core::musicbrainz::LookUps;
use nexus_core::nexus::account::RequestId;
use nexus_core::nexus::requests::{
    APP_UNAVAILABLE, AppBatchNote as Note, AppBatchResolution as Resolution, AppBatchStep, BATCH_MAX_LINES,
    BatchLine, BatchLineProgress, BatchLineView, Change, JobId, MusicBrainzId, Progress, QueueState,
    QueuedItem, Refusal, RequestError, TransportError, WireError, app_batch_import_again,
    app_batch_kept, app_batch_next, app_batch_not_found,
};
use nexus_core::nexus::requests::{APP_BATCH_ANOTHER_FINISHED, APP_BATCH_STILL_READING, APP_BATCH_WATCH_GAP_SECS, Completed, QueueProjection, app_batch_give_up, app_batch_kept_late, app_batch_unread_full, project_queue_shown};
use serde::{Deserialize, Serialize};

use super::queue::same_scope;
use super::{Context, calls};

const WORKING: &str = "Your Nexus server is working through this batch.";
const SIGNED_OUT_ONE: &str = "You signed out during an import. The server carries on adding the albums it found, but this PC can no longer look up the others or add the songs to your playlist. Import the playlist again to finish it.";
const SIGNED_OUT_MANY: &str = "You signed out during some imports. The server carries on adding the albums it found, but this PC can no longer look up the others or add the songs to your playlists. Import those playlists again to finish them.";
const UNCONFIRMED_OLD: &str = "The previous sign-in ended before this PC could confirm the batch number.";

#[derive(Serialize, Deserialize)]
struct Saved {
    request: u64,
    submitting_session: u64,
    job: Option<JobId>,
    singles: bool,
    lines: Vec<BatchLine>,
    resolution: BTreeMap<u16, Resolution>,
    #[serde(default)] fills: Vec<Vec<crate::asked::Fill>>,
    #[serde(default)] exported_fills: BTreeSet<u16>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] legacy: bool,
    /// Start after the last lookup entered, even when interrupted before its answer.
    #[serde(default, skip_serializing_if = "Option::is_none")] stopped_at: Option<u16>,
    /// C83: beside `resolution`, by line, what 0.41.26 can't read (it passes over the field).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")] notes: BTreeMap<u16, Note>,
}
impl Saved {
    /// A bare "Late" (as 4740096f saved it) is kept as 0.41.26 reads it from the next write on.
    fn keep_late_as_0_41_26_reads(&mut self) {
        let late: Vec<u16> = self.resolution.iter().filter(|(_, r)| matches!(r, Resolution::Late)).map(|(&i, _)| i).collect();
        for index in late { self.keep(index, Resolution::Late); }
    }
    fn keep(&mut self, index: u16, kept: Resolution) {
        let (kept, note) = app_batch_kept(kept, self.note(index));
        self.resolution.insert(index, kept);
        self.set_note(index, note);
    }
    fn note(&self, index: u16) -> Note { self.notes.get(&index).copied().unwrap_or_default() }
    fn set_note(&mut self, index: u16, note: Note) {
        if note.is_empty() { self.notes.remove(&index); } else { self.notes.insert(index, note); }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Line {
    pub title: String, pub detail: String,
    // Set only when composing a page, never in a saved result or the working list.
    #[serde(skip)] long_result: bool,
}
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct View {
    pub notice: String, pub lines: Vec<Line>, pub job: Option<JobId>,
    // Never count an unreadable file as proof that its job ended.
    #[serde(skip)] damaged: Option<JobId>,
    #[serde(skip)] last_result: Option<JobId>,
}

fn grouped(count: usize) -> String {
    let mut digits = count.to_string();
    let mut at = digits.len();
    while at > 3 {
        at -= 3;
        digits.insert(at, ',');
    }
    digits
}

impl View {
    // Saved results contain the displayed words, including the artist. Only
    // the last separator belongs to us. A refused row gives its own reason.
    fn summary(&self) -> (usize, String) {
        use nexus_core::nexus::requests::{APP_BATCH_NOT_FOUND, APP_BATCH_TOO_LATE, APP_BATCH_UNCONFIRMED};
        let mut counts = BTreeMap::new();
        let mut total = 0;
        for line in self.lines.iter().filter(|l| l.long_result) {
            let words = line.detail.rsplit_once(" · ").map_or(line.detail.as_str(), |(_, words)| words);
            let outcome = match words {
                "On the list" => (0, "on the list"),
                "Asked" => (1, "asked"),
                "Release found" => (2, "release found"),
                "Waiting" => (3, "waiting"),
                "Finding the song's release" => (4, "finding the song's release"),
                APP_BATCH_NOT_FOUND => (5, "not found"),
                "Missed while this PC was away" => (6, "missed while this PC was away"),
                "Look-up didn't finish in time" => (7, "look-up didn't finish in time"),
                APP_BATCH_TOO_LATE => (8, "looked up too late"),
                APP_BATCH_UNCONFIRMED => (9, "look-up couldn't be confirmed"),
                _ => (10, "failed"),
            };
            *counts.entry(outcome).or_default() += 1;
            total += 1;
        }
        let labels = counts.into_iter().map(|((_, outcome), n)| format!("{} {outcome}", grouped(n))).collect::<Vec<_>>();
        let repeated = labels.iter().all(|label| self.notice.contains(label.as_str()));
        (total, if repeated { String::new() } else { labels.join(" · ") })
    }

    pub(crate) fn update(&self, page: &crate::ui::View<'_>, previous: &Self) {
        self.show(page, page.get_server_batch_expanded() && self.last_result == previous.last_result);
    }

    pub(crate) fn show(&self, page: &crate::ui::View<'_>, expanded: bool) {
        use slint::{ModelRc, VecModel};
        let (count, counts) = self.summary();
        let expanded = expanded && count > 0;
        let button = match (count, expanded) {
            (0, _) => String::new(),
            (_, true) => "Hide songs".into(),
            _ => format!("Show {} songs", grouped(count)),
        };
        // A missed batch read alone can't tell us whether Requests is down.
        let shown = self.notice.strip_prefix(APP_UNAVAILABLE)
            .map(|rest| format!("Couldn't update this import. Nexus Music will retry.{rest}"));
        let notice = shown.as_deref().unwrap_or(&self.notice);
        page.set_server_batch_lead(notice.lines().next().unwrap_or_default().into());
        page.set_server_batch_notice(notice.into());
        page.set_server_batch_counts(counts.into());
        page.set_server_batch_button(button.into());
        page.set_server_batch_expanded(expanded);
        let lines = self.lines.iter().filter(|line| expanded || !line.long_result).map(|line| crate::ui::BatchRequestLine {
            title: line.title.as_str().into(),
            detail: line.detail.as_str().into(),
        }).collect::<Vec<_>>();
        page.set_server_batch_lines(ModelRc::new(VecModel::from(lines)));
    }
}

enum Retire { Seen(PathBuf), Damaged(PathBuf) }

trait BatchOps: Send + Sync {
    fn queue(&self, ctx: Context) -> Result<Vec<QueuedItem>, RequestError>;
    fn begin(&self, ctx: Context, request: RequestId, change: Change) -> Result<JobId, RequestError>;
    fn batch_lines(&self, ctx: Context, job: JobId) -> Result<Vec<BatchLineView>, RequestError>;
    fn after(&self, ctx: Context, job: JobId) -> Result<Progress, RequestError>;
    fn resolve(&self, ctx: Context, job: JobId, index: u16, release: Option<MusicBrainzId>) -> Result<(), RequestError>;
    fn lookup(&self, line: &BatchLine, singles: bool) -> Result<Option<MusicBrainzId>, String>;
    fn wake_queue(&self);
    fn on_view(&self);
    /// Draw the block again in a second: an ordinary last read has ended by then, and its rows never blink.
    fn on_view_soon(&self);
    fn on_error(&self, ctx: Context, err: RequestError);
}
struct RealOps;
impl BatchOps for RealOps {
    fn queue(&self, ctx: Context) -> Result<Vec<QueuedItem>, RequestError> { super::backend(ctx).queue() }
    fn begin(&self, ctx: Context, request: RequestId, change: Change) -> Result<JobId, RequestError> { super::backend(ctx).begin(request, change) }
    fn batch_lines(&self, ctx: Context, job: JobId) -> Result<Vec<BatchLineView>, RequestError> { super::backend(ctx).batch_lines(job) }
    fn after(&self, ctx: Context, job: JobId) -> Result<Progress, RequestError> { super::backend(ctx).after(job) }
    fn resolve(&self, ctx: Context, job: JobId, index: u16, release: Option<MusicBrainzId>) -> Result<(), RequestError> { super::backend(ctx).resolve_batch_line(job, index, release) }
    fn lookup(&self, line: &BatchLine, singles: bool) -> Result<Option<MusicBrainzId>, String> { line.resolve_on_device(crate::musicbrainz::service(), singles) }
    fn wake_queue(&self) { super::queue::WORKER.wake(); }
    fn on_view(&self) { crate::controller::post(|ctl| ctl.server_batch_changed()); }
    fn on_view_soon(&self) { crate::controller::post(|_| slint::Timer::single_shot(Duration::from_secs(1), || RealOps.on_view())); }
    fn on_error(&self, ctx: Context, err: RequestError) { crate::controller::post(move |ctl| ctl.batch_error(ctx, err)); }
}

#[derive(Default)]
struct Coord {
    desired: Option<Context>,
    folder: Option<PathBuf>,
    inbox: VecDeque<(Context, Vec<Want>, bool)>,
    /// The list being worked through (or the error beside it).
    view: Option<(Context, View)>,
    /// C83: lists that ended, shown after `view` until replaced once they have been on screen.
    ended: Vec<(Context, View, bool)>,
    active: bool,
    wake: bool,
    stop: bool,
    /// C83b: since when each finished list's last read has failed, and how often; when this running
    /// app first saw each line it is asked for, and when it last looked.
    held: HashMap<JobId, Held>,
    watch: HashMap<(JobId, u16), SystemTime>,
    looked: Option<SystemTime>,
    // Attendance is separate from timing a late lookup. A closed row keeps its verdict
    // while the server adds the other albums. True once we have seen the row close here.
    here: HashMap<(JobId, u16), bool>,
    last_attempt: Option<SystemTime>,
    /// The sign-in whose lists the above are about: job numbers are each server's own.
    owner: Option<Context>,
}
impl Coord {
    fn attending(&mut self, now: SystemTime) {
        if self.last_attempt.replace(now).is_some_and(|last|
            now.duration_since(last).is_ok_and(|gap| gap.as_secs() >= nexus_core::nexus::requests::RESOLUTION_WAIT_SECONDS))
        {
            self.here.retain(|_, closed| *closed);
        }
    }
}
/// C88: a finished list whose last read keeps failing, and its own time for the next, whatever wakes the worker.
struct Held { ctx: Context, since: Instant, reads: u32, next: Instant }
struct BatchWorker { shared: Arc<(Mutex<Coord>, Condvar)>, thread: Option<JoinHandle<()>> }

static WORKER: LazyLock<BatchWorker> = LazyLock::new(|| BatchWorker::new(Arc::new(RealOps), Duration::from_secs(3), Duration::from_secs(10), Duration::from_secs(60)));
pub(crate) fn view(context: Context) -> View { WORKER.view(context) }
/// The Requests page showed `shown` (what `view` gave) in a window on screen.
pub(crate) fn seen(context: Context, shown: &View, saver: &crate::saver::Saver) { WORKER.seen_on(context, shown, saver); }
pub(crate) fn active() -> bool { WORKER.active() }
/// The list the block names (`view`'s job) and each list that ended in it.
pub(crate) fn shown(context: Context) -> (Option<JobId>, Vec<JobId>) { WORKER.shown(context) }
/// The queue for a page beside this PC's block, given what it `shown`. C83b: a list that failed
/// reads in the block, with its songs and why, not also under "Didn't go through" while there.
pub(crate) fn beside_block(items: &[QueuedItem], (live, ended): &(Option<JobId>, Vec<JobId>)) -> QueueProjection {
    let mut page = project_queue_shown(items, *live);
    page.failed.retain(|row| !ended.contains(&row.job));
    page
}
pub(crate) fn set_scope(scope: Option<Context>, folder: PathBuf) { WORKER.set_scope(scope, folder); }
pub(crate) fn submit(context: Context, folder: PathBuf, wants: Vec<Want>, singles: bool) { WORKER.submit(context, folder, wants, singles); }

fn path(folder: &Path, c: Context) -> PathBuf { folder.join(format!("requests-{}-{}-{}.json", c.backend.to_hex(), c.account.get(), c.restore)) }
fn results(file: &Path, c: Context) -> PathBuf { file.with_extension(format!("{}.results", c.session.get())) }
fn result_file(dir: &Path, job: JobId) -> PathBuf { dir.join(format!("{}.json", job.0)) }

fn unseen(dir: &Path) -> std::io::Result<Vec<View>> {
    let mut views = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(views),
        entries => entries?,
    };
    for entry in entries {
        let file = entry?.path();
        let Some(id) = file.file_stem().and_then(|s| s.to_str()?.parse().ok()).map(JobId) else { continue };
        if file != result_file(dir, id) { continue; } // including interrupted writes
        let view = std::fs::read(file).ok().and_then(|b| serde_json::from_slice::<View>(&b).ok());
        views.push(view.filter(|v| v.job == Some(id)).unwrap_or_else(|| View {
            notice: "Couldn't read an import's result on this PC.".into(), damaged: Some(id), ..View::default()
        }));
    }
    views.sort_by_key(|v| v.job.map(|j| j.0));
    Ok(views)
}

fn read_list(file: &Path) -> Result<Vec<Saved>, String> {
    match std::fs::read(file) {
        Ok(b) => serde_json::from_slice(&b).or_else(|_| serde_json::from_slice::<Saved>(&b).map(|mut o| { o.legacy = true; vec![o] }))
            .map(|mut list: Vec<Saved>| { list.iter_mut().for_each(Saved::keep_late_as_0_41_26_reads); list })
            .map_err(|_| "Couldn't read this PC's saved batch.".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err("Couldn't read this PC's saved batch.".into()),
    }
}
fn record_list(file: &Path, saved: &[Saved]) -> Result<(), String> {
    if saved.is_empty() {
        return std::fs::remove_file(file).or_else(|e| (e.kind() == std::io::ErrorKind::NotFound).then_some(()).ok_or_else(|| "Couldn't clear the finished batch on this PC.".into()));
    }
    let bytes = serde_json::to_vec(saved).map_err(|_| "Couldn't save the batch on this PC.".to_string())?;
    crate::config::write_surely(file, &bytes).map_err(|_| "Couldn't save the batch on this PC.".into())
}
fn render_lines(saved: &Saved, rows: &[BatchLineView], saw_wait: impl Fn(u16) -> bool) -> Vec<Line> {
    use BatchLineProgress::*;
    rows.iter().filter_map(|row| {
        let input = saved.lines.get(usize::from(row.index))?;
        let detail = match &row.progress {
            Waiting => "Waiting".into(), NeedsResolution => "Finding the song's release".into(),
            Found { .. } => "Release found".into(), Asked { .. } => "Asked".into(),
            Done { .. } => "On the list".into(),
            NotFound => app_batch_not_found(&row.progress, saved.resolution.get(&row.index), saved.note(row.index))
                .map(|not_found| not_found.words_when_waiting("PC", matches!(saved.resolution.get(&row.index), None | Some(Resolution::Started)) && saw_wait(row.index))).unwrap_or_default(),
            Failed { reason, .. } => reason.app_sentence().into_owned(),
        };
        Some(Line { title: input.song.clone(), detail: format!("{} · {detail}", input.artist), long_result: false })
    }).collect()
}
fn export_fills(file: &Path, fills: &Path, list: &mut [Saved], idx: usize, rows: &[BatchLineView]) -> Result<(), String> {
    let (mut exported, mut notes, now) = (Vec::new(), Vec::new(), chrono::Utc::now().timestamp());
    for row in rows {
        let (BatchLineProgress::Asked { album } | BatchLineProgress::Done { album }) = &row.progress else { continue };
        let Some(fill) = list[idx].fills.get(usize::from(row.index)).filter(|f| !f.is_empty()) else { continue };
        if !list[idx].exported_fills.contains(&row.index) {
            notes.push(crate::asked::Asked { album: album.offer.0.as_str().to_owned(), title: album.title.clone(), artist: album.artist.clone(), at: now, fills: fill.clone(), ..Default::default() });
            exported.push(row.index);
        }
    }
    if exported.is_empty() { return Ok(()); }
    super::fill::remember(fills, notes)?;
    list[idx].exported_fills.extend(exported);
    record_list(file, list)
}
/// Save every irreversible step before starting it. A look-up cut off once is
/// done again; twice, given up (core's `app_batch_next`). A lost response can
/// replay that result once. C83b: a refusal as late is kept by how long the app watched the line.
/// A failed look-up is no answer: noted, the line is looked up again on a later pass; if MusicBrainz
/// is `down`, the pass's others wait too. It is not a cut-off and leaves their count as it was.
#[allow(clippy::too_many_arguments)]
fn settle(
    file: &Path, list: &mut [Saved], idx: usize, index: u16, watched_secs: u64, down: &mut LookUps,
    lookup: impl FnOnce(&BatchLine, bool) -> Result<Option<MusicBrainzId>, String>,
    send: impl FnOnce(Option<MusicBrainzId>) -> Result<(), RequestError>,
) -> Result<(), String> {
    let (step, note) = app_batch_next(list[idx].resolution.get(&index), list[idx].note(index));
    if down.stopped() && matches!(step, AppBatchStep::Lookup) { return Ok(()); }
    list[idx].set_note(index, note);
    let (release, sends) = match step {
        AppBatchStep::Wait => return Ok(()),
        AppBatchStep::Send { release, sends } => (release, sends),
        AppBatchStep::Lookup => {
            list[idx].stopped_at = Some(index);
            list[idx].resolution.insert(index, Resolution::Started);
            list[idx].set_note(index, Note { failed: false, ..note });
            record_list(file, list)?;
            let line = list[idx].lines.get(usize::from(index)).ok_or_else(|| RequestError::UnexpectedAnswer.to_string())?.clone();
            match lookup(&line, list[idx].singles) {
                Ok(release) => { down.found(); (release, 1) }
                Err(stopped) if stopped == STOPPED => return Ok(()), // cut off, and met again as such
                Err(error) => { down.failed(&error); list[idx].resolution.remove(&index); list[idx].set_note(index, Note { failed: true, ..note }); return record_list(file, list); }
            }
        }
    };
    list[idx].resolution.insert(index, Resolution::Ready { release: release.clone(), sends });
    record_list(file, list)?;
    match send(release) {
        Ok(()) => { list[idx].resolution.insert(index, Resolution::Accepted); record_list(file, list) }
        Err(RequestError::Refused(Refusal::NotAllowed)) => { let (kept, note) = app_batch_kept_late(list[idx].note(index), watched_secs); list[idx].resolution.insert(index, kept); list[idx].set_note(index, note); record_list(file, list) }
        Err(RequestError::Transport(_)) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}
fn note_switched_off(ctx: Context, err: &RequestError) {
    if matches!(err, RequestError::Refused(Refusal::SwitchedOff | Refusal::LidarrNotSetUp)) { super::switched_off(ctx); }
}

/// C90: the call that ended so never left this PC, for want of a place: not asked yet, so it costs its list nothing.
fn never_sent(err: &RequestError) -> bool {
    *err == RequestError::Transport(TransportError::Unreachable) && crate::app_nexus_calls::UNSENT.take()
}

struct Pass<'a> {
    shared: &'a (Mutex<Coord>, Condvar),
    ops: &'a dyn BatchOps,
    ctx: Context,
    file: PathBuf,
    fill_file: PathBuf,
    unreachable: bool,
    begin_unreachable: bool,
    begin_no_room: bool, // (none of them left this PC: nothing is said)
    no_room: bool,       // C90: some call of this pass found no place
    stopped: bool,
    waits: (Duration, Duration), // before a held list's second read, doubled each time, and at most
    next_read: Option<Instant>,  // when only held lists are left
    view_rank: u8, // 1=finished/dropped, 2=unreachable, 3=parked, 4=working
    best_view: Option<View>,
    ended: Vec<View>,
}
impl Pass<'_> {
    fn still_active(&self) -> bool { let st = self.shared.0.lock().unwrap(); !st.stop && same_scope(st.desired, Some(self.ctx)) }
    fn drop_at(&self, list: &mut Vec<Saved>, idx: usize) -> Result<(), String> {
        list.remove(idx);
        record_list(&self.file, list)
    }
    // Fills are already exported. Keep the result before retiring its only source.
    fn finish(&mut self, list: &mut Vec<Saved>, idx: usize, view: View) -> Result<(), String> {
        if list[idx].legacy { self.drop_at(list, idx)?; self.ops.on_view(); return Ok(()); }
        let dir = results(&self.file, self.ctx);
        let file = result_file(&dir, view.job.unwrap());
        std::fs::create_dir_all(&dir)
            .and_then(|_| crate::config::write_surely(&file, &serde_json::to_vec(&view)?))
            .map_err(|_| "Couldn't save the import's result on this PC.")?;
        self.drop_at(list, idx)?;
        self.end(view);
        Ok(())
    }
    fn propose(&mut self, rank: u8, view: View) {
        if rank > self.view_rank { (self.view_rank, self.best_view) = (rank, Some(view)); }
    }
    /// A list that ended (or was dropped, with its notice): every one is shown, not just the last.
    fn end(&mut self, view: View) { self.view_rank = self.view_rank.max(1); self.ended.push(view); }
    /// `live`: also put the list being worked through in the block (none: lists only ended).
    fn flush_view(&mut self, live: bool) {
        let view = if live { self.best_view.take() } else { None };
        if view.is_none() && self.ended.is_empty() { return; }
        let mut st = self.shared.0.lock().unwrap();
        if st.stop || !same_scope(st.desired, Some(self.ctx)) { return; }
        let before = (st.view.clone(), st.ended.clone());
        if !self.ended.is_empty() {
            // C83b: a list that ended is shown by its result, not also by what it showed before.
            if st.view.as_ref().is_some_and(|(_, v)| v.job.is_some() && self.ended.iter().any(|e| e.job == v.job)) { st.view = None; }
            st.ended.extend(self.ended.drain(..).map(|v| (self.ctx, v, false)));
        }
        // (A list worked through this pass that was already put in the block stays there.)
        if live && (view.is_some() || (self.view_rank < 3 && !self.no_room)) { st.view = view.map(|v| (self.ctx, v)); }
        if (&st.view, &st.ended) == (&before.0, &before.1) { return; }
        drop(st);
        self.ops.on_view();
    }
    fn handle_err(&mut self, list: &mut Vec<Saved>, job: JobId, err: RequestError) -> Result<(), String> {
        match err {
            RequestError::Transport(TransportError::Stopped) => { self.stopped = true; Ok(()) }
            e if never_sent(&e) => { self.no_room = true; Ok(()) }
            e if e.temporarily_unreachable() || e == RequestError::Refused(Refusal::Busy) => { self.unreachable = true; Ok(()) }
            RequestError::Refused(Refusal::JobNotFound) => {
                if let Some(i) = list.iter().position(|s| s.job == Some(job)) {
                    if self.shared.0.lock().unwrap().held.remove(&job).is_some() { self.ops.on_view(); }
                    if self.best_view.as_ref().is_some_and(|v| v.job == Some(job)) { (self.view_rank, self.best_view) = (0, None); }
                    self.finish(list, i, View { notice: Refusal::JobNotFound.app_sentence().into_owned(), job: Some(job), ..View::default() })?;
                }
                Ok(())
            }
            e => { note_switched_off(self.ctx, &e); Err(e.to_string()) }
        }
    }
    fn fetch_queue(&mut self) -> Result<Option<HashMap<JobId, QueueState>>, String> {
        // A failed attempt still means this PC was here.
        self.shared.0.lock().unwrap().attending(SystemTime::now());
        match self.ops.queue(self.ctx) {
            Ok(items) => Ok(Some(items.into_iter().map(|i| (i.job, i.state)).collect())),
            Err(RequestError::Transport(TransportError::Stopped)) => { self.stopped = true; Ok(None) }
            Err(e) if never_sent(&e) => { self.no_room = true; Ok(None) }
            Err(e) if e.temporarily_unreachable() || e == RequestError::Refused(Refusal::Busy) => { self.unreachable = true; Ok(None) }
            Err(RequestError::Refused(Refusal::Malformed | Refusal::Incompatible)) => Ok(Some(HashMap::new())),
            Err(e) => { note_switched_off(self.ctx, &e); Err(e.to_string()) }
        }
    }
    fn begin_unsent(&mut self, list: &mut Vec<Saved>) -> Result<(), String> {
        if self.begin_unreachable { return Ok(()); }
        let mut i = 0;
        while i < list.len() {
            if list[i].job.is_some() { i += 1; continue; }
            if !self.still_active() { self.stopped = true; return Ok(()); }
            let Some(req) = RequestId::new(list[i].request) else {
                self.drop_at(list, i)?;
                self.end(View { notice: "The saved batch number couldn't be read.".into(), ..View::default() });
                continue;
            };
            match self.ops.begin(self.ctx, req, Change::Batch { singles: list[i].singles, lines: list[i].lines.clone() }) {
                Ok(job) => { list[i].job = Some(job); list[i].legacy = false; record_list(&self.file, list)?; self.ops.wake_queue(); i += 1; }
                Err(RequestError::Transport(TransportError::Stopped)) => { self.stopped = true; return Ok(()); }
                Err(e) if e.temporarily_unreachable() || matches!(e, RequestError::Transport(TransportError::Unconfirmed)) => { self.begin_no_room = never_sent(&e) && (self.begin_no_room || !self.begin_unreachable); self.begin_unreachable = true; i += 1; }
                Err(err) => { note_switched_off(self.ctx, &err); self.drop_at(list, i)?; self.ops.on_error(self.ctx, err); }
            }
        }
        Ok(())
    }
    fn drain_inbox(&mut self, list: &mut Vec<Saved>) -> Result<(), String> {
        loop {
            let next = {
                let mut st = self.shared.0.lock().unwrap();
                if st.stop || !same_scope(st.desired, Some(self.ctx)) { self.stopped = true; return Ok(()); }
                st.inbox.pop_front()
            };
            let Some((ctx, wants, singles)) = next else { break };
            if !same_scope(Some(ctx), Some(self.ctx)) { continue; }
            let (lines, fills): (Vec<_>, Vec<_>) = wants.into_iter().flat_map(|w| w.songs.into_iter().map(move |song| {
                (BatchLine { artist: w.artist.clone(), album: w.album.clone(), song: song.clone() }, w.fills.iter().filter(|f| f.title == song).cloned().collect())
            })).unzip();
            if lines.is_empty() { continue; }
            if lines.len() > BATCH_MAX_LINES { self.ops.on_error(self.ctx, RequestError::Refused(Refusal::TooLarge)); continue; }
            let request = match calls::new_id() { Ok(id) => id.get(), Err(e) => { self.ops.on_error(self.ctx, e.into()); continue; } };
            list.push(Saved { request, submitting_session: self.ctx.session.get(), job: None, singles, lines, resolution: BTreeMap::new(), fills, exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() });
            record_list(&self.file, list)?;
        }
        self.begin_unsent(list)
    }
    fn attend_live(&mut self, list: &mut Vec<Saved>, job: JobId, rank: u8, flush_now: bool) -> Result<(), String> {
        self.drain_inbox(list)?;
        if self.stopped { return Ok(()); }
        let rows = match self.ops.batch_lines(self.ctx, job) { Ok(r) => r, Err(e) => return self.handle_err(list, job, e) };
        let Some(idx) = list.iter().position(|s| s.job == Some(job)) else { return Ok(()) };
        if list[idx].legacy { list[idx].legacy = false; record_list(&self.file, list)?; }
        export_fills(&self.file, &self.fill_file, list, idx, &rows)?;
        {
            let mut st = self.shared.0.lock().unwrap();
            for row in rows.iter().filter(|r| r.progress == BatchLineProgress::NeedsResolution) {
                st.here.insert((job, row.index), false);
            }
        }
        self.propose(rank, View { notice: WORKING.into(), lines: render_lines(&list[idx], &rows, |i| self.saw_wait(job, i)), job: Some(job), ..View::default() });
        if flush_now { self.flush_view(true); }
        // C83b: once MusicBrainz is down (C88: or seems so), the pass's other look-ups wait for the next.
        let (mut down, last) = (LookUps::default(), list[idx].stopped_at);
        let mut wanted: Vec<_> = rows.iter().filter(|r| r.progress == BatchLineProgress::NeedsResolution).collect();
        // Rotate lookups only. A saved answer at the cursor may still need its first send.
        wanted.sort_by_key(|r| last.is_some_and(|last| r.index <= last)
            && !matches!(list[idx].resolution.get(&r.index), Some(Resolution::Ready { .. })));
        for row in &wanted {
            self.drain_inbox(list)?;
            if self.stopped || !self.still_active() { self.stopped = true; return Ok(()); }
            let Some(idx) = list.iter().position(|s| s.job == Some(job)) else { return Ok(()) };
            let mut deferred = None;
            let watched = self.watched(job, &rows, row.index);
            settle(&self.file, list, idx, row.index, watched, &mut down, |l, s| self.ops.lookup(l, s), |rel| {
                match self.ops.resolve(self.ctx, job, row.index, rel) {
                    sent @ (Ok(()) | Err(RequestError::Refused(Refusal::NotAllowed))) => sent,
                    Err(e) => { deferred = Some(e); Err(RequestError::Transport(TransportError::Unreachable)) }
                }
            })?;
            if let Some(err) = deferred {
                if !never_sent(&err) { return self.handle_err(list, job, err); }
                self.no_room = true;
                if let Some(Resolution::Ready { sends, .. }) = list[idx].resolution.get_mut(&row.index) { *sends -= 1; }
                return record_list(&self.file, list);
            }
        }
        Ok(())
    }
    /// C83b: how long this running app has watched a line it is asked for, each counted from the
    /// pass that first read it; a break longer than core's gap (asleep, Offline, closed) ends it.
    fn watched(&self, job: JobId, rows: &[BatchLineView], index: u16) -> u64 {
        let (mut st, now) = (self.shared.0.lock().unwrap(), SystemTime::now());
        if st.looked.is_some_and(|t| now.duration_since(t).map_or(true, |gap| gap.as_secs() > APP_BATCH_WATCH_GAP_SECS)) { st.watch.clear(); }
        st.attending(now);
        st.looked = Some(now);
        for row in rows.iter().filter(|r| r.progress == BatchLineProgress::NeedsResolution) { st.watch.entry((job, row.index)).or_insert(now); }
        st.watch.get(&(job, index)).and_then(|t| now.duration_since(*t).ok()).map_or(0, |d| d.as_secs())
    }
    fn saw_wait(&self, job: JobId, index: u16) -> bool {
        let mut st = self.shared.0.lock().unwrap();
        let Some(closed) = st.here.get_mut(&(job, index)) else { return false };
        *closed = true;
        true
    }
    fn check_job(&mut self, list: &mut Vec<Saved>, job: JobId) -> Result<(), String> {
        self.drain_inbox(list)?;
        if self.stopped { return Ok(()); }
        if self.shared.0.lock().unwrap().held.get(&job).is_some_and(|h| h.next > Instant::now()) { return Ok(()); }
        let progress = match self.ops.after(self.ctx, job) { Ok(p) => p, Err(e) => return self.handle_err(list, job, e) };
        if progress == Progress::Working { return self.attend_live(list, job, 4, true); }
        // What the block showed of it while it was worked through is past, however long its last read waits.
        if self.shared.0.lock().unwrap().view.take_if(|(_, v)| v.job == Some(job)).is_some() { self.ops.on_view_soon(); }
        let rows = match self.ops.batch_lines(self.ctx, job) {
            Ok(rows) => Some(rows),
            // C83: a read that may pass keeps the list (and its playlist fills) for the next pass.
            Err(RequestError::Transport(TransportError::Stopped)) => { self.stopped = true; return Ok(()); }
            // C83b: it holds only its own list, and is given up once core says so (as before).
            Err(e) if matches!(e, RequestError::Transport(_) | RequestError::Wire(WireError::Status) | RequestError::Refused(Refusal::Busy | Refusal::NotDealtWith)) || e.temporarily_unreachable() => {
                let (mut st, now, no_room) = (self.shared.0.lock().unwrap(), Instant::now(), never_sent(&e));
                let held = st.held.entry(job).or_insert(Held { ctx: self.ctx, since: now, reads: 0, next: now });
                if no_room { self.no_room = true; } else {
                    if held.reads == 0 { held.since = now; }
                    (held.next, held.reads) = (now + (self.waits.0 * 2u32.saturating_pow(held.reads)).min(self.waits.1), held.reads + 1);
                }
                if no_room || !app_batch_give_up(held.since.elapsed().as_secs(), held.reads) {
                    drop(st);
                    return { self.ops.on_view(); Ok(()) };
                }
                None
            }
            Err(_) => None,
        };
        self.shared.0.lock().unwrap().held.remove(&job);
        let Some(idx) = list.iter().position(|s| s.job == Some(job)) else { return Ok(()) };
        if let Some(rows) = &rows { export_fills(&self.file, &self.fill_file, list, idx, rows)?; }
        let mut notice: String = match &progress {
            Progress::Done(done) => done.sentence().into(),
            Progress::Failed(r) => { if *r == Refusal::SwitchedOff { super::switched_off(self.ctx); } r.app_sentence().into_owned() }
            Progress::Working => unreachable!(),
        };
        let lines = rows.as_deref().map_or_else(Vec::new, |r| render_lines(&list[idx], r, |i| self.saw_wait(job, i)));
        {
            let mut st = self.shared.0.lock().unwrap();
            st.watch.retain(|(j, _), _| *j != job);
            st.here.retain(|(j, _), _| *j != job);
        }
        let saved = &list[idx];
        if let Some(hint) = app_batch_import_again(rows.iter().flatten().filter_map(|r| app_batch_not_found(&r.progress, saved.resolution.get(&r.index), saved.note(r.index)))) {
            notice = format!("{notice}\n{hint}");
        }
        if rows.is_none() { notice = format!("{notice}\n{}", app_batch_unread_full(saved.fills.iter().flatten().map(|f| f.playlist_name.as_str()), !saved.exported_fills.is_empty())); }
        self.finish(list, idx, View { notice, lines, job: Some(job), ..View::default() })
    }
    fn run(&mut self, loaded: &mut Option<PathBuf>) -> Result<bool, String> {
        let mut list = read_list(&self.file)?;
        let sess = self.ctx.session.get();
        let dir = results(&self.file, self.ctx);
        if loaded.as_ref() != Some(&dir) {
            let mut views = unseen(&dir).map_err(|_| "Couldn't read an import's result on this PC.")?;
            // Interrupted between the result write and work removal.
            let before = list.len();
            list.retain(|e| e.submitting_session != sess || !views.iter().any(|v| v.job.is_some() && v.job == e.job));
            if before != list.len() { record_list(&self.file, &list)?; }
            // If work survived too, protect the damaged copy before replacing it.
            for view in &mut views {
                if let Some(job) = view.damaged.filter(|id| list.iter().any(|e| e.submitting_session == sess && e.job == Some(*id))) {
                    let file = result_file(&dir, job);
                    crate::config::set_aside(&file).ok_or("Couldn't keep the damaged import result on this PC.")?;
                    view.damaged = None;
                }
            }
            self.ended = views;
            self.flush_view(false);
            *loaded = Some(dir);
        }
        let states = if list.iter().any(|e| e.legacy && e.submitting_session != sess && e.job.is_some()) {
            self.fetch_queue()?
        } else {
            None
        };
        if self.stopped { return Ok(!list.is_empty()); }
        let (mut old_jobs, mut old_unsent, before) = (0usize, 0usize, list.len());
        list.retain(|e| {
            if e.submitting_session == sess { return true; }
            if e.legacy {
                let (Some(j), Some(q)) = (e.job, &states) else { return e.job.is_some() };
                if q.get(&j).is_some_and(|s| !matches!(s, QueueState::Failed { .. })) { old_jobs += 1; }
                return false;
            }
            if e.job.is_some() { old_jobs += 1; } else { old_unsent += 1; }
            false
        });
        if list.len() != before { record_list(&self.file, &list)?; }
        if old_jobs > 0 || old_unsent > 0 {
            let notice = [(old_jobs == 1).then_some(SIGNED_OUT_ONE), (old_jobs > 1).then_some(SIGNED_OUT_MANY), (old_unsent > 0).then_some(UNCONFIRMED_OLD)].into_iter().flatten().collect::<Vec<_>>().join(" ");
            self.end(View { notice, ..View::default() });
        }
        self.drain_inbox(&mut list)?;
        if self.stopped { return Ok(!list.is_empty()); }
        let jobs: Vec<JobId> = list.iter().filter(|s| s.submitting_session == sess).filter_map(|s| s.job).collect();
        if !jobs.is_empty() && !self.unreachable {
            let states = match states { Some(s) => Some(s), None => self.fetch_queue()? };
            if let Some(states) = states {
                let (mut parked, mut working, mut check) = (Vec::new(), Vec::new(), Vec::new());
                for job in jobs {
                    match states.get(&job) {
                        Some(QueueState::WaitingForYou { can_resolve: true, .. }) => parked.push(job),
                        Some(QueueState::BatchWorking { .. }) => working.push(job),
                        Some(QueueState::BatchQueued { .. }) => if let Some(s) = list.iter_mut().find(|s| s.job == Some(job) && s.legacy) { s.legacy = false; record_list(&self.file, &list)?; },
                        _ => check.push(job),
                    }
                }
                let no_working = working.is_empty();
                for job in parked { if self.stopped || self.unreachable { break; } self.attend_live(&mut list, job, 3, no_working)?; }
                for job in working { if self.stopped || self.unreachable { break; } self.attend_live(&mut list, job, 4, false)?; }
                for job in check { if self.stopped || self.unreachable { break; } self.check_job(&mut list, job)?; }
            }
        }
        self.flush_view(!self.unreachable);
        let st = self.shared.0.lock().unwrap();
        self.next_read = list.iter().map(|s| st.held.get(&s.job?).map(|h| h.next)).collect::<Option<Vec<_>>>().and_then(|all| all.into_iter().min()).filter(|_| !self.no_room);
        Ok(!list.is_empty())
    }
}

impl BatchWorker {
    fn new(ops: Arc<dyn BatchOps>, active_wait: Duration, error_wait: Duration, max_error_wait: Duration) -> Self {
        let shared = Arc::new((Mutex::new(Coord::default()), Condvar::new()));
        let s = shared.clone();
        let thread = std::thread::Builder::new().name("requests-batch".into()).spawn(move || {
            let mut loaded = None;
            let (mut deadline, mut backoff, mut in_err): (Option<Instant>, Duration, bool) = (None, error_wait, false);
            loop {
                let target = {
                    let mut st = s.0.lock().unwrap();
                    while !st.stop && !st.wake && (in_err || st.inbox.is_empty()) {
                        if let Some(until) = deadline {
                            let Some(rem) = until.checked_duration_since(Instant::now()) else { break; };
                            let (g, r) = s.1.wait_timeout(st, rem).unwrap();
                            st = g;
                            if r.timed_out() { break; }
                        } else { st = s.1.wait(st).unwrap(); }
                    }
                    if st.stop { return; }
                    st.wake = false;
                    let cleared = match st.desired {
                        None => { loaded = None; st.active = false; st.ended.clear(); st.view.take().is_some() }
                        Some(c) if st.view.as_ref().is_some_and(|(o, _)| !o.same_session(c)) => { st.view = None; true }
                        _ => false,
                    };
                    if let Some(c) = st.desired {
                        st.ended.retain(|(o, _, _)| o.same_session(c));
                        if st.owner.replace(c).is_some_and(|o| !o.same_session(c)) { loaded = None; st.held.clear(); st.watch.clear(); st.here.clear(); st.last_attempt = None; }
                    }
                    if cleared { (backoff, in_err) = (error_wait, false); }
                    let target = st.desired.zip(st.folder.clone());
                    drop(st);
                    if cleared { ops.on_view(); }
                    target
                };
                let Some((ctx, folder)) = target else { (deadline, backoff, in_err) = (None, error_wait, false); continue };
                let file = path(&folder, ctx);
                let mut pass = Pass { shared: &s, ops: ops.as_ref(), ctx, file: file.clone(), fill_file: super::fill::file(&folder, ctx), unreachable: false, begin_unreachable: false, begin_no_room: false, no_room: false, stopped: false, waits: (error_wait, max_error_wait), next_read: None, view_rank: 0, best_view: None, ended: Vec::new() };
                let res = pass.run(&mut loaded);
                pass.flush_view(false); // lists that ended before a pass was cut short
                let mut st = s.0.lock().unwrap();
                let same = !st.stop && same_scope(st.desired, Some(ctx));
                let (err_notice, more, clear_stale) = match res {
                    Ok(more) => {
                        let retry = pass.unreachable || (pass.begin_unreachable && !pass.begin_no_room && pass.view_rank < 3) || (pass.stopped && same);
                        let clear = in_err && !retry && !pass.no_room && pass.view_rank == 0 && same && st.view.take().is_some();
                        (retry.then(|| APP_UNAVAILABLE.into()), more || !st.inbox.is_empty(), clear)
                    }
                    Err(notice) => (Some(notice), !st.inbox.is_empty() || file.exists(), false),
                };
                let mut changed = clear_stale;
                if let Some(notice) = err_notice.as_ref().filter(|_| same) {
                    let job = pass.best_view.as_ref().map_or_else(|| st.view.as_ref().filter(|(o, _)| o.same_session(ctx)).and_then(|(_, x)| x.job), |v| v.job);
                    let lines = pass.best_view.map(|v| v.lines).or_else(|| st.view.as_ref().filter(|(o, _)| o.same_session(ctx)).map(|(_, x)| x.lines.clone())).unwrap_or_default();
                    let next = Some((ctx, View { notice: notice.clone(), lines, job, ..View::default() }));
                    changed = st.view != next;
                    st.view = next;
                }
                let is_err = err_notice.is_some();
                st.active = more && same && !is_err && pass.next_read.is_none();
                drop(st);
                if changed { ops.on_view(); }
                (deadline, backoff, in_err) = if more && same {
                    if is_err { (Some(Instant::now() + backoff), (backoff * 2).min(max_error_wait), true) }
                    else { (Some(pass.next_read.unwrap_or_else(|| Instant::now() + active_wait)), error_wait, in_err && pass.no_room) }
                } else { (None, error_wait, false) };
            }
        }).expect("requests-batch worker");
        Self { shared, thread: Some(thread) }
    }
    fn set_scope(&self, scope: Option<Context>, folder: PathBuf) {
        let mut st = self.shared.0.lock().unwrap();
        let changed = !same_scope(st.desired, scope) || st.folder.as_ref() != Some(&folder);
        (st.desired, st.folder) = (scope, Some(folder));
        if scope.is_none() { st.inbox.clear(); st.active = false; }
        if changed { st.wake = true; self.shared.1.notify_one(); }
    }
    fn submit(&self, context: Context, folder: PathBuf, wants: Vec<Want>, singles: bool) {
        let mut st = self.shared.0.lock().unwrap();
        if !same_scope(st.desired, Some(context)) { return; }
        st.folder = Some(folder);
        st.inbox.push_back((context, wants, singles));
        st.ended.retain(|(_, _, seen)| !seen);
        st.active = true;
        st.wake = true;
        self.shared.1.notify_one();
    }
    /// The list being worked through, then each list that ended: their notices (each sentence
    /// once) and lines in that order, naming the working list, or else the last that ended.
    fn view(&self, context: Context) -> View { self.shared.0.lock().map(|st| composed(&st, context)).unwrap_or_default() }
    #[cfg(test)]
    fn seen(&self, context: Context, shown: &View) {
        let saver = crate::saver::Saver::new();
        self.seen_on(context, shown, &saver);
        assert!(saver.flush());
    }
    fn seen_on(&self, context: Context, shown: &View, saver: &crate::saver::Saver) {
        let mut st = self.shared.0.lock().unwrap();
        if !st.ended.iter().any(|(_, _, seen)| !seen) || composed(&st, context) != *shown { return; }
        let Some(folder) = &st.folder else { return };
        let dir = results(&path(folder, context), context);
        let mut retire = Vec::new();
        for (_, view, seen) in st.ended.iter_mut().filter(|(o, _, seen)| !seen && o.same_session(context)) {
            *seen = true;
            if let Some(job) = view.job { retire.push(Retire::Seen(result_file(&dir, job))); }
            if let Some(id) = view.damaged { retire.push(Retire::Damaged(result_file(&dir, id))); }
        }
        // A pass may be looking up hundreds more songs. Use the window's
        // background saver, which also drains on normal exit.
        if !retire.is_empty() {
            saver.transaction(move || {
                for action in retire {
                    match action {
                        Retire::Seen(file) => { let _ = crate::config::remove_surely(&file); }
                        Retire::Damaged(file) => { crate::config::set_aside(&file); }
                    }
                }
            });
        }
    }
    fn active(&self) -> bool { self.shared.0.lock().unwrap().active }
    fn shown(&self, context: Context) -> (Option<JobId>, Vec<JobId>) {
        let st = self.shared.0.lock().unwrap();
        (composed(&st, context).job, st.ended.iter().filter(|(o, _, _)| o.same_session(context)).filter_map(|(_, v, _)| v.job).collect())
    }
}
/// The list being worked through, then each list that ended: their notices (each sentence once)
/// and lines in that order, naming the working list, or else the last that ended.
fn composed(st: &Coord, context: Context) -> View {
    let live = st.view.as_ref().filter(|(o, _)| o.same_session(context)).map(|(_, x)| x.clone());
    let mut view = live.clone().unwrap_or_default();
    // C85: a finished list whose result can't be read yet says so of itself, while the server is reached.
    let held = view.notice != APP_UNAVAILABLE && st.held.values().any(|h| h.ctx.same_session(context));
    if held { view.notice = [view.notice.as_str(), APP_BATCH_STILL_READING].join("\n").trim_start().into(); }
    for (_, ended, _) in st.ended.iter().filter(|(o, _, _)| o.same_session(context)) {
        // C83b: beside a list still worked through, one that ended is "another" import.
        let words = ended.notice.lines().map(|s| if (held || live.as_ref().is_some_and(|v| v.job.is_some())) && s == Completed::Batch.sentence() { APP_BATCH_ANOTHER_FINISHED } else { s });
        for sentence in words.filter(|s| s.starts_with("Couldn't read ") || !view.notice.lines().any(|t| t == *s)).collect::<Vec<_>>() {
            if !view.notice.is_empty() { view.notice.push('\n'); }
            view.notice.push_str(sentence);
        }
        view.last_result = ended.job.or(view.last_result);
        view.lines.extend(ended.lines.iter().cloned().map(|mut line| {
            line.long_result = ended.lines.len() > 30;
            line
        }));
        if live.is_none() { view.job = ended.job.or(view.job); }
    }
    view
}
impl Drop for BatchWorker {
    fn drop(&mut self) {
        { self.shared.0.lock().unwrap().stop = true; self.shared.1.notify_one(); }
        if let Some(h) = self.thread.take() { let _ = h.join(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::account::{AccountId, SessionId};
    use nexus_core::nexus::proto::BackendId;
    use nexus_core::nexus::requests::{BatchAlbum, Completed, OfferName, QueuedKind};
    use std::num::NonZeroU64;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::time::Instant;

    fn ctx(account: u64, session: u64) -> Context {
        Context {
            backend: BackendId::from_bytes([2; 16]),
            generation: 1,
            account: AccountId::new(account).unwrap(),
            session: SessionId::new(session).unwrap(),
            restore: 0,
            life: 1,
            offline: false,
            verified: true,
            checking: false,
        }
    }

    fn job(n: u64) -> JobId { JobId(NonZeroU64::new(n).unwrap()) }

    fn mbid(n: u64) -> MusicBrainzId {
        MusicBrainzId::new(&format!("5e1f0000-0000-4000-8000-{n:012}")).unwrap()
    }

    fn want(artist: &str, album: &str, song: &str, playlist: &str) -> Want {
        Want {
            artist: artist.into(),
            album: album.into(),
            songs: vec![song.into()],
            fills: if playlist.is_empty() { Vec::new() } else {
                vec![crate::asked::Fill { playlist: playlist.into(), playlist_name: playlist.into(), title: song.into(), artists: vec![artist.into()], seconds: 180, added: 1 }]
            },
            ..Default::default()
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let id = calls::new_id().unwrap().get();
        let dir = std::env::temp_dir().join(format!("nexus-batch-{tag}-{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// How long a test waits for something the worker is to do before failing with what it waited
    /// for. Only a failure's limit: every wait ends as soon as its condition holds (milliseconds
    /// on a quiet machine). 4 s ran out on 11 Dec beside a Wine walk (C81).
    const PATIENCE: Duration = Duration::from_secs(30);

    fn wait_until(cond: impl Fn() -> bool, msg: &str) {
        let deadline = Instant::now() + PATIENCE;
        while !cond() {
            assert!(Instant::now() < deadline, "{msg}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    struct StubOps {
        in_flight: AtomicU64,
        max_in_flight: AtomicU64,
        on_queue: Box<dyn Fn(Context) -> Result<Vec<QueuedItem>, RequestError> + Send + Sync>,
        on_begin: Box<dyn Fn(Context, RequestId, Change) -> Result<JobId, RequestError> + Send + Sync>,
        on_lines: Box<dyn Fn(Context, JobId) -> Result<Vec<BatchLineView>, RequestError> + Send + Sync>,
        on_after: Box<dyn Fn(Context, JobId) -> Result<Progress, RequestError> + Send + Sync>,
        on_resolve: Box<dyn Fn(Context, JobId, u16, Option<MusicBrainzId>) -> Result<(), RequestError> + Send + Sync>,
        on_lookup: Box<dyn Fn(&BatchLine, bool) -> Result<Option<MusicBrainzId>, String> + Send + Sync>,
        on_view_cb: Box<dyn Fn() + Send + Sync>,
        errors: Mutex<Vec<(Context, RequestError)>>,
        wakes: AtomicU64,
        soon: AtomicU64,
    }

    impl StubOps {
        fn track_call<T>(&self, f: impl FnOnce() -> T) -> T {
            let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(cur, Ordering::SeqCst);
            let out = f();
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            out
        }
        fn base() -> Self {
            Self {
                in_flight: AtomicU64::new(0),
                max_in_flight: AtomicU64::new(0),
                on_queue: Box::new(|_| Ok(Vec::new())),
                on_begin: Box::new(|_, _, _| Ok(job(1))),
                on_lines: Box::new(|_, _| Ok(Vec::new())),
                on_after: Box::new(|_, _| Ok(Progress::Done(Completed::Batch))),
                on_resolve: Box::new(|_, _, _, _| Ok(())),
                on_lookup: Box::new(|_, _| Ok(Some(mbid(99)))),
                on_view_cb: Box::new(|| {}),
                errors: Mutex::new(Vec::new()),
                wakes: AtomicU64::new(0),
                soon: AtomicU64::new(0),
            }
        }
    }

    impl BatchOps for StubOps {
        fn queue(&self, ctx: Context) -> Result<Vec<QueuedItem>, RequestError> { self.track_call(|| (self.on_queue)(ctx)) }
        fn begin(&self, ctx: Context, r: RequestId, c: Change) -> Result<JobId, RequestError> { self.track_call(|| (self.on_begin)(ctx, r, c)) }
        fn batch_lines(&self, ctx: Context, j: JobId) -> Result<Vec<BatchLineView>, RequestError> { self.track_call(|| (self.on_lines)(ctx, j)) }
        fn after(&self, ctx: Context, j: JobId) -> Result<Progress, RequestError> { self.track_call(|| (self.on_after)(ctx, j)) }
        fn resolve(&self, ctx: Context, j: JobId, i: u16, r: Option<MusicBrainzId>) -> Result<(), RequestError> { self.track_call(|| (self.on_resolve)(ctx, j, i, r)) }
        fn lookup(&self, line: &BatchLine, s: bool) -> Result<Option<MusicBrainzId>, String> { (self.on_lookup)(line, s) }
        fn wake_queue(&self) { self.wakes.fetch_add(1, Ordering::SeqCst); }
        fn on_view(&self) { (self.on_view_cb)(); }
        fn on_view_soon(&self) { self.soon.fetch_add(1, Ordering::SeqCst); }
        fn on_error(&self, ctx: Context, err: RequestError) { self.errors.lock().unwrap().push((ctx, err)); }
    }

    fn qitem(j: JobId, state: QueueState) -> QueuedItem {
        QueuedItem { job: j, kind: QueuedKind::Batch, release: None, artist_id: None, title: String::new(), artist: String::new(), cover: String::new(), state }
    }

    #[test]
    fn interrupted_batch_replays_a_saved_resolution_at_most_once() {
        let dir = temp_dir("replay");
        let file = dir.join("batch.json");
        let mut list = vec![Saved {
            request: 77, submitting_session: 3, job: Some(job(6)), singles: true,
            lines: vec![BatchLine { artist: "Artist".into(), album: "".into(), song: "Song".into() }],
            resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
        }];
        record_list(&file, &list).unwrap();
        let expected = mbid(42);
        settle(&file, &mut list, 0, 0, 0, &mut LookUps::default(), |line, singles| {
            assert_eq!(&line.song, "Song");
            assert!(singles);
            let disk = read_list(&file).unwrap();
            assert!(matches!(disk[0].resolution.get(&0), Some(Resolution::Started)));
            Ok(Some(expected.clone()))
        }, |result| {
            assert_eq!(result, Some(expected.clone()));
            Err(RequestError::Transport(TransportError::Unreachable))
        }).unwrap();
        let mut list = read_list(&file).unwrap();
        settle(&file, &mut list, 0, 0, 0, &mut LookUps::default(), |_, _| panic!("lookup repeated"), |result| {
            assert_eq!(result, Some(expected));
            Err(RequestError::Transport(TransportError::Unreachable))
        }).unwrap();
        let mut list = read_list(&file).unwrap();
        settle(&file, &mut list, 0, 0, 0, &mut LookUps::default(), |_, _| panic!("lookup repeated"), |_| panic!("too many sends")).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn two_lists_and_third_begin_immediately_and_queued_lists_skip_batch_lines() {
        let dir = temp_dir("multi");
        let c = ctx(1, 1);
        let stage = Arc::new(Mutex::new(HashMap::<JobId, QueueState>::new()));
        let lines_called = Arc::new(Mutex::new(Vec::<JobId>::new()));
        let after_called = Arc::new(Mutex::new(Vec::<JobId>::new()));
        let mut ops = StubOps::base();
        let next_j = Arc::new(AtomicU64::new(1));
        {
            let (stage, next_j) = (stage.clone(), next_j.clone());
            ops.on_begin = Box::new(move |_, _, _| {
                let id = job(next_j.fetch_add(1, Ordering::SeqCst));
                let mut st = stage.lock().unwrap();
                let qs = if st.is_empty() { QueueState::BatchWorking { added: 0, total: 1 } } else { QueueState::BatchQueued { total: 1 } };
                st.insert(id, qs);
                Ok(id)
            });
        }
        {
            let stage = stage.clone();
            ops.on_queue = Box::new(move |_| Ok(stage.lock().unwrap().iter().map(|(&j, &s)| qitem(j, s)).collect()));
        }
        {
            let lines_called = lines_called.clone();
            ops.on_lines = Box::new(move |_, j| {
                lines_called.lock().unwrap().push(j);
                Ok(vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::Waiting }])
            });
        }
        {
            let after_called = after_called.clone();
            ops.on_after = Box::new(move |_, j| {
                after_called.lock().unwrap().push(j);
                Ok(Progress::Done(Completed::Batch))
            });
        }
        let ops = Arc::new(ops);
        let worker = BatchWorker::new(ops.clone(), Duration::from_millis(15), Duration::from_millis(30), Duration::from_millis(300));
        worker.set_scope(Some(c), dir.clone());
        worker.submit(c, dir.clone(), vec![want("Quillon Vane", "Glass Orchard", "S1", "")], false);
        worker.submit(c, dir.clone(), vec![want("Quillon Vane", "Paper Tides", "S2", "")], false);
        worker.submit(c, dir.clone(), vec![want("Quillon Vane", "Cinder Pier", "S3", "")], false);
        let file = path(&dir, c);
        wait_until(|| read_list(&file).is_ok_and(|l| l.len() == 3 && l.iter().all(|s| s.job.is_some())), "all 3 lists begun");
        // (The queue is woken just after each list is saved: waited for, not slept for.)
        wait_until(|| ops.wakes.load(Ordering::SeqCst) >= 3, "the queue woken after each of the 3 Begins");
        std::thread::sleep(Duration::from_millis(60));
        // Queued jobs 2 and 3 MUST NOT have received batch_lines or after calls!
        assert!(lines_called.lock().unwrap().iter().all(|&j| j == job(1)), "queued lists got batch_lines: {:?}", *lines_called.lock().unwrap());
        assert!(after_called.lock().unwrap().is_empty(), "live lists got after: {:?}", *after_called.lock().unwrap());
        assert_eq!(ops.max_in_flight.load(Ordering::SeqCst), 1);

        // Complete all 3 -> file pruned & worker goes idle.
        stage.lock().unwrap().clear();
        wait_until(|| !file.exists() && !worker.active(), "all 3 pruned");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_single_saved_file_resumes_in_every_state() {
        let c = ctx(1, 5);
        // (1) job: None -> replays exact saved request id.
        let dir = temp_dir("legacy-unconfirmed");
        let file = path(&dir, c);
        let old = Saved {
            request: 9001, submitting_session: 5, job: None, singles: false,
            lines: vec![BatchLine { artist: "A".into(), album: "B".into(), song: "S".into() }],
            resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
        };
        std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
        let seen_req = Arc::new(AtomicU64::new(0));
        let mut ops = StubOps::base();
        {
            let seen_req = seen_req.clone();
            ops.on_begin = Box::new(move |_, r, _| { seen_req.store(r.get(), Ordering::SeqCst); Ok(job(55)) });
        }
        ops.on_after = Box::new(|_, _| Ok(Progress::Done(Completed::Batch)));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && seen_req.load(Ordering::SeqCst) == 9001, "legacy job:None replayed 9001");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);

        // (2) Working + mid-lookup (Started, Ready, Accepted) + finished states in legacy single-Saved format.
        let dir = temp_dir("legacy-res");
        let file = path(&dir, c);
        let mut res_map = BTreeMap::new();
        res_map.insert(0, Resolution::Started);
        res_map.insert(1, Resolution::Ready { release: Some(mbid(11)), sends: 1 });
        res_map.insert(2, Resolution::Accepted);
        let old = Saved {
            request: 9002, submitting_session: 5, job: Some(job(12)), singles: true,
            lines: vec![
                BatchLine { artist: "A".into(), album: "".into(), song: "S0".into() },
                BatchLine { artist: "A".into(), album: "".into(), song: "S1".into() },
                BatchLine { artist: "A".into(), album: "".into(), song: "S2".into() },
            ],
            resolution: res_map, fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
        };
        std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
        let resolved = Arc::new(Mutex::new(Vec::<(u16, Option<MusicBrainzId>)>::new()));
        let lookups = Arc::new(AtomicU64::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let mut ops = StubOps::base();
        {
            let done = done.clone();
            ops.on_queue = Box::new(move |_| Ok(if done.load(Ordering::SeqCst) { vec![] } else { vec![qitem(job(12), QueueState::WaitingForYou { pending: 2, total: 3, can_resolve: true })] }));
        }
        ops.on_lines = Box::new(|_, _| Ok(vec![
            BatchLineView { index: 0, placed: false, progress: BatchLineProgress::NeedsResolution },
            BatchLineView { index: 1, placed: false, progress: BatchLineProgress::NeedsResolution },
            BatchLineView { index: 2, placed: false, progress: BatchLineProgress::NeedsResolution },
        ]));
        {
            let lookups = lookups.clone();
            ops.on_lookup = Box::new(move |_, _| { lookups.fetch_add(1, Ordering::SeqCst); Ok(Some(mbid(999))) });
        }
        {
            let (resolved, done) = (resolved.clone(), done.clone());
            ops.on_resolve = Box::new(move |_, _, idx, rel| {
                let mut r = resolved.lock().unwrap();
                r.push((idx, rel));
                if r.len() >= 2 { done.store(true, Ordering::SeqCst); }
                Ok(())
            });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists(), "legacy mid-lookup finished");
        // C83: a look-up cut off once (Started) is done again, once; Ready resends what it kept;
        // Accepted waits.
        assert_eq!(lookups.load(Ordering::SeqCst), 1, "Started->one fresh look-up, Ready->cached, Accepted->Wait");
        assert_eq!(*resolved.lock().unwrap(), vec![(0, Some(mbid(999))), (1, Some(mbid(11)))]);
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parked_list_runs_lookups_before_polling_others_and_new_begin_runs_between_lookups() {
        let dir = temp_dir("b5-priority");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        record_list(&file, &[
            Saved { request: 1, submitting_session: 1, job: Some(job(1)), singles: false, lines: vec![BatchLine { artist: "A".into(), album: "Al1".into(), song: "S1".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
            Saved { request: 2, submitting_session: 1, job: Some(job(2)), singles: false, lines: vec![BatchLine { artist: "A".into(), album: "".into(), song: "P0".into() }, BatchLine { artist: "A".into(), album: "".into(), song: "P1".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
        ]).unwrap();

        let trace = Arc::new(Mutex::new(Vec::<String>::new()));
        let (l1_entered_tx, l1_entered_rx) = mpsc::channel();
        let (l1_release_tx, l1_release_rx) = mpsc::channel();
        let l1_release_rx = Arc::new(Mutex::new(l1_release_rx));
        let done_all = Arc::new(AtomicBool::new(false));
        let mut ops = StubOps::base();
        {
            let done_all = done_all.clone();
            ops.on_queue = Box::new(move |_| Ok(if done_all.load(Ordering::SeqCst) { vec![] } else {
                vec![
                    qitem(job(1), QueueState::BatchWorking { added: 0, total: 1 }),
                    qitem(job(2), QueueState::WaitingForYou { pending: 2, total: 2, can_resolve: true }),
                ]
            }));
        }
        {
            let trace = trace.clone();
            ops.on_lines = Box::new(move |_, j| {
                trace.lock().unwrap().push(format!("lines:{}", j.0.get()));
                if j == job(2) {
                    Ok(vec![
                        BatchLineView { index: 0, placed: false, progress: BatchLineProgress::NeedsResolution },
                        BatchLineView { index: 1, placed: false, progress: BatchLineProgress::NeedsResolution },
                    ])
                } else {
                    Ok(vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::Waiting }])
                }
            });
        }
        {
            let (trace, l1_release_rx) = (trace.clone(), l1_release_rx.clone());
            ops.on_lookup = Box::new(move |line, _| {
                trace.lock().unwrap().push(format!("lookup:{}", line.song));
                if line.song == "P0" {
                    let _ = l1_entered_tx.send(());
                    let _ = l1_release_rx.lock().unwrap().recv_timeout(PATIENCE);
                }
                Ok(Some(mbid(7)))
            });
        }
        {
            let trace = trace.clone();
            ops.on_resolve = Box::new(move |_, j, idx, _| { trace.lock().unwrap().push(format!("resolve:{}:{idx}", j.0.get())); Ok(()) });
        }
        {
            let trace = trace.clone();
            ops.on_begin = Box::new(move |_, _, _| { trace.lock().unwrap().push("begin:3".into()); Ok(job(3)) });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(20), Duration::from_millis(30), Duration::from_millis(300));
        worker.set_scope(Some(c), dir.clone());
        l1_entered_rx.recv_timeout(PATIENCE).expect("parked lookup 0 started first");
        // Submit list 3 WHILE lookup 0 is in flight; release lookup 0 -> list 3 Begin MUST run before lookup 1!
        worker.submit(c, dir.clone(), vec![want("A", "Al3", "S3", "")], false);
        l1_release_tx.send(()).unwrap();
        wait_until(|| trace.lock().unwrap().iter().any(|e| e == "lines:1"), "working list polled after parked lookups");
        done_all.store(true, Ordering::SeqCst);
        let t = trace.lock().unwrap().clone();
        let pos = |k: &str| t.iter().position(|e| e == k).unwrap_or_else(|| panic!("missing {k} in {t:?}"));
        assert!(pos("lines:2") < pos("lines:1"), "parked list 2 must be attended before working list 1: {t:?}");
        assert!(pos("lookup:P0") < pos("begin:3") && pos("begin:3") < pos("lookup:P1"), "new Begin must run between two lookups: {t:?}");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn eleventh_list_busy_refusal_removes_unsent_entry_and_surfaces_server_sentence() {
        let dir = temp_dir("busy11");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        let ten: Vec<Saved> = (1..=10).map(|n| Saved {
            request: n, submitting_session: 1, job: Some(job(n)), singles: false,
            lines: vec![BatchLine { artist: "A".into(), album: format!("Al{n}"), song: "S".into() }],
            resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
        }).collect();
        record_list(&file, &ten).unwrap();
        let mut ops = StubOps::base();
        ops.on_queue = Box::new(|_| Ok((1..=10).map(|n| qitem(job(n), QueueState::BatchQueued { total: 1 })).collect()));
        ops.on_begin = Box::new(|_, _, _| Err(RequestError::Refused(Refusal::Busy)));
        let ops = Arc::new(ops);
        let worker = BatchWorker::new(ops.clone(), Duration::from_millis(20), Duration::from_millis(30), Duration::from_millis(300));
        worker.set_scope(Some(c), dir.clone());
        worker.submit(c, dir.clone(), vec![want("A", "Eleventh", "S11", "")], false);
        wait_until(|| !ops.errors.lock().unwrap().is_empty(), "11th list refusal delivered");
        let errs = ops.errors.lock().unwrap();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].1.to_string(), "Requests are busy. Try again in a moment.");
        assert_eq!(read_list(&file).unwrap().len(), 10, "lists 1..10 untouched, 11th pruned");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unreachable_or_unconfirmed_begin_retries_same_request_id_across_restart_for_one_server_job() {
        let dir = temp_dir("b6-idem");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        let server_receipts = Arc::new(Mutex::new(HashMap::<u64, JobId>::new()));
        let attempts = Arc::new(AtomicU64::new(0));

        // First worker: Begin writes on server then reply is lost (Unconfirmed), then worker drops (app closed).
        let mut ops1 = StubOps::base();
        {
            let (server_receipts, attempts) = (server_receipts.clone(), attempts.clone());
            ops1.on_begin = Box::new(move |_, req, _| {
                attempts.fetch_add(1, Ordering::SeqCst);
                server_receipts.lock().unwrap().entry(req.get()).or_insert_with(|| job(77));
                Err(RequestError::Transport(TransportError::Unconfirmed))
            });
        }
        let w1 = BatchWorker::new(Arc::new(ops1), Duration::from_millis(500), Duration::from_millis(500), Duration::from_millis(1000));
        w1.set_scope(Some(c), dir.clone());
        w1.submit(c, dir.clone(), vec![want("Quillon Vane", "Glass Orchard", "S1", "")], false);
        wait_until(|| attempts.load(Ordering::SeqCst) >= 1, "first Begin attempted");
        drop(w1);
        let on_disk = read_list(&file).unwrap();
        assert_eq!(on_disk.len(), 1);
        assert_eq!(on_disk[0].job, None);
        let saved_req = on_disk[0].request;

        // Second worker (after restart): replays EXACT same request ID -> gets existing job 77 (1 job total).
        let mut ops2 = StubOps::base();
        {
            let server_receipts = server_receipts.clone();
            ops2.on_begin = Box::new(move |_, req, _| {
                let mut m = server_receipts.lock().unwrap();
                let next = job((m.len() as u64) + 1);
                Ok(*m.entry(req.get()).or_insert(next))
            });
        }
        ops2.on_queue = Box::new(|_| Ok(vec![qitem(job(77), QueueState::BatchQueued { total: 1 })]));
        let w2 = BatchWorker::new(Arc::new(ops2), Duration::from_millis(15), Duration::from_millis(30), Duration::from_millis(300));
        w2.set_scope(Some(c), dir.clone());
        wait_until(|| read_list(&file).is_ok_and(|l| l.len() == 1 && l[0].job == Some(job(77))), "replayed Begin confirmed");
        assert_eq!(server_receipts.lock().unwrap().len(), 1, "exact same request ID -> 1 server job");
        assert!(server_receipts.lock().unwrap().contains_key(&saved_req));
        drop(w2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn queue_failure_and_old_server_empty_queue_fall_back_to_serial_after_checks() {
        let dir = temp_dir("b4-fallback");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        record_list(&file, &[
            Saved { request: 1, submitting_session: 1, job: Some(job(1)), singles: false, lines: vec![BatchLine { artist: "A".into(), album: "B1".into(), song: "S1".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
            Saved { request: 2, submitting_session: 1, job: Some(job(2)), singles: false, lines: vec![BatchLine { artist: "A".into(), album: "B2".into(), song: "S2".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
        ]).unwrap();
        let afters = Arc::new(Mutex::new(Vec::<JobId>::new()));
        let mut ops = StubOps::base();
        ops.on_queue = Box::new(|_| Err(RequestError::Refused(Refusal::Malformed)));
        {
            let afters = afters.clone();
            ops.on_after = Box::new(move |_, j| { afters.lock().unwrap().push(j); Ok(Progress::Done(Completed::Batch)) });
        }
        let ops = Arc::new(ops);
        let worker = BatchWorker::new(ops.clone(), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists(), "both checked serially via after()");
        assert_eq!(*afters.lock().unwrap(), vec![job(1), job(2)]);
        assert_eq!(ops.max_in_flight.load(Ordering::SeqCst), 1, "never more than 1 call in flight");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sign_out_and_new_session_drops_old_entries_with_exact_b3_words_and_scope_fences_in_flight() {
        // 1 confirmed entry -> singular B3 words; 2 confirmed -> plural B3 words; 1 unconfirmed -> UNCONFIRMED_OLD.
        for (entries, expected) in [
            (vec![(Some(job(1)), 1u64)], SIGNED_OUT_ONE),
            (vec![(Some(job(1)), 1), (Some(job(2)), 1)], SIGNED_OUT_MANY),
            (vec![(None, 1)], UNCONFIRMED_OLD),
        ] {
            let dir = temp_dir("b3-signout");
            let new_c = ctx(1, 2);
            let file = path(&dir, new_c);
            let saved: Vec<Saved> = entries.into_iter().enumerate().map(|(i, (j, sess))| Saved {
                request: (i + 1) as u64, submitting_session: sess, job: j, singles: false,
                lines: vec![BatchLine { artist: "A".into(), album: "B".into(), song: "S".into() }],
                resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
            }).collect();
            record_list(&file, &saved).unwrap();
            let worker = BatchWorker::new(Arc::new(StubOps::base()), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
            worker.set_scope(Some(new_c), dir.clone());
            wait_until(|| !file.exists() && worker.view(new_c).notice == expected, "exact B3 notice shown");
            drop(worker);
            let _ = std::fs::remove_dir_all(dir);
        }

        // Scope switch A -> B while A's Begin is in flight: delivers nothing to B and leaves B's file untouched.
        let dir = temp_dir("b3-fence");
        let (a, b) = (ctx(1, 1), ctx(2, 1));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (rel_tx, rel_rx) = mpsc::channel();
        let rel_rx = Arc::new(Mutex::new(rel_rx));
        let mut ops = StubOps::base();
        {
            let rel_rx = rel_rx.clone();
            ops.on_begin = Box::new(move |_, _, _| {
                let _ = entered_tx.send(());
                let _ = rel_rx.lock().unwrap().recv_timeout(PATIENCE);
                Err(RequestError::Refused(Refusal::Busy))
            });
        }
        let ops = Arc::new(ops);
        let worker = BatchWorker::new(ops.clone(), Duration::from_millis(15), Duration::from_millis(30), Duration::from_millis(300));
        worker.set_scope(Some(a), dir.clone());
        worker.submit(a, dir.clone(), vec![want("A", "B", "S", "")], false);
        entered_rx.recv_timeout(PATIENCE).expect("A's Begin started");
        worker.set_scope(Some(b), dir.clone());
        rel_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(!path(&dir, b).exists(), "A's batch must never write to B's file");
        assert!(worker.view(b).notice.is_empty(), "A's notice must never leak to B");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn same_album_in_two_lists_merges_playlist_fills_into_real_fill_file() {
        let dir = temp_dir("fills");
        let c = ctx(1, 1);
        let album = BatchAlbum { offer: OfferName(mbid(101)), title: "Glass Orchard".into(), artist: "Quillon Vane".into() };
        let mut ops = StubOps::base();
        let next_j = Arc::new(AtomicU64::new(1));
        ops.on_begin = Box::new(move |_, _, _| Ok(job(next_j.fetch_add(1, Ordering::SeqCst))));
        ops.on_lines = Box::new(move |_, _| Ok(vec![BatchLineView { index: 0, placed: true, progress: BatchLineProgress::Done { album: album.clone() } }]));
        ops.on_after = Box::new(|_, _| Ok(Progress::Done(Completed::Batch)));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        worker.submit(c, dir.clone(), vec![want("Quillon Vane", "Glass Orchard", "Song One", "Playlist A")], false);
        worker.submit(c, dir.clone(), vec![want("Quillon Vane", "Glass Orchard", "Song Two", "Playlist B")], false);
        wait_until(|| !path(&dir, c).exists() && !worker.active(), "both lists exported fills and pruned");
        let raw = std::fs::read(super::super::fill::file(&dir, c)).unwrap();
        let saved_fills: Vec<crate::asked::Asked> = serde_json::from_slice(&raw).unwrap();
        assert_eq!(saved_fills.len(), 1, "merged onto one album note");
        let playlists: BTreeSet<&str> = saved_fills[0].fills.iter().map(|f| f.playlist.as_str()).collect();
        assert_eq!(playlists, BTreeSet::from(["Playlist A", "Playlist B"]));
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn view_follows_b7_priority_without_flipping_and_idle_makes_zero_calls() {
        let dir = temp_dir("b7-view");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        record_list(&file, &[
            Saved { request: 1, submitting_session: 1, job: Some(job(1)), singles: false, lines: vec![BatchLine { artist: "A".into(), album: "Al1".into(), song: "WorkingSong".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
            Saved { request: 2, submitting_session: 1, job: Some(job(2)), singles: false, lines: vec![BatchLine { artist: "A".into(), album: "Al2".into(), song: "ParkedSong".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
        ]).unwrap();
        let mode = Arc::new(AtomicU64::new(0)); // 0=working+parked, 1=parked only, 2=all done
        let queue_calls = Arc::new(AtomicU64::new(0));
        let seen_during_mode0 = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut ops = StubOps::base();
        {
            let (mode, queue_calls) = (mode.clone(), queue_calls.clone());
            ops.on_queue = Box::new(move |_| {
                queue_calls.fetch_add(1, Ordering::SeqCst);
                Ok(match mode.load(Ordering::SeqCst) {
                    0 => vec![qitem(job(1), QueueState::BatchWorking { added: 0, total: 1 }), qitem(job(2), QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true })],
                    1 => vec![qitem(job(2), QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true })],
                    _ => vec![],
                })
            });
        }
        ops.on_lines = Box::new(|_, _| Ok(vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::Waiting }]));
        let worker = Arc::new(BatchWorker::new(Arc::new(ops), Duration::from_millis(12), Duration::from_millis(20), Duration::from_millis(200)));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| worker.view(c).lines.first().map(|l| l.title.as_str()) == Some("WorkingSong"), "working wins over parked");
        // Several passes stay pinned to WorkingSong (never flips to ParkedSong).
        for _ in 0..8 {
            if let Some(t) = worker.view(c).lines.first().map(|l| l.title.clone()) { seen_during_mode0.lock().unwrap().push(t); }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(seen_during_mode0.lock().unwrap().iter().all(|t| t == "WorkingSong"), "must never flip to ParkedSong: {:?}", *seen_during_mode0.lock().unwrap());

        // Job 1 finishes -> ParkedSong takes over cleanly.
        mode.store(1, Ordering::SeqCst);
        wait_until(|| worker.view(c).lines.first().map(|l| l.title.as_str()) == Some("ParkedSong"), "parked takes over once working finishes");

        // All done -> worker goes idle and makes 0 further calls.
        mode.store(2, Ordering::SeqCst);
        wait_until(|| !file.exists() && !worker.active(), "pruned and idle");
        let calls_at_idle = queue_calls.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(queue_calls.load(Ordering::SeqCst), calls_at_idle, "zero calls once nothing is saved");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn f1_closed_line_not_allowed_records_settled_and_continues_other_owed_lists() {
        let dir = temp_dir("f1-notallowed");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        record_list(&file, &[
            Saved { request: 1, submitting_session: 1, job: Some(job(1)), singles: false, lines: vec![BatchLine { artist: "A".into(), album: "".into(), song: "Closed0".into() }, BatchLine { artist: "A".into(), album: "".into(), song: "Open1".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
            Saved { request: 2, submitting_session: 1, job: Some(job(2)), singles: false, lines: vec![BatchLine { artist: "B".into(), album: "".into(), song: "Parked2".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
            Saved { request: 3, submitting_session: 1, job: Some(job(3)), singles: false, lines: vec![BatchLine { artist: "C".into(), album: "Alb3".into(), song: "Done3".into() }], resolution: BTreeMap::new(), fills: vec![vec![crate::asked::Fill { playlist: "Pl3".into(), playlist_name: "Pl3".into(), title: "Done3".into(), artists: vec!["C".into()], seconds: 180, added: 1 }]], exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
        ]).unwrap();
        let resolved = Arc::new(Mutex::new(Vec::<(u64, u16)>::new()));
        let finished = Arc::new(AtomicBool::new(false));
        let mut ops = StubOps::base();
        {
            let finished = finished.clone();
            ops.on_queue = Box::new(move |_| Ok(if finished.load(Ordering::SeqCst) { vec![] } else {
                vec![
                    qitem(job(1), QueueState::WaitingForYou { pending: 2, total: 2, can_resolve: true }),
                    qitem(job(2), QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true }),
                ]
            }));
        }
        ops.on_lines = Box::new(|_, j| Ok(match j.0.get() {
            1 => vec![
                BatchLineView { index: 0, placed: false, progress: BatchLineProgress::NeedsResolution },
                BatchLineView { index: 1, placed: false, progress: BatchLineProgress::NeedsResolution },
            ],
            2 => vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::NeedsResolution }],
            _ => vec![BatchLineView { index: 0, placed: true, progress: BatchLineProgress::Done { album: BatchAlbum { offer: OfferName(mbid(303)), title: "Alb3".into(), artist: "C".into() } } }],
        }));
        {
            let (resolved, finished) = (resolved.clone(), finished.clone());
            ops.on_resolve = Box::new(move |_, j, idx, _| {
                if j == job(1) && idx == 0 { return Err(RequestError::Refused(Refusal::NotAllowed)); }
                resolved.lock().unwrap().push((j.0.get(), idx));
                if resolved.lock().unwrap().len() >= 2 { finished.store(true, Ordering::SeqCst); }
                Ok(())
            });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(15), Duration::from_millis(25), Duration::from_millis(250));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists(), "all 3 lists must finish despite NotAllowed on line 0");
        assert_eq!(*resolved.lock().unwrap(), vec![(1, 1), (2, 0)], "remaining line on list 1 and parked list 2 must both resolve");
        assert!(!worker.view(c).notice.contains("can't make that request"), "must never show NotAllowed sentence: {:?}", worker.view(c));
        assert!(super::super::fill::file(&dir, c).exists(), "list 3 playlist fill must still export");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn f1_mid_pass_error_backs_off_doubles_caps_resets_and_never_claims_working() {
        let dir = temp_dir("f1-backoff");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        record_list(&file, &[
            Saved { request: 1, submitting_session: 1, job: Some(job(1)), singles: false, lines: vec![BatchLine { artist: "A".into(), album: "B".into(), song: "S".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
        ]).unwrap();
        let times = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let mut ops = StubOps::base();
        ops.on_queue = Box::new(|_| Ok(vec![qitem(job(1), QueueState::BatchWorking { added: 0, total: 1 })]));
        {
            let times = times.clone();
            ops.on_lines = Box::new(move |_, _| {
                let mut t = times.lock().unwrap();
                t.push(Instant::now());
                // 1:6 cap ratio matching production 10s -> 20s -> 40s -> 60s -> 60s:
                // Attempts 1..=5 fail (25, 50, 100, 150[cap], 150[cap]); attempt 6 succeeds (resets);
                // attempt 7 fails (reset back to ~25ms); attempt 8+ succeed.
                if matches!(t.len(), 1..=5 | 7) {
                    Err(RequestError::Refused(Refusal::NotDealtWith))
                } else {
                    Ok(vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::Waiting }])
                }
            });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(12), Duration::from_millis(25), Duration::from_millis(150));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| times.lock().unwrap().len() >= 2, "first retry fired");
        // While retrying on error, active() must be false and view must NOT claim work is going on.
        assert!(!worker.active(), "must not claim active while retrying on error");
        assert!(!worker.view(c).notice.contains("working through"), "must not claim working while retrying: {:?}", worker.view(c));
        wait_until(|| times.lock().unwrap().len() >= 8, "coordinator must retry, cap, recover, reset backoff, and recover again");
        let ts = times.lock().unwrap().clone();
        let (g1, g2, g3, g4, g5, g_reset) = (
            ts[1].duration_since(ts[0]), ts[2].duration_since(ts[1]), ts[3].duration_since(ts[2]),
            ts[4].duration_since(ts[3]), ts[5].duration_since(ts[4]), ts[7].duration_since(ts[6]),
        );
        assert!(g1 >= Duration::from_millis(18), "first retry gap too short: {g1:?}");
        assert!(g2 >= Duration::from_millis(38), "second retry must double (~50ms): {g2:?}");
        assert!(g3 >= Duration::from_millis(80), "third retry must double (~100ms): {g3:?}");
        assert!(g4 >= Duration::from_millis(120), "fourth retry reaches cap (~150ms): {g4:?}");
        assert!(g5 >= Duration::from_millis(120) && g5 < g4 * 3, "fifth retry stays capped (does not keep doubling): g4={g4:?} g5={g5:?}");
        assert!(g_reset >= Duration::from_millis(18) && g_reset < g4, "clean pass must reset backoff below capped wait: g_reset={g_reset:?} g4={g4:?}");
        wait_until(|| worker.view(c).notice.contains("working through"), "recovered view replaces error");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn f1_deadline_survives_spurious_wake_and_stopped_same_scope_rearms() {
        let dir = temp_dir("f1-spurious");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        record_list(&file, &[
            Saved { request: 1, submitting_session: 1, job: Some(job(1)), singles: false, lines: vec![BatchLine { artist: "A".into(), album: "B".into(), song: "S".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
        ]).unwrap();
        let attempts = Arc::new(AtomicU64::new(0));
        let times = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let mut ops = StubOps::base();
        {
            let (attempts, times) = (attempts.clone(), times.clone());
            ops.on_queue = Box::new(move |_| {
                times.lock().unwrap().push(Instant::now());
                match attempts.fetch_add(1, Ordering::SeqCst) {
                    0 => Err(RequestError::Transport(TransportError::Stopped)), // Stopped with unchanged scope -> must re-arm!
                    1 => Ok(vec![qitem(job(1), QueueState::BatchWorking { added: 0, total: 1 })]),
                    _ => Ok(vec![]),
                }
            });
        }
        ops.on_lines = Box::new(|_, _| Err(RequestError::Refused(Refusal::Malformed)));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(12), Duration::from_millis(350), Duration::from_millis(700));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| attempts.load(Ordering::SeqCst) >= 1, "first attempt hit Stopped");
        // Fire 3 spurious condvar notifies well before the 350 ms deadline; must NOT lose the timer or fire early!
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(10));
            worker.shared.1.notify_one();
        }
        wait_until(|| !file.exists(), "re-armed timer must fire after deadline and finish");
        let ts = times.lock().unwrap().clone();
        assert!(ts.len() >= 3, "expected at least 3 queue attempts, got {}", ts.len());
        assert!(ts[1].duration_since(ts[0]) >= Duration::from_millis(280), "spurious wakes must not fire retry early: {:?}", ts[1].duration_since(ts[0]));
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn f2_unreadable_saved_file_plus_press_does_not_spin_or_touch_file() {
        let dir = temp_dir("f2-corrupt");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        let corrupt = b"{not valid json";
        std::fs::write(&file, corrupt).unwrap();
        let view_posts = Arc::new(AtomicU64::new(0));
        let mut ops = StubOps::base();
        {
            let view_posts = view_posts.clone();
            ops.on_view_cb = Box::new(move || { view_posts.fetch_add(1, Ordering::SeqCst); });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(60), Duration::from_millis(300));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| worker.view(c).notice == "Couldn't read this PC's saved batch.", "read error surfaced");
        // Press an import while the saved file is unreadable -> MUST NOT spin or flood on_view!
        worker.submit(c, dir.clone(), vec![want("Quillon Vane", "Glass Orchard", "S1", "")], false);
        std::thread::sleep(Duration::from_millis(180));
        let posts = view_posts.load(Ordering::SeqCst);
        assert!(posts <= 2, "must not spin or redraw per retry loop (saw {posts} view posts)");
        assert!(!worker.active(), "must not claim active while corrupt file blocks queued press");
        assert_eq!(std::fs::read(&file).unwrap(), corrupt, "must never delete or overwrite an unreadable file");
        // Once the corrupt file is cleared, the queued press is recovered automatically!
        std::fs::remove_file(&file).unwrap();
        wait_until(|| !worker.active() && !file.exists() && worker.view(c).notice != "Couldn't read this PC's saved batch.", "recovers queued press once file is readable again");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn f3_legacy_finished_or_unknown_file_prunes_silently_and_waits_when_unreachable() {
        let make_legacy = |file: &Path, sess: u64, j: u64| {
            let old = Saved {
                request: 55, submitting_session: sess, job: Some(job(j)), singles: false,
                lines: vec![BatchLine { artist: "A".into(), album: "B".into(), song: "S".into() }],
                resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
            };
            std::fs::write(file, serde_json::to_vec(&old).unwrap()).unwrap();
        };

        // (a) Same sign-in, server reports finished -> pruned with NO notice.
        let dir = temp_dir("f3-same-done");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        make_legacy(&file, 5, 10);
        let worker = BatchWorker::new(Arc::new(StubOps::base()), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && !worker.active(), "legacy finished pruned");
        assert!(worker.view(c).notice.is_empty(), "same-session finished legacy file must show NO notice, got {:?}", worker.view(c).notice);
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);

        // (b) Same sign-in, server reports JobNotFound (>24h old) -> pruned with NO notice.
        let dir = temp_dir("f3-same-gone");
        let file = path(&dir, c);
        make_legacy(&file, 5, 11);
        let mut ops = StubOps::base();
        ops.on_after = Box::new(|_, _| Err(RequestError::Refused(Refusal::JobNotFound)));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && !worker.active(), "legacy JobNotFound pruned");
        assert!(worker.view(c).notice.is_empty(), "JobNotFound must show NO notice, got {:?}", worker.view(c).notice);
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);

        // (c) Different sign-in, server Queue unreachable first then empty -> waits (does not guess), then prunes with NO notice & clears stale error!
        let dir = temp_dir("f3-old-done");
        let new_c = ctx(1, 6);
        let file = path(&dir, new_c);
        make_legacy(&file, 5, 12);
        let q_calls = Arc::new(AtomicU64::new(0));
        let mut ops = StubOps::base();
        {
            let q_calls = q_calls.clone();
            ops.on_queue = Box::new(move |_| {
                if q_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(RequestError::Transport(TransportError::Unreachable))
                } else {
                    Ok(vec![])
                }
            });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(25), Duration::from_millis(200));
        worker.set_scope(Some(new_c), dir.clone());
        // (Not active between passes either: the words go just after the file does.)
        wait_until(|| !file.exists() && !worker.active() && worker.view(new_c).notice.is_empty(), "legacy old-session finished pruned after server answered, with NO notice");
        assert!(q_calls.load(Ordering::SeqCst) >= 2, "must wait for successful server answer rather than guess");
        assert!(worker.view(new_c).notice.is_empty(), "old-session finished legacy file must show NO notice (and clear stale error), got {:?}", worker.view(new_c).notice);
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);

        // (d) Different sign-in, server Queue shows job STILL live -> pruned WITH exact B3 notice!
        let dir = temp_dir("f3-old-live");
        let file = path(&dir, new_c);
        make_legacy(&file, 5, 13);
        let mut ops = StubOps::base();
        ops.on_queue = Box::new(|_| Ok(vec![qitem(job(13), QueueState::BatchWorking { added: 0, total: 1 })]));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(new_c), dir.clone());
        wait_until(|| !file.exists() && worker.view(new_c).notice == SIGNED_OUT_ONE, "old-session STILL-LIVE legacy file must show exact B3 notice");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);

        // (e) Same sign-in, legacy file STILL running on server (Walk 4 mid-import update) -> carries on and shows finished notice!
        let dir = temp_dir("f3-same-live");
        let file = path(&dir, c);
        make_legacy(&file, 5, 14);
        let live = Arc::new(AtomicBool::new(true));
        let mut ops = StubOps::base();
        {
            let live = live.clone();
            ops.on_queue = Box::new(move |_| Ok(if live.load(Ordering::SeqCst) { vec![qitem(job(14), QueueState::BatchWorking { added: 0, total: 1 })] } else { vec![] }));
        }
        ops.on_lines = Box::new(|_, _| Ok(vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::Waiting }]));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| worker.view(c).notice.contains("working through"), "mid-import legacy resumes as live");
        live.store(false, Ordering::SeqCst);
        wait_until(|| !file.exists() && worker.view(c).notice == "The request batch has finished.", "mid-import legacy shows finished notice");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn f4_failing_begin_does_not_hold_up_parked_list_lookups() {
        let dir = temp_dir("f4-begin");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        record_list(&file, &[
            Saved { request: 1, submitting_session: 1, job: Some(job(1)), singles: false, lines: vec![BatchLine { artist: "A".into(), album: "".into(), song: "Parked0".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
            Saved { request: 2, submitting_session: 1, job: None, singles: false, lines: vec![BatchLine { artist: "B".into(), album: "Alb2".into(), song: "Unsent2".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
            Saved { request: 3, submitting_session: 1, job: Some(job(3)), singles: false, lines: vec![BatchLine { artist: "C".into(), album: "Alb3".into(), song: "Queued3".into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() },
        ]).unwrap();
        let resolved = Arc::new(AtomicBool::new(false));
        let mut ops = StubOps::base();
        ops.on_begin = Box::new(|_, _, _| Err(RequestError::Transport(TransportError::Unreachable)));
        ops.on_queue = Box::new(|_| Ok(vec![
            qitem(job(1), QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true }),
            qitem(job(3), QueueState::BatchQueued { total: 1 }),
        ]));
        ops.on_lines = Box::new(|_, _| Ok(vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::NeedsResolution }]));
        {
            let resolved = resolved.clone();
            ops.on_resolve = Box::new(move |_, j, idx, _| {
                if j == job(1) && idx == 0 { resolved.store(true, Ordering::SeqCst); }
                Ok(())
            });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(15), Duration::from_millis(40), Duration::from_millis(300));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| resolved.load(Ordering::SeqCst), "parked list 1 must still get its lookup while list 2 Begin fails");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn g1_job_not_found_shows_notice_for_current_format_and_stays_silent_for_legacy() {
        let c = ctx(1, 5);
        let entry = Saved {
            request: 88, submitting_session: 5, job: Some(job(88)), singles: false,
            lines: vec![BatchLine { artist: "A".into(), album: "B".into(), song: "S".into() }],
            resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
        };

        // (a) Current-format list file (JSON array) -> pruned WITH JobNotFound sentence.
        let dir = temp_dir("g1-current");
        let file = path(&dir, c);
        record_list(&file, &[entry]).unwrap();
        let mut ops = StubOps::base();
        ops.on_after = Box::new(|_, _| Err(RequestError::Refused(Refusal::JobNotFound)));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(120));
        worker.set_scope(Some(c), dir.clone());
        // The list leaves the file before the pass shows its notice, and `active` starts false.
        wait_until(|| !file.exists() && !worker.active() && !worker.view(c).notice.is_empty(), "current-format JobNotFound pruned");
        assert_eq!(worker.view(c).notice, Refusal::JobNotFound.app_sentence(), "current-format entry must show JobNotFound notice");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);

        // (b) Old single-object legacy file -> pruned SILENTLY with no notice.
        let dir = temp_dir("g1-legacy");
        let file = path(&dir, c);
        let old = Saved {
            request: 89, submitting_session: 5, job: Some(job(89)), singles: false,
            lines: vec![BatchLine { artist: "A".into(), album: "B".into(), song: "S".into() }],
            resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
        };
        std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
        let mut ops = StubOps::base();
        ops.on_after = Box::new(|_, _| Err(RequestError::Refused(Refusal::JobNotFound)));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(120));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && !worker.active(), "legacy JobNotFound pruned");
        assert!(worker.view(c).notice.is_empty(), "legacy entry must stay silent on JobNotFound, got {:?}", worker.view(c).notice);
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn g2_fetch_queue_non_compat_error_backs_off_shows_sentence_and_preserves_old_legacy() {
        // (a) Same session: NotDealtWith on Queue must back off with its own sentence, NOT fall through to after/working!
        let dir = temp_dir("g2-same");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        record_list(&file, &[Saved {
            request: 1, submitting_session: 1, job: Some(job(1)), singles: false,
            lines: vec![BatchLine { artist: "A".into(), album: "B".into(), song: "S".into() }],
            resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
        }]).unwrap();
        let q_calls = Arc::new(AtomicU64::new(0));
        let after_calls = Arc::new(AtomicU64::new(0));
        let mut ops = StubOps::base();
        {
            let q_calls = q_calls.clone();
            ops.on_queue = Box::new(move |_| {
                if q_calls.fetch_add(1, Ordering::SeqCst) < 2 {
                    Err(RequestError::Refused(Refusal::NotDealtWith))
                } else {
                    Ok(vec![qitem(job(1), QueueState::BatchQueued { total: 1 })])
                }
            });
        }
        {
            let after_calls = after_calls.clone();
            ops.on_after = Box::new(move |_, _| { after_calls.fetch_add(1, Ordering::SeqCst); Ok(Progress::Working) });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(15), Duration::from_millis(30), Duration::from_millis(180));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| q_calls.load(Ordering::SeqCst) >= 1 && worker.view(c).notice == Refusal::NotDealtWith.app_sentence(), "NotDealtWith sentence shown on Queue error");
        assert!(!worker.active(), "must not claim active during Queue error backoff");
        wait_until(|| q_calls.load(Ordering::SeqCst) >= 3 && worker.view(c).notice.is_empty(), "recovers cleanly and clears stale error");
        assert_eq!(after_calls.load(Ordering::SeqCst), 0, "NotDealtWith on Queue must not fall through to after()");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);

        // (b) Earlier session legacy entry: NotDealtWith on Queue must NOT prune it silently; once Queue answers live, show B3 notice!
        let dir = temp_dir("g2-old-legacy");
        let new_c = ctx(1, 6);
        let file = path(&dir, new_c);
        let old = Saved {
            request: 55, submitting_session: 5, job: Some(job(13)), singles: false,
            lines: vec![BatchLine { artist: "A".into(), album: "B".into(), song: "S".into() }],
            resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
        };
        std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
        let q_calls = Arc::new(AtomicU64::new(0));
        let mut ops = StubOps::base();
        {
            let q_calls = q_calls.clone();
            ops.on_queue = Box::new(move |_| {
                if q_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(RequestError::Refused(Refusal::NotDealtWith))
                } else {
                    Ok(vec![qitem(job(13), QueueState::BatchWorking { added: 0, total: 1 })])
                }
            });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(15), Duration::from_millis(25), Duration::from_millis(150));
        worker.set_scope(Some(new_c), dir.clone());
        wait_until(|| !file.exists() && worker.view(new_c).notice == SIGNED_OUT_ONE, "must wait through NotDealtWith and then show B3 notice for live legacy job");
        assert!(q_calls.load(Ordering::SeqCst) >= 2);
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn c77_line(song: &str) -> BatchLine { BatchLine { artist: "Wren Hollow".into(), album: format!("{song} Album"), song: song.into() } }
    fn c77_words(view: &View) -> Vec<String> { view.lines.iter().map(|l| format!("{}: {}", l.title, l.detail)).collect() }

    /// C77: a saved list written as today's app writes it (the old file shape) still loads.
    /// The server ended five lines as not found; the three this PC never got there read
    /// "Missed while this PC was away", the answered one keeps today's words, the Ready one
    /// (never confirmed) reads so since C83, and the finished list says to import the playlist again.
    #[test]
    fn c77_lines_missed_while_away_read_so_and_the_finished_list_says_import_again() {
        let dir = temp_dir("c77-missed");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        let lines: Vec<_> = ["S0", "S1", "S2", "S3", "S4"].into_iter().map(c77_line).collect();
        let old = serde_json::json!([{
            "request": 9100, "submitting_session": 5, "job": 21, "singles": false,
            "lines": lines,
            "resolution": { "1": "Started", "2": "Accepted", "3": { "Ready": { "release": null, "sends": 1 } } },
            "fills": [], "exported_fills": []
        }]);
        std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
        let mut ops = StubOps::base();
        ops.on_lines = Box::new(|_, _| Ok(vec![
            BatchLineView { index: 0, placed: false, progress: BatchLineProgress::NotFound },
            BatchLineView { index: 1, placed: false, progress: BatchLineProgress::NotFound },
            BatchLineView { index: 2, placed: false, progress: BatchLineProgress::NotFound },
            BatchLineView { index: 3, placed: false, progress: BatchLineProgress::NotFound },
            BatchLineView { index: 4, placed: true, progress: BatchLineProgress::Done { album: BatchAlbum { offer: OfferName(mbid(4)), title: "S4 Album".into(), artist: "Wren Hollow".into() } } },
        ]));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && !worker.view(c).lines.is_empty(), "finished list shown");
        let view = worker.view(c);
        assert_eq!(c77_words(&view), [
            "S0: Wren Hollow · Missed while this PC was away",
            "S1: Wren Hollow · Missed while this PC was away",
            "S2: Wren Hollow · Couldn't find a release",
            "S3: Wren Hollow · Look-up couldn't be confirmed",
            "S4: Wren Hollow · On the list",
        ]);
        assert_eq!(view.notice, "The request batch has finished.\nImport the playlist again to finish the albums that were missed or couldn't be confirmed.");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// C77: albums truly not found (this PC answered) keep today's words and no hint.
    #[test]
    fn c77_truly_not_found_keeps_todays_words_and_no_hint() {
        let dir = temp_dir("c77-notfound");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        let saved = vec![Saved {
            request: 9101, submitting_session: 5, job: Some(job(22)), singles: false,
            lines: vec![c77_line("S0")], resolution: BTreeMap::from([(0, Resolution::Accepted)]),
            fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
        }];
        record_list(&file, &saved).unwrap();
        let mut ops = StubOps::base();
        ops.on_lines = Box::new(|_, _| Ok(vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::NotFound }]));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && !worker.view(c).lines.is_empty(), "finished list shown");
        let view = worker.view(c);
        assert_eq!(c77_words(&view), ["S0: Wren Hollow · Couldn't find a release"]);
        assert_eq!(view.notice, "The request batch has finished.");
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// C77: a reply the server refused (NotAllowed: the line had already closed) is not
    /// kept as accepted, is never sent again, and the line reads as missed.
    #[test]
    fn c77_a_reply_refused_as_late_is_not_kept_as_accepted() {
        let dir = temp_dir("c77-late");
        let c = ctx(1, 5);
        let file = path(&dir, c);
        let saved = vec![Saved {
            request: 9102, submitting_session: 5, job: Some(job(23)), singles: false,
            lines: vec![c77_line("S0")], resolution: BTreeMap::new(),
            fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new(),
        }];
        record_list(&file, &saved).unwrap();
        let (closed, sends) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let after_refusal = Arc::new(Mutex::new(None::<bool>));
        let mut ops = StubOps::base();
        {
            let closed = closed.clone();
            ops.on_queue = Box::new(move |_| Ok(if closed.load(Ordering::SeqCst) { vec![] } else {
                vec![qitem(job(23), QueueState::WaitingForYou { pending: 1, total: 1, can_resolve: true })]
            }));
        }
        {
            let (closed, file, after_refusal) = (closed.clone(), file.clone(), after_refusal.clone());
            ops.on_lines = Box::new(move |_, _| {
                if closed.load(Ordering::SeqCst) {
                    let kept = read_list(&file).unwrap();
                    // C83: kept as 0.41.26 reads it (Accepted), with the note that it was missed.
                    after_refusal.lock().unwrap().get_or_insert(matches!(kept[0].resolution.get(&0), Some(Resolution::Accepted)) && !kept[0].note(0).missed);
                    return Ok(vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::NotFound }]);
                }
                Ok(vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::NeedsResolution }])
            });
        }
        {
            let (closed, sends) = (closed.clone(), sends.clone());
            ops.on_resolve = Box::new(move |_, _, _, _| {
                sends.fetch_add(1, Ordering::SeqCst);
                closed.store(true, Ordering::SeqCst);
                Err(RequestError::Refused(Refusal::NotAllowed))
            });
        }
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(10), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        wait_until(|| !file.exists() && !worker.view(c).lines.is_empty() && worker.view(c).notice.contains("has finished"), "finished list shown");
        assert_eq!(*after_refusal.lock().unwrap(), Some(false), "a refused reply must not be kept as plainly accepted");
        assert_eq!(sends.load(Ordering::SeqCst), 1, "a refused reply is never sent again");
        let view = worker.view(c);
        assert_eq!(c77_words(&view), ["S0: Wren Hollow · Missed while this PC was away"]);
        assert!(view.notice.ends_with("\nImport the playlist again to finish the albums that were missed."), "{:?}", view.notice);
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// C79: the view names the list it shows (working, finished, or kept beside an
    /// error), so the page can leave just that list out of "In progress".
    #[test]
    fn c79_the_view_names_the_list_it_shows_and_the_page_shows_each_list_once() {
        use nexus_core::nexus::requests::project_queue_shown;
        let dir = temp_dir("c79-shown");
        let c = ctx(1, 1);
        let file = path(&dir, c);
        let saved = |n: u64, song: &str| Saved { request: n, submitting_session: 1, job: Some(job(n)), singles: false, lines: vec![BatchLine { artist: "Wren Hollow".into(), album: format!("Meadow Lark {n}"), song: song.into() }], resolution: BTreeMap::new(), fills: Vec::new(), exported_fills: BTreeSet::new(), legacy: false, stopped_at: None, notes: BTreeMap::new() };
        record_list(&file, &[saved(1, "Field Song 1"), saved(2, "Field Song 2")]).unwrap();
        // 0: list 1 working, list 2 queued; 1: server unreachable; 2: list 1 done, list 2 queued;
        // 3: list 2 working; 4: both done.
        let mode = Arc::new(AtomicU64::new(0));
        let queue = |m: u64| -> Vec<QueuedItem> { match m {
            0 | 1 => vec![qitem(job(1), QueueState::BatchWorking { added: 0, total: 1 }), qitem(job(2), QueueState::BatchQueued { total: 1 })],
            2 => vec![qitem(job(2), QueueState::BatchQueued { total: 1 })],
            3 => vec![qitem(job(2), QueueState::BatchWorking { added: 0, total: 1 })],
            _ => vec![],
        } };
        let mut ops = StubOps::base();
        {
            let mode = mode.clone();
            ops.on_queue = Box::new(move |_| match mode.load(Ordering::SeqCst) {
                1 => Err(RequestError::Transport(TransportError::Unreachable)),
                m => Ok(queue(m)),
            });
        }
        ops.on_lines = Box::new(|_, _| Ok(vec![BatchLineView { index: 0, placed: false, progress: BatchLineProgress::Waiting }]));
        let worker = BatchWorker::new(Arc::new(ops), Duration::from_millis(12), Duration::from_millis(20), Duration::from_millis(200));
        worker.set_scope(Some(c), dir.clone());
        let title = |v: &View| v.lines.first().map(|l| l.title.clone()).unwrap_or_default();
        let rows = |m: u64, v: &View| { let p = project_queue_shown(&queue(m), v.job); (p.in_progress.into_iter().map(|r| r.detail).collect::<Vec<_>>(), p.sidebar) };

        wait_until(|| title(&worker.view(c)) == "Field Song 1", "list 1 in the block");
        let v = worker.view(c);
        assert_eq!(v.job, Some(job(1)), "the working view names list 1: {v:?}");
        assert_eq!(rows(0, &v), (vec!["Queued · 1 to add".to_owned()], "Requests (2)".to_owned()), "list 2 stays a row; both count");

        mode.store(1, Ordering::SeqCst);
        wait_until(|| worker.view(c).notice == APP_UNAVAILABLE, "unreachable notice");
        let v = worker.view(c);
        assert_eq!((title(&v), v.job), ("Field Song 1".into(), Some(job(1))), "the lines kept beside the error still name list 1");

        mode.store(2, Ordering::SeqCst);
        wait_until(|| worker.view(c).notice == "The request batch has finished.", "list 1 finished");
        let v = worker.view(c);
        assert_eq!((title(&v), v.job), ("Field Song 1".into(), Some(job(1))), "the finished view names list 1");
        assert_eq!(rows(2, &v).0, ["Queued · 1 to add"]);

        mode.store(3, Ordering::SeqCst);
        wait_until(|| title(&worker.view(c)) == "Field Song 2", "list 2 in the block");
        let v = worker.view(c);
        assert_eq!(v.job, Some(job(2)));
        assert_eq!(rows(3, &v), (Vec::<String>::new(), "Requests (1)".to_owned()), "shown once, still counted");

        mode.store(4, Ordering::SeqCst);
        wait_until(|| !file.exists() && !worker.active(), "both finished");
        assert_eq!(worker.view(c).job, Some(job(2)));
        drop(worker);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// C83's tests, in a file of their own (`include!` keeps them inside this module's helpers).
    mod c83 {
        use super::*;
        include!("batch_c83_tests.rs");
    }

    /// C83b's tests (12 Dec), beside C83's, whose helpers they use.
    mod c83b {
        use super::*;
        include!("batch_c83b_tests.rs");
    }
    /// C85: follow-ups from the read of C83b, with the same helpers.
    mod c85 {
        use super::*;
        include!("batch_c85_tests.rs");
    }
    /// C88: findings of the 12 Dec day read, with the same helpers.
    mod c88 {
        use super::*;
        include!("batch_c88_tests.rs");
    }
    mod c90 {
        use super::*;
        include!("batch_c90_tests.rs");
    }
    mod c91 {
        use super::*;
        include!("batch_c91_tests.rs");
    }
    #[test]
    fn c95_a_missed_import_read_does_not_hide_a_separate_requests_outage() {
        use crate::ui;
        use slint::ComponentHandle;
        let _events = crate::controller::test_loop::take();
        let win = ui::MainWindow::new().unwrap();
        win.window().set_size(slint::LogicalSize::new(820.0, 560.0));
        win.show().unwrap();
        let app = win.global::<ui::App>();
        app.set_signed_in(true);
        app.set_page(ui::Page::Search);
        app.set_route("requests".into());
        let page = win.global::<ui::View>();
        let shot = || win.window().take_snapshot().unwrap().as_bytes().to_vec();
        let healthy = shot();
        View { notice: APP_UNAVAILABLE.into(), ..View::default() }.show(&page, false);
        let retry = shot();
        assert!(retry != healthy);
        assert_eq!(page.get_server_batch_notice(), "Couldn't update this import. Nexus Music will retry.");
        page.set_empty(APP_UNAVAILABLE.into());
        let outage = shot();
        assert!(outage != retry, "show the page outage beside the retry");
        page.set_queue_error(APP_UNAVAILABLE.into());
        assert!(shot() == outage, "only one outage sentence");
        page.set_empty("".into());
        assert!(shot() != retry, "the queue alone can report the outage");
        page.set_queue_error("".into());
        assert!(shot() == retry);
    }

    #[test]
    fn c95_a_retry_is_about_this_import_and_keeps_its_rows_and_the_other_result() {
        use slint::{ComponentHandle, Model};
        let _events = crate::controller::test_loop::take();
        let win = crate::ui::MainWindow::new().unwrap();
        let page = win.global::<crate::ui::View>();
        let mut v = View {
            notice: format!("{APP_UNAVAILABLE}\n{APP_BATCH_ANOTHER_FINISHED}"),
            lines: vec![Line { title: "River".into(), detail: "Waiting".into(), long_result: false }],
            ..Default::default()
        };
        v.show(&page, false);
        assert_eq!(page.get_server_batch_notice().as_str(), format!("Couldn't update this import. Nexus Music will retry.\n{APP_BATCH_ANOTHER_FINISHED}"));
        assert_eq!(page.get_server_batch_lead(), page.get_server_batch_notice().lines().next().unwrap());
        assert_eq!(page.get_server_batch_lines().row_count(), 1);
        v.notice = Completed::Batch.sentence().into();
        v.show(&page, false);
        assert_eq!(page.get_server_batch_notice().as_str(), Completed::Batch.sentence());
    }

    mod c94 {
        use super::*;
        include!("batch_c94_tests.rs");
    }
}
