#!/usr/bin/env python3
"""scripts/release-beta's checks (I1), in its check-only form (--dry-run) against a stand-in for
GitHub: never GitHub, never a build, never a publish.

    python3 -I scripts/test_release_beta.py [-v]

Each case runs the script under test (this tree's scripts/release-beta, or RELEASE_BETA_UNDER_TEST)
in a scratch clone of this repository with:
  - a fake HOME (so the gate's receipts are the case's own);
  - a local bare repository as the remote for branches and tags (RELEASE_REMOTE);
  - the phone repo's stand-in for GitHub's releases (tools/github/standin.py: NEXUS_GITHUB_STANDIN,
    else the phone line tree's, ~/.cache/nexus-music-android/trees/nexus-build, and no other), its
    admin address as RELEASE_STAND_IN;
  - the rig's own git settings for every git call (a scratch HOME and GIT_CONFIG_GLOBAL, no system
    file), never the person's; the stand-in and the scratch folder are removed however the run
    ends (a rig built in part, a failure, Ctrl+C, SIGTERM), and a folder left by a killed run is
    removed by the next run after a day;
  - a `gh` first on PATH that records any call and fails, and git told that github.com is a
    folder that does not exist: a case that reached GitHub would fail, and says so.
The stand-in listens on 127.0.0.1 only, on four ports the system gives as free (I1b: never a fixed
range, so never the walk kit's 7xxx ports), or NEXUS_TEST_PORTS..+3 if that is set.
Without the stand-in the checks cannot run: they are skipped, and said to be skipped, loudly, on
standard error and in unittest's result ("OK (skipped=...)"); scripts/gate shows it in its verdict."""
import atexit
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.request
from pathlib import Path

TREE = Path(__file__).resolve().parent.parent
REPO = "Comfydata276/nexus-music"
BRANCH = "t3/nexus-release-test"


# The one place the stand-in is taken from when NEXUS_GITHUB_STANDIN is not set (I1b fix round 1):
# the phone repo's line tree, never whichever tree sorts first, so no engineer's half-changed tree
# decides a gate.
LINE_STANDIN = Path.home() / ".cache/nexus-music-android/trees/nexus-build/tools/github/standin.py"


def standin_path():
    given = os.environ.get("NEXUS_GITHUB_STANDIN")
    found = Path(given) if given else LINE_STANDIN
    return found if found.is_file() else None


NO_STAND_IN = ("SKIPPED: scripts/release-beta's checks did not run: no stand-in for GitHub (the phone repo's "
               f"tools/github/standin.py: NEXUS_GITHUB_STANDIN={os.environ.get('NEXUS_GITHUB_STANDIN', '(not set)')}, "
               f"else {LINE_STANDIN}, is not a file)")


def free_ports(count):
    """Ports the system gives as free on 127.0.0.1 (taken together, so all different)."""
    given = os.environ.get("NEXUS_TEST_PORTS")
    if given:
        return [int(given) + i for i in range(count)]
    held = []
    try:
        for _ in range(count):
            s = socket.socket()
            s.bind(("127.0.0.1", 0))
            held.append(s)
        return [s.getsockname()[1] for s in held]
    finally:
        for s in held:
            s.close()


def scratch_git(home):
    """An environment for git that reads no settings of the person running the tests: a HOME and a
    global settings file of the rig's own (author set there, no signing, no hooks), no system file."""
    gitconfig = Path(home) / ".gitconfig"
    if not gitconfig.exists():
        gitconfig.write_text("[user]\n\tname = Test\n\temail = test@example.invalid\n[commit]\n\tgpgsign = false\n"
                             "[tag]\n\tgpgsign = false\n[core]\n\thooksPath = /dev/null\n[init]\n\tdefaultBranch = main\n")
    return {"PATH": "/usr/local/bin:/usr/bin:/bin", "HOME": str(home), "GIT_CONFIG_GLOBAL": str(gitconfig),
            "GIT_CONFIG_NOSYSTEM": "1", "LANG": "C.UTF-8", "GIT_TERMINAL_PROMPT": "0"}


def swept(prefix):
    """A folder of this test's own from a run that was killed (more than a day old), removed."""
    for old in Path(tempfile.gettempdir()).glob(prefix + "*"):
        try:
            if old.is_dir() and not old.is_symlink() and old.stat().st_uid == os.getuid() and time.time() - old.stat().st_mtime > 86400:
                shutil.rmtree(old, ignore_errors=True)
        except OSError:
            pass


def interrupted(*_):
    """A gate stopped (SIGTERM) ends the tests as Ctrl+C does, so each rig's cleanup still runs."""
    raise KeyboardInterrupt


def on_every_way_out(close):
    """`close` runs at the end however the tests end: passed, failed, Ctrl+C or SIGTERM."""
    atexit.register(close)
    if threading.current_thread() is threading.main_thread() and signal.getsignal(signal.SIGTERM) is signal.SIG_DFL:
        signal.signal(signal.SIGTERM, interrupted)


GIT = {}   # (the rig's own git settings, scratch_git's, once a rig is built)


GIT = {}   # (the rig's own git settings, scratch_git's, once a rig is built)


def run(*args, cwd=None, env=None, check=True):
    """A command; git, unless told otherwise, with the rig's own settings and none of the person's."""
    if env is None and args[0] == "git" and GIT:
        env = GIT
    done = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True)
    if check and done.returncode:
        raise RuntimeError(f"{args}: {done.returncode}\n{done.stdout}\n{done.stderr}")
    return done


class Rig:
    """One scratch clone, remote, fake HOME and stand-in for all the cases."""

    def __init__(self):
        swept("release-beta-test-")
        self.dir = Path(tempfile.mkdtemp(prefix="release-beta-test-"))
        self.standin, self.log = None, None
        on_every_way_out(self.close)
        try:
            self.build()
        except BaseException:
            self.close()
            raise

    def build(self):
        self.api, self.site, self.assets, self.admin = free_ports(4)
        self.home = self.dir / "home"
        self.receipts = self.home / ".cache/nexus-music-android/gates/receipts"
        self.receipts.mkdir(parents=True)
        GIT.clear()
        GIT.update(scratch_git(self.home))
        self.bin = self.dir / "bin"
        self.bin.mkdir()
        self.gh_calls = self.dir / "gh-calls"
        gh = self.bin / "gh"
        gh.write_text(f"#!/bin/sh\necho \"$@\" >> {self.gh_calls}\necho 'gh was called: GitHub is not for tests' >&2\nexit 97\n")
        gh.chmod(0o755)
        # The stand-in.
        tls = self.dir / "tls"
        tls.mkdir()
        run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=127.0.0.1",
            "-keyout", str(tls / "key.pem"), "-out", str(tls / "cert.pem"))
        self.log = open(self.dir / "standin.log", "w")
        self.standin = subprocess.Popen(
            [sys.executable, "-I", str(standin_path()), "--data", str(self.dir / "standin"), "--cert", str(tls / "cert.pem"),
             "--key", str(tls / "key.pem"), "--repo", REPO, "--host", "127.0.0.1", "--api", str(self.api),
             "--site", str(self.site), "--assets", str(self.assets), "--admin", str(self.admin)],
            stdout=subprocess.DEVNULL, stderr=self.log)
        self.stand_in = f"http://127.0.0.1:{self.admin}"
        for _ in range(100):
            try:
                urllib.request.urlopen(f"{self.stand_in}/__admin/log", timeout=1).read()
                break
            except OSError:
                time.sleep(0.1)
        else:
            raise RuntimeError("the stand-in did not start: " + (self.dir / "standin.log").read_text())
        # The remote and the clone.
        self.remote = self.dir / "remote.git"
        run("git", "init", "-q", "--bare", str(self.remote))
        self.work = self.dir / "work"
        run("git", "clone", "-q", "--no-checkout", str(TREE), str(self.work))
        run("git", "checkout", "-q", "-B", BRANCH, run("git", "rev-parse", "HEAD", cwd=TREE).stdout.strip(), cwd=self.work)
        under_test = Path(os.environ.get("RELEASE_BETA_UNDER_TEST", TREE / "scripts/release-beta"))
        shutil.copy2(under_test, self.work / "scripts/release-beta")
        self.commit_all("the script under test")
        run("git", "remote", "set-url", "origin", f"https://github.com/{REPO}.git", cwd=self.work)
        # Anything that would still go to github.com goes nowhere.
        run("git", "config", f"url.{self.dir}/no-github/.insteadOf", "https://github.com/", cwd=self.work)

    def commit_all(self, message):
        run("git", "add", "-A", cwd=self.work)
        run("git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-q", "--allow-empty",
            "-m", message, cwd=self.work)
        self.commit = run("git", "rev-parse", "HEAD", cwd=self.work).stdout.strip()
        run("git", "push", "-q", "--force", str(self.remote), f"HEAD:refs/heads/{BRANCH}", cwd=self.work)

    def cargo_version(self, version):
        toml = self.work / "Cargo.toml"
        lines = toml.read_text().splitlines(keepends=True)
        at = next(i for i, line in enumerate(lines) if line.startswith("version = "))
        lines[at] = f'version = "{version}"\n'
        toml.write_text("".join(lines))
        self.commit_all(f"Cargo.toml says {version}")

    def handed_out(self, *versions):
        """The list of numbers handed out privately, committed; with none given, no such list."""
        listed = self.work / "scripts/handed-out"
        listed.unlink(missing_ok=True)
        if versions:
            listed.write_text("# made-up\n" + "".join(version + "\n" for version in versions))
        self.commit_all("handed out")

    def receipt(self, verdict="PASS", commit=None, mode="full", repo="windows"):
        commit = commit or self.commit
        (self.receipts / f"{self.commit}.windows.full").write_text(
            f"repo={repo}\ncommit={commit}\nmode={mode}\nverdict={verdict}\nslice=test\n")

    def no_receipt(self):
        for found in self.receipts.glob("*"):
            found.unlink()

    def publish(self, tag, prerelease=True, draft=False):
        query = f"tag={tag}&name=NexusMusic-Setup-{tag[1:]}.exe&prerelease={int(prerelease)}" + ("&draft=1" if draft else "")
        urllib.request.urlopen(urllib.request.Request(f"{self.stand_in}/__admin/release?{query}", data=b"made-up installer",
                                                      method="POST"), timeout=5).read()

    def clear(self):
        urllib.request.urlopen(urllib.request.Request(f"{self.stand_in}/__admin/clear", data=b"", method="POST"), timeout=5).read()
        for ref in run("git", "for-each-ref", "--format=%(refname)", "refs/tags", cwd=self.remote).stdout.split():
            run("git", "update-ref", "-d", ref, cwd=self.remote)

    def tag(self, tag):
        run("git", "push", "-q", str(self.remote), f"{self.commit}:refs/tags/{tag}", cwd=self.work)

    def release_beta(self, *args, stand_in=True, remote=None, dry=True):
        env = {"PATH": f"{self.bin}:/usr/local/bin:/usr/bin:/bin", "HOME": str(self.home), "LANG": "C.UTF-8",
               "GH_TOKEN": "not-a-token", "GIT_TERMINAL_PROMPT": "0", "GIT_CONFIG_GLOBAL": GIT["GIT_CONFIG_GLOBAL"],
               "GIT_CONFIG_NOSYSTEM": "1"}
        if stand_in:
            env["RELEASE_STAND_IN"] = self.stand_in
            env["RELEASE_REMOTE"] = str(self.remote) if remote is None else remote
        notes = self.dir / "notes.md"
        notes.write_text("Made-up notes.\n")
        done = run("scripts/release-beta", *(["--dry-run"] if dry else []), *args, str(notes),
                   cwd=self.work, env=env, check=False)
        return done.returncode, done.stdout + done.stderr

    def close(self):
        """The stand-in stopped by the handle this rig holds, and the folder removed. (Safe to run
        twice, and on a rig built only in part.)"""
        if self.standin is not None and self.standin.poll() is None:
            self.standin.terminate()
            try:
                self.standin.wait(10)
            except subprocess.TimeoutExpired:
                self.standin.kill()
                self.standin.wait(10)
        if self.log is not None:
            self.log.close()
        shutil.rmtree(self.dir, ignore_errors=True)


@unittest.skipIf(standin_path() is None, NO_STAND_IN)
class ReleaseBetaChecks(unittest.TestCase):
    rig = None

    @classmethod
    def setUpClass(cls):
        cls.rig = Rig()

    @classmethod
    def tearDownClass(cls):
        if cls.rig:
            cls.rig.close()

    def setUp(self):
        rig = self.rig
        rig.clear()
        rig.no_receipt()
        rig.handed_out("1.0.0")
        rig.cargo_version("0.41.30")
        rig.publish("v0.41.29", prerelease=False)
        rig.publish("v0.41.30")
        rig.publish("nightly")
        rig.receipt()

    def tearDown(self):
        self.assertFalse(self.rig.gh_calls.exists(), "gh was called: " + (self.rig.gh_calls.read_text() if self.rig.gh_calls.exists() else ""))

    def passes(self, *args):
        code, said = self.rig.release_beta(*args)
        self.assertEqual(code, 0, said)
        return said

    def refuses(self, words, *args, **kwargs):
        code, said = self.rig.release_beta(*args, **kwargs)
        self.assertNotEqual(code, 0, said)
        self.assertIn(words, said)
        self.assertNotIn("All checks passed", said)
        return said

    # ---- a version given --------------------------------------------------------------------
    def test_a_version_above_everything_published_with_the_gate_passed_is_built_as_that_version(self):
        said = self.passes("--one-host", "0.41.31")
        self.assertIn(f"All checks passed for 0.41.31 at {self.rig.commit}", said)
        self.assertIn("highest published: 0.41.30", said)
        self.assertIn("built as 0.41.31 (Cargo.toml says 0.41.30", said)
        self.assertIn("scripts/package-windows --one-host --version 0.41.31", said)
        self.assertIn("NexusMusic-Setup-0.41.31.exe", said)
        self.assertIn("refs/tags/v0.41.31", said)
        self.assertIn("--title Nexus\\ Music\\ 0.41.31\\ \\(beta\\)", said)
        self.assertNotIn("scripts/check", said.split("Would now")[1])

    def test_a_version_not_in_the_form_is_refused(self):
        for wrong in ("0.41", "v0.41.31", "0.41.031", "0.41.31.1", "0.41.31-beta", "0.41.65536", "1.2.x"):
            with self.subTest(wrong):
                self.refuses("isn't three plain numbers", "--one-host", wrong)

    def test_a_version_published_already_or_below_the_highest_is_refused(self):
        self.refuses("Version 0.41.30 is already released. Give a higher version.", "0.41.30")
        self.refuses("Version 0.41.29 is already released.", "0.41.29")
        self.refuses("Version 0.41.28 isn't above 0.41.30, the highest already published. Give a higher version.", "0.41.28")
        self.refuses("isn't above 0.41.30", "0.9.99")

    def test_betas_count_as_published_and_numbers_compare_as_numbers(self):
        self.rig.publish("v0.41.100")
        self.refuses("Version 0.41.31 isn't above 0.41.100", "0.41.31")
        self.passes("0.41.101")

    def test_a_draft_is_not_published_but_its_version_is_taken(self):
        self.rig.publish("v0.41.40", draft=True)
        self.passes("0.41.31")
        self.refuses("Version 0.41.40 is already released.", "0.41.40")

    def test_a_tag_on_github_without_a_release_is_refused(self):
        self.rig.tag("v0.41.31")
        self.refuses("Version 0.41.31 already has a tag on GitHub (a beta, perhaps). Give a higher version.", "0.41.31")

    def test_explicit_gate_failure_also_blocks_an_unversioned_beta(self):
        self.rig.receipt(verdict="FAIL")
        self.refuses("says FAIL")

    def test_without_a_passed_gate_on_exactly_this_commit_nothing_is_built(self):
        self.rig.no_receipt()
        self.refuses(f"No passed full gate on exactly {self.rig.commit}: there is no", "0.41.31")
        for receipt in (dict(verdict="FAIL"), dict(commit="0" * 40), dict(mode="round"), dict(repo="phone")):
            with self.subTest(**receipt):
                self.rig.receipt(**receipt)
                self.refuses(f"No passed full gate on exactly {self.rig.commit}", "0.41.31")

    def test_a_commit_not_pushed_is_refused(self):
        run("git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-q", "--allow-empty",
            "-m", "not pushed", cwd=self.rig.work)
        unpushed = run("git", "rev-parse", "HEAD", cwd=self.rig.work).stdout.strip()
        (self.rig.receipts / f"{unpushed}.windows.full").write_text(f"repo=windows\ncommit={unpushed}\nmode=full\nverdict=PASS\n")
        try:
            self.refuses("This commit isn't what's on GitHub's", "0.41.31")
        finally:
            run("git", "reset", "-q", "--hard", "HEAD~1", cwd=self.rig.work)

    def test_cargo_tomls_number_does_not_limit_a_given_one(self):
        # (The rule: above every version published; Cargo.toml's own number is never compared
        # with an installed copy's unless it is published, and then it is checked itself.)
        self.rig.cargo_version("0.42.0")
        self.rig.receipt()
        said = self.passes("0.41.31")
        self.assertIn("Cargo.toml says 0.42.0", said)

    # ---- the old way, without a version ----------------------------------------------------------
    def test_without_a_version_cargo_tomls_is_used_as_before(self):
        self.refuses("Version 0.41.30 is already released. Bump the version in Cargo.toml.", "--one-host")
        self.rig.cargo_version("0.41.31")
        said = self.passes("--one-host")
        self.assertIn("All checks passed for 0.41.31", said)
        self.assertNotIn("--version", said)
        # No receipt for the new commit: as before, the checks and tests are run, not refused.
        self.assertIn("scripts/check", said.split("Would now")[1])
        self.rig.receipt()
        self.assertNotIn("scripts/check", self.passes("--one-host").split("Would now")[1])

    # ---- 1.x is not published before the live switch ------------------------------------------------
    # (Every case has all else a beta needs: the gate's PASS on this commit, the branch pushed and a
    # number above every one published. Only the stop is left to refuse it.)
    STOPPED = "1.x is not published before the live switch"
    WORD = "--owner-said-publish="

    def one_x(self):
        self.rig.cargo_version("1.0.0")
        self.rig.receipt()

    def test_a_1x_beta_with_all_else_in_order_is_refused(self):
        self.one_x()
        for args in (["1.0.0"], ["--one-host", "1.0.1"], ["2.0.0"], [], ["--one-host"]):
            with self.subTest(args=args):
                said = self.refuses(self.STOPPED, *args)
                self.assertIn("Nothing was built or published.", said)
                self.assertNotIn(self.WORD, said, "the refusal must not hand over the way round it")

    def test_a_1x_beta_for_real_is_refused_before_github_is_asked(self):
        self.one_x()
        said = self.refuses(self.STOPPED, "1.0.0", dry=False, stand_in=False)
        self.assertNotIn("Couldn't ask GitHub", said)

    def test_the_owners_word_is_for_the_very_version_published(self):
        self.one_x()
        said = self.passes(self.WORD + "1.0.1", "--one-host", "1.0.1")
        self.assertIn(f"All checks passed for 1.0.1 at {self.rig.commit}", said)
        self.assertIn("1.x, on the owner's word for 1.0.1", said)
        self.rig.cargo_version("1.0.1")
        self.rig.receipt()
        self.assertIn("All checks passed for 1.0.1", self.passes(self.WORD + "1.0.1"), "Cargo.toml's own number")
        for word, args in (("1.0.1", ["1.0.2"]), ("1.0.0", ["1.0.1"]), ("1.0.2", []), ("1", ["1.0.1"]), ("", ["1.0.1"]),
                           ("yes", ["1.0.1"]), ("1.0.10", ["1.0.1"]), ("1.0.*", ["1.0.1"])):
            with self.subTest(word=word, args=args):
                self.refuses("The owner's word was given for", self.WORD + word, *args)
        self.refuses("Unknown option", self.WORD[:-1], "1.0.1")
        self.refuses("given twice", self.WORD + "1.0.1", self.WORD + "1.0.1", "1.0.1")

    def test_the_word_takes_the_place_of_no_other_check(self):
        self.one_x()
        self.rig.no_receipt()
        self.refuses("No passed full gate on exactly", self.WORD + "1.0.1", "1.0.1")
        self.rig.receipt()
        self.rig.publish("v1.0.1")
        self.refuses("Version 1.0.1 is already released.", self.WORD + "1.0.1", "1.0.1")
        self.rig.publish("v1.0.3")
        self.refuses("Version 1.0.2 isn't above 1.0.3", self.WORD + "1.0.2", "1.0.2")

    def test_a_number_handed_out_privately_is_never_published_whatever_is_said(self):
        """Whoever has it would never be offered what was published under it, or under a lower one."""
        self.one_x()
        self.refuses("1.0.0 was handed out privately", self.WORD + "1.0.0")
        self.refuses("1.0.0 was handed out privately", self.WORD + "1.0.0", "1.0.0")
        self.passes(self.WORD + "1.0.1", "1.0.1")
        self.rig.handed_out("1.0.0", "1.0.10", "1.0.9")
        self.rig.receipt()
        for version in ("1.0.0", "1.0.9", "1.0.10", "1.0.2"):
            with self.subTest(version=version):
                self.refuses("1.0.10 was handed out privately", self.WORD + version, version)
        self.passes(self.WORD + "1.0.11", "1.0.11")
        self.rig.handed_out()
        self.rig.receipt()
        self.refuses("Couldn't read which versions were handed out", self.WORD + "1.0.11", "1.0.11")

    def test_a_line_of_that_list_that_cannot_be_read_stops_the_run(self):
        """Passed over in silence, its number would count as never handed out."""
        self.one_x()
        for line in ("1.0.3 ", " 1.0.3", "1.0.3 # for a PC", "v1.0.3", "1.0.3-beta", "1.0", "1.0.03", "0.41.40", "1.0.3\r", " "):
            with self.subTest(line=line):
                self.rig.handed_out("1.0.0", line, "1.0.1")
                self.rig.receipt()
                self.refuses("a line in scripts/handed-out that isn't a version", self.WORD + "1.0.4", "1.0.4")
        self.rig.handed_out("1.0.0", "", "# another", "1.0.3")
        self.rig.receipt()
        self.passes(self.WORD + "1.0.4", "1.0.4")

    def test_neither_line_goes_out_under_the_others_number_whatever_is_said(self):
        self.one_x()
        self.refuses("Cargo.toml says 1.0.0", "0.41.31")
        self.refuses("Cargo.toml says 1.0.0", self.WORD + "0.41.31", "0.41.31")
        self.rig.cargo_version("0.41.30")
        self.rig.receipt()
        self.refuses("Cargo.toml says 0.41.30", "1.0.0")
        self.refuses("Cargo.toml says 0.41.30", self.WORD + "1.0.0", "1.0.0")

    def test_the_word_has_no_place_in_0x(self):
        self.refuses("is for 1.x only", self.WORD + "0.41.31", "0.41.31")

    def test_this_tree_as_it_stands_is_refused(self):
        # (setUp gives the scratch clone a 0.x number; here it has the one this commit really has.)
        real = run("git", "show", "HEAD:Cargo.toml", cwd=TREE).stdout
        version = next(line for line in real.splitlines() if line.startswith("version")).split('"')[1]
        self.assertFalse(version.startswith("0."), "this is the 1.x line")
        self.rig.cargo_version(version)
        self.rig.receipt()
        self.refuses(self.STOPPED)
        # 1.0.0 is what is handed out for the test period.
        self.assertIn("1.0.0", (TREE / "scripts/handed-out").read_text().splitlines())

    # ---- the stand-in is for tests only -------------------------------------------------------------
    def test_the_stand_in_is_only_for_a_dry_run_and_a_local_remote(self):
        self.refuses("give --dry-run", "0.41.31", dry=False)
        self.refuses("RELEASE_REMOTE is a local git repository", "0.41.31", remote="origin")
        self.refuses("RELEASE_REMOTE is a local git repository", "0.41.31", remote="https://example.invalid/r.git")

    def test_options_after_the_version_are_refused(self):
        self.refuses("Unknown option", "--two-host", "0.41.31")
        self.refuses("Give the options first, then the version", "0.41.31", "--one-host")


class WhereTheStandInComesFrom(unittest.TestCase):
    """NEXUS_GITHUB_STANDIN if set, else the phone line tree's, and never another tree's (I1b fix round 1)."""

    def test_only_the_named_place_or_the_line_tree(self):
        with tempfile.TemporaryDirectory() as folder:
            mine = Path(folder) / "standin.py"
            mine.write_text("# made-up\n")
            before = os.environ.get("NEXUS_GITHUB_STANDIN")
            try:
                os.environ["NEXUS_GITHUB_STANDIN"] = str(mine)
                self.assertEqual(standin_path(), mine)
                os.environ["NEXUS_GITHUB_STANDIN"] = str(Path(folder) / "missing.py")
                self.assertIsNone(standin_path())
                del os.environ["NEXUS_GITHUB_STANDIN"]
                self.assertEqual(standin_path(), LINE_STANDIN if LINE_STANDIN.is_file() else None)
            finally:
                if before is None:
                    os.environ.pop("NEXUS_GITHUB_STANDIN", None)
                else:
                    os.environ["NEXUS_GITHUB_STANDIN"] = before
        self.assertEqual(LINE_STANDIN, Path.home() / ".cache/nexus-music-android/trees/nexus-build/tools/github/standin.py")


class PackageWindowsArguments(unittest.TestCase):
    """scripts/package-windows refuses a version not in the form before anything is built (a
    `docker` first on PATH records any call)."""

    def test_a_version_not_in_the_form_builds_nothing(self):
        with tempfile.TemporaryDirectory() as folder:
            calls = Path(folder) / "docker-calls"
            docker = Path(folder) / "docker"
            docker.write_text(f"#!/bin/sh\necho \"$@\" >> {calls}\nexit 97\n")
            docker.chmod(0o755)
            env = {"PATH": f"{folder}:/usr/local/bin:/usr/bin:/bin", "HOME": folder, "LANG": "C.UTF-8"}
            for args in (["--version", "0.41"], ["--version", "v0.41.31"], ["--version", "0.41.031"],
                         ["--version", "0.41.65536"], ["--version"], ["--version", ""], ["--one-host", "0.41.31"], ["--bogus"]):
                with self.subTest(args=args):
                    done = run(str(TREE / "scripts/package-windows"), *args, env=env, check=False)
                    self.assertNotEqual(done.returncode, 0, done.stdout + done.stderr)
                    self.assertFalse(calls.exists(), f"{args}: docker was called")


if standin_path() is None:
    print("\n" + "*" * 100 + "\n" + NO_STAND_IN + "\n" + "*" * 100 + "\n", file=sys.stderr, flush=True)

if __name__ == "__main__":
    unittest.main()
