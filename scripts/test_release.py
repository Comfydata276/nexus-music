#!/usr/bin/env python3
"""scripts/release (a Stable release) run whole, its checks and its steps, with everything outside
it a stand-in (I1b): never GitHub, never a build, never a publish.

    python3 -I scripts/test_release.py [-v]

Each case runs the script under test (this tree's scripts/release, or RELEASE_UNDER_TEST: give it
the script as it was before I1b, `git show beaf21fd:scripts/release`, to see that every case that
passed before passes the same way) in a scratch clone of this repository with:
  - git told that the repository's GitHub address is a local bare repository (its main branch and
    tags), and that any other github.com address is a folder that does not exist;
  - a `gh` first on PATH that answers from the case's list of releases (`release view`, and the
    `api` listing of releases) and records every call, `release create` included, publishing
    nothing;
  - stand-ins for scripts/check, scripts/dx and scripts/package-windows in the clone that record
    their calls (and the shared compile cache's setting), the last leaving two made-up installers
    in dist/.
Every git call, the setup's and the script's, reads the rig's own settings (a scratch HOME and
GIT_CONFIG_GLOBAL, no system file), never the person's. The scratch folder is removed however the
run ends (a rig built in part, a failure, Ctrl+C, SIGTERM); one left by a killed run is removed by
the next run after a day.
The steps it takes are compared call by call: the same as before I1b in every case that passed
before, and nothing built or published in every case that is refused."""
import atexit
import os
import shutil
import signal
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path

TREE = Path(__file__).resolve().parent.parent
REPO = "Comfydata276/nexus-music"

GH = r'''#!/usr/bin/env bash
# Stand-in for gh: releases come from $RIG/releases ("<tag> draft|-" lines); every call is recorded.
printf 'gh %s\n' "$*" >> "$RIG/calls"
case "$1 $2" in
  "release view")
    awk -v t="$3" '$1 == t { found=1 } END { exit !found }' "$RIG/releases" && exit 0
    echo "release not found" >&2; exit 1 ;;
  "release create") exit 0 ;;
esac
if [ "$1" = api ]; then
  [ -e "$RIG/api-fails" ] && { echo "HTTP 502" >&2; exit 1; }
  case "$*" in
    *"repos/{owner}/{repo}/releases?per_page=100"*'--jq .[] | "\(.tag_name) \(if .draft then "draft" else "-" end)"'*)
      cat "$RIG/releases"; exit 0 ;;
  esac
fi
echo "stand-in gh: not a call scripts/release makes: $*" >&2
exit 97
'''

STEP = r'''#!/usr/bin/env bash
# Stand-in for scripts/{name}: records the call.
printf '{name} %s (NEXUS_SCCACHE=%s)\n' "$*" "${{NEXUS_SCCACHE-unset}}" >> "$RIG/calls"
'''

PACKAGE = STEP + r'''cd "$(dirname "$0")/.."
version="$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)"
mkdir -p dist
echo made-up > "dist/NexusMusic-Setup-$version.exe"
echo made-up > "dist/NexusMusic-$version-portable.exe"
'''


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


def run(*args, cwd=None, env=None, check=True):
    """A command; git, unless told otherwise, with the rig's own settings and none of the person's."""
    if env is None and args[0] == "git" and GIT:
        env = GIT
    done = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True)
    if check and done.returncode:
        raise RuntimeError(f"{args}: {done.returncode}\n{done.stdout}\n{done.stderr}")
    return done


class Rig:
    """One scratch clone, remote and fake HOME for all the cases."""

    def __init__(self):
        swept("release-test-")
        self.dir = Path(tempfile.mkdtemp(prefix="release-test-"))
        on_every_way_out(self.close)
        try:
            self.build()
        except BaseException:
            self.close()
            raise

    def build(self):
        self.home = self.dir / "home"
        self.home.mkdir()
        GIT.clear()
        GIT.update(scratch_git(self.home))
        self.bin = self.dir / "bin"
        self.bin.mkdir()
        (self.bin / "gh").write_text(GH)
        (self.bin / "gh").chmod(0o755)
        self.calls = self.dir / "calls"
        self.releases = self.dir / "releases"
        self.remote = self.dir / "remote.git"
        run("git", "init", "-q", "--bare", str(self.remote))
        self.work = self.dir / "work"
        run("git", "clone", "-q", "--no-checkout", str(TREE), str(self.work))
        run("git", "checkout", "-q", "-B", "main", run("git", "rev-parse", "HEAD", cwd=TREE).stdout.strip(), cwd=self.work)
        under_test = Path(os.environ.get("RELEASE_UNDER_TEST", TREE / "scripts/release"))
        shutil.copy2(under_test, self.work / "scripts/release")
        (self.work / "scripts/release").chmod(0o755)
        for name, text in (("check", STEP), ("dx", STEP), ("package-windows", PACKAGE)):
            path = self.work / "scripts" / name
            path.write_text(text.replace("{name}", name).replace("{{", "{").replace("}}", "}"))
            path.chmod(0o755)
        run("git", "remote", "set-url", "origin", f"https://github.com/{REPO}.git", cwd=self.work)
        # The repository's GitHub address is the local remote; anything else on github.com goes nowhere.
        run("git", "config", f"url.{self.remote}.insteadOf", f"https://github.com/{REPO}.git", cwd=self.work)
        run("git", "config", f"url.{self.dir}/no-github/.insteadOf", "https://github.com/", cwd=self.work)
        self.notes = self.dir / "notes.md"
        self.notes.write_text("Made-up notes.\n")
        self.commit_all("the script under test and its stand-in steps")

    def commit_all(self, message, push=True):
        run("git", "add", "-A", cwd=self.work)
        run("git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid", "commit", "-q", "--allow-empty",
            "-m", message, cwd=self.work)
        self.commit = run("git", "rev-parse", "HEAD", cwd=self.work).stdout.strip()
        if push:
            run("git", "push", "-q", "--force", str(self.remote), "HEAD:refs/heads/main", cwd=self.work)

    def cargo_version(self, version):
        toml = self.work / "Cargo.toml"
        lines = toml.read_text().splitlines(keepends=True)
        at = next(i for i, line in enumerate(lines) if line.startswith("version = "))
        lines[at] = f'version = "{version}"\n'
        toml.write_text("".join(lines))
        self.commit_all(f"Cargo.toml says {version}")
        self.version = version

    def handed_out(self, *versions):
        """The list of numbers handed out privately, committed; with none given, no such list."""
        listed = self.work / "scripts/handed-out"
        listed.unlink(missing_ok=True)
        if versions:
            listed.write_text("# made-up\n" + "".join(version + "\n" for version in versions))
        self.commit_all("handed out")

    def published(self, *releases):
        """Each "<tag>" (a release or beta) or "<tag> draft"."""
        self.releases.write_text("".join((r if " " in r else r + " -") + "\n" for r in releases))

    def tag(self, tag):
        run("git", "push", "-q", str(self.remote), f"{self.commit}:refs/tags/{tag}", cwd=self.work)

    def clear(self):
        for ref in run("git", "for-each-ref", "--format=%(refname)", "refs/tags", cwd=self.remote).stdout.split():
            run("git", "update-ref", "-d", ref, cwd=self.remote)
        self.calls.unlink(missing_ok=True)
        (self.dir / "api-fails").unlink(missing_ok=True)
        shutil.rmtree(self.work / "dist", ignore_errors=True)

    def release(self, *args):
        self.calls.unlink(missing_ok=True)
        env = {"PATH": f"{self.bin}:/usr/local/bin:/usr/bin:/bin", "HOME": str(self.home), "LANG": "C.UTF-8",
               "RIG": str(self.dir), "GH_TOKEN": "not-a-token", "GIT_TERMINAL_PROMPT": "0",
               "GIT_CONFIG_GLOBAL": GIT["GIT_CONFIG_GLOBAL"], "GIT_CONFIG_NOSYSTEM": "1"}
        done = run("scripts/release", *args, cwd=self.work, env=env, check=False)
        calls = self.calls.read_text().splitlines() if self.calls.exists() else []
        return done.returncode, done.stdout + done.stderr, calls

    def close(self):
        """(Safe to run twice, and on a rig built only in part.)"""
        shutil.rmtree(self.dir, ignore_errors=True)


class Release(unittest.TestCase):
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
        rig.handed_out("1.0.0")
        rig.cargo_version("0.41.33")
        # Stable 0.41.30, then two betas (I1: betas no longer move Cargo.toml), and a tag not a version.
        rig.published("v0.41.32", "v0.41.31", "v0.41.30", "nightly")

    # What scripts/release did before I1b, call by call, for a release that passes.
    def steps(self, version, notes):
        tail = ["--notes-file", str(self.rig.notes)] if notes else ["--generate-notes"]
        return [f"gh release view v{version}",
                "check  (NEXUS_SCCACHE=unset)",
                "dx cargo test --workspace --quiet (NEXUS_SCCACHE=unset)",
                "package-windows  (NEXUS_SCCACHE=0)",
                " ".join(["gh release create", f"v{version}", f"dist/NexusMusic-Setup-{version}.exe",
                          f"dist/NexusMusic-{version}-portable.exe", "--target", self.rig.commit,
                          "--title", f"Nexus Music {version}", *tail])]

    @staticmethod
    def acting(calls):
        """The calls that do something: every call but the listing of releases (a read, new in I1b)."""
        return [c for c in calls if not c.startswith("gh api ")]

    def passes(self, *args):
        code, said, calls = self.rig.release(*args)
        self.assertEqual(code, 0, said)
        return said, calls

    def refuses(self, words, *args):
        code, said, calls = self.rig.release(*args)
        self.assertNotEqual(code, 0, said)
        self.assertIn(words, said)
        made = [c for c in calls if not c.startswith(("gh release view", "gh api "))]
        self.assertEqual(made, [], "refused, yet something was built or published")
        return said, calls

    def refuses_first(self, words, *args):
        """Refused before anything is asked of GitHub or built."""
        said, calls = self.refuses(words, *args)
        self.assertEqual(calls, [], "something was asked of GitHub first")
        self.assertIn("Nothing was built or published.", said)

    # ---- every case that passed before I1b passes the same way ---------------------------------
    def test_a_version_above_every_published_one_is_built_and_published_as_before(self):
        said, calls = self.passes(str(self.rig.notes))
        self.assertEqual(self.acting(calls), self.steps("0.41.33", notes=True), said)

    def test_explicit_gate_failure_blocks_stable(self):
        path = self.rig.home / ".cache/nexus-music-android/gates/receipts" / f"{self.rig.commit}.windows.full"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"repo=windows\ncommit={self.rig.commit}\nmode=full\nverdict=FAIL\n")
        self.addCleanup(path.unlink)
        self.refuses_first("says FAIL")

    def test_without_notes_github_writes_them_as_before(self):
        said, calls = self.passes()
        self.assertEqual(self.acting(calls), self.steps("0.41.33", notes=False), said)

    def test_the_first_release_of_all_passes_as_before(self):
        self.rig.published()
        said, calls = self.passes(str(self.rig.notes))
        self.assertEqual(self.acting(calls), self.steps("0.41.33", notes=True), said)

    def test_versions_compare_as_numbers(self):
        self.rig.published("v0.41.99", "v0.40.120")
        self.rig.cargo_version("0.41.100")
        said, calls = self.passes(str(self.rig.notes))
        self.assertEqual(self.acting(calls), self.steps("0.41.100", notes=True), said)

    # ---- the refusals that were there before I1b -----------------------------------------------
    def test_a_version_already_released_is_refused(self):
        self.rig.cargo_version("0.41.32")
        self.refuses("Version 0.41.32 is already released. Bump the version in Cargo.toml.", str(self.rig.notes))

    def test_a_version_with_a_tag_but_no_release_is_refused(self):
        self.rig.tag("v0.41.33")
        self.refuses("Version 0.41.33 already has a tag on GitHub (a beta, perhaps).", str(self.rig.notes))

    def test_a_commit_not_on_main_or_a_changed_tree_is_refused(self):
        (self.rig.work / "stray.txt").write_text("not committed")
        try:
            self.refuses("There are uncommitted changes.", str(self.rig.notes))
        finally:
            (self.rig.work / "stray.txt").unlink()
        self.rig.commit_all("not pushed", push=False)
        try:
            self.refuses("This commit isn't what's on GitHub's main branch.", str(self.rig.notes))
        finally:
            run("git", "reset", "-q", "--hard", "HEAD~1", cwd=self.rig.work)

    # ---- I1b: above every version published, betas included ------------------------------------
    def test_a_version_below_a_published_beta_is_refused(self):
        # A gap in the betas' numbers: 0.41.31 was never used, but beta copies are on 0.41.32 and
        # would never be offered it.
        self.rig.published("v0.41.32", "v0.41.30")
        self.rig.cargo_version("0.41.31")
        self.refuses("Version 0.41.31 isn't above 0.41.32, the highest already published. Bump the version in Cargo.toml.",
                     str(self.rig.notes))

    def test_a_draft_or_a_tag_not_a_version_does_not_count_as_published(self):
        self.rig.published("v0.42.0 draft", "v0.41.32", "nightly", "v1.0")
        said, calls = self.passes(str(self.rig.notes))
        self.assertEqual(self.acting(calls), self.steps("0.41.33", notes=True), said)

    def test_when_the_releases_cannot_be_listed_nothing_is_published(self):
        (self.rig.dir / "api-fails").write_text("")
        self.refuses("Couldn't list the releases on GitHub. Nothing was published.", str(self.rig.notes))

    # ---- 1.x is not published before the live switch ------------------------------------------------
    STOPPED = "1.x is not published before the live switch"
    WORD = "--owner-said-publish="

    def test_a_1x_release_is_refused_before_anything_is_asked(self):
        for version in ("1.0.0", "1.4.2", "2.0.0", "1.0.0-beta"):
            self.rig.cargo_version(version)
            for args in ([str(self.rig.notes)], [], ["--dry-run", str(self.rig.notes)]):
                with self.subTest(version=version, args=args):
                    self.refuses_first(self.STOPPED, *args)
                    said, _ = self.refuses(self.STOPPED, *args)
                    self.assertNotIn(self.WORD, said, "the refusal must not hand over the way round it")

    def test_the_owners_word_is_for_the_very_version_published(self):
        self.rig.cargo_version("1.0.1")
        notes = str(self.rig.notes)
        said, calls = self.passes(self.WORD + "1.0.1", notes)
        self.assertEqual(self.acting(calls), self.steps("1.0.1", notes=True), said)
        said, calls = self.passes(notes, "--dry-run", self.WORD + "1.0.1")
        self.assertEqual(self.acting(calls), ["gh release view v1.0.1"], said)
        self.assertIn("1.x, on the owner's word for 1.0.1", said)
        for word in ("1.0.0", "1.0.10", "1.0", "1.0.*", "yes", ""):
            with self.subTest(word=word):
                self.refuses_first("The owner's word was given for", self.WORD + word, notes)
        self.refuses_first("Unknown option", self.WORD[:-1], notes)
        self.refuses_first("given twice", self.WORD + "1.0.1", self.WORD + "1.0.1", notes)

    def test_the_word_takes_the_place_of_no_other_check_and_has_no_place_in_0x(self):
        self.refuses_first("is for 1.x only", self.WORD + "0.41.33", str(self.rig.notes))
        self.rig.cargo_version("1.0.1")
        self.rig.published("v1.0.1")
        self.refuses("Version 1.0.1 is already released.", self.WORD + "1.0.1", str(self.rig.notes))
        self.rig.published("v1.0.2")
        self.refuses("isn't above 1.0.2", self.WORD + "1.0.1", str(self.rig.notes))

    def test_a_number_handed_out_privately_is_never_published_whatever_is_said(self):
        notes = str(self.rig.notes)
        self.rig.cargo_version("1.0.0")
        self.refuses_first("1.0.0 was handed out privately", self.WORD + "1.0.0", notes)
        self.refuses_first("1.0.0 was handed out privately", self.WORD + "1.0.0", "--dry-run", notes)
        self.rig.cargo_version("1.0.10")
        self.passes(self.WORD + "1.0.10", "--dry-run", notes)
        self.rig.handed_out("1.0.0", "1.0.10", "1.0.9")
        self.refuses_first("1.0.10 was handed out privately", self.WORD + "1.0.10", notes)
        self.rig.cargo_version("1.0.2")
        self.refuses_first("1.0.10 was handed out privately", self.WORD + "1.0.2", notes)
        self.rig.handed_out()
        self.refuses_first("Couldn't read which versions were handed out", self.WORD + "1.0.2", notes)

    def test_a_line_of_that_list_that_cannot_be_read_stops_the_run(self):
        """Passed over in silence, its number would count as never handed out."""
        notes = str(self.rig.notes)
        self.rig.cargo_version("1.0.4")
        for line in ("1.0.3 ", " 1.0.3", "1.0.3 # for a PC", "v1.0.3", "1.0.3-beta", "1.0", "1.0.03", "0.41.40", "1.0.3\r", " "):
            with self.subTest(line=line):
                self.rig.handed_out("1.0.0", line, "1.0.1")
                self.refuses_first("a line in scripts/handed-out that isn't a version", self.WORD + "1.0.4", "--dry-run", notes)
        self.rig.handed_out("1.0.0", "", "# another", "1.0.3")
        self.passes(self.WORD + "1.0.4", "--dry-run", notes)

    # ---- I1b: a dry run makes every check and stops ---------------------------------------------
    def test_a_dry_run_checks_everything_and_builds_and_publishes_nothing(self):
        said, calls = self.passes("--dry-run", str(self.rig.notes))
        self.assertEqual(self.acting(calls), ["gh release view v0.41.33"], said)
        self.assertIn(f"All checks passed for 0.41.33 at {self.rig.commit} (highest published: 0.41.32).", said)
        self.assertIn("NEXUS_SCCACHE=0 scripts/package-windows", said)
        self.assertIn(f"gh release create v0.41.33 dist/NexusMusic-Setup-0.41.33.exe dist/NexusMusic-0.41.33-portable.exe "
                      f"--target {self.rig.commit} --title Nexus\\ Music\\ 0.41.33 --notes-file", said)
        self.assertFalse((self.rig.work / "dist").exists(), "a dry run built something")
        self.rig.published("v0.41.32", "v0.41.30")
        self.rig.cargo_version("0.41.31")
        self.refuses("isn't above 0.41.32", "--dry-run", str(self.rig.notes))

    # ---- I1b fix round 1: the options anywhere, each spelled exactly so; the notes file checked --------
    def test_a_dry_run_asked_for_after_the_notes_publishes_nothing(self):
        said, calls = self.passes(str(self.rig.notes), "--dry-run")
        self.assertEqual(self.acting(calls), ["gh release view v0.41.33"], said)
        self.assertIn("All checks passed for 0.41.33", said)
        self.assertFalse((self.rig.work / "dist").exists(), "a dry run built something")

    def test_an_option_not_spelled_exactly_so_is_refused_before_anything_is_asked(self):
        notes = str(self.rig.notes)
        for args, bad in ((["--dryrun", notes], "--dryrun"), (["-n", notes], "-n"), ([notes, "--dry_run"], "--dry_run"),
                          (["--", notes], "--")):
            with self.subTest(args=args):
                self.refuses_first(f"Unknown option {bad}.", *args)
        self.refuses_first("--dry-run given twice.", "--dry-run", "--dry-run", notes)

    def test_two_notes_files_are_refused(self):
        other = self.rig.dir / "other.md"
        other.write_text("More made-up notes.\n")
        self.refuses_first("Give one notes file at most.", str(self.rig.notes), str(other))

    def test_a_notes_file_that_is_missing_or_empty_is_refused_in_a_dry_run_too(self):
        empty = self.rig.dir / "empty.md"
        empty.write_text("")
        missing = str(self.rig.dir / "missing.md")
        for args in (["--dry-run", missing], [missing], ["--dry-run", str(empty)], ["--dry-run", str(self.rig.dir)], ["--dry-run", ""]):
            with self.subTest(args=args):
                self.refuses_first("isn't a file with the release notes in it.", *args)


if __name__ == "__main__":
    unittest.main()
