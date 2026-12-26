"""Offline reader fixtures. python3 -IB scripts/test_gate_panics.py"""
import hashlib
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

SCRIPT = Path(__file__).with_name("gate_results.py").resolve()
SUPERVISOR = SCRIPT.with_name("gate-observe")
OBSERVER = SCRIPT.with_name("gate_uncaught.py")
BANNER = "thread 'nexus::tests::nothing_that_plays_names_it' (123) panicked at src/lib.rs:15:4:"
WORKER = "thread '<unnamed>' panicked at src/lib.rs:34:19:"
PASS = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured"
FAIL = "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured"


def worker(name):
    return "worker-" + hashlib.sha256(name.encode()).hexdigest()[:12]


class Reader(unittest.TestCase):
    def setUp(self):
        home = tempfile.TemporaryDirectory()
        self.addCleanup(home.cleanup)
        self.home = Path(home.name)
        self.run_dir = self.home / "run"
        self.run_dir.mkdir()
        self.supervisor = self.home / "gate-observe"
        self.observer = self.home / "gate_uncaught.py"
        shutil.copyfile(SUPERVISOR, self.supervisor)
        shutil.copyfile(OBSERVER, self.observer)
        (self.run_dir / "gate.log").touch()
        self.receipts = self.home / "receipts"
        self.receipt = self.receipts / ("a" * 40 + ".windows.round")
        self.args = ["verdict", str(self.run_dir), "0", "3", str(self.receipts)]
        (self.run_dir / "commit").write_text("a" * 40)
        (self.run_dir / "meta").write_text("mode=round\n")
        (self.run_dir / "steps.tsv").write_text("named\t0\t1\nworkspace\t0\t1\nharness\t0\t1\n")
        (self.run_dir / "named.log").write_text(PASS)
        self.workspace(PASS)
        (self.run_dir / "harness.runs").write_text("1")
        (self.run_dir / "harness.log").write_text(
            "the live device at random: 2 runs of 300 steps, no failure\nwith devices that sleep: 2 more, no failure\n"
            f"{PASS}; finished in 0.1s\n")

    def workspace(self, text):
        (self.run_dir / "workspace.log").write_text(text)

    def original(self):
        return {p: p.read_bytes() for p in [self.receipt, *(self.run_dir / name for name in ("verdict.txt", "exit", "failed.txt"))]}

    def verdict(self, *groups, rc=0, turn=0, incomplete=None, limit=None):
        self.args[2] = str(turn)
        prefix = ["prlimit", "--" + limit, "--"] if limit else []
        with (self.run_dir / "verdict.txt").open("wb") as f:
            result = subprocess.run([*prefix, sys.executable, "-IB", SCRIPT, *self.args],
                                    stdout=f, stderr=subprocess.PIPE, timeout=15)
        self.assertEqual(result.returncode, rc, result.stderr)
        (self.run_dir / "exit").write_text(str(rc) + "\n")
        if rc in (2, 75):
            self.assertFalse(self.receipts.exists())
            return
        before = self.original()
        child = subprocess.run([*prefix, "bash", self.supervisor, self.run_dir, self.receipt],
                               capture_output=True, timeout=80)
        self.assertEqual(self.original(), before)
        self.assertEqual(child.returncode, 0, child.stderr)
        for folder in (self.run_dir, self.receipts):
            self.assertFalse(list(folder.glob(".observe.*")))
        self.out = (self.run_dir / "verdict.txt").read_text() + (self.run_dir / "uncaught.txt").read_text()
        self.sibling = Path(str(self.receipt) + ".uncaught")
        extra = self.sibling.read_text().splitlines()
        self.assertEqual(extra[0], "uncaught.receipt_sha256=" + hashlib.sha256(before[self.receipt]).hexdigest())
        self.assertTrue(all(line.startswith("uncaught.") for line in extra))
        lines = self.receipt.read_text().splitlines() + extra
        self.fields = dict(line.split("=", 1) for line in lines)
        self.assertEqual(len(lines), len(self.fields))
        self.assertEqual(self.fields["uncaught.policy"], "warn")
        self.assertEqual(self.fields["uncaught.coverage"], "visible-banners-only")
        self.assertEqual(self.fields.get("uncaught.incomplete"), incomplete)
        if not rc:
            self.assertTrue(self.out.startswith("GATE PASSED  round gate"))
            self.assertEqual(self.fields["verdict"], "PASS")
            self.assertEqual((self.run_dir / "failed.txt").read_bytes(), b"")
        self.assertIn("libtest hides captured output", self.out)
        actual = [v for k, v in self.fields.items() if k.startswith("uncaught.") and k[9:].isdigit()]
        self.assertEqual(sorted(actual), sorted(groups))
        if incomplete:
            self.assertIn("WARNING incomplete panic evidence  " + incomplete, self.out)
            if incomplete == "observation":
                self.assertNotIn("uncaught.count", self.fields)
                return
        for kind, key, prefix in [("warning", "count", "WARNING UNCAUGHT"), ("failed", "already_failed", "PANIC already failed"),
                                  ("expected", "expected", "PANIC expected")]:
            subset = [g.split(" ", 1)[1] for g in groups if g.startswith(kind + " ")]
            shown = [s for s in self.out.splitlines() if s.startswith("  " + prefix + "  ")]
            self.assertEqual(sorted(shown), sorted(f"  {prefix}  {g}" for g in subset))
            if "uncaught.omitted" not in self.fields:
                self.assertEqual(int(self.fields["uncaught." + key]), sum(int(s.rsplit(" x", 1)[1]) for s in subset))

    def final(self, warn="0", status=1, script=None):
        self.receipts.mkdir(exist_ok=True)
        result = subprocess.run([sys.executable, "-IB", script or SCRIPT.with_name("gate_finalize.py"),
                                 self.run_dir, "0", "3", self.receipt, warn],
                                capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, status, result.stdout + result.stderr)
        self.assertEqual(result.stdout.split()[1], "FAILED" if status else "PASSED")
        self.assertIn(f"  receipt {self.receipt}\n", result.stdout)
        self.assertIn("verdict=" + ("FAIL" if status else "PASS"), self.receipt.read_text().splitlines())
        sibling = Path(str(self.receipt) + ".uncaught").read_text().splitlines()
        self.assertIn("uncaught.receipt_sha256=" + hashlib.sha256(self.receipt.read_bytes()).hexdigest(), sibling)
        self.assertIn("uncaught.policy=" + ("fail" if warn == "0" else "warn"), sibling)
        return sibling

    def test_policy_decides_every_event_and_binds_the_final_bytes(self):
        self.assertIn("uncaught.count=0", self.final(status=0))
        self.workspace(WORKER + "\n" + PASS)
        self.assertIn("uncaught.count=1", self.final())
        self.assertIn("FAILED UNCAUGHT", (self.run_dir / "uncaught.txt").read_text())
        self.assertIn("workspace", (self.run_dir / "failed.txt").read_text())
        self.assertIn("uncaught.count=1", self.final(warn="1", status=0))
        self.assertIn("WARNING UNCAUGHT", (self.run_dir / "uncaught.txt").read_text())
        self.assertIn("uncaught.count=1", self.final())
        self.assertEqual(len(list(self.receipts.iterdir())), 2)

    def test_incomplete_cannot_pass_under_either_policy(self):
        (self.run_dir / "gate.log").unlink()
        for warn in ("0", "1"):
            self.assertIn("uncaught.incomplete=missing", self.final(warn))

    def test_broken_observer_or_wrong_evidence_cannot_reuse_a_pass(self):
        self.final(status=0)
        for name in ("gate_finalize.py", "gate_results.py"):
            shutil.copyfile(SCRIPT.with_name(name), self.home / name)
        for code in ("exit 91", "exit 0", 'echo uncaught.count=0 > "$2.uncaught"'):
            self.supervisor.write_text(code + "\n")
            notes = self.final(script=self.home / "gate_finalize.py")
            self.assertIn("uncaught.incomplete=observation", notes)


    def test_warn_does_not_overrule_a_failed_test(self):
        self.workspace(WORKER + "\n" + FAIL)
        self.assertIn("uncaught.count=1", self.final(warn="1"))

    def test_supervisor_term_publishes_both_notes_and_reaps_the_observer(self):
        self.verdict()
        for path in (self.sibling, self.run_dir / "uncaught.txt", self.run_dir / "uncaught.tsv"):
            path.unlink()
        before = self.original()
        files = set(self.home.rglob("*"))
        read, write = os.pipe()
        self.addCleanup(os.close, read)
        self.observer.write_text(f"""import os, signal, time
def stop(*args):
    os.write({write}, b"T")
    raise SystemExit(0)
signal.signal(signal.SIGTERM, stop)
os.write({write}, b"R")
time.sleep(300)
""")
        with subprocess.Popen(["bash", self.supervisor, self.run_dir, self.receipt],
                              pass_fds=(write,), stderr=subprocess.PIPE) as supervisor:
            os.close(write)
            ready, _, _ = select.select([read], [], [], 5)
            supervisor.terminate()
            _, err = supervisor.communicate(timeout=10)
            self.assertEqual(supervisor.returncode, 143, err)
            self.assertTrue(ready)
            self.assertEqual(os.read(read, 2), b"RT")
        self.assertEqual(before, self.original())
        self.assertEqual(set(self.home.rglob("*")) - files, {self.sibling, self.run_dir / "uncaught.txt"})
        self.assertIn("WARNING incomplete", (self.run_dir / "uncaught.txt").read_text())
        note = self.sibling.read_text().splitlines()
        self.assertIn("uncaught.receipt_sha256=" + hashlib.sha256(before[self.receipt]).hexdigest(), note)
        self.assertIn("uncaught.incomplete=observation", note)
        self.assertIn("uncaught.observer_exit=143", note)

    def test_oversized_warnings_and_fields_with_valid_digests_are_rejected(self):
        for large in ("warnings", "fields"):
            with self.subTest(large=large):
                self.observer.write_text(f"""import hashlib, pathlib, sys
scratch = pathlib.Path(sys.argv[2])
with (scratch / "ready").open("xb") as manifest:
    for name in ("index", "warnings", "fields"):
        data = b"uncaught.count=0\\n" if name == "fields" else b""
        if name == {large!r}:
            data += b"uncaught.padding=" if name == "fields" else b""
            data = data.ljust(65537, b"x")
        with (scratch / name).open("xb") as f:
            f.write(data)
        manifest.write((hashlib.sha256(data).hexdigest() + "  " + name + "\\n").encode())
""")
                self.verdict(incomplete="observation")
                self.assertEqual(self.fields["uncaught.observer_exit"], "0")

    def test_observer_failure_keeps_only_its_numeric_exit(self):
        for code, status in (("raise SystemExit(7)", "7"),
                             ("import signal; signal.raise_signal(signal.SIGKILL)", "137")):
            with self.subTest(status=status):
                self.observer.write_text("print('opaque-marker')\n" + code)
                self.verdict(incomplete="observation")
                self.assertEqual(self.fields["uncaught.observer_exit"], status)
                self.assertNotIn("opaque-marker", self.sibling.read_text() + (self.run_dir / "uncaught.txt").read_text())

    def test_own_failed_banner_only_once_and_only_in_its_binary(self):
        self.workspace(f"""running 1 test
test nexus::tests::nothing_that_plays_names_it ... FAILED
failures:
---- nexus::tests::nothing_that_plays_names_it stdout ----
{BANNER}
{WORKER}
{BANNER}
{FAIL}
running 1 test
test nexus::tests::nothing_that_plays_names_it ... ok
successes:
---- nexus::tests::nothing_that_plays_names_it stdout ----
{BANNER}
{PASS}""")
        self.verdict("failed workspace nexus::tests::nothing_that_plays_names_it RustPanic test x1",
                     f"warning workspace nexus::tests::nothing_that_plays_names_it RustPanic {worker('<unnamed>')} x1",
                     "warning workspace nexus::tests::nothing_that_plays_names_it RustPanic test x2", rc=1)
        self.assertEqual(self.fields["verdict"], "FAIL")

    def test_one_successful_should_panic_cannot_excuse_a_worker(self):
        self.workspace(f"""running 1 test
test nexus::tests::nothing_that_plays_names_it - should panic ... ok
successes:
---- nexus::tests::nothing_that_plays_names_it stdout ----
{WORKER}
{BANNER}
{PASS}""")
        self.verdict(f"warning workspace nexus::tests::nothing_that_plays_names_it RustPanic {worker('<unnamed>')} x1",
                     "expected workspace nexus::tests::nothing_that_plays_names_it RustPanic test x1")

    def test_split_single_result_and_missing_summary(self):
        self.workspace(f"running 1 test\ntest nexus::tests::nothing_that_plays_names_it - should panic ... \n{BANNER}\nok\n{PASS}")
        (self.run_dir / "named.log").write_text(
            f"test nexus::tests::nothing_that_plays_names_it - should panic ... ok\n---- nexus::tests::nothing_that_plays_names_it stdout ----\n{BANNER}\nrunning 1 test\n{PASS}")
        self.verdict("expected workspace nexus::tests::nothing_that_plays_names_it RustPanic test x1", "warning named nexus::tests::nothing_that_plays_names_it RustPanic test x1")

    def test_interleaving_quotes_and_opaque_names(self):
        marker = "nexus::tests::opaque_marker_123abc"
        self.workspace(f"running 2 tests\ntest other ... ok\ntest nexus::tests::nothing_that_plays_names_it ... {WORKER}\n{PASS}\n"
                       f"example: {BANNER}\n'{BANNER}'\n at src/lib.rs:15:4\n"
                       f"test {marker} ... ok\n---- {marker} stdout ----\n"
                       f"thread '{marker}' panicked at src/a.rs:2:3:\nprivate-message\n{PASS}")
        hashed = "test-" + hashlib.sha256(marker.encode()).hexdigest()[:12]
        self.verdict(f"warning workspace unattributed RustPanic {worker('<unnamed>')} x1",
                     f"warning workspace {hashed} RustPanic test x1")
        text = self.out + self.receipt.read_text() + self.sibling.read_text() + (self.run_dir / "uncaught.tsv").read_text()
        self.assertNotIn(marker, text)
        self.assertNotIn("private-message", text)
        self.assertNotIn("src/a.rs", text)

    def test_failed_test_remains_a_failure_even_if_cargo_claims_success(self):
        self.workspace(f"test nexus::tests::nothing_that_plays_names_it ... FAILED\nfailures:\n---- nexus::tests::nothing_that_plays_names_it stdout ----\n{BANNER}\n{FAIL}")
        self.verdict("failed workspace nexus::tests::nothing_that_plays_names_it RustPanic test x1", rc=1)
        self.assertNotIn("WARNING", self.out)

    def test_failed_line_with_ok_summary_cannot_explain_a_panic(self):
        name = "nexus::tests::nothing_that_plays_names_it"
        self.workspace(f"running 1 test\ntest {name} ... FAILED\nfailures:\n---- {name} stdout ----\n{BANNER}\n{PASS}")
        self.verdict(f"warning workspace {name} RustPanic test x1", rc=1)

    def test_uncaptured_harness_failure_after_a_separate_worker_panic(self):
        # From the saved W1 mixed-fault run with four search workers. Libtest
        # prints the result after both panics, without a test-start line.
        (self.run_dir / "steps.tsv").write_text("named\t0\t1\nworkspace\t0\t1\nharness\t101\t1\n")
        (self.run_dir / "harness.log").write_text("""running 1 test
long search workers: 4

thread '<unnamed>' (114) panicked at core/src/link/device/live/harness.rs:2358:13:
I2 planted panic on 2 devices, seed 100100
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
I2 planted Rest error on seed 100099
I2 replay: 34 actions

long search failure: 2 devices, seed 100099 (violation)

thread 'link::device::live::harness::the_live_device_in_one_host_mode_at_random_long' (112) panicked at core/src/link/device/live/harness.rs:2555:25:
I2: planted violation at rest
  2 devices, seed 100099
  the shortest failing sequence found (1 actions):
    Rest
test link::device::live::harness::the_live_device_in_one_host_mode_at_random_long ... FAILED

failures:

failures:
    link::device::live::harness::the_live_device_in_one_host_mode_at_random_long

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 2075 filtered out; finished in 0.32s
""")
        name = "link::device::live::harness::the_live_device_in_one_host_mode_at_random_long"
        self.verdict(f"failed harness {name} RustPanic test x1",
                     f"warning harness unattributed RustPanic {worker('<unnamed>')} x1", rc=1)
        rows = (self.run_dir / "uncaught.tsv").read_text().splitlines()[1:]
        self.assertCountEqual(rows, [f"harness\t4\tunattributed\t{worker('<unnamed>')}\twarning",
                                     f"harness\t12\t{name}\ttest\tfailed"])

    def test_ownerless_banner_needs_a_matching_later_failure_in_this_binary(self):
        name = "nexus::tests::nothing_that_plays_names_it"
        self.workspace(f"running 1 test\n{BANNER}\ntest {name} ... ok\n{PASS}\n"
                       f"running 1 test\n{BANNER}\n{BANNER}\ntest {name} ... FAILED\n{FAIL}\n"
                       f"running 1 test\n{BANNER}\ntest {name} ... FAILED\n")
        self.verdict(f"warning workspace unattributed RustPanic {worker(name)} x3",
                     f"failed workspace {name} RustPanic test x1", rc=1)

    def test_bad_utf8_preserves_both_sides_of_the_damage_and_other_steps(self):
        (self.run_dir / "gate.log").write_text(WORKER)
        (self.run_dir / "workspace.log").write_bytes(
            (WORKER + "\n").encode() + b"\xff\xfe\n" + (WORKER + "\n" + PASS).encode())
        label = worker("<unnamed>")
        self.verdict(f"warning gate unattributed RustPanic {label} x1",
                     f"warning workspace unattributed RustPanic {label} x2", incomplete="utf8")
        rows = (self.run_dir / "uncaught.tsv").read_text().splitlines()[1:]
        self.assertEqual([r.split("\t")[1] for r in rows if r.startswith("workspace\t")], ["1", "3"])
        self.workspace("\ufffd\n" + PASS)
        self.verdict(f"warning gate unattributed RustPanic {label} x1")

    def test_a_banner_in_the_server_log_counts(self):
        # G1: the server step's log is read like every other step's.
        (self.run_dir / "steps.tsv").write_text("named\t0\t1\nworkspace\t0\t1\nserver\t0\t1\nharness\t0\t1\n")
        (self.run_dir / "server.log").write_text(f"{WORKER}\n{PASS}\n")
        self.verdict(f"warning server unattributed RustPanic {worker('<unnamed>')} x1")
        self.assertEqual(self.fields["uncaught.count"], "1")

    def test_a_recorded_step_missing_from_the_list_is_still_read(self):
        (self.run_dir / "steps.tsv").write_text("named\t0\t1\nworkspace\t0\t1\nharness\t0\t1\nnewstep\t0\t1\n")
        (self.run_dir / "newstep.log").write_text(f"{WORKER}\n{PASS}\n")
        self.verdict(f"warning newstep unattributed RustPanic {worker('<unnamed>')} x1")

    def test_every_step_of_the_gate_has_its_log_on_the_list(self):
        import runpy
        steps = runpy.run_path(str(SCRIPT))
        names = runpy.run_path(str(OBSERVER))["LOG_NAMES"]
        for step in [*steps["FULL"], *steps["ROUND"], "gate"]:
            self.assertIn(step, names, f"gate_uncaught.py does not read {step}.log")

    def test_lost_partial_step(self):
        (self.run_dir / "steps.tsv").write_text("named\t0\t1\n")
        self.workspace(WORKER)
        self.verdict(f"warning workspace unattributed RustPanic {worker('<unnamed>')} x1", rc=1, incomplete="unfinished")
        self.assertEqual(self.fields["step.workspace"], "not-run")

    def test_invalid_no_turn_and_refusal(self):
        self.verdict(rc=75, turn=75)
        refused = self.run_dir / "refused"
        refused.write_text("dirty")
        self.verdict(rc=2)
        refused.unlink()
        (self.run_dir / "changed").write_text("dirty")
        self.verdict(rc=1)
        self.assertEqual(self.fields["verdict"], "INVALID")

    def test_publication_never_follows_links(self):
        self.receipts.mkdir()
        for dest, target in [(self.run_dir / "uncaught.tsv", self.run_dir / "failed.txt"),
                             (self.run_dir / "uncaught.txt", self.run_dir / "verdict.txt"),
                             (Path(str(self.receipt) + ".uncaught"), self.receipt)]:
            dest.symlink_to(target)
        (self.run_dir / "uncaught.tsv.new").symlink_to("exit")
        self.verdict()
        self.assertTrue((self.run_dir / "uncaught.tsv.new").is_symlink())
        for path in (self.run_dir / "uncaught.tsv", self.run_dir / "uncaught.txt", self.sibling):
            self.assertFalse(path.is_symlink())

    def test_previous_receipt_never_gets_a_new_sibling(self):
        self.receipts.mkdir()
        self.receipt.write_bytes(b"run=/earlier\nverdict=PASS\n")
        subprocess.run(["bash", self.supervisor, self.run_dir, self.receipt], check=True, timeout=10)
        self.assertFalse(Path(str(self.receipt) + ".uncaught").exists())
        self.assertFalse((self.run_dir / "uncaught.txt").exists())
        self.assertEqual(self.receipt.read_bytes(), b"run=/earlier\nverdict=PASS\n")

    def test_incomplete_side_publication_is_visible_in_run(self):
        self.verdict()
        self.sibling.unlink()
        self.sibling.mkdir()
        before = self.original()
        subprocess.run(["bash", self.supervisor, self.run_dir, self.receipt], capture_output=True, timeout=10)
        self.assertEqual(before, self.original())
        self.assertIn("WARNING incomplete panic evidence", (self.run_dir / "uncaught.txt").read_text())

    def test_zero_exit_and_short_warning_still_get_the_parent_note(self):
        self.workspace(WORKER + "\n" + PASS)
        source = self.observer.read_text()
        write = 'output.write(line + "\\n")'
        self.assertEqual(source.count(write), 1)
        self.observer.write_text(source.replace(write, """if name == "warnings":
                    data = b"x" * 5000
                    output.digest.update(data)
                    assert os.write(f.fileno(), data) == 4096
                else:
                    """ + write) + """
with open(os.path.join(sys.argv[1], "returned"), "x"):
    pass
""")
        self.verdict(limit="fsize=4096", incomplete="observation")
        self.assertTrue((self.run_dir / "returned").exists())

    def test_manifest_alone_rejects_a_short_warning_without_a_file_limit(self):
        self.workspace(WORKER + "\n" + PASS)
        source = self.observer.read_text()
        write = 'output.write(line + "\\n")'
        self.assertEqual(source.count(write), 1)
        self.observer.write_text(source.replace(write, """if name == "warnings":
                    data = b"x" * 5000
                    output.digest.update(data)
                    assert f.write(data[:4096]) == 4096
                else:
                    """ + write))
        self.verdict(incomplete="observation")
        self.assertEqual(self.fields["uncaught.observer_exit"], "0")

    def test_index_publication_failure(self):
        (self.run_dir / "uncaught.tsv").mkdir()
        self.verdict(incomplete="observation")

    def test_extra_fifo_device_huge_log_and_long_line(self):
        extra = self.run_dir / "release.log"
        for kind in ("fifo", "device", "large", "line"):
            with self.subTest(kind=kind):
                if kind == "fifo":
                    os.mkfifo(extra)
                elif kind == "device":
                    extra.symlink_to("/dev/zero")
                elif kind == "large":
                    with extra.open("wb") as f:
                        f.truncate(33 << 20)
                else:
                    extra.write_text("x" * 65537)
                self.verdict(incomplete="long line" if kind == "line" else "observation")
                extra.unlink()

    def test_two_worker_headers_on_one_line_keep_the_row_and_mark_interleaving(self):
        self.workspace(WORKER + " " + BANNER + "\n" + PASS)
        self.verdict(f"warning workspace unattributed RustPanic {worker('<unnamed>')} x1",
                     incomplete="interleaved")

    def test_long_lines_skip_only_the_affected_line_and_keep_positions(self):
        large = "é" * 200000
        exact = WORKER.replace("src/", "é" * (65536 - len(WORKER)) + "src/")
        (self.run_dir / "gate.log").write_text(exact + "\r\n" + large + "\u2028" + WORKER + "\r" + large)
        self.verdict(f"warning gate unattributed RustPanic {worker('<unnamed>')} x2",
                     incomplete="long line")
        rows = (self.run_dir / "uncaught.tsv").read_text().splitlines()[1:]
        self.assertEqual([row.split("\t")[1] for row in rows], ["1", "3"])

    def test_real_observer_timeout_ignoring_term(self):
        self.observer.write_text("""import signal, sys, time
from pathlib import Path
signal.signal(signal.SIGTERM, signal.SIG_IGN)
run = Path(sys.argv[1])
assert (run / "verdict.txt").read_text().startswith("GATE PASSED")
assert (run / "exit").read_bytes() == b"0\\n"
assert (run / "failed.txt").read_bytes() == b""
assert "verdict=PASS" in next((run.parent / "receipts").glob("*.windows.round")).read_text()
(run / "started").touch()
time.sleep(300)
""")
        start = time.monotonic()
        self.verdict(incomplete="observation")
        self.assertTrue((self.run_dir / "started").exists())
        self.assertGreaterEqual(time.monotonic() - start, 60)

    def test_kill_nonzero_noise_abnormal_exit_missing_observer(self):
        for code in ("import signal; signal.raise_signal(signal.SIGKILL)", "raise SystemExit(7)",
                     "raise GeneratorExit", "raise MemoryError", "raise RecursionError",
                     OBSERVER.read_text() + "\nprint('x' * 1048576)\n", None):
            with self.subTest(code=code and code[-35:]):
                if code:
                    self.observer.write_text(code)
                else:
                    self.observer.unlink()
                self.verdict(incomplete="observation")
                self.assertNotIn("x" * 80, self.out)

    def test_kill_preserves_failed_result_and_failure_list(self):
        self.workspace("test tests::bad ... FAILED\n" + FAIL)
        self.observer.write_text("import signal; signal.raise_signal(signal.SIGKILL)")
        self.verdict(rc=1, incomplete="observation")
        self.assertEqual((self.run_dir / "failed.txt").read_text(), "workspace: tests::bad\n")

    def test_original_then_warnings_on_attach(self):
        gate = SCRIPT.with_name("gate").read_text()
        attach = gate[gate.index("attach() {"):].split("\n}", 1)[0] + '\n}\nattach "$1"'
        (self.run_dir / "started").touch()
        self.workspace(WORKER + "\n" + PASS)
        for status in (0, 1):
            if status:
                (self.run_dir / "changed").write_text("dirty")
            self.verdict(f"warning workspace unattributed RustPanic {worker('<unnamed>')} x1", rc=status)
            client = subprocess.run(["bash", "-c", attach, "fixture", self.run_dir],
                                    capture_output=True, timeout=10)
            self.assertEqual(client.stdout, self.out.encode())
            self.assertEqual(client.returncode, status)

    def test_boundaries_and_last_unterminated_banner(self):
        (self.run_dir / "gate.log").write_bytes(("start\r" + WORKER + "\r\n" + WORKER + "\u2028" + WORKER).encode())
        self.verdict(f"warning gate unattributed RustPanic {worker('<unnamed>')} x3")
        rows = (self.run_dir / "uncaught.tsv").read_text().splitlines()[1:]
        self.assertEqual([row.split("\t")[1] for row in rows], ["2", "3", "4"])

    def many_workers(self):
        with (self.run_dir / "workspace.log").open("w") as f:
            for n in range(500):
                f.write(f"thread 'worker{n}' panicked at src/lib.rs:1:2:\n")
            f.write(PASS)

    def test_capped_groups_and_complete_index(self):
        self.many_workers()
        labels = sorted(f"warning workspace unattributed RustPanic {worker('worker'+str(i))} x1" for i in range(500))
        self.verdict(*labels[:64])
        self.assertEqual(self.fields["uncaught.omitted"], "436")
        self.assertEqual(self.fields["uncaught.count"], "500")
        self.assertEqual(len((self.run_dir / "uncaught.tsv").read_text().splitlines()), 501)

    def test_small_file_limit(self):
        self.many_workers()
        self.verdict(limit="fsize=4096", incomplete="observation")

    def test_56_mib_and_half_a_million_lines(self):
        with (self.run_dir / "workspace.log").open("wb") as f:
            for _ in range(500):
                f.write(b"ordinary log words\n" * 1000)
            f.write(PASS.encode())
        self.verdict(limit="as=" + str(56 << 20))
        self.assertNotIn("WARNING", self.out)


if __name__ == "__main__":
    unittest.main()
