//! One spawn gate and live-process list shared by all three helper processes of the Nexus
//! server's component (`--nexus-call`, `--nexus-probe`, `--nexus-live-resolve`).
//!
//! Why one gate: on Windows and Wine, `Command::spawn` creates the child's first thread
//! suspended and resumes it in a second step, and Rust's std serializes spawns behind its own
//! process lock. Checking `active()` before `spawn()` alone leaves a window where a start
//! begins or finishes after `quitting()`, or while `shutdown()` is running, leaving an orphan
//! helper process behind after the app exits.
//!
//! - `start` acquires the spawn slot, checks `!closed && wanted()`, spawns, extracts caller
//!   pipes, and puts the child in `running` **before** releasing the slot.
//! - `quitting()` (`close`) only marks the gate closed and wakes queued spawners; it never
//!   waits on an in-flight spawn or reaps children on the window's thread.
//! - `shutdown()` marks the gate closed, waits at most [`SPAWN_WAIT`] (2 s) for any single
//!   in-flight spawn to finish registering, then kills and reaps every helper in `running`
//!   within [`REAP`] (2 s). With no spawn in flight (ordinary quit), the wait is 0 ms.
//! - Never uses a Windows job object: that would also terminate the update installer launched
//!   by the app.

use std::io;
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use super::note;

/// The most `shutdown()` waits for an in-flight `Command::spawn` to finish registering.
pub(super) const SPAWN_WAIT: Duration = Duration::from_secs(2);
/// The most killed helpers are waited on for reaping before letting go.
const REAP: Duration = Duration::from_secs(2);

/// The app's one shared helper gate and live list.
pub(super) static HELPERS: Helpers = Helpers::new();

/// Why a helper process was not started.
#[derive(Debug)]
pub(super) enum StartError {
    /// The app is quitting/shut down, or the caller's `wanted()` check returned false.
    Stopped,
    /// `Command::spawn` failed, or required stdio pipes were missing.
    Spawn(io::Error),
}

struct Gate {
    /// One thread holds the spawn slot (checking `wanted()`, calling `spawn()`, and registering).
    spawning: bool,
    /// Set by `quitting()` and `shutdown()`: no new helper may start.
    closed: bool,
    /// Set by `shutdown()` once it has drained `running`: a late spawn that finished past
    /// [`SPAWN_WAIT`] cleans up its own child immediately.
    drained: bool,
}

pub(super) struct Helpers {
    gate: Mutex<Gate>,
    changed: Condvar,
    running: Mutex<Vec<(u64, Child)>>,
    next_id: AtomicU64,
}

struct SpawnGuard<'a>(&'a Helpers);

impl Drop for SpawnGuard<'_> {
    fn drop(&mut self) {
        let mut gate = self.0.gate.lock().unwrap_or_else(|p| p.into_inner());
        gate.spawning = false;
        self.0.changed.notify_all();
    }
}

impl Helpers {
    pub(super) const fn new() -> Self {
        Self {
            gate: Mutex::new(Gate { spawning: false, closed: false, drained: false }),
            changed: Condvar::new(),
            running: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(0),
        }
    }

    /// Marks the gate closed and wakes any thread waiting to spawn. Never waits for an in-flight
    /// spawn and never reaps children, so the window's thread (`quitting()`) returns at once.
    pub(super) fn close(&self) {
        let mut gate = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        gate.closed = true;
        self.changed.notify_all();
    }

    /// Closes the gate, waits at most [`SPAWN_WAIT`] for any in-flight start to finish and
    /// register its child, then kills and reaps every helper in `running`.
    pub(super) fn shutdown(&self) {
        self.shutdown_within(SPAWN_WAIT);
    }

    fn shutdown_within(&self, wait: Duration) {
        let deadline = Instant::now() + wait;
        let mut children = {
            let mut gate = self.gate.lock().unwrap_or_else(|p| p.into_inner());
            gate.closed = true;
            self.changed.notify_all();
            while gate.spawning {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                let (next, timed_out) = self.changed.wait_timeout(gate, left).unwrap_or_else(|p| p.into_inner());
                gate = next;
                if timed_out.timed_out() {
                    break;
                }
            }
            gate.drained = true;
            std::mem::take(&mut *self.running.lock().unwrap_or_else(|p| p.into_inner()))
        };
        if children.is_empty() {
            return;
        }
        // Issue OS termination to every helper immediately, then reap all within one REAP budget.
        for (_, child) in &mut children {
            let _ = child.kill();
        }
        let began = Instant::now();
        while !children.is_empty() && began.elapsed() < REAP {
            children.retain_mut(|(id, child)| {
                if matches!(child.try_wait(), Ok(None)) {
                    true
                } else {
                    note(format_args!("helper {id} shutdown {}", child.id()));
                    false
                }
            });
            if !children.is_empty() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        for (id, child) in children {
            note(format_args!("helper {id} shutdown-unreaped {}", child.id()));
        }
    }

    /// Acquires the single spawn slot, checks `!closed` and `wanted()` (after any wait for the
    /// slot, so a retired ask never spawns), runs `spawn()`, extracts pipes via `take`, and puts
    /// the child into `running` before releasing the slot.
    pub(super) fn start<T>(
        &self,
        wanted: impl Fn() -> bool,
        spawn: impl FnOnce() -> io::Result<Child>,
        take: impl FnOnce(&mut Child) -> Option<T>,
    ) -> Result<(u64, u32, T), StartError> {
        let mut gate = self.gate.lock().unwrap_or_else(|p| p.into_inner());
        while gate.spawning && !gate.closed {
            gate = self.changed.wait(gate).unwrap_or_else(|p| p.into_inner());
        }
        if gate.closed {
            return Err(StartError::Stopped);
        }
        gate.spawning = true;
        drop(gate);
        let guard = SpawnGuard(self);

        if !wanted() {
            return Err(StartError::Stopped);
        }
        let mut child = spawn().map_err(StartError::Spawn)?;
        let pid = child.id();
        let Some(taken) = take(&mut child) else {
            end(&mut child);
            return Err(StartError::Spawn(io::Error::new(io::ErrorKind::BrokenPipe, "missing helper stdio")));
        };
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);

        enum Disposition {
            Live,
            ClosedForShutdown,
            AlreadyDrained(Child),
        }
        let disposition = {
            let mut gate = self.gate.lock().unwrap_or_else(|p| p.into_inner());
            let disp = if gate.drained {
                Disposition::AlreadyDrained(child)
            } else {
                self.running.lock().unwrap_or_else(|p| p.into_inner()).push((id, child));
                if gate.closed {
                    Disposition::ClosedForShutdown
                } else {
                    Disposition::Live
                }
            };
            gate.spawning = false;
            self.changed.notify_all();
            disp
        };
        std::mem::forget(guard);

        match disposition {
            Disposition::AlreadyDrained(mut child) => {
                end(&mut child);
                note(format_args!("helper {id} late-shutdown {pid}"));
                Err(StartError::Stopped)
            }
            Disposition::ClosedForShutdown => {
                // `child` is registered in `running` for `shutdown()` to kill and reap before
                // process exit; dropping `taken` closes pipes right away.
                drop(taken);
                Err(StartError::Stopped)
            }
            Disposition::Live => {
                if !wanted() {
                    self.kill(id);
                    return Err(StartError::Stopped);
                }
                Ok((id, pid, taken))
            }
        }
    }

    /// Polls `id` without blocking. `None`: already removed (e.g. killed by `shutdown()`).
    /// Removes the child once it has exited or failed to poll.
    pub(super) fn try_wait(&self, id: u64) -> Option<io::Result<Option<ExitStatus>>> {
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        let at = running.iter().position(|(n, _)| *n == id)?;
        match running[at].1.try_wait() {
            Ok(Some(status)) => {
                running.remove(at);
                Some(Ok(Some(status)))
            }
            Ok(None) => Some(Ok(None)),
            Err(error) => {
                let (_, mut child) = running.remove(at);
                let _ = child.kill();
                drop(running);
                reap(&mut child);
                Some(Err(error))
            }
        }
    }

    /// Kills and reaps `id` if it is still in `running`.
    pub(super) fn kill(&self, id: u64) -> bool {
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        let Some(at) = running.iter().position(|(n, _)| *n == id) else { return false };
        let (_, mut child) = running.remove(at);
        // Issue the kill syscall before releasing `running` so `shutdown()` can never observe
        // an empty list before this child has been terminated.
        let _ = child.kill();
        drop(running);
        reap(&mut child);
        true
    }

    #[cfg(test)]
    pub(super) fn running_count(&self) -> usize {
        self.running.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

pub(super) fn quitting() {
    HELPERS.close();
}

pub(super) fn shutdown() {
    HELPERS.shutdown();
}

fn end(child: &mut Child) {
    let _ = child.kill();
    reap(child);
}

fn reap(child: &mut Child) {
    let began = Instant::now();
    while began.elapsed() < REAP {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::process::{ChildStdout, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::{Arc, mpsc};

    const SLEEP_VAR: &str = "NEXUS_TEST_HELPERS_SLEEP";

    fn maybe_sleep_child() -> bool {
        if std::env::var_os(SLEEP_VAR).is_some() {
            let _out = std::io::stdout();
            std::thread::sleep(Duration::from_secs(30));
            std::process::exit(0);
        }
        false
    }

    fn spawn_sleeper(test_path: &str) -> io::Result<Child> {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args(["--exact", test_path])
            .env(SLEEP_VAR, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.spawn()
    }

    /// A start held open while `shutdown()` runs: `shutdown()` waits for the in-flight start to
    /// register, then kills and reaps its child, while queued and subsequent starts never spawn.
    #[test]
    fn shutdown_waits_for_held_start_kills_its_child_and_blocks_new_starts() {
        const PATH: &str = "nexus::helpers::tests::shutdown_waits_for_held_start_kills_its_child_and_blocks_new_starts";
        if maybe_sleep_child() {
            return;
        }
        let helpers = Arc::new(Helpers::new());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let child_stdout: Arc<Mutex<Option<ChildStdout>>> = Arc::new(Mutex::new(None));

        let t1 = {
            let helpers = helpers.clone();
            let child_stdout = child_stdout.clone();
            std::thread::spawn(move || {
                helpers.start(
                    || true,
                    || {
                        entered_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        spawn_sleeper(PATH)
                    },
                    |child| {
                        *child_stdout.lock().unwrap() = child.stdout.take();
                        Some(())
                    },
                )
            })
        };
        entered_rx.recv_timeout(Duration::from_secs(5)).expect("spawn did not enter gate");

        let queued_spawns = Arc::new(AtomicUsize::new(0));
        let t_queued = {
            let helpers = helpers.clone();
            let queued_spawns = queued_spawns.clone();
            std::thread::spawn(move || {
                helpers.start(
                    || true,
                    || {
                        queued_spawns.fetch_add(1, Ordering::SeqCst);
                        spawn_sleeper(PATH)
                    },
                    |_| Some(()),
                )
            })
        };

        let (done_tx, done_rx) = mpsc::channel();
        let t_shutdown = {
            let helpers = helpers.clone();
            std::thread::spawn(move || {
                helpers.shutdown();
                done_tx.send(()).unwrap();
            })
        };

        // Queued spawner wakes immediately on `closed` and never spawns.
        assert!(matches!(t_queued.join().unwrap(), Err(StartError::Stopped)));
        assert_eq!(queued_spawns.load(Ordering::SeqCst), 0);
        // `shutdown()` waits for the held in-flight start rather than returning early.
        assert!(done_rx.recv_timeout(Duration::from_millis(150)).is_err(), "shutdown returned while start was still held");

        // Let the held start finish spawning and registering; `shutdown()` then kills it.
        release_tx.send(()).unwrap();
        assert!(matches!(t1.join().unwrap(), Err(StartError::Stopped)));
        t_shutdown.join().unwrap();
        assert_eq!(helpers.running_count(), 0);

        // Child stdout closes immediately when the OS process is dead (not after 30 s).
        let mut stdout = child_stdout.lock().unwrap().take().expect("held child was spawned");
        let began = Instant::now();
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        assert!(began.elapsed() < Duration::from_secs(2), "child still alive after shutdown: {:?}", began.elapsed());

        // No new helper may start after shutdown.
        let after_spawns = AtomicUsize::new(0);
        let after = helpers.start(
            || true,
            || {
                after_spawns.fetch_add(1, Ordering::SeqCst);
                spawn_sleeper(PATH)
            },
            |_| Some(()),
        );
        assert!(matches!(after, Err(StartError::Stopped)));
        assert_eq!(after_spawns.load(Ordering::SeqCst), 0);
    }

    /// `quitting()` (`close`) never blocks on an in-flight start, wakes queued spawners without
    /// spawning, and leaves any child spawned mid-quit in `running` for `shutdown()` to end.
    #[test]
    fn quitting_does_not_block_on_in_flight_start_and_shutdown_cleans_it() {
        const PATH: &str = "nexus::helpers::tests::quitting_does_not_block_on_in_flight_start_and_shutdown_cleans_it";
        if maybe_sleep_child() {
            return;
        }
        let helpers = Arc::new(Helpers::new());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let child_stdout: Arc<Mutex<Option<ChildStdout>>> = Arc::new(Mutex::new(None));

        let t1 = {
            let helpers = helpers.clone();
            let child_stdout = child_stdout.clone();
            std::thread::spawn(move || {
                helpers.start(
                    || true,
                    || {
                        entered_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        spawn_sleeper(PATH)
                    },
                    |child| {
                        *child_stdout.lock().unwrap() = child.stdout.take();
                        Some(())
                    },
                )
            })
        };
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let began = Instant::now();
        helpers.close();
        assert!(began.elapsed() < Duration::from_millis(200), "quitting must not block on in-flight spawn");

        release_tx.send(()).unwrap();
        assert!(matches!(t1.join().unwrap(), Err(StartError::Stopped)));
        assert_eq!(helpers.running_count(), 1, "child stays registered for shutdown");

        helpers.shutdown();
        assert_eq!(helpers.running_count(), 0);
        let mut stdout = child_stdout.lock().unwrap().take().unwrap();
        let read_began = Instant::now();
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        assert!(read_began.elapsed() < Duration::from_secs(2));
    }

    /// A start wedged past `SPAWN_WAIT` does not stall `shutdown()`, and if it ever completes
    /// later it cleans up its own child immediately.
    #[test]
    fn shutdown_wait_is_bounded_and_late_spawn_cleans_itself_up() {
        const PATH: &str = "nexus::helpers::tests::shutdown_wait_is_bounded_and_late_spawn_cleans_itself_up";
        if maybe_sleep_child() {
            return;
        }
        assert_eq!(SPAWN_WAIT, Duration::from_secs(2));
        let helpers = Arc::new(Helpers::new());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let child_stdout: Arc<Mutex<Option<ChildStdout>>> = Arc::new(Mutex::new(None));

        let t1 = {
            let helpers = helpers.clone();
            let child_stdout = child_stdout.clone();
            std::thread::spawn(move || {
                helpers.start(
                    || true,
                    || {
                        entered_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        spawn_sleeper(PATH)
                    },
                    |child| {
                        *child_stdout.lock().unwrap() = child.stdout.take();
                        Some(())
                    },
                )
            })
        };
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let began = Instant::now();
        helpers.shutdown_within(Duration::from_millis(150));
        assert!(began.elapsed() >= Duration::from_millis(120) && began.elapsed() < Duration::from_secs(2));

        release_tx.send(()).unwrap();
        assert!(matches!(t1.join().unwrap(), Err(StartError::Stopped)));
        assert_eq!(helpers.running_count(), 0);
        let mut stdout = child_stdout.lock().unwrap().take().unwrap();
        let read_began = Instant::now();
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        assert!(read_began.elapsed() < Duration::from_secs(2), "late child must be killed immediately");
    }

    /// A queued spawner re-checks `wanted()` after acquiring the spawn gate (not only before
    /// waiting for the lock), and an ordinary shutdown with no spawn in flight returns at once.
    #[test]
    fn wanted_is_rechecked_after_waiting_and_ordinary_shutdown_is_immediate() {
        let helpers = Arc::new(Helpers::new());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let wanted = Arc::new(AtomicBool::new(true));
        let second_spawns = Arc::new(AtomicUsize::new(0));

        let t1 = {
            let helpers = helpers.clone();
            std::thread::spawn(move || {
                helpers.start(
                    || true,
                    || {
                        entered_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        Err(io::Error::new(io::ErrorKind::NotFound, "stub"))
                    },
                    |_| Some(()),
                )
            })
        };
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let t2 = {
            let helpers = helpers.clone();
            let wanted = wanted.clone();
            let second_spawns = second_spawns.clone();
            std::thread::spawn(move || {
                helpers.start(
                    || wanted.load(Ordering::SeqCst),
                    || {
                        second_spawns.fetch_add(1, Ordering::SeqCst);
                        Err(io::Error::new(io::ErrorKind::NotFound, "must not run"))
                    },
                    |_| Some(()),
                )
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        wanted.store(false, Ordering::SeqCst);
        release_tx.send(()).unwrap();
        assert!(matches!(t1.join().unwrap(), Err(StartError::Spawn(_))));
        assert!(matches!(t2.join().unwrap(), Err(StartError::Stopped)));
        assert_eq!(second_spawns.load(Ordering::SeqCst), 0);

        let began = Instant::now();
        helpers.shutdown();
        assert!(began.elapsed() < Duration::from_millis(100), "ordinary shutdown must not wait");
    }
}
