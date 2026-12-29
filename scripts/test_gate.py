#!/usr/bin/env python3
"""Tests for scripts/gate and scripts/gate_results.py, against stand-in steps.

    python3 -I scripts/test_gate.py            (about a minute; no build turn, no container)

The last class checks one thing beside the gate: scripts/package-windows, the release scripts'
build step, runs without the shared compile cache.

Each test makes a small scratch repository holding this tree's scripts/gate and
scripts/gate_results.py, a stand-in scripts/dx and scripts/check (they print what cargo would and
exit as told by a scenario file), a stand-in build turn and a stand-in docker. The gate runs in
its own session (not systemd) unless the test says otherwise. The worst fault the gate could
have is a verdict of PASSED, or a PASS receipt, when a step failed: the tests named
test_a_failed_* look for exactly that.
"""
import os
import runpy
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
# The one rule for "production code under server/ or core/" lives in the lead's tools (G1). The
# ServerStep tests use the real one, so the gate and lead-merge are tested against the same table of
# cases; without those tools (any machine but devbox) they are skipped. Every other test gets a
# stand-in that always answers "not needed".
TOOLS = os.path.join(os.path.expanduser("~"), ".cache", "nexus-music-android", "tools")
LINE_REF = "refs/remotes/origin/t3/nexus-step4"
STAND_IN_RULE = '''import subprocess, sys
line = subprocess.run(["git", "-C", sys.argv[2], "rev-parse", "-q", "--verify", "refs/remotes/origin/t3/nexus-step4"],
                      capture_output=True, text=True).stdout.strip() or "none"
print(f"suite=not-needed\\nbase={line}\\nline={line}\\nwhy=stand-in for the shared rule: not needed")
'''

FAKE_DX = r'''#!/usr/bin/env bash
# Stand-in for scripts/dx: says what cargo would, as the scenario file tells it.
echo "$*" >> "$HOME/calls.log"
scenario() { sed -n "s/^$1=//p" "$HOME/scenario" 2>/dev/null | tail -1; }
args=" $* "
case "$args" in
  *" check-locked "*) step=locked ;;
  *" xwin check "*) step=msvc ;;
  *" cargo test --locked --manifest-path server/Cargo.toml ") step=server ;;
  *" --profile harness "*) step=harness ;;
  *" cargo test "*" -- "*) step=named ;;
  *" cargo test "*) step=workspace ;;
  *) echo "stand-in dx: unknown command $*" >&2; exit 64 ;;
esac
how="$(scenario "$step")"; how="${how:-pass}"
runs=$(sed -n 's/.*NEXUS_HARNESS_RUNS=\([0-9]*\).*/\1/p' <<<"${DX_DOCKER_ARGS:-}")
[ "$(scenario touch)" = "$step" ] && echo changed > "$(dirname "$0")/../stray-file"
case "$how" in
  slow) sleep "$(scenario sleep)"; how=pass ;;
  no-verdict)
    # At the first step the old PASS must already be out of circulation.
    key="$(cat "$NEXUS_GATE_RUN/commit").windows.full"
    if [ ! -e "$NEXUS_GATE_DIR/receipts/$key" ]; then
      cp "$NEXUS_GATE_RUN/previous.receipt" "$HOME/retired"
    fi
    echo 'raise SystemExit(3)' > "$NEXUS_GATE_RUN/bin/gate_finalize.py"
    how=pass ;;
  hang) exec sleep 300 ;;
  oom) echo "   Compiling nexus-core"; exit 137 ;;
  crash) echo "error[E0425]: cannot find value \`x\` in this scope"; echo "error: could not compile \`nexus-core\`"; exit 101 ;;
esac
case "$step:$how" in
  locked:pass) echo "borrow-audit: no cell of the controller is borrowed twice at once, as far as this can see"
    echo "    Finished \`dev\` profile [unoptimized + debuginfo] target(s) in 0.27s" ;;
  locked:fail) echo "borrow-audit: the controller's cell is borrowed twice at src/x.rs:1"; exit 1 ;;
  locked:lie) echo "    Finished \`dev\` profile [unoptimized + debuginfo] target(s) in 0.27s" ;;
  msvc:pass) echo "    Finished \`release\` profile [optimized] target(s) in 29.79s" ;;
  msvc:fail) echo "error[E0433]: failed to resolve: use of undeclared crate windows"; exit 101 ;;
  msvc:lie) echo "    Checking nexus-core" ;;
  workspace:pass|named:pass)
    echo "test result: ok. 1471 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; finished in 9.1s"
    echo "test result: ok. 402 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.2s" ;;
  server:pass)
    echo "test result: ok. 671 passed; 0 failed; 16 ignored; 0 measured; 0 filtered out; finished in 380.2s"
    echo "test result: ok. 12 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.0s" ;;
  server:fail)
    echo "test requests::way_back_tests::s19f_looks_once ... FAILED"
    echo "test result: FAILED. 682 passed; 1 failed; 16 ignored; 0 measured; 0 filtered out; finished in 380.2s"
    echo "error: test failed, to rerun pass \`--lib\`"; exit 101 ;;
  server:lie)
    echo "test requests::way_back_tests::s19f_looks_once ... FAILED"
    echo "test result: FAILED. 682 passed; 1 failed; 16 ignored; 0 measured; 0 filtered out; finished in 380.2s" ;;
  server:zero)
    echo "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.0s" ;;
  workspace:fail|named:fail)
    echo "test link::device::live::press_tests::a_press_is_kept ... FAILED"
    echo "test link::host::tests::the_judge_waits ... FAILED"
    echo "test result: FAILED. 1469 passed; 2 failed; 2 ignored; 0 measured; 0 filtered out; finished in 9.1s"
    echo "error: 1 target failed:"; exit 101 ;;
  workspace:lie|named:lie)
    echo "test core::x ... FAILED"
    echo "test result: FAILED. 10 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1s" ;;
  workspace:zero|named:zero)
    echo "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1499 filtered out; finished in 0.0s" ;;
  harness:missing-summary|harness:cut-summary)
    echo "the live device at random: 40000 runs of 300 steps, no failure"
    echo "with devices that sleep: 20000 more, no failure"
    if [ "$how" = cut-summary ]; then printf "test result: ok. 1 passed; 0 failed; 0 ignored;"; fi ;;
  harness:interleaved|harness:interleaved-short|harness:interleaved-short-asleep|harness:interleaved-none-asleep)
    # Captured from the Windows gate on 8bb4d8a7428a; the line about devices that sleep came later.
    total=40000 asleep=20000
    if [ "$how" = interleaved-short ]; then total=39999; fi
    if [ "$how" = interleaved-short-asleep ]; then asleep=19999; fi
    echo "test result: okthe live device at random: $total runs of 300 steps, no failure"
    echo "H2 source Pause after a timed-out Give: 0 runs"
    [ "$how" = interleaved-none-asleep ] || echo "with devices that sleep: $asleep more, no failure"
    echo ". 1 passed; 0 failed; 0 ignored; 0 measured; 1836 filtered out; finished in 166.48s" ;;
  harness:pass|harness:short|harness:lie)
    echo "    Finished \`harness\` profile [optimized] target(s) in 1m 05s"
    total=$(( 2 * runs )); [ "$how" = short ] && total=$(( runs + 300 ))
    [ "$how" = lie ] || echo "the live device at random: $total runs of 300 steps, no failure"
    [ "$how" = lie ] || echo "with devices that sleep: $runs more, no failure"
    echo "test link::device::live::harness::the_live_device_in_one_host_mode_at_random_long ... ok"
    echo "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1498 filtered out; finished in 151.20s" ;;
  harness:fail)
    echo "    Finished \`harness\` profile [optimized] target(s) in 1m 05s"
    echo "thread 'x' panicked at core/src/link/device/live/harness.rs:2019:39:"
    echo "the follower's Play never sounded"
    echo "  3 devices, seed 512345"
    echo "test link::device::live::harness::the_live_device_in_one_host_mode_at_random_long ... FAILED"
    echo "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1498 filtered out; finished in 40.0s"
    exit 101 ;;
  *) echo "stand-in dx: no such scenario $step:$how" >&2; exit 64 ;;
esac
'''

FAKE_CHECK = '''#!/usr/bin/env bash
# Stand-in for scripts/check (the real one runs the borrow audit, then scripts/dx cargo build).
cd "$(dirname "$0")/.."
exec scripts/dx check-locked "$@"
'''

FAKE_RELEASE_TESTS = '''"""Stand-in for scripts/test_release*.py, as the scenario file tells it (release=...)."""
import os
import unittest

home = os.environ["HOME"]
with open(os.path.join(home, "scenario")) as f:
    how = dict(line.strip().split("=", 1) for line in f if "=" in line).get("release", "pass")
with open(os.path.join(home, "calls.log"), "a") as f:
    f.write("release tests\\n")

if how != "zero":
    class ReleaseChecks(unittest.TestCase):
        def test_a_release_check(self):
            self.assertNotEqual(how, "fail", "a release check failed")

        @unittest.skipIf(how == "skip", "SKIPPED: scripts/release-beta's checks did not run: no stand-in for GitHub")
        def test_a_check_against_the_stand_in(self):
            pass
'''

FAKE_TURN = '''#!/usr/bin/env bash
echo "turn $BUILD_LANE" >> "$HOME/turns.log"
[ -e "$HOME/no-turn" ] && exit 75
exec "$@"
'''

FAKE_DOCKER = '''#!/usr/bin/env bash
echo "$*" >> "$HOME/docker.log"
'''


class Gate(unittest.TestCase):
    systemd = False

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="gate-test-")
        self.home = os.path.join(self.tmp, "home")
        self.tree = os.path.join(self.tmp, "tree")
        self.gates = os.path.join(self.tmp, "gates")
        self.bin = os.path.join(self.tmp, "bin")
        for d in (self.home, self.bin, os.path.join(self.tree, "scripts")):
            os.makedirs(d)
        for name in ("gate", "gate_results.py", "gate_finalize.py", "gate-observe", "gate_uncaught.py"):
            shutil.copy2(os.path.join(HERE, name), os.path.join(self.tree, "scripts", name))
        self.write(os.path.join(self.tree, "scripts", "dx"), FAKE_DX)
        self.write(os.path.join(self.tree, "scripts", "check"), FAKE_CHECK)
        self.write(os.path.join(self.tree, "scripts", "test_release_standin.py"), FAKE_RELEASE_TESTS)
        self.write(os.path.join(self.tree, ".gitignore"), "/target\n")
        # A little of the real layout for the server step: a core module with tests beside it,
        # and the server.
        for rel, text in (("core/src/lib.rs", "pub fn a() {}\n#[cfg(test)]\nmod tests;\n"),
                          ("core/src/tests.rs", "#[test]\nfn t() {}\n"),
                          ("server/src/main.rs", "fn main() {}\n"),
                          ("server/tests/journal.rs", "#[test]\nfn j() {}\n")):
            os.makedirs(os.path.dirname(os.path.join(self.tree, rel)), exist_ok=True)
            self.write(os.path.join(self.tree, rel), text)
        self.tools = os.path.join(self.home, ".cache", "nexus-music-android", "tools")
        os.makedirs(os.path.join(self.tools, "bin"))
        self.write(os.path.join(self.tools, "bin", "nexus-prodpaths"), STAND_IN_RULE)
        self.turn = os.path.join(self.bin, "build-turn")
        self.write(self.turn, FAKE_TURN)
        self.write(os.path.join(self.bin, "docker"), FAKE_DOCKER)
        git = ["git", "-C", self.tree, "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
        subprocess.run(["git", "init", "-q", "-b", "work", self.tree], check=True)
        subprocess.run(git + ["add", "."], check=True)
        subprocess.run(git + ["commit", "-qm", "stand-in tree"], check=True)
        self.commit = subprocess.run(["git", "-C", self.tree, "rev-parse", "HEAD"], check=True,
                                     capture_output=True, text=True).stdout.strip()
        # The line, as last fetched: this first commit.
        subprocess.run(["git", "-C", self.tree, "update-ref", LINE_REF, self.commit], check=True)
        self.line = self.commit
        self.scenario()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    @staticmethod
    def write(path, text):
        with open(path, "w") as f:
            f.write(text)
        os.chmod(path, 0o755)

    def scenario(self, **steps):
        with open(os.path.join(self.home, "scenario"), "w") as f:
            f.write("".join(f"{k}={v}\n" for k, v in steps.items()))

    def env(self, **extra):
        env = {"PATH": self.bin + ":" + os.environ["PATH"], "HOME": self.home, "NEXUS_SLICE": "gatetest",
               "NEXUS_BUILD_TURN": self.turn, "NEXUS_GATE_DIR": self.gates,
               "NEXUS_GATE_SYSTEMD": "1" if self.systemd else "0", "LANG": "C.UTF-8"}
        for k in ("XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"):
            if k in os.environ:
                env[k] = os.environ[k]
        env.update(extra)
        return env

    def gate(self, *args, timeout=60, **extra):
        p = subprocess.run(["bash", os.path.join(self.tree, "scripts", "gate"), *args], cwd=self.tree,
                           env=self.env(**extra), capture_output=True, text=True, timeout=timeout)
        self.last_err = p.stderr
        return p.returncode, p.stdout, p.stderr

    def receipt(self, mode="full"):
        path = os.path.join(self.gates, "receipts", f"{self.commit}.windows.{mode}")
        if not os.path.exists(path):
            return None
        with open(path) as f:
            return dict(l.rstrip("\n").split("=", 1) for l in f if "=" in l)

    def calls(self):
        try:
            with open(os.path.join(self.home, "calls.log")) as f:
                return f.read().splitlines()
        except OSError:
            return []

    def assertFailedNotPassed(self, rc, out, receipt_mode="full"):
        self.assertEqual(rc, 1, out + self.last_err)
        self.assertTrue(out.startswith("GATE FAILED"), out)
        self.assertNotIn("GATE PASSED", out)
        r = self.receipt(receipt_mode)
        self.assertIsNotNone(r, "a finished gate leaves a receipt")
        self.assertEqual(r["verdict"], "FAIL", r)


class HarnessFailure(unittest.TestCase):
    def test_the_final_seed_wins_over_an_earlier_panic_hook(self):
        judge = runpy.run_path(os.path.join(HERE, "gate_results.py"))["judge"]
        for diagnostic in ("(violation)", "(panic): first panic"):
            with self.subTest(diagnostic=diagnostic), tempfile.TemporaryDirectory() as run:
                with open(os.path.join(run, "harness.runs"), "w") as f:
                    f.write("20000\n")
                with open(os.path.join(run, "harness.log"), "w") as f:
                    f.write("thread 'worker' panicked at harness.rs:1:\nlater: 2 devices, seed 100100\n")
                    f.write(f"long search failure: 2 devices, seed 100099 {diagnostic}\n")
                result, _, notes, named = judge("harness", 101, 1, run, {})
                self.assertEqual(result, "FAILED")
                self.assertEqual(named, ["harness 2 devices, seed 100099"])
                self.assertIn("first panic" if "panic" in diagnostic else "shortest failing sequence", notes[0])
                self.assertNotIn("100100", notes[0])


class FullGate(Gate):
    def test_full_gate_passes_and_leaves_a_pass_receipt(self):
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        self.assertTrue(out.startswith("GATE PASSED  full gate, windows, " + self.commit[:12]), out)
        self.assertLessEqual(len(out.splitlines()), 12, out)
        self.assertIn("libtest hides captured output of passing tests", out)
        self.assertNotIn("WARNING", out)
        with open(os.path.join(self.gates, "receipts", self.commit + ".windows.full.uncaught")) as f:
            self.assertIn("uncaught.count=0\n", f.readlines())
        for step in ("locked", "workspace", "msvc", "harness", "release"):
            self.assertRegex(out, rf"\n  {step} +passed ")
        self.assertRegex(out, r"\n  server +not needed +stand-in for the shared rule: not needed \(decided in \d+ ms\)\n")
        self.assertIn("1873 passed, 0 failed, 2 ignored", out)
        self.assertIn("2 tests of the release scripts", out)
        self.assertNotIn("SKIPPED", out)
        self.assertIn("40000 of 40000 runs, compile 1m05s, runs 2m31s, 20000 of 20000 with devices that sleep", out)
        r = self.receipt()
        self.assertEqual((r["repo"], r["commit"], r["mode"], r["verdict"]), ("windows", self.commit, "full", "PASS"))
        self.assertEqual({k: v for k, v in r.items() if "server" in k}, {"server.suite": "not-needed"})
        self.assertIsNone(self.receipt("round"))
        calls = self.calls()
        self.assertEqual(calls[0], "check-locked --locked")
        self.assertEqual(calls[1], "cargo test --locked --workspace --no-fail-fast")
        self.assertEqual(calls[2], "cargo xwin check --release --locked --target x86_64-pc-windows-msvc")
        self.assertEqual(calls[3], "cargo test --profile harness --locked -p nexus-core "
                         "the_live_device_in_one_host_mode_at_random_long -- --ignored --nocapture")
        self.assertEqual(calls[4], "release tests", "the release scripts' tests run last (I1b)")
        with open(os.path.join(self.home, "turns.log")) as f:
            self.assertEqual(f.read(), "turn rust\n", "one build turn, on the rust lane, for the whole gate")

    def test_a_failed_release_check_is_never_passed(self):
        self.scenario(release="fail")
        rc, out, _ = self.gate()
        self.assertFailedNotPassed(rc, out)
        self.assertRegex(out, r"\n  release +FAILED ")
        self.assertIn("test_release_standin.ReleaseChecks.test_a_release_check", out)

    def test_release_checks_skipped_are_said_in_the_verdict(self):
        self.scenario(release="skip")
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        self.assertRegex(out, r"\n  release +passed .*2 tests of the release scripts, 1 SKIPPED")
        self.assertIn("SKIPPED: scripts/release-beta's checks did not run: no stand-in for GitHub", out)
        self.assertIn("1 SKIPPED", self.receipt()["step.release"])

    def test_no_release_test_run_is_failed(self):
        self.scenario(release="zero")
        rc, out, _ = self.gate()
        self.assertFailedNotPassed(rc, out)
        self.assertIn("no test ran", out)

    def test_harness_report_inside_the_libtest_result(self):
        self.scenario(harness="interleaved")
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        self.assertIn("40000 of 40000 runs, runs 2m46s, 20000 of 20000 with devices that sleep", out)
        self.assertEqual(self.receipt()["verdict"], "PASS")

    def test_harness_requires_both_the_full_count_and_a_complete_result(self):
        for how in ("missing-summary", "cut-summary", "interleaved-short", "interleaved-short-asleep", "interleaved-none-asleep"):
            with self.subTest(how=how):
                self.scenario(harness=how)
                rc, out, _ = self.gate()
                self.assertFailedNotPassed(rc, out)
                self.assertRegex(out, r"\n  harness +FAILED ", out)

    def test_a_failed_step_is_never_passed(self):
        cases = [("locked", "fail"), ("locked", "crash"), ("locked", "lie"), ("locked", "oom"),
                 ("workspace", "fail"), ("workspace", "crash"), ("workspace", "lie"), ("workspace", "zero"),
                 ("workspace", "oom"), ("msvc", "fail"), ("msvc", "lie"), ("harness", "fail"),
                 ("harness", "short"), ("harness", "lie"), ("harness", "crash")]
        for step, how in cases:
            with self.subTest(step=step, how=how):
                self.scenario(**{step: how})
                rc, out, err = self.gate()
                self.assertFailedNotPassed(rc, out)
                self.assertRegex(out, rf"\n  {step} +FAILED ", out)

    def test_a_failed_test_is_named_in_the_verdict(self):
        self.scenario(workspace="fail")
        rc, out, _ = self.gate()
        self.assertFailedNotPassed(rc, out)
        self.assertIn("failed: link::device::live::press_tests::a_press_is_kept, link::host::tests::the_judge_waits", out)
        self.scenario(harness="fail")
        rc, out, _ = self.gate()
        self.assertFailedNotPassed(rc, out)
        self.assertIn("harness 3 devices, seed 512345", out)

    def test_a_failed_locked_build_stops_the_gate(self):
        self.scenario(locked="crash")
        rc, out, _ = self.gate()
        self.assertFailedNotPassed(rc, out)
        self.assertIn("error[E0425]", out)
        self.assertEqual(out.count("not run (the locked build failed)"), 5, out)
        self.assertNotIn("server.", "".join(self.receipt()), "no server line for a gate that never decided")
        self.assertEqual(len(self.calls()), 1)

    def test_a_hung_step_is_stopped_at_its_time_limit(self):
        self.scenario(workspace="hang")
        t0 = time.time()
        rc, out, _ = self.gate(NEXUS_GATE_STEP_TIMEOUT="2")
        self.assertLess(time.time() - t0, 30)
        self.assertFailedNotPassed(rc, out)
        self.assertIn("stopped at its time limit (2s)", out)
        with open(os.path.join(self.home, "docker.log")) as f:
            self.assertRegex(f.read(), r"^kill nexus-gate-gatetest-[0-9a-f]{8}-\d{6}-workspace$")

    def test_a_later_failed_gate_replaces_an_earlier_pass_receipt(self):
        rc, _, _ = self.gate()
        self.assertEqual(rc, 0)
        self.assertEqual(self.receipt()["verdict"], "PASS")
        time.sleep(1.1)  # run folders are named to the second
        self.scenario(msvc="fail")
        rc, out, _ = self.gate()
        self.assertFailedNotPassed(rc, out)

    def test_no_verdict_after_admission_does_not_restore_a_previous_pass(self):
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        prior = self.receipt()
        self.assertEqual(prior["verdict"], "PASS")
        self.scenario(locked="no-verdict")
        rc, out, err = self.gate()
        self.assertEqual(rc, 3, out + err)
        self.assertTrue(out.startswith("GATE NO VERDICT"), out)
        with open(os.path.join(self.home, "retired")) as f:
            self.assertEqual(dict(line.rstrip("\n").split("=", 1) for line in f), prior)
        self.assertIsNone(self.receipt())

    def test_a_change_during_the_run_voids_it(self):
        self.scenario(touch="workspace")
        rc, out, _ = self.gate()
        self.assertEqual(rc, 1, out + self.last_err)
        self.assertTrue(out.startswith("GATE INVALID"), out)
        self.assertIn("VOID: the tree changed during the run", out)
        self.assertEqual(self.receipt()["verdict"], "INVALID")

    def test_no_build_turn_is_no_verdict_and_no_receipt(self):
        open(os.path.join(self.home, "no-turn"), "w").close()
        rc, out, _ = self.gate()
        self.assertEqual(rc, 75, out)
        self.assertTrue(out.startswith("GATE NOT RUN"), out)
        self.assertIsNone(self.receipt())

    def test_a_dirty_tree_is_refused(self):
        open(os.path.join(self.tree, "untracked"), "w").close()
        rc, out, err = self.gate()
        self.assertEqual(rc, 2)
        self.assertIn("changes or untracked files", err)
        self.assertFalse(os.path.exists(os.path.join(self.gates, "runs")))
        self.assertEqual(self.calls(), [])

    def test_no_slice_is_refused(self):
        rc, _, err = self.gate(NEXUS_SLICE="")
        self.assertEqual(rc, 2)
        self.assertIn("NEXUS_SLICE is not set", err)

    def test_a_gate_started_under_build_turn_is_refused(self):
        # build-turn names its own process in the holder file; here that is this test runner,
        # an ancestor of the gate, as build-turn would be.
        holder = os.path.join(self.home, ".cache", "nexus-music-android", "build-turn.holder")
        os.makedirs(os.path.dirname(holder), exist_ok=True)  # (the stand-in tools made it)
        with open(holder, "w") as f:
            f.write(f"2026-12-06T12:00:00+10:00 pid {os.getpid()}: scripts/gate\n")
        rc, _, err = self.gate()
        self.assertEqual(rc, 2)
        self.assertIn("do not run the gate under build-turn", err)
        self.assertFalse(os.path.exists(os.path.join(self.gates, "runs")))
        with open(holder, "w") as f:
            f.write("2026-12-06T12:00:00+10:00 pid 999999999: someone else's build\n")
        rc, out, _ = self.gate()
        self.assertEqual(rc, 0, out)

    def test_the_gate_dying_inside_its_turn_is_failed(self):
        # The turn ends with no steps written at all (the inner gate crashed).
        self.write(self.turn, "#!/usr/bin/env bash\nexit 1\n")
        rc, out, _ = self.gate()
        self.assertFailedNotPassed(rc, out)
        self.assertEqual(out.count("NOT RUN (the gate stopped early"), 6, out)


class ServerHelpers(Gate):
    """What the server-step tests share."""

    def change(self, files, msg="change"):
        for rel, text in files.items():
            path = os.path.join(self.tree, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as f:
                f.write(text)
        git = ["git", "-C", self.tree, "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
        subprocess.run(git + ["add", "-A"], check=True)
        subprocess.run(git + ["commit", "-qm", msg], check=True)
        self.commit = subprocess.run(["git", "-C", self.tree, "rev-parse", "HEAD"], check=True,
                                     capture_output=True, text=True).stdout.strip()

    def server_lines(self):
        return {k: v for k, v in self.receipt().items() if k.startswith("server.")}

    def server_calls(self):
        return [c for c in self.calls() if "--manifest-path server/Cargo.toml" in c]

    def assertRan(self, out, base):
        self.assertEqual(self.server_calls(), ["cargo test --locked --manifest-path server/Cargo.toml"])
        lines = self.server_lines()
        self.assertEqual(set(lines), {"server.suite", "server.passed", "server.failed", "server.ignored",
                                      "server.seconds", "server.base"}, lines)
        self.assertEqual(lines["server.suite"], "ran")
        self.assertRegex(lines["server.seconds"], r"^\d+$")
        self.assertEqual(lines["server.base"], base)
        self.assertRegex(out, r"\n  server +(passed|FAILED) ")
        self.assertNotIn("step.server", "".join(self.receipt()))
        return lines

    def assertNotNeeded(self, out):
        self.assertEqual(self.server_calls(), [])
        self.assertEqual(self.server_lines(), {"server.suite": "not-needed"})
        self.assertRegex(out, r"\n  server +not needed +no production change")


class ServerStep(ServerHelpers):
    """G1: the server suite runs inside the gate when the commit changes production code under
    server/ or core/ since the line, by lead-merge's own rule; otherwise it is not needed.
    These use the lead's real tools; they are skipped where those are absent."""

    def setUp(self):
        if not os.path.isfile(os.path.join(TOOLS, "bin", "nexus-prodpaths")):
            self.skipTest(f"needs the lead's tools at {TOOLS} (bin/nexus-prodpaths): the real rule is "
                          "not on this machine")
        super().setUp()
        shutil.rmtree(self.tools)
        os.symlink(TOOLS, self.tools)

    def test_ran(self):
        self.change({"core/src/lib.rs": "pub fn a() { 1; }\n#[cfg(test)]\nmod tests;\n"})
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        lines = self.assertRan(out, self.line)
        self.assertEqual((lines["server.passed"], lines["server.failed"], lines["server.ignored"]), ("683", "0", "16"))
        self.assertIn("server suite: 683 passed, 0 failed, 16 ignored", out)
        self.assertIn("1 production path(s) under server/ or core/ since", out)
        self.assertEqual(self.receipt()["verdict"], "PASS")
        calls = self.calls()
        self.assertEqual(calls.index("cargo test --locked --manifest-path server/Cargo.toml"), 2,
                         "the server suite runs after the workspace tests, in the same turn")
        with open(os.path.join(self.home, "turns.log")) as f:
            self.assertEqual(f.read(), "turn rust\n", "no second build turn for the server suite")

    def test_not_needed(self):
        self.change({"scripts/notes.txt": "only scripts\n", "src/app.rs": "fn app() {}\n"})
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        self.assertNotNeeded(out)

    def test_failed(self):
        self.change({"server/src/main.rs": "fn main() { 2; }\n"})
        for how in ("fail", "lie", "zero"):
            with self.subTest(how=how):
                self.scenario(server=how)
                rc, out, _ = self.gate()
                self.assertFailedNotPassed(rc, out)
                self.assertRegex(out, r"\n  server +FAILED ")
                lines = self.server_lines()
                self.assertEqual(lines["server.suite"], "ran")
                if how != "zero":
                    self.assertEqual(lines["server.failed"], "1")
                    self.assertIn("requests::way_back_tests::s19f_looks_once", out)
                time.sleep(1.1)  # run folders are named to the second
        self.assertEqual(len(self.server_calls()), 3, "one run a gate: never a retry")

    def test_a_tests_only_diff(self):
        # core/ tests run in the workspace step: a change to them alone does not need the suite.
        self.change({"core/src/tests.rs": "#[test]\nfn t2() {}\n", "core/tests/more.rs": "#[test]\nfn m() {}\n"})
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        self.assertNotNeeded(out)
        self.assertIn("; 2 test file(s)", out)

    def test_a_server_tests_only_diff_runs(self):
        # Ruling of 18 Dec: server tests run nowhere else (the workspace excludes server/).
        self.change({"server/tests/journal.rs": "#[test]\nfn j2() {}\n"})
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        self.assertRan(out, self.line)
        self.assertIn("first server/tests/journal.rs", out)

    def test_a_diff_that_touches_both(self):
        self.change({"core/src/tests.rs": "#[test]\nfn t3() {}\n", "server/src/main.rs": "fn main() { 3; }\n"})
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        self.assertRan(out, self.line)
        self.assertIn("first server/src/main.rs", out)

    def test_a_missing_or_stale_line_ref_runs(self):
        self.change({"scripts/notes.txt": "a change the rule would let pass\n"})
        subprocess.run(["git", "-C", self.tree, "update-ref", "-d", LINE_REF], check=True)
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        self.assertRan(out, "none")
        self.assertIn("is missing: the suite runs", out)
        # Stale: the local line branch (lead-merge moves it before it pushes) is ahead of the ref.
        time.sleep(1.1)
        os.remove(os.path.join(self.home, "calls.log"))
        subprocess.run(["git", "-C", self.tree, "update-ref", LINE_REF, self.line], check=True)
        subprocess.run(["git", "-C", self.tree, "update-ref", "refs/heads/t3/nexus-step4", self.commit], check=True)
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        self.assertRan(out, "none")
        self.assertIn("is stale", out)

class ServerStepWithoutTheRule(ServerHelpers):
    """When the shared rule cannot answer (missing, a half answer, an error), the suite runs. No
    real tools needed."""
    def test_no_answer_from_the_rule_runs(self):
        for how in ("missing", "garbage", "fails"):
            with self.subTest(how=how):
                if how == "missing":
                    shutil.rmtree(self.tools)
                else:
                    os.makedirs(os.path.join(self.tools, "bin"), exist_ok=True)
                    self.write(os.path.join(self.tools, "bin", "nexus-prodpaths"),
                               "print('suite=not-needed')\n" if how == "garbage" else "raise SystemExit(2)\n")
                rc, out, err = self.gate()
                self.assertEqual(rc, 0, out + err)
                self.assertRan(out, "none")
                self.assertIn("could not decide", out)
                os.remove(os.path.join(self.home, "calls.log"))
                time.sleep(1.1)  # run folders are named to the second


class Rounds(Gate):
    def test_a_round_runs_its_filters_the_workspace_and_4000_harness_runs(self):
        rc, out, err = self.gate("--round", "press_tests,link::host")
        self.assertEqual(rc, 0, out + err)
        self.assertTrue(out.startswith("GATE PASSED  round gate (press_tests,link::host), windows"), out)
        self.assertIn("4000 of 4000 runs", out)
        self.assertIn("2000 of 2000 with devices that sleep", out)
        calls = self.calls()
        self.assertEqual(calls[0], "cargo test --locked --workspace --no-fail-fast -- press_tests link::host")
        self.assertEqual(calls[1], "cargo test --locked --workspace --no-fail-fast")
        self.assertTrue(calls[2].startswith("cargo test --profile harness"))
        self.assertEqual(len(calls), 3)
        self.assertEqual(self.receipt("round")["verdict"], "PASS")
        self.assertIsNone(self.receipt("full"), "a round never leaves a full receipt")

    def test_a_round_whose_filters_match_nothing_fails(self):
        self.scenario(named="zero")
        rc, out, _ = self.gate("--round", "no_such_test")
        self.assertFailedNotPassed(rc, out, "round")
        self.assertIn("no test matched the filters", out)

    def test_a_failed_round_step_is_never_passed(self):
        for step, how in [("named", "fail"), ("workspace", "lie"), ("harness", "short")]:
            with self.subTest(step=step, how=how):
                self.scenario(**{step: how})
                rc, out, _ = self.gate("--round", "a")
                self.assertFailedNotPassed(rc, out, "round")

    def test_round_filters_are_checked(self):
        rc, _, err = self.gate("--round", "a b")
        self.assertEqual(rc, 2)
        self.assertIn("no spaces", err)


class Detached(Gate):
    def test_a_killed_client_leaves_the_gate_running_and_wait_comes_back_to_it(self):
        self.scenario(workspace="slow", sleep="3")
        client = subprocess.Popen(["bash", os.path.join(self.tree, "scripts", "gate")], cwd=self.tree,
                                  env=self.env(), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                  start_new_session=True)
        runs = os.path.join(self.gates, "runs")
        for _ in range(100):
            found = [d for d in os.listdir(runs)] if os.path.isdir(runs) else []
            if found and os.path.exists(os.path.join(runs, found[0], "started")):
                break
            time.sleep(0.1)
        os.killpg(client.pid, signal.SIGKILL)  # the client we started, by its own handle
        client.wait()
        self.assertFalse(os.path.exists(os.path.join(runs, found[0], "verdict.txt")), "still running")
        rc, out, _ = self.gate("--wait", self.commit[:10])
        self.assertEqual(rc, 0, out)
        self.assertTrue(out.startswith("GATE PASSED"), out)

    def test_wait_says_a_failed_gate_failed(self):
        self.scenario(harness="fail")
        rc, _, err = self.gate("--detach")
        self.assertEqual(rc, 0, err)
        self.assertIn("scripts/gate --wait " + self.commit[:12], err)
        rc, out, _ = self.gate("--wait")
        self.assertFailedNotPassed(rc, out)

    def test_wait_with_no_gate_is_refused(self):
        rc, _, err = self.gate("--wait")
        self.assertEqual(rc, 2)
        self.assertIn("no Windows gate has run", err)


class ReleaseBuildWithoutCache(unittest.TestCase):
    """scripts/package-windows (the build step of scripts/release and scripts/release-beta)
    builds without the shared compile cache, whatever its caller set, and (I1) packages only an
    exe whose version resource says the version it was built as."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="package-test-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        os.makedirs(os.path.join(self.tmp, "scripts"))
        shutil.copy2(os.path.join(HERE, "package-windows"), os.path.join(self.tmp, "scripts"))
        with open(os.path.join(self.tmp, "Cargo.toml"), "w") as f:
            f.write('[package]\nversion = "9.9.9"\n')
        # The stand-in build writes an exe whose version strings say what build.rs would: the
        # version handed into the container (NEXUS_RELEASE_VERSION), else Cargo.toml's; or, to
        # test the refusal, FAKE_RESOURCE.
        Gate.write(os.path.join(self.tmp, "scripts", "dx"), """#!/usr/bin/env bash
cd "$(dirname "$0")/.."
echo "NEXUS_SCCACHE=${NEXUS_SCCACHE-unset} DX_DOCKER_ARGS=${DX_DOCKER_ARGS-} $*" >> calls.log
if [ "$1" = cargo ]; then
  mkdir -p target/x86_64-pc-windows-msvc/release
  said="$(grep -o 'NEXUS_RELEASE_VERSION=[^ ]*' <<<"${DX_DOCKER_ARGS-}" | cut -d= -f2)"
  said="${FAKE_RESOURCE:-${said:-9.9.9}}"
  python3 -I -c 'import sys; open(sys.argv[1], "wb").write(b"MZ" + b"".join((k + "\\0").encode("utf-16-le") + b"\\0\\0" + (sys.argv[2] + "\\0").encode("utf-16-le") for k in ("FileVersion", "ProductVersion")))' \\
    target/x86_64-pc-windows-msvc/release/nexus-music.exe "$said"
fi
""")

    def package(self, *args, **env):
        p = subprocess.run(["bash", "scripts/package-windows", *args], cwd=self.tmp, capture_output=True, text=True,
                           env={**os.environ, "NEXUS_SCCACHE": "1", **env}, timeout=30)
        calls_log = os.path.join(self.tmp, "calls.log")
        calls = []
        if os.path.exists(calls_log):
            with open(calls_log) as f:
                calls = f.read().splitlines()
            os.remove(calls_log)
        return p, calls

    def test_the_package_step_runs_every_container_with_the_cache_off(self):
        for args in ([], ["--one-host"], ["--version", "0.41.31"], ["--one-host", "--version", "0.41.31"]):
            with self.subTest(args=args):
                p, calls = self.package(*args)
                self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
                self.assertIn("The release build does not use the shared compile cache.", p.stdout)
                self.assertEqual(len(calls), 2, calls)  # the xwin build, then makensis
                self.assertTrue(calls[0].startswith("NEXUS_SCCACHE=0 "), calls)
                self.assertIn(" cargo xwin build --release", calls[0])
                self.assertTrue(all(c.startswith("NEXUS_SCCACHE=0 ") for c in calls), calls)

    def test_the_version_is_the_one_given_else_cargo_tomls(self):
        for args, version in (([], "9.9.9"), (["--version", "0.41.31"], "0.41.31"), (["--one-host", "--version", "1.0.0"], "1.0.0")):
            with self.subTest(args=args):
                p, calls = self.package(*args)
                self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
                build, installer = calls
                given = "-e NEXUS_RELEASE_VERSION=" + version
                self.assertEqual(given in build, version != "9.9.9", build)
                self.assertIn(f"makensis -V2 -DVERSION={version} installer/nexus-music.nsi", installer)
                self.assertTrue(os.path.exists(os.path.join(self.tmp, "dist", f"NexusMusic-{version}-portable.exe")))
                one_host = "-e NEXUS_MUSIC_ONE_HOST=" + ("1" if "--one-host" in args else "0")
                self.assertTrue(build.split(" cargo ")[0].endswith(one_host), build)

    def test_joining_a_jam_is_compiled_in_only_when_asked_for_and_says_so(self):
        for args, on in (([], "0"), (["--one-host"], "0"), (["--jam-guest"], "1"), (["--one-host", "--jam-guest", "--version", "0.41.31"], "1")):
            with self.subTest(args=args):
                # (Nothing in the caller's environment has a say.)
                p, calls = self.package(*args, NEXUS_MUSIC_JAM_GUEST="1", DX_DOCKER_ARGS="-e NEXUS_MUSIC_JAM_GUEST=1")
                self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
                said = [word for word in calls[0].split() if word.startswith("NEXUS_MUSIC_JAM_GUEST=")]
                self.assertEqual(said[-1], "NEXUS_MUSIC_JAM_GUEST=" + on, calls[0])
                self.assertEqual("JOIN PAGE COMPILED IN" in p.stdout, on == "1", p.stdout)

    def test_a_version_in_the_callers_environment_is_not_taken(self):
        # scripts/release gives no version: a stray variable never makes a Stable another number.
        p, calls = self.package(NEXUS_RELEASE_VERSION="0.41.99")
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertNotIn("0.41.99", " ".join(calls))
        self.assertIn("-DVERSION=9.9.9 ", calls[1])

    def test_an_exe_saying_another_version_is_not_packaged(self):
        for args, wrong in (([], "0.41.30"), (["--version", "0.41.31"], "9.9.9"), (["--version", "0.41.31"], "")):
            with self.subTest(args=args, wrong=wrong):
                p, calls = self.package(*args, FAKE_RESOURCE=wrong or "x")
                self.assertNotEqual(p.returncode, 0)
                self.assertIn("Nothing was packaged.", p.stderr)
                self.assertEqual(len(calls), 1, calls)  # no makensis
                self.assertFalse(os.path.exists(os.path.join(self.tmp, "dist")))


class OneGateLock(Gate):
    """The one-gate lock inside scripts/gate: bare/wrapped combinations, killed caller, --wait, board lines."""

    def setUp(self):
        super().setUp()
        self.events = os.path.join(self.tmp, "events.log")
        self.lock_file = os.path.join(self.gates, "one-gate.lock")
        self.board = os.path.join(self.home, ".cache", "nexus-music-android", "briefs", "nexus-build-bulletin.md")
        self.write(self.turn, f"""#!/usr/bin/env bash
echo "enter $NEXUS_SLICE" >> "{self.events}"
if [ -f "{self.tmp}/hold.$NEXUS_SLICE" ]; then
  while [ -f "{self.tmp}/hold.$NEXUS_SLICE" ]; do sleep 0.05; done
fi
"$@"; rc=$?
echo "leave $NEXUS_SLICE" >> "{self.events}"
exit $rc
""")

    def hold(self, slice_name):
        p = os.path.join(self.tmp, f"hold.{slice_name}")
        open(p, "w").close()
        return p

    def read_lines(self, path):
        if not os.path.exists(path):
            return []
        with open(path) as f:
            return f.read().splitlines()

    def wait_for_event(self, want, timeout=15):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if want in self.read_lines(self.events):
                return
            time.sleep(0.05)
        self.fail(f"never saw event {want!r}; got {self.read_lines(self.events)!r}")

    def launch(self, slice_name, wrapped=False, extra=()):
        gate_cmd = ["bash", os.path.join(self.tree, "scripts", "gate"), *extra]
        cmd = ["flock", self.lock_file, *gate_cmd] if wrapped else gate_cmd
        if wrapped:
            os.makedirs(self.gates, exist_ok=True)
        return subprocess.Popen(cmd, cwd=self.tree, env=self.env(NEXUS_SLICE=slice_name),
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                start_new_session=True)

    def assertNoOverlap(self, first, second):
        lines = self.read_lines(self.events)
        self.assertEqual(lines, [f"enter {first}", f"leave {first}", f"enter {second}", f"leave {second}"], lines)

    def run_pair(self, first_wrapped, second_wrapped):
        h = self.hold("first")
        p1 = self.launch("first", wrapped=first_wrapped)
        self.wait_for_event("enter first")
        p2 = self.launch("second", wrapped=second_wrapped)
        time.sleep(0.6)
        self.assertEqual(self.read_lines(self.events), ["enter first"], "second must wait while first holds lock")
        os.remove(h)
        out1, err1 = p1.communicate(timeout=30)
        out2, err2 = p2.communicate(timeout=30)
        self.assertEqual(p1.returncode, 0, out1 + err1)
        self.assertEqual(p2.returncode, 0, out2 + err2)
        self.assertNoOverlap("first", "second")
        return err1, err2

    def test_bare_and_bare_second_waits_and_names_holder_on_first_line(self):
        err1, err2 = self.run_pair(False, False)
        self.assertNotIn("no longer needed", err1 + err2)
        first_line = err2.splitlines()[0]
        self.assertIn("waiting for the one-gate lock", first_line)
        self.assertIn("first", first_line)

    def test_wrapped_and_bare(self):
        err1, err2 = self.run_pair(True, False)
        self.assertIn("flock around scripts/gate is no longer needed", err1)
        first_line = err2.splitlines()[0]
        self.assertIn("waiting for the one-gate lock", first_line)
        self.assertIn("first", first_line)

    def test_bare_and_wrapped(self):
        err1, err2 = self.run_pair(False, True)
        self.assertNotIn("no longer needed", err1)
        self.assertIn("flock around scripts/gate is no longer needed", err2)

    def test_wrapped_and_wrapped(self):
        err1, err2 = self.run_pair(True, True)
        self.assertIn("flock around scripts/gate is no longer needed", err1)
        self.assertIn("flock around scripts/gate is no longer needed", err2)

    def test_killed_wrapped_caller_keeps_lock_until_unit_ends_and_wait_from_third_shell_works(self):
        h1 = self.hold("first")
        p1 = self.launch("first", wrapped=True)
        self.wait_for_event("enter first")
        # Kill the wrapped caller (and its flock process): one-gate.lock is released,
        # but the detached unit still holds one-gate.unit.lock.
        os.killpg(p1.pid, signal.SIGKILL)
        p1.communicate()
        p2 = self.launch("second", wrapped=True)
        time.sleep(0.6)
        self.assertEqual(self.read_lines(self.events), ["enter first"],
                         "lock must stay held by the first unit after its wrapped caller is killed")
        # Third shell uses --wait while second is queued behind first.
        p3 = subprocess.Popen(["bash", os.path.join(self.tree, "scripts", "gate"), "--wait", self.commit[:12]],
                              cwd=self.tree, env=self.env(NEXUS_SLICE="third"),
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        os.remove(h1)
        out2, err2 = p2.communicate(timeout=30)
        out3, err3 = p3.communicate(timeout=30)
        self.assertEqual(p2.returncode, 0, out2 + err2)
        self.assertEqual(p3.returncode, 0, out3 + err3)
        self.assertTrue(out3.startswith("GATE PASSED"), out3)
        self.assertNoOverlap("first", "second")
        first_line = err2.splitlines()[0]
        self.assertIn("waiting for the one-gate lock", first_line)
        self.assertIn("first", first_line)
        self.assertIn("flock around scripts/gate is no longer needed", err2)

    def test_killed_bare_caller_keeps_lock_until_unit_ends(self):
        h1 = self.hold("first")
        p1 = self.launch("first", wrapped=False)
        self.wait_for_event("enter first")
        os.killpg(p1.pid, signal.SIGKILL)
        p1.communicate()
        p2 = self.launch("second", wrapped=False)
        time.sleep(0.6)
        self.assertEqual(self.read_lines(self.events), ["enter first"],
                         "lock must stay held by the first unit after its bare caller is killed")
        os.remove(h1)
        out2, err2 = p2.communicate(timeout=30)
        self.assertEqual(p2.returncode, 0, out2 + err2)
        self.assertNoOverlap("first", "second")
        self.assertIn("waiting for the one-gate lock", err2.splitlines()[0])

    def test_board_lines_are_written_for_pass_and_fail(self):
        rc, out, err = self.gate(NEXUS_SLICE="s1")
        self.assertEqual(rc, 0, out + err)
        self.scenario(msvc="fail")
        rc2, out2, err2 = self.gate(NEXUS_SLICE="s2")
        self.assertEqual(rc2, 1, out2 + err2)
        lines = self.read_lines(self.board)
        self.assertEqual(len(lines), 4, lines)
        self.assertIn("s1 (gate, windows): GATE STARTED", lines[0])
        self.assertIn(self.commit[:12], lines[0])
        self.assertIn("s1 (gate, windows): GATE PASSED", lines[1])
        self.assertIn("s2 (gate, windows): GATE STARTED", lines[2])
        self.assertIn("s2 (gate, windows): GATE FAILED", lines[3])


class DxSwapLimit(unittest.TestCase):
    """DX-SWAP-LIMIT: scripts/dx caps swap equal to memory by default and for DX_DOCKER_ARGS --memory."""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="dx-swap-test-")
        self.bin = os.path.join(self.tmp, "bin")
        self.home = os.path.join(self.tmp, "home")
        os.makedirs(self.bin)
        os.makedirs(self.home)
        docker = os.path.join(self.bin, "docker")
        Gate.write(docker, "#!/usr/bin/env bash\nprintf '%s\\0' \"$@\"\n")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def run_dx(self, **extra):
        env = {
            "PATH": self.bin + ":" + os.environ["PATH"],
            "HOME": self.home,
            "NEXUS_DEV_CACHE": os.path.join(self.tmp, "cache"),
            "NEXUS_SCCACHE": "0",
            "LANG": "C.UTF-8",
        }
        env.update(extra)
        p = subprocess.run(
            ["bash", os.path.join(HERE, "dx"), "true"],
            cwd=os.path.dirname(HERE),
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        return p.stdout.split("\0")[:-1]

    @staticmethod
    def flag_values(argv, flag):
        """All values passed for `--flag val` or `--flag=val` before the image/command."""
        out = []
        i = 0
        while i < len(argv):
            a = argv[i]
            if a == flag and i + 1 < len(argv):
                out.append(argv[i + 1])
                i += 2
                continue
            if a.startswith(flag + "="):
                out.append(a.split("=", 1)[1])
            i += 1
        return out

    def test_default_sets_memory_and_equal_memory_swap(self):
        for env, want in (({}, "8g"), ({"NEXUS_MEMORY": "6g"}, "6g"), ({"NEXUS_MEMORY": "10g"}, "10g")):
            with self.subTest(want=want):
                argv = self.run_dx(**env)
                self.assertEqual(self.flag_values(argv, "--memory"), [want], argv)
                self.assertEqual(self.flag_values(argv, "--memory-swap"), [want], argv)

    def test_dx_docker_args_memory_gets_matching_memory_swap_for_every_form(self):
        cases = [
            ("--memory 4g", "4g"),
            ("--memory=4g", "4g"),
            ("-m 4g", "4g"),
            ("-m4g", "4g"),
            ("-m=4g", "4g"),
            ("--name gate-step --memory 6144m -e FOO=1", "6144m"),
            ("--memory 6g --memory=4g", "4g"),
        ]
        for extra, want in cases:
            with self.subTest(extra=extra):
                argv = self.run_dx(DX_DOCKER_ARGS=extra)
                self.assertNotIn("8g", self.flag_values(argv, "--memory"), argv)
                self.assertEqual(self.flag_values(argv, "--memory-swap"), [want], argv)

        # Unrelated --memory-* flags do not suppress the default --memory / --memory-swap pair.
        for extra in ("--memory-swappiness=0", "--memory-reservation 4g"):
            with self.subTest(extra=extra):
                argv = self.run_dx(DX_DOCKER_ARGS=extra)
                self.assertEqual(self.flag_values(argv, "--memory"), ["8g"], argv)
                self.assertEqual(self.flag_values(argv, "--memory-swap"), ["8g"], argv)

    def test_dx_docker_args_with_explicit_memory_swap_is_left_alone(self):
        for extra, want_mem, want_swap in (
            ("--memory 4g --memory-swap 6g", ["4g"], ["6g"]),
            ("--memory=4g --memory-swap=6g", ["4g"], ["6g"]),
            ("-m4g --memory-swap=8g", [], ["8g"]),
            ("--memory-swap 12g", ["8g"], ["12g"]),
            ("--memory-swap=12g", ["8g"], ["12g"]),
        ):
            with self.subTest(extra=extra):
                argv = self.run_dx(DX_DOCKER_ARGS=extra)
                self.assertEqual(self.flag_values(argv, "--memory"), want_mem, argv)
                self.assertEqual(self.flag_values(argv, "--memory-swap"), want_swap, argv)

    def test_inside_script_keeps_jobs_from_memory_max_and_writes_swap_peak_when_present(self):
        argv = self.run_dx()
        inside = argv[argv.index("-c") + 1]
        self.assertIn("/sys/fs/cgroup/memory.max", inside)
        self.assertNotIn("memory.swap.max", inside)
        self.assertIn("/sys/fs/cgroup/memory.swap.peak", inside)
        self.assertIn("${NEXUS_DX_PEAK}.swap", inside)

    def test_inside_script_writes_memory_events_when_present(self):
        argv = self.run_dx()
        inside = argv[argv.index("-c") + 1]
        self.assertIn("/sys/fs/cgroup/memory.events", inside)
        self.assertIn("${NEXUS_DX_PEAK}.events", inside)


class GateSwapPeak(Gate):
    """DX-SWAP-LIMIT: scripts/gate copies memory.swap.peak and shows both peaks in summary and receipt."""

    def test_verdict_and_receipt_show_memory_and_swap_peaks_when_present(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = os.path.join(tmp, "run")
            receipts = os.path.join(tmp, "receipts")
            os.makedirs(run)
            commit = "a" * 40
            self.write(os.path.join(run, "commit"), commit + "\n")
            self.write(os.path.join(run, "meta"), "mode=full\nbranch=t3/aur-dx-swap\nslice=dx-swap\ntree=t\ngate=g\n")
            self.write(os.path.join(run, "waited"), "1\n")
            self.write(os.path.join(run, "memory"), "memory=8g available=16GiB\n")
            self.write(os.path.join(run, "server.decision"), "suite=run\nbase=none\nwhy=test\ndecided_ms=5\n")
            self.write(os.path.join(run, "steps.tsv"),
                       "locked\t0\t2\nworkspace\t0\t9\nserver\t0\t4\nmsvc\t0\t5\nharness\t0\t7\nrelease\t0\t1\n")
            self.write(os.path.join(run, "locked.log"),
                       "borrow-audit: no cell of the controller is borrowed twice at once\n"
                       "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.27s\n")
            self.write(os.path.join(run, "workspace.log"),
                       "test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.0s\n")
            self.write(os.path.join(run, "server.log"),
                       "test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.0s\n")
            self.write(os.path.join(run, "msvc.log"),
                       "    Finished `release` profile [optimized] target(s) in 5.00s\n")
            self.write(os.path.join(run, "harness.runs"), "10\n")
            self.write(os.path.join(run, "harness.log"),
                       "    Finished `harness` profile [optimized] target(s) in 1.00s\n"
                       "the live device at random: 20 runs of 300 steps, no failure\n"
                       "with devices that sleep: 10 more, no failure\n"
                       "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.00s\n")
            self.write(os.path.join(run, "release.log"), "Ran 50 tests in 1.0s\n\nOK\n")

            # workspace: 3.2 GiB RAM peak + 0 swap; msvc: 1.5 GiB RAM + 50 MiB swap;
            # harness: 2.0 GiB RAM only (no swap file); server: 1.0 GiB RAM + 0 swap.
            self.write(os.path.join(run, "workspace.peak"), f"{int(3.2 * 2**30)}\n")
            self.write(os.path.join(run, "workspace.swap.peak"), "0\n")
            self.write(os.path.join(run, "msvc.peak"), f"{int(1.5 * 2**30)}\n")
            self.write(os.path.join(run, "msvc.swap.peak"), f"{50 * 2**20}\n")
            self.write(os.path.join(run, "harness.peak"), f"{2 * 2**30}\n")
            self.write(os.path.join(run, "server.peak"), f"{1 * 2**30}\n")
            self.write(os.path.join(run, "server.swap.peak"), "0\n")

            p = subprocess.run(
                [sys.executable, "-I", os.path.join(HERE, "gate_results.py"), "verdict", run, "0", "30", receipts],
                capture_output=True, text=True, timeout=15,
            )
            self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
            self.assertRegex(p.stdout, r"\n  workspace +passed .*peak 3\.2 GiB, swap 0 MiB\n")
            self.assertRegex(p.stdout, r"\n  msvc +passed .*peak 1\.5 GiB, swap 50\.0 MiB\n")
            self.assertRegex(p.stdout, r"\n  harness +passed .*peak 2\.0 GiB\n")
            self.assertRegex(p.stdout, r"\n  server +passed .*peak 1\.0 GiB, swap 0 MiB\n")

            with open(os.path.join(receipts, f"{commit}.windows.full")) as f:
                r = dict(l.rstrip("\n").split("=", 1) for l in f if "=" in l)
            self.assertIn("peak 3.2 GiB, swap 0 MiB", r["step.workspace"])
            self.assertIn("peak 1.5 GiB, swap 50.0 MiB", r["step.msvc"])
            self.assertIn("peak 2.0 GiB", r["step.harness"])
            self.assertNotIn("swap", r["step.harness"])
            self.assertEqual(r["peak.server"], "peak 1.0 GiB, swap 0 MiB")
            self.assertEqual(
                {k for k in r if k.startswith("server.")},
                {"server.suite", "server.passed", "server.failed", "server.ignored", "server.seconds", "server.base"},
            )

    def test_gate_copies_swap_peak_beside_memory_peak(self):
        # Stand-in dx writes peak + swap peak for `named`, and only peak for `workspace`.
        dx_path = os.path.join(self.tree, "scripts", "dx")
        with open(dx_path) as f:
            dx_body = f.read()
        hook = (
            'peak_rel=$(sed -n \'s/.*NEXUS_DX_PEAK=\\/work\\/\\([^ ]*\\).*/\\1/p\' <<<"${DX_DOCKER_ARGS:-}")\n'
            'if [ -n "$peak_rel" ]; then\n'
            '  mkdir -p "$(dirname "$peak_rel")"\n'
            '  echo 2147483648 > "$peak_rel"\n'
            '  [ "$step" = named ] && echo 0 > "$peak_rel.swap"\n'
            'fi\n'
        )
        self.write(dx_path, dx_body.replace('how="$(scenario "$step")"; how="${how:-pass}"\n',
                                            'how="$(scenario "$step")"; how="${how:-pass}"\n' + hook, 1))
        git = ["git", "-C", self.tree, "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
        subprocess.run(git + ["add", "scripts/dx"], check=True)
        subprocess.run(git + ["commit", "-qm", "write peaks in stand-in dx"], check=True)
        self.commit = subprocess.run(["git", "-C", self.tree, "rev-parse", "HEAD"], check=True,
                                     capture_output=True, text=True).stdout.strip()

        rc, out, err = self.gate("--round", "a")
        self.assertEqual(rc, 0, out + err)
        self.assertRegex(out, r"\n  named +passed .*peak 2\.0 GiB, swap 0 MiB\n")
        self.assertRegex(out, r"\n  workspace +passed .*peak 2\.0 GiB\n")
        r = self.receipt("round")
        self.assertIn("peak 2.0 GiB, swap 0 MiB", r["step.named"])
        self.assertIn("peak 2.0 GiB", r["step.workspace"])
        self.assertNotIn("swap", r["step.workspace"])

    def test_oom_kill_marks_step_failed_even_on_exit_101_named_test_or_exit_0(self):
        with tempfile.TemporaryDirectory() as tmp:
            run = os.path.join(tmp, "run")
            receipts = os.path.join(tmp, "receipts")
            os.makedirs(run)
            commit = "b" * 40
            self.write(os.path.join(run, "commit"), commit + "\n")
            self.write(os.path.join(run, "meta"), "mode=full\nbranch=t3/aur-dx-swap\nslice=dx-swap\ntree=t\ngate=g\n")
            self.write(os.path.join(run, "waited"), "1\n")
            self.write(os.path.join(run, "memory"), "memory=8g available=16GiB\n")
            self.write(os.path.join(run, "server.decision"), "suite=run\nbase=none\nwhy=test\ndecided_ms=5\n")
            self.write(os.path.join(run, "steps.tsv"),
                       "locked\t0\t2\nworkspace\t101\t9\nserver\t101\t4\nmsvc\t0\t5\nharness\t0\t7\nrelease\t0\t1\n")
            self.write(os.path.join(run, "locked.log"),
                       "borrow-audit: no cell of the controller is borrowed twice at once\n"
                       "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.27s\n")
            self.write(os.path.join(run, "workspace.log"),
                       "test asks::tests::blamed_child ... FAILED\n"
                       "test result: FAILED. 9 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.0s\n")
            self.write(os.path.join(run, "server.log"),
                       "error: could not compile `nexus-server`\n")
            self.write(os.path.join(run, "msvc.log"),
                       "    Finished `release` profile [optimized] target(s) in 5.00s\n")
            self.write(os.path.join(run, "harness.runs"), "10\n")
            self.write(os.path.join(run, "harness.log"),
                       "    Finished `harness` profile [optimized] target(s) in 1.00s\n"
                       "the live device at random: 20 runs of 300 steps, no failure\n"
                       "with devices that sleep: 10 more, no failure\n"
                       "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.00s\n")
            self.write(os.path.join(run, "release.log"), "Ran 50 tests in 1.0s\n\nOK\n")

            # locked: exit 0 but 2 oom_kills -> must be FAILED, never pass.
            self.write(os.path.join(run, "locked.events"), "low 0\nhigh 0\nmax 5\noom 2\noom_kill 2\n")
            # workspace: exit 101 with named test + 1 oom_kill -> failed.txt must mention OOM too.
            self.write(os.path.join(run, "workspace.peak"), f"{8 * 2**30}\n")
            self.write(os.path.join(run, "workspace.swap.peak"), "0\n")
            self.write(os.path.join(run, "workspace.events"), "oom 1\noom_kill 1\n")
            # server: exit 101 with 1 oom_kill.
            self.write(os.path.join(run, "server.events"), "oom 1\noom_kill 1\n")
            # msvc: exit 0 with oom_kill 0 -> passes cleanly, receipt records 0.
            self.write(os.path.join(run, "msvc.events"), "oom 0\noom_kill 0\n")
            # harness: no .events file (kernel without memory.events) -> passes cleanly, no oom_kills key.

            p = subprocess.run(
                [sys.executable, "-I", os.path.join(HERE, "gate_results.py"), "verdict", run, "0", "30", receipts],
                capture_output=True, text=True, timeout=15,
            )
            self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
            self.assertTrue(p.stdout.startswith("GATE FAILED"), p.stdout)
            self.assertRegex(p.stdout, r"\n  locked +FAILED .*2 processes killed at the memory limit \(8g\)\n")
            self.assertRegex(p.stdout, r"\n  workspace +FAILED .*1 process killed at the memory limit \(8g\)\n")
            self.assertRegex(p.stdout, r"\n  server +FAILED .*1 process killed at the memory limit \(8g\)\n")
            self.assertRegex(p.stdout, r"\n  msvc +passed ")
            self.assertNotIn("msvc       FAILED", p.stdout)

            with open(os.path.join(run, "failed.txt")) as f:
                failed_txt = f.read()
            self.assertIn("locked: 2 processes killed at the memory limit (8g)", failed_txt)
            self.assertIn("workspace: 1 process killed at the memory limit (8g)", failed_txt)
            self.assertIn("workspace: asks::tests::blamed_child", failed_txt)
            self.assertIn("server: 1 process killed at the memory limit (8g)", failed_txt)

            with open(os.path.join(receipts, f"{commit}.windows.full")) as f:
                r = dict(l.rstrip("\n").split("=", 1) for l in f if "=" in l)
            self.assertEqual(r["verdict"], "FAIL")
            self.assertEqual(r["step.locked.oom_kills"], "2")
            self.assertIn("2 processes killed at the memory limit (8g)", r["step.locked"])
            self.assertEqual(r["step.workspace.oom_kills"], "1")
            self.assertIn("1 process killed at the memory limit (8g)", r["step.workspace"])
            self.assertEqual(r["step.msvc.oom_kills"], "0")
            self.assertNotIn("killed at the memory limit", r["step.msvc"])
            self.assertNotIn("step.harness.oom_kills", r)
            self.assertEqual(r["oom_kills.server"], "1")
            self.assertIn("1 process killed at the memory limit (8g)", r["peak.server"])
            self.assertEqual(
                {k for k in r if k.startswith("server.")},
                {"server.suite", "server.passed", "server.failed", "server.ignored", "server.seconds", "server.base"},
            )

    def test_gate_copies_memory_events_and_fails_on_oom_kill(self):
        dx_path = os.path.join(self.tree, "scripts", "dx")
        with open(dx_path) as f:
            dx_body = f.read()
        hook = (
            'peak_rel=$(sed -n \'s/.*NEXUS_DX_PEAK=\\/work\\/\\([^ ]*\\).*/\\1/p\' <<<"${DX_DOCKER_ARGS:-}")\n'
            'if [ -n "$peak_rel" ]; then\n'
            '  mkdir -p "$(dirname "$peak_rel")"\n'
            '  echo 8589934592 > "$peak_rel"\n'
            '  echo 0 > "$peak_rel.swap"\n'
            '  if [ "$step" = workspace ]; then printf "oom 1\\noom_kill 1\\n" > "$peak_rel.events";\n'
            '  else printf "oom 0\\noom_kill 0\\n" > "$peak_rel.events"; fi\n'
            'fi\n'
        )
        self.write(dx_path, dx_body.replace('how="$(scenario "$step")"; how="${how:-pass}"\n',
                                            'how="$(scenario "$step")"; how="${how:-pass}"\n' + hook, 1))
        git = ["git", "-C", self.tree, "-c", "user.name=t", "-c", "user.email=t@example.invalid"]
        subprocess.run(git + ["add", "scripts/dx"], check=True)
        subprocess.run(git + ["commit", "-qm", "write memory.events in stand-in dx"], check=True)
        self.commit = subprocess.run(["git", "-C", self.tree, "rev-parse", "HEAD"], check=True,
                                     capture_output=True, text=True).stdout.strip()

        rc, out, err = self.gate("--round", "a")
        self.assertFailedNotPassed(rc, out, receipt_mode="round")
        self.assertRegex(out, r"\n  named +passed .*peak 8\.0 GiB, swap 0 MiB\n")
        self.assertRegex(out, r"\n  workspace +FAILED .*1 process killed at the memory limit \(8g\)\n")
        r = self.receipt("round")
        self.assertEqual(r["step.named.oom_kills"], "0")
        self.assertEqual(r["step.workspace.oom_kills"], "1")
        with open(os.path.join(r["run"], "failed.txt")) as f:
            self.assertIn("workspace: 1 process killed at the memory limit (8g)", f.read())


@unittest.skipUnless(shutil.which("systemd-run") and subprocess.run(
    ["systemctl", "--user", "show-environment"], capture_output=True).returncode == 0, "no user systemd here")
class InASystemdUnit(Gate):
    systemd = True

    def test_the_gate_runs_in_its_own_user_unit(self):
        rc, out, err = self.gate()
        self.assertEqual(rc, 0, out + err)
        self.assertIn("started in systemd unit nexus-gate-gatetest-", err)


if __name__ == "__main__":
    unittest.main(verbosity=1)
