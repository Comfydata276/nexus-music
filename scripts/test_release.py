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
    nothing; a draft made by it is kept with the SHA-256 of each file, as GitHub gives them, and
    publishing that draft makes its tag in the local remote;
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
import hashlib
import json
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
# What the stand-in build puts in each file, and the first digits of its SHA-256, as the command that
# publishes a draft names the build that was walked.
MADE_UP = "made-up\n"
def digits(text): return hashlib.sha256(text.encode()).hexdigest()[:12]

GH = r'''#!/usr/bin/env bash
# Stand-in for gh: releases come from $RIG/releases ("<tag> draft|-" lines); every call is recorded.
printf 'gh %s\n' "$*" >> "$RIG/calls"
case "$1 $2 $*" in
  *--draft*|*--slurp*|*PATCH*|*releases/latest*) exec python3 -I "$RIG/bin/drafts" "$@" ;;
  "release view "*isDraft*) exec python3 -I "$RIG/bin/drafts" "$@" ;;
esac
case "$1 $2" in
  "release view")
    awk -v t="$3" -v drafts="$([ -e "$RIG/view-misses-drafts" ] || echo 1)" '$1 == t && (drafts || $2 != "draft") { found=1 } END { exit !found }' "$RIG/releases" && exit 0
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

DRAFTS = r'''#!/usr/bin/env python3
# Stand-in for what GitHub does with drafts: $RIG/drafts.json, a list of releases as its API gives them.
import hashlib, json, os, subprocess, sys
rig, args = os.environ["RIG"], sys.argv[1:]
kept = os.path.join(rig, "drafts.json")
drafts = json.load(open(kept)) if os.path.exists(kept) else []
def keep():
    json.dump(drafts, open(kept, "w"))
def after(word):
    return args[args.index(word) + 1]
if args[:2] == ["release", "create"]:
    assets = [{"name": os.path.basename(f), "size": os.path.getsize(f), "state": "uploaded",
               "digest": "sha256:" + hashlib.sha256(open(f, "rb").read()).hexdigest()} for f in args[3:] if f.startswith("dist/")]
    drafts.append({"id": 700 + len(drafts), "tag_name": args[2], "draft": True, "prerelease": "--prerelease" in args,
                   "target_commitish": after("--target"), "assets": assets})
    spoil = os.path.join(rig, "upload-spoils")
    if os.path.exists(spoil):
        assets[0]["digest"] = "sha256:" + "0" * 64
    keep()
    print("https://github.invalid/releases/tag/untagged-made-up")
elif args[:2] == ["release", "view"]:
    print("true" if any(d["tag_name"] == args[2] and d["draft"] for d in drafts) else "false")
elif args == ["api", "--paginate", "--slurp", "repos/{owner}/{repo}/releases?per_page=100"]:
    if os.path.exists(os.path.join(rig, "api-fails")):
        sys.exit("HTTP 502")
    print(json.dumps([[{"id": 1, "tag_name": "v0.0.1", "draft": False, "assets": []}], drafts]))
elif args[:3] == ["api", "--method", "PATCH"]:
    if os.path.exists(os.path.join(rig, "patch-fails")):
        sys.exit("HTTP 502")
    draft = next(d for d in drafts if args[3] == "repos/{owner}/{repo}/releases/%d" % d["id"])
    assert args[4:] == ["-F", "draft=false", "-f", "make_latest=true"], args
    draft["draft"] = False
    keep()
    answer_lost = os.path.exists(os.path.join(rig, "patch-answer-lost"))
    at = open(os.path.join(rig, "tag-goes-to")).read() if os.path.exists(os.path.join(rig, "tag-goes-to")) else draft["target_commitish"]
    subprocess.run(["git", "--git-dir", os.path.join(rig, "remote.git"), "update-ref", "refs/tags/" + draft["tag_name"], at], check=True)
    if answer_lost:
        sys.exit("HTTP 502")
    print(json.dumps(draft))
elif args == ["api", "repos/{owner}/{repo}/releases/latest"]:
    if os.path.exists(os.path.join(rig, "another-is-latest")):
        print(json.dumps({"tag_name": "v0.40.14"}))
    else:
        print(json.dumps([d for d in drafts if not d["draft"]][-1]))
else:
    sys.exit("stand-in gh: not a call scripts/release makes of a draft: %s" % args)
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
# (Built again, the same version has other bytes.)
if [ -e "$RIG/build-says" ]; then cp "$RIG/build-says" "dist/NexusMusic-Setup-$version.exe"; fi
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
        (self.bin / "drafts").write_text(DRAFTS)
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
        if not (self.work / "Cargo.toml").read_text().split('\nversion = "')[1].startswith("0."):
            self.receipt()

    def receipt_path(self, commit=None):
        return self.home / ".cache/nexus-music-android/gates/receipts" / f"{commit or self.commit}.windows.full"

    def receipt(self, **other):
        """The full gate passed on the commit, as its receipt says (every 1.x commit of the rig has one)."""
        says = {"repo": "windows", "commit": self.commit, "mode": "full", "verdict": "PASS", **other}
        self.receipt_path().parent.mkdir(parents=True, exist_ok=True)
        self.receipt_path().write_text("".join(f"{key}={value}\n" for key, value in says.items()))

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
        for left in ("api-fails", "patch-fails", "upload-spoils", "tag-goes-to", "view-misses-drafts", "drafts.json",
                     "patch-answer-lost", "another-is-latest", "build-says"):
            (self.dir / left).unlink(missing_ok=True)
        shutil.rmtree(self.work / "dist", ignore_errors=True)

    def release(self, *args, **environment):
        self.calls.unlink(missing_ok=True)
        env = {"PATH": f"{self.bin}:/usr/local/bin:/usr/bin:/bin", "HOME": str(self.home), "LANG": "C.UTF-8",
               "RIG": str(self.dir), "GH_TOKEN": "not-a-token", "GIT_TERMINAL_PROMPT": "0",
               "GIT_CONFIG_GLOBAL": GIT["GIT_CONFIG_GLOBAL"], "GIT_CONFIG_NOSYSTEM": "1", **environment}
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

    # What scripts/release did before I1b, call by call, for a release that passes; since
    # RELEASE-TOOL-1X with one-host linking, and as a draft.
    def steps(self, version, notes):
        tail = ["--notes-file", str(self.rig.notes)] if notes else ["--generate-notes"]
        return [f"gh release view v{version}",
                "check  (NEXUS_SCCACHE=unset)",
                "dx cargo test --workspace --quiet (NEXUS_SCCACHE=unset)",
                "package-windows --one-host (NEXUS_SCCACHE=0)",
                " ".join(["gh release create", f"v{version}", f"dist/NexusMusic-Setup-{version}.exe",
                          f"dist/NexusMusic-{version}-portable.exe", "--target", self.rig.commit,
                          "--title", f"Nexus Music {version}", *tail, "--draft"])]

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
    def test_a_version_above_every_published_one_is_built_and_made_a_draft(self):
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


class Draft(Release):
    """RELEASE-TOOL-1X: a run only ever makes a draft, which no app is offered; a second run
    publishes that very draft, its files the ones that were built."""
    VERSION = "1.4.0"
    WORD = "--owner-said-publish=1.4.0"
    PUBLISH = ("--publish-draft=1.4.0", "--walked=" + digits(MADE_UP), WORD)

    def setUp(self):
        super().setUp()
        self.rig.cargo_version(self.VERSION)
        self.rig.published("v0.41.40", "v0.40.14")

    def drafted(self):
        """A draft made, and the run that made it: what it said."""
        said, calls = self.passes(self.WORD, str(self.rig.notes))
        self.assertEqual([c for c in calls if "PATCH" in c], [], "the run that builds published something")
        self.assertTrue(any(c.startswith("gh release create v1.4.0 ") and c.endswith(" --draft") for c in calls), calls)
        return said

    def drafts(self, change=None):
        kept = self.rig.dir / "drafts.json"
        drafts = json.loads(kept.read_text())
        if change:
            change(drafts)
            kept.write_text(json.dumps(drafts))
        return drafts

    def stays_a_draft(self, words, *args):
        code, said, calls = self.rig.release(*(args or self.PUBLISH))
        self.assertNotEqual(code, 0, said)
        self.assertIn(words, said)
        self.assertEqual([c for c in calls if "PATCH" in c or not c.startswith("gh api ")], [], "refused, yet something was done")

    # ---- making the draft ----------------------------------------------------------------------------
    def test_the_build_has_one_host_linking(self):
        code, said, calls = self.rig.release(self.WORD, str(self.rig.notes))
        self.assertEqual(code, 0, said)
        self.assertEqual([c for c in calls if c.startswith("package-windows")], ["package-windows --one-host (NEXUS_SCCACHE=0)"])
        said, _ = self.passes_dry(self.WORD)
        self.assertIn("NEXUS_SCCACHE=0 scripts/package-windows --one-host\n", said)

    def passes_dry(self, *args):
        self.rig.clear()
        return self.passes("--dry-run", *args)

    def test_a_run_makes_a_draft_and_ends_with_the_files_and_the_command_that_publishes_it(self):
        said = self.drafted()
        (draft,) = self.drafts()
        self.assertEqual((draft["draft"], draft["prerelease"], draft["target_commitish"]), (True, False, self.rig.commit))
        last = said.rstrip().splitlines()
        dist = self.rig.work / "dist"
        self.assertEqual([line.strip() for line in last[-4:]],
                         [str(dist / "NexusMusic-Setup-1.4.0.exe"), str(dist / "NexusMusic-1.4.0-portable.exe"),
                          "Once they have been walked, this publishes them, from this same folder:",
                          f"scripts/release --publish-draft=1.4.0 --walked={digits(MADE_UP)} --owner-said-publish=1.4.0"])
        self.assertIn(f"The installer's SHA-256: {hashlib.sha256(MADE_UP.encode()).hexdigest()}\n", said)

    def test_without_the_1x_line_the_command_has_no_owners_word(self):
        self.rig.cargo_version("0.41.41")
        said, _ = self.passes(str(self.rig.notes))
        self.assertEqual(said.rstrip().splitlines()[-1].strip(), f"scripts/release --publish-draft=0.41.41 --walked={digits(MADE_UP)}")

    def test_a_dry_run_makes_no_draft_and_keeps_no_hashes(self):
        said, calls = self.passes("--dry-run", self.WORD, str(self.rig.notes))
        self.assertEqual(self.acting(calls), ["gh release view v1.4.0"])
        self.assertIn(" --draft", said)
        self.assertFalse((self.rig.work / "dist").exists() or (self.rig.dir / "drafts.json").exists())

    def test_a_second_draft_of_a_version_is_refused(self):
        self.drafted()
        self.rig.published("v0.41.40", "v1.4.0 draft")
        self.refuses("There is already a draft of 1.4.0 on GitHub. Publish it with the command its run ended with, or delete it there first.", self.WORD, str(self.rig.notes))
        # (Also where looking a release up by its tag does not find drafts.)
        (self.rig.dir / "view-misses-drafts").write_text("")
        self.refuses("There is already a draft of 1.4.0 on GitHub. Publish it with the command its run ended with, or delete it there first.", self.WORD, str(self.rig.notes))

    def test_a_build_that_leaves_a_file_out_makes_no_draft(self):
        package = self.rig.work / "scripts/package-windows"
        before = package.read_text()
        package.write_text(before.replace('echo made-up > "dist/NexusMusic-Setup-$version.exe"', ":"))
        self.rig.commit_all("a build that leaves no installer")
        try:
            code, said, calls = self.rig.release(self.WORD, str(self.rig.notes))
        finally:
            package.write_text(before)
            self.rig.commit_all("as it was")
        self.assertNotEqual(code, 0, said)
        self.assertIn("The build left no dist/NexusMusic-Setup-1.4.0.exe", said)
        self.assertEqual([c for c in calls if "release create" in c], [])

    def test_a_draft_that_github_does_not_hold_as_built_is_said_at_once(self):
        (self.rig.dir / "upload-spoils").write_text("")
        code, said, _ = self.rig.release(self.WORD, str(self.rig.notes))
        self.assertNotEqual(code, 0, said)
        self.assertIn("NexusMusic-Setup-1.4.0.exe on GitHub isn't the file that was built", said)
        self.assertNotIn("this publishes them", said)

    # ---- publishing it ---------------------------------------------------------------------------------
    def test_the_draft_is_published_and_nothing_is_built(self):
        self.drafted()
        said, calls = self.passes(*self.PUBLISH)
        done = [c for c in calls if not c.startswith("gh api --paginate ")]
        self.assertEqual(done, ["gh api --method PATCH repos/{owner}/{repo}/releases/700 -F draft=false -f make_latest=true",
                                "gh api repos/{owner}/{repo}/releases/latest"])
        self.assertFalse(self.drafts()[0]["draft"])
        self.assertIn("1.4.0 is published", said)

    def test_the_tag_goes_on_the_commit_that_was_built_whatever_was_pushed_since(self):
        self.drafted()
        built = self.rig.commit
        self.rig.cargo_version("1.5.0")
        self.passes(*self.PUBLISH)
        tag = run("git", "rev-parse", "refs/tags/v1.4.0", cwd=self.rig.remote).stdout.strip()
        self.assertEqual(tag, built)

    def test_a_dry_run_of_publishing_checks_all_of_it_and_publishes_nothing(self):
        self.drafted()
        said, calls = self.passes("--dry-run", *self.PUBLISH)
        self.assertEqual([c for c in calls if not c.startswith("gh api --paginate ")], [])
        self.assertIn("All checks passed", said)
        self.assertTrue(self.drafts()[0]["draft"])
        self.drafts(lambda d: d[0]["assets"].pop())
        self.stays_a_draft("isn't on GitHub's draft", "--dry-run", *self.PUBLISH)

    def test_files_on_github_that_are_not_those_built_are_not_published(self):
        def other(d): d[0]["assets"][0]["digest"] = "sha256:" + "1" * 64
        def no_hash(d): d[0]["assets"][1]["digest"] = None
        def gone(d): del d[0]["assets"][0]
        def one_more(d): d[0]["assets"].append(dict(d[0]["assets"][0], name="NexusMusic-Setup-1.3.0.exe"))
        def doubled(d): d[0]["assets"].append(dict(d[0]["assets"][0]))
        def half(d): d[0]["assets"][0]["state"] = "starter"
        for change, words in ((other, "isn't the file that was built"), (no_hash, "isn't the file that was built"), (gone, "isn't on GitHub's draft"),
                              (one_more, "NexusMusic-Setup-1.3.0.exe on GitHub's draft wasn't built"), (doubled, "twice"), (half, "isn't the file that was built")):
            with self.subTest(change=change.__name__):
                self.rig.clear()
                self.drafted()
                self.drafts(change)
                self.stays_a_draft(words)

    def test_a_draft_that_is_not_the_one_made_is_not_published(self):
        def elsewhere(d): d[0]["target_commitish"] = "main"
        def a_beta(d): d[0]["prerelease"] = True
        def public(d): d[0]["draft"] = False
        def two(d): d.append(dict(d[0], id=900))
        def deleted(d): d.clear()
        for change, words in ((elsewhere, "isn't for the commit that was built"), (a_beta, "marked as a pre-release"), (public, "no draft of 1.4.0"),
                              (two, "2 drafts of 1.4.0"), (deleted, "no draft of 1.4.0")):
            with self.subTest(change=change.__name__):
                self.rig.clear()
                self.drafted()
                self.drafts(change)
                self.stays_a_draft(words)

    def test_a_built_file_changed_since_stops_it_and_one_tidied_away_does_not(self):
        self.drafted()
        built = self.rig.work / "dist/NexusMusic-1.4.0-portable.exe"
        built.write_text("another build\n")
        self.stays_a_draft("dist/NexusMusic-1.4.0-portable.exe isn't the file that was built")
        built.unlink()
        self.passes(*self.PUBLISH)

    def test_without_what_the_draft_run_kept_nothing_is_published(self):
        self.drafted()
        kept = self.rig.work / "dist/NexusMusic-1.4.0.draft"
        text = kept.read_text()
        for broken in (text.replace("version=1.4.0", "version=1.3.0"), text.replace(self.rig.commit, "main"), text + text,
                       "\n".join(text.splitlines()[:-1]) + "\n", ""):
            with self.subTest(broken=broken):
                kept.write_text(broken)
                self.stays_a_draft("doesn't read as this script wrote it")
        kept.unlink()
        self.stays_a_draft("no dist/NexusMusic-1.4.0.draft here")

    def test_what_was_published_or_handed_out_meanwhile_stops_it(self):
        self.drafted()
        self.rig.published("v0.41.40", "v1.4.1")
        self.stays_a_draft("isn't above 1.4.1")
        self.rig.published("v0.41.40")
        self.rig.tag("v1.4.0")
        self.stays_a_draft("already has a tag on GitHub")
        run("git", "update-ref", "-d", "refs/tags/v1.4.0", cwd=self.rig.remote)
        self.rig.handed_out("1.0.0", "1.4.0")
        self.stays_a_draft("1.4.0 was handed out privately")

    def test_a_failed_gate_or_a_commit_no_longer_on_main_stops_it(self):
        self.drafted()
        path = self.rig.home / ".cache/nexus-music-android/gates/receipts" / f"{self.rig.commit}.windows.full"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("verdict=FAIL\n")
        self.stays_a_draft("says FAIL")
        path.unlink()
        run("git", "reset", "-q", "--hard", "HEAD~1", cwd=self.rig.work)
        self.rig.commit_all("main without that commit")
        self.stays_a_draft("isn't on GitHub's main branch")

    def test_this_folder_is_as_github_has_main_or_nothing_is_published(self):
        """(The numbers handed out are read from it.)"""
        self.drafted()
        self.rig.commit_all("not pushed", push=False)
        try:
            self.stays_a_draft("This commit isn't what's on GitHub's main branch.")
        finally:
            run("git", "reset", "-q", "--hard", "HEAD~1", cwd=self.rig.work)

    def test_when_github_does_not_answer_nothing_is_published(self):
        self.drafted()
        (self.rig.dir / "api-fails").write_text("")
        self.stays_a_draft("Couldn't list the releases on GitHub.")

    def test_publishing_that_fails_or_goes_wrong_is_said(self):
        self.drafted()
        (self.rig.dir / "patch-fails").write_text("")
        code, said, _ = self.rig.release(*self.PUBLISH)
        self.assertNotEqual(code, 0, said)
        self.assertIn("Look at the release on GitHub", said)
        (self.rig.dir / "patch-fails").unlink()
        other = run("git", "rev-parse", "HEAD~1", cwd=self.rig.work).stdout.strip()
        (self.rig.dir / "tag-goes-to").write_text(other)
        code, said, _ = self.rig.release(*self.PUBLISH)
        self.assertNotEqual(code, 0, said)
        self.assertIn("IS published", said)

    # ---- RELEASE-TOOL-1X, round one (M1): the command says which build was walked ----------------------
    def test_the_command_of_a_first_build_never_publishes_a_second_one(self):
        """Made, walked and found wanting; the draft deleted, and the same number built again."""
        first = self.drafted().rstrip().splitlines()[-1].split()[1:]
        self.drafts(lambda d: d.clear())
        (self.rig.dir / "build-says").write_text("mended\n")
        second = self.drafted().rstrip().splitlines()[-1].split()[1:]
        self.stays_a_draft("isn't the build that was walked", *first)
        self.stays_a_draft("isn't the build that was walked", "--dry-run", *first)
        self.assertTrue(self.drafts()[0]["draft"])
        self.assertNotEqual(first, second)
        self.passes(*second)
        self.assertFalse(self.drafts()[0]["draft"])

    def test_the_build_walked_is_named_in_full_or_nothing_is_asked(self):
        self.drafted()
        publish, walked, word = self.PUBLISH
        self.refuses_first("Say which build was walked", publish, word)
        whole = hashlib.sha256(MADE_UP.encode()).hexdigest()
        for odd in ("", whole[:11], whole[:13], whole, whole[:12].upper(), "g" * 12, whole[:11] + "*", "." * 12):
            with self.subTest(walked=odd):
                self.refuses_first("isn't the first 12 digits of a SHA-256", publish, "--walked=" + odd, word)
        self.refuses_first("--walked given twice", publish, walked, walked, word)
        self.refuses_first("--walked is for --publish-draft", walked, word, str(self.rig.notes))

    def test_the_hash_is_said_in_the_dry_run_of_publishing_too(self):
        self.drafted()
        said, _ = self.passes("--dry-run", *self.PUBLISH)
        self.assertIn(f"The installer's SHA-256: {hashlib.sha256(MADE_UP.encode()).hexdigest()}\n", said)

    # ---- (S1): the same command once more, when it is out already -----------------------------------------
    def again(self, *args):
        """The publish command given again: what it said, and that it did nothing and never says to delete."""
        code, said, calls = self.rig.release(*args, *self.PUBLISH)
        self.assertEqual([c for c in calls if "PATCH" in c or not c.startswith("gh api ")], [])
        self.assertNotIn("delete", said.lower())
        return code, said

    def test_a_release_that_is_out_already_is_said_to_be_and_checked_again(self):
        self.drafted()
        (self.rig.dir / "patch-answer-lost").write_text("")
        code, said, _ = self.rig.release(*self.PUBLISH)
        self.assertNotEqual(code, 0, said)
        self.assertNotIn("delete", said.lower())
        for args in ([], ["--dry-run"]):
            with self.subTest(args=args):
                code, said = self.again(*args)
                self.assertEqual(code, 0, said)
                self.assertIn("1.4.0 is published already", said)
        (self.rig.dir / "another-is-latest").write_text("")
        code, said = self.again()
        self.assertNotEqual(code, 0, said)
        self.assertIn("GitHub doesn't give it as the latest release", said)

    def test_what_has_the_tag_but_is_not_this_release_is_said(self):
        def other_file(d): d[0]["assets"][0]["digest"] = "sha256:" + "1" * 64
        def one_more(d): d[0]["assets"].append(dict(d[0]["assets"][0], name="NexusMusic-Setup-1.3.0.exe"))
        def one_less(d): d[0]["assets"].pop()
        def a_beta(d): d[0]["prerelease"] = True
        def a_draft(d): d[0]["draft"] = True
        def nothing(d): d.clear()
        for change, words in ((other_file, "other files than the ones built here"), (one_more, "other files than the ones built here"),
                              (one_less, "other files than the ones built here"), (a_beta, "published as a beta"),
                              (a_draft, "no published release"), (nothing, "no published release")):
            with self.subTest(change=change.__name__):
                self.rig.clear()
                self.drafted()
                self.passes(*self.PUBLISH)
                self.drafts(change)
                code, said = self.again()
                self.assertNotEqual(code, 0, said)
                self.assertIn("already has a tag on GitHub", said)
                self.assertIn(words, said)
        with self.subTest("the tag on another commit"):
            self.rig.clear()
            self.drafted()
            other = run("git", "rev-parse", "HEAD~1", cwd=self.rig.work).stdout.strip()
            (self.rig.dir / "tag-goes-to").write_text(other)
            self.rig.release(*self.PUBLISH)
            code, said = self.again()
            self.assertNotEqual(code, 0, said)
            self.assertIn(f"on another commit than the one built ({other})", said)

    def test_when_the_releases_cannot_be_listed_what_has_the_tag_is_not_guessed(self):
        self.drafted()
        self.passes(*self.PUBLISH)
        (self.rig.dir / "api-fails").write_text("")
        code, said = self.again()
        self.assertNotEqual(code, 0, said)
        self.assertIn("Couldn't list the releases on GitHub.", said)

    # ---- (S2): 1.x only with the full gate passed on the very commit ----------------------------------------
    NOT_PASSED = (None, dict(commit="0" * 40), dict(mode="round"), dict(repo="phone"), dict(verdict="PASSED"))

    def test_a_1x_commit_without_a_passed_gate_is_neither_built_nor_published(self):
        for other in self.NOT_PASSED:
            with self.subTest(receipt=other):
                self.rig.receipt_path().unlink() if other is None else self.rig.receipt(**other)
                for args in ([], ["--dry-run"]):
                    self.refuses_first("No passed full gate on exactly", self.WORD, *args, str(self.rig.notes))
        self.rig.receipt()
        self.drafted()
        for other in self.NOT_PASSED:
            with self.subTest(publishing=True, receipt=other):
                self.rig.receipt_path().unlink() if other is None else self.rig.receipt(**other)
                self.stays_a_draft("No passed full gate on exactly")
        self.rig.receipt()
        self.passes(*self.PUBLISH)

    def test_a_0x_release_goes_without_a_receipt_as_before(self):
        self.rig.cargo_version("0.41.41")
        self.assertFalse(self.rig.receipt_path().exists())
        self.passes(str(self.rig.notes))

    # ---- (S3): nothing of the app's own is set from the caller's shell ---------------------------------------
    def test_a_setting_left_over_from_a_trial_build_is_refused(self):
        for left in ("-e NEXUS_BUILD_CHANNEL=beta", "--memory 11g -e NEXUS_MUSIC_ONE_HOST=0", "--env=NEXUS_RELEASE_VERSION=1.0.9"):
            for args in ([], ["--dry-run"]):
                with self.subTest(left=left, args=args):
                    code, said, calls = self.rig.release(self.WORD, *args, str(self.rig.notes), DX_DOCKER_ARGS=left)
                    self.assertNotEqual(code, 0, said)
                    self.assertIn("DX_DOCKER_ARGS sets something of the app's own", said)
                    self.assertEqual(calls, [])
        code, said, _ = self.rig.release(self.WORD, str(self.rig.notes), DX_DOCKER_ARGS="--memory 11g")
        self.assertEqual(code, 0, said)

    def test_publishing_is_asked_for_exactly_and_on_the_owners_word(self):
        self.drafted()
        for version in ("", "v1.4.0", "1.4", "1.04.0", "../1.4.0", "1.4.0 "):
            with self.subTest(version=version):
                self.refuses_first("isn't three plain numbers", f"--publish-draft={version}", self.WORD)
        self.refuses_first("1.x is not published before the live switch", "--publish-draft=1.4.0")
        self.refuses_first("The owner's word was given for", "--publish-draft=1.4.0", "--owner-said-publish=1.4.1")
        self.refuses_first("--publish-draft given twice", "--publish-draft=1.4.0", *self.PUBLISH)
        self.refuses_first("Unknown option", "--publish-draft", self.WORD)
        self.refuses_first("The draft has its notes", *self.PUBLISH, str(self.rig.notes))
        self.assertTrue(self.drafts()[0]["draft"])


# (Draft takes Release's rig and helpers, not its cases again.)
for _case in [name for name in dir(Release) if name.startswith("test_")]:
    if _case not in vars(Draft):
        setattr(Draft, _case, None)


if __name__ == "__main__":
    unittest.main()
