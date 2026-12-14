//! How long each step of a request took, and of each group of an import: one plain line a
//! step in the server's own log, beside the few it already writes.
//!
//! A line names the step, its milliseconds and how it went, all from the fixed words below,
//! and counts requests from 1 at each start. It never says what was asked for or by whom:
//! no title, artist, search, address, account or release, and no number Lidarr knows one by.

use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::Method;
use nexus_core::bulk::PreparedStage;
use nexus_core::nexus::requests::{Change, Refusal};

use super::lock;

/// Where the lines go: the server's log, or a test's list.
pub(super) type Say = Arc<dyn Fn(&str) + Send + Sync>;

/// The server's log is what it prints. A line that can't be written is let go: a request is
/// never stopped by its own timing.
pub(super) fn log() -> Say {
    Arc::new(|line| drop(writeln!(std::io::stdout().lock(), "{line}")))
}

/// A wait for a turn, or for a place at Lidarr, shorter than this wasn't one.
pub(super) const WAITED: Duration = Duration::from_millis(50);
/// A long wait for Lidarr to finish with an artist is said this often, not once a look.
const IDLE_SAID_EVERY: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Went {
    Ok,
    /// Lidarr answered, with this status.
    Answered(u16),
    OutOfTime,
    NoAnswer,
    /// The server's own check before a change said no: nothing was sent.
    NotSent,
}

impl std::fmt::Display for Went {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Went::Ok => write!(f, "ok"),
            Went::Answered(status) => write!(f, "answered {status}"),
            Went::OutOfTime => write!(f, "out of time"),
            Went::NoAnswer => write!(f, "no answer"),
            Went::NotSent => write!(f, "not sent"),
        }
    }
}

/// How a request left the server's hands this time.
pub(super) enum Ended {
    Done,
    Failed(Refusal),
    /// Lidarr was away: it waits in line again.
    BackInLine,
    /// An import waits for its device's answers.
    ForItsDevice,
    /// An import is still at the same artist: it waits in line again.
    ForAnImport,
    /// An earlier request's "new releases" setting for the artist is still to be put back: it
    /// waits in line again.
    ForItsSetting,
}

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ended::Done => write!(f, "done"),
            // The wire's own code for it, such as `lidarr_unavailable`.
            Ended::Failed(reason) => write!(f, "failed {}", serde_json::to_value(reason).ok()
                .and_then(|code| code.as_str().map(str::to_owned)).unwrap_or_default()),
            Ended::BackInLine => write!(f, "back in line"),
            Ended::ForItsDevice => write!(f, "waits for its device"),
            Ended::ForAnImport => write!(f, "waits for an import"),
            Ended::ForItsSetting => write!(f, "waits for the artist's setting"),
        }
    }
}

pub(super) fn kind(change: &Change) -> &'static str {
    match change {
        Change::Request { .. } => "request",
        Change::AddArtist { .. } => "artist",
        Change::AddWanting { .. } | Change::Want { .. } => "releases",
        Change::ListSingles { .. } => "singles",
        Change::Cancel { .. } => "removal",
        Change::Batch { .. } => "import",
    }
}

/// The step a call to Lidarr is, from its method and the fixed part of its path. A path's
/// own number, and everything after it or a `?`, is never looked at further than this.
fn step(method: &Method, path: &str) -> &'static str {
    let path = path.split('?').next().unwrap_or_default().trim_matches('/');
    let mut parts = path.split('/');
    let (first, second) = (parts.next().unwrap_or_default(), parts.next());
    match (method.as_str(), first, second) {
        ("GET", "artist", None) => "read artists",
        ("GET", "artist", Some("lookup")) => "look up",
        ("GET", "artist", Some(_)) => "read artist",
        ("POST", "artist", _) => "add artist",
        ("PUT", "artist", _) => "change artist",
        ("GET", "album", None) => "read albums",
        ("GET", "album", Some("lookup")) => "look up",
        ("GET", "album", Some(_)) => "read album",
        ("POST", "album", _) => "add album",
        ("PUT", "album", _) => "mark albums",
        ("GET", "rootfolder", _) => "read folder",
        ("GET", "metadataprofile", _) => "read profiles",
        ("POST", "metadataprofile", _) => "add profile",
        ("GET", "wanted", _) => "read missing",
        ("GET", "queue", _) => "read downloads",
        ("GET", "system", _) => "check",
        ("GET", "command", _) => LOOK,
        ("POST", "command", _) => "start search",
        _ => "other call",
    }
}

const LOOK: &str = "look whether busy";

/// Waits and looks in a row, said as the one wait they are.
struct Idle {
    since: Instant,
    until: Instant,
    looks: u32,
    went: Went,
}

struct Stage {
    name: String,
    since: Instant,
    failed: u32,
}

#[derive(Default)]
struct State {
    stage: Option<Stage>,
    idle: Option<Idle>,
    /// Spent on the server's own records, all together.
    records: Duration,
}

/// One request, or one import, while a worker has it.
pub(super) struct Steps {
    kind: &'static str,
    number: u64,
    /// When it was asked for, and since when it has waited in line this time; not known for
    /// one asked for before the server last started.
    asked: Option<(Instant, Instant)>,
    began: Instant,
    say: Say,
    state: Mutex<State>,
}

impl Steps {
    pub(super) fn new(kind: &'static str, number: u64, asked: Option<(Instant, Instant)>, say: Say) -> Self {
        Self { kind, number, asked, began: Instant::now(), say, state: Mutex::default() }
    }

    fn line(&self, state: &State, step: &str, took: Duration, went: &dyn std::fmt::Display) {
        let stage = state.stage.as_ref().map(|stage| format!("{}, ", stage.name)).unwrap_or_default();
        (self.say)(&format!("Requests: {} {}, {stage}{step}, {} ms, {went}", self.kind, self.number, took.as_millis()));
    }

    /// Says the wait that has just ended, if there was one.
    fn idled(&self, state: &mut State) {
        let Some(idle) = state.idle.take() else { return };
        let took = idle.until - idle.since;
        match idle.looks {
            0 => self.line(state, "wait", took, &idle.went),
            1 => self.line(state, "wait until idle", took, &format!("{}, 1 look", idle.went)),
            looks => self.line(state, "wait until idle", took, &format!("{}, {looks} looks", idle.went)),
        }
    }

    fn idle(&self, since: Instant, look: Option<Went>) {
        let mut state = lock(&self.state);
        let idle = state.idle.get_or_insert(Idle { since, until: since, looks: 0, went: Went::Ok });
        idle.until = Instant::now();
        if let Some(went) = look {
            idle.looks += 1;
            idle.went = went;
        }
        if idle.until - idle.since >= IDLE_SAID_EVERY {
            self.idled(&mut state);
        }
        if look.is_some_and(|went| went != Went::Ok) && let Some(stage) = &mut state.stage {
            stage.failed += 1;
        }
    }

    /// A call to Lidarr, as it ended.
    pub(super) fn call(&self, method: &Method, path: &str, since: Instant, went: Went) {
        let step = step(method, path);
        if step == LOOK {
            return self.idle(since, Some(went));
        }
        let took = since.elapsed();
        let mut state = lock(&self.state);
        self.idled(&mut state);
        self.line(&state, step, took, &went);
        if went != Went::Ok && let Some(stage) = &mut state.stage {
            stage.failed += 1;
        }
    }

    pub(super) fn paused(&self, since: Instant) {
        self.idle(since, None);
    }

    /// A wait for someone else to finish. Not said if there was none.
    pub(super) fn waited(&self, what: &'static str, since: Instant) {
        let took = since.elapsed();
        if took < WAITED {
            return;
        }
        let mut state = lock(&self.state);
        self.idled(&mut state);
        self.line(&state, what, took, &Went::Ok);
    }

    /// Something as a whole, its parts said before it.
    pub(super) fn whole(&self, what: &str, took: Duration, went: &dyn std::fmt::Display) {
        let mut state = lock(&self.state);
        self.idled(&mut state);
        self.line(&state, what, took, went);
    }

    pub(super) fn records(&self, since: Instant) {
        lock(&self.state).records += since.elapsed();
    }

    /// Its number and when it was asked for, if that is known.
    pub(super) fn asked(&self) -> Option<(u64, Instant)> {
        self.asked.map(|(asked, _)| (self.number, asked))
    }

    pub(super) fn in_line(&self) {
        if let Some((_, since)) = self.asked {
            self.line(&lock(&self.state), "in line", self.began - since, &Went::Ok);
        }
    }

    /// An import moves on: the group it leaves is said as a whole.
    pub(super) fn stage(&self, stage: Option<PreparedStage>) {
        let name = stage.map(|stage| match stage {
            PreparedStage::Asking { group, of } => format!("group {group} of {of}"),
            PreparedStage::Watching { group, of } => format!("group {group} of {of} watched"),
            PreparedStage::Settling => "settling".to_owned(),
        });
        self.named_stage(name);
    }

    pub(super) fn looking_up(&self) {
        self.named_stage(Some("look-ups".to_owned()));
    }

    fn named_stage(&self, name: Option<String>) {
        let mut state = lock(&self.state);
        if state.stage.as_ref().map(|stage| &stage.name) == name.as_ref() {
            return;
        }
        self.idled(&mut state);
        if let Some(stage) = &state.stage {
            let (took, failed) = (stage.since.elapsed(), stage.failed);
            let went: &dyn std::fmt::Display = if failed == 0 { &Went::Ok } else { &format!("{failed} not ok") };
            self.line(&state, "all of it", took, went);
        }
        state.stage = name.map(|name| Stage { name, since: Instant::now(), failed: 0 });
    }

    pub(super) fn ended(&self, ended: Ended) {
        self.named_stage(None);
        let mut state = lock(&self.state);
        self.idled(&mut state);
        self.line(&state, "own records", state.records, &Went::Ok);
        let since = self.asked.map_or(self.began, |(asked, _)| asked);
        self.line(&state, "from asking to here", since.elapsed(), &ended);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_is_named_from_the_fixed_part_of_its_path_alone() {
        for (method, path, name) in [
            (Method::GET, "artist", "read artists"),
            (Method::GET, "artist/41", "read artist"),
            (Method::GET, "artist/lookup?term=Quillon%20Vane", "look up"),
            (Method::GET, "album?artistId=41", "read albums"),
            (Method::GET, "album/97", "read album"),
            (Method::GET, "album/lookup?term=Glass%20Orchard", "look up"),
            (Method::PUT, "album/monitor", "mark albums"),
            (Method::POST, "command", "start search"),
            (Method::GET, "wanted/missing?includeArtist=true&page=1&pageSize=500", "read missing"),
            (Method::GET, "Glass%20Orchard/97", "other call"),
            (Method::DELETE, "artist/41", "other call"),
        ] {
            assert_eq!(step(&method, path), name, "{method} {path}");
        }
    }

    fn said() -> (Say, Arc<Mutex<Vec<String>>>) {
        let lines: Arc<Mutex<Vec<String>>> = Arc::default();
        let kept = lines.clone();
        (Arc::new(move |line: &str| lock(&kept).push(line.to_owned())), lines)
    }

    #[test]
    fn waits_and_looks_in_a_row_are_one_line_and_a_group_is_said_whole() {
        let (say, lines) = said();
        let steps = Steps::new("import", 3, None, say);
        steps.in_line();
        steps.stage(Some(PreparedStage::Asking { group: 1, of: 2 }));
        steps.call(&Method::POST, "artist", Instant::now(), Went::Answered(503));
        steps.stage(Some(PreparedStage::Asking { group: 2, of: 2 }));
        steps.stage(Some(PreparedStage::Settling));
        for _ in 0..3 {
            steps.call(&Method::GET, "command", Instant::now(), Went::Ok);
            steps.paused(Instant::now());
        }
        steps.waited("wait for turn", Instant::now());
        steps.ended(Ended::Failed(Refusal::LidarrUnavailable));
        let shape: Vec<_> = lock(&lines).iter().map(|line| {
            let parts: Vec<_> = line.split(", ").map(|part| if part.ends_with(" ms") { "N ms" } else { part }).collect();
            parts.join(", ")
        }).collect();
        assert_eq!(shape, [
            "Requests: import 3, group 1 of 2, add artist, N ms, answered 503",
            "Requests: import 3, group 1 of 2, all of it, N ms, 1 not ok",
            "Requests: import 3, group 2 of 2, all of it, N ms, ok",
            "Requests: import 3, settling, wait until idle, N ms, ok, 3 looks",
            "Requests: import 3, settling, all of it, N ms, ok",
            "Requests: import 3, own records, N ms, ok",
            "Requests: import 3, from asking to here, N ms, failed lidarr_unavailable",
        ]);
    }

    #[test]
    fn a_wait_that_goes_on_is_said_before_it_ends() {
        let (say, lines) = said();
        let steps = Steps::new("request", 1, None, say);
        steps.paused(Instant::now().checked_sub(IDLE_SAID_EVERY).unwrap());
        assert_eq!(lock(&lines).len(), 1);
    }
}
