"""walks/line: the full set on the line itself, not only on delivered files. See walks/README.md.

    walks/line [--windows <commit or ref>] [--phone <commit or ref>] [--set all|local|linking]
               [--slot-wait <minutes>] [--own-kit]

For the heads of both lines (or the two commits given): builds the Windows app and the phone
APK the way a beta is built, with one-host linking on (`scripts/package-windows --one-host`;
Gradle `:app:assembleRelease -PnexusChannel=beta -PnexusOneHost=true`, signed with a
throwaway debug key of the kit's own, never the project's key), and the backend image from
the Windows commit; each build through the machine's queue (`build-turn`), and reused when one
was already made for the same commit. Then runs the set with the kit of the commits under test
(their `walks/`), writes the page to `<line dir>/<windows8>-<phone8>.md` and adds one line to
the board.

Safe with no one watching: all waiting is inside (the build queue; an emulator slot, waited
for up to --slot-wait minutes, after which the page says NOT RUN: no emulator slot); a lock so
two runs never overlap; full tear-down on any exit, SIGTERM and SIGHUP included.

Exit status: 0 every check passed; 1 a check failed or did not run; 4 not run at all (lock
held, no emulator slot, a build failed, too little disk). Never a release script, never the
project's signing key, nothing under the project's private configuration."""
import argparse
import fcntl
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

HOME = Path.home()
CACHE = HOME / ".cache" / "nexus-music-android"
ROOT = Path(os.environ.get("NEXUS_LINE_DIR", CACHE / "walks"))
BOARD = Path(os.environ.get("NEXUS_BOARD", CACHE / "briefs" / "nexus-build-bulletin.md"))
BUILD_TURN = Path(os.environ.get("NEXUS_BUILD_TURN", CACHE / "bin" / "build-turn"))
KIT = Path(__file__).resolve().parent            # this checkout's walks/kit
SLICE = os.environ.get("NEXUS_LINE_SLICE", "walks")
PORTS = os.environ.get("NEXUS_LINE_PORTS", "7300")   # apart from any engineer's walk on 7200
EMU_PORT = os.environ.get("NEXUS_LINE_EMU_PORT", "5576")
LINES = {"windows": os.environ.get("NEXUS_LINE_WINDOWS", "t3/nexus-step4"),
         "phone": os.environ.get("NEXUS_LINE_PHONE", "nexus-step4")}
MIN_FREE = 25 * 2**30
KEY_PASS = "android"    # Android's own well-known debug-key password: the key is a throwaway


class NotRun(Exception):
    """The run cannot happen: says why, for the page and the board."""


def log(line):
    print(f"line: {line}", flush=True)


def sh(*args, cwd=None, env=None, check=True, out=None, timeout=None):
    """Runs a command; with `out`, its output goes to that file (a build's log)."""
    if out is not None:
        with open(out, "a") as f:
            f.write(f"\n$ {' '.join(map(str, args))}\n")
            f.flush()
            child = subprocess.Popen(list(map(str, args)), cwd=cwd, env=env, stdout=f, stderr=subprocess.STDOUT)
            CHILDREN.append(child)
            try:
                code = child.wait(timeout=timeout)
            finally:
                CHILDREN.remove(child)
        if check and code:
            raise subprocess.CalledProcessError(code, args)
        return code
    return subprocess.run(list(map(str, args)), cwd=cwd, env=env, check=check, capture_output=True, text=True,
                          timeout=timeout)


CHILDREN = []


def free_disk():
    return shutil.disk_usage("/").free


# ---- the two repositories: kept mirrors, so no engineer's tree is touched -----------------
def origin_urls():
    """The Windows repository's address from this checkout; the phone's beside it."""
    windows = os.environ.get("NEXUS_LINE_WINDOWS_GIT")
    for where in (KIT, ROOT / "git" / "windows.git"):     # this checkout, else the kept mirror
        if not windows:
            said = sh("git", "-C", where, "remote", "get-url", "origin", check=False)
            windows = said.stdout.strip() if said.returncode == 0 else ""
    if not windows:
        raise NotRun("no address for the Windows repository: set NEXUS_LINE_WINDOWS_GIT")
    phone = os.environ.get("NEXUS_LINE_PHONE_GIT") or re.sub(r"nexus-music(\.git)?$", r"nexus-music-android\1", windows)
    return {"windows": windows, "phone": phone}


def mirror(name, url):
    """A bare copy of the repository's branches under <line dir>/git, fetched afresh."""
    path = ROOT / "git" / f"{name}.git"
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        sh("git", "init", "-q", "--bare", path)
        sh("git", "-C", path, "remote", "add", "origin", url)
    sh("git", "-C", path, "fetch", "-q", "--prune", "origin", "+refs/heads/*:refs/heads/*", timeout=600)
    return path


def resolve(repo, ref):
    try:
        return sh("git", "-C", repo, "rev-parse", "--verify", f"{ref}^{{commit}}").stdout.strip()
    except subprocess.CalledProcessError:
        raise NotRun(f"no commit or branch {ref!r} in {repo.name}")


def source(repo, commit, work):
    """`work` made exactly the commit's files, leaving what git ignores (target/, build/) for
    the next build to reuse."""
    fresh = work.with_name(work.name + ".new")
    shutil.rmtree(fresh, ignore_errors=True)
    fresh.mkdir(parents=True)
    archive = subprocess.Popen(["git", "-C", str(repo), "archive", commit], stdout=subprocess.PIPE)
    subprocess.run(["tar", "-x", "-C", str(fresh)], stdin=archive.stdout, check=True)
    if archive.wait():
        raise NotRun(f"git archive of {commit[:8]} failed")
    work.mkdir(parents=True, exist_ok=True)
    sh("rsync", "-a", "--delete", "--filter=:- .gitignore", f"{fresh}/", f"{work}/")
    shutil.rmtree(fresh)
    (work / ".walks-commit").write_text(commit + "\n")


def queue_env(lane, **extra):
    env = {k: v for k, v in os.environ.items() if k not in ("NEXUS_SIGN", "NEXUS_SIGNING_DIR", "DX_DOCKER_ARGS")}
    env.update(NEXUS_SLICE=SLICE, BUILD_LANE=lane, **extra)
    return env


def need_disk(what):
    if free_disk() < MIN_FREE:
        raise NotRun(f"{free_disk() / 2**30:.0f} GB free, under 25 GB: {what} not started")


# ---- builds ------------------------------------------------------------------------------
def windows_build(repo, commit, notes):
    """The portable exe as a beta is built (scripts/package-windows --one-host), and the
    backend image from the same commit. Reused when made before for this commit."""
    folder = ROOT / "builds" / f"windows-{commit[:12]}"
    image = f"nexus-music-server:build-{commit[:7]}"
    exe = next(iter(sorted(folder.glob("NexusMusic-*-portable.exe"))), None)
    have_image = sh("docker", "image", "inspect", image, check=False).returncode == 0
    work = ROOT / "work" / "windows"
    logs = ROOT / "logs" / f"windows-{commit[:12]}.log"
    logs.parent.mkdir(parents=True, exist_ok=True)
    if exe is None or not have_image:
        source(repo, commit, work)
    if exe is None:
        need_disk("the Windows build")
        log(f"building Windows {commit[:8]} (one-host linking on); log {logs}")
        started = time.monotonic()
        shutil.rmtree(work / "dist", ignore_errors=True)
        code = sh(BUILD_TURN, "scripts/package-windows", "--one-host", cwd=work, check=False, out=logs,
                  env=queue_env("rust", DX_DOCKER_ARGS=f"--name nexus-{SLICE}-build"))
        built = sorted((work / "dist").glob("NexusMusic-*-portable.exe"))
        if code or not built:
            raise NotRun(f"the Windows build of {commit[:8]} failed (exit {code}); log {logs}")
        folder.mkdir(parents=True, exist_ok=True)
        exe = folder / built[0].name
        shutil.copy2(built[0], exe)
        notes.append(f"Windows {exe.name} built from {commit[:8]} in {time.monotonic() - started:.0f} s, one-host linking on")
    else:
        notes.append(f"Windows {exe.name} reused (built before from {commit[:8]})")
    if not have_image:
        need_disk("the backend image build")
        log(f"building the backend image {image}")
        started = time.monotonic()
        code = sh(BUILD_TURN, "docker", "build", "-q", "-f", "server/Dockerfile", "--label", "nexus.walks.line=1",
                  "-t", image, ".", cwd=work, check=False, out=logs, env=queue_env("rust"))
        if code:
            raise NotRun(f"the backend image build of {commit[:8]} failed (exit {code}); log {logs}")
        notes.append(f"backend image {image} built in {time.monotonic() - started:.0f} s")
    else:
        notes.append(f"backend image {image} reused")
    return exe, image


def debug_key():
    """The kit's own throwaway debug key (made once), never the project's."""
    keys = ROOT / "keys"
    store = keys / "debug.keystore"
    if not store.exists():
        keys.mkdir(parents=True, exist_ok=True)
        sh("docker", "run", "--rm", "-u", f"{os.getuid()}:{os.getgid()}", "-v", f"{keys}:/k", "nexus-music-android",
           "keytool", "-genkeypair", "-keystore", "/k/debug.keystore", "-storepass", KEY_PASS, "-keypass", KEY_PASS,
           "-alias", "androiddebugkey", "-dname", "CN=Walk kit throwaway debug key,O=Example,C=US",
           "-keyalg", "RSA", "-keysize", "2048", "-validity", "10000")
    return keys


def signer(apk, keys=None):
    """The SHA-256 of the certificate an APK, or the throwaway keystore, is signed with."""
    if keys is not None:
        args = ["keytool", "-list", "-v", "-keystore", "/k/debug.keystore", "-storepass", KEY_PASS]
        mounts = ["-v", f"{keys}:/k:ro"]
    else:
        # apksigner of the shared SDK (an APK signed with v2/v3 only has no JAR signature).
        sdk = (CACHE / "sdk").resolve()
        tools = sorted((sdk / "build-tools").iterdir())[-1].name
        args = [f"/sdk/build-tools/{tools}/apksigner", "verify", "--print-certs", f"/a/{apk.name}"]
        mounts = ["-v", f"{apk.parent}:/a:ro", "-v", f"{sdk}:/sdk:ro"]
    said = sh("docker", "run", "--rm", "-u", f"{os.getuid()}:{os.getgid()}", *mounts, "nexus-music-android", *args).stdout
    found = re.search(r"SHA-?256[^:]*:\s*([0-9A-Fa-f:]+)", said)
    return found.group(1).replace(":", "").lower() if found else None


def phone_build(repo, commit, notes):
    """The APK as a beta is built, one-host linking on, signed with the throwaway key."""
    folder = ROOT / "builds" / f"phone-{commit[:12]}"
    apk = folder / "app-release.apk"
    if apk.exists():
        notes.append(f"phone APK reused (built before from {commit[:8]})")
        return apk
    need_disk("the phone build")
    work = ROOT / "work" / "phone"
    logs = ROOT / "logs" / f"phone-{commit[:12]}.log"
    logs.parent.mkdir(parents=True, exist_ok=True)
    source(repo, commit, work)
    keys = debug_key()
    log(f"building the phone app {commit[:8]} (one-host linking on, throwaway key); log {logs}")
    started = time.monotonic()
    out = work / "app" / "build" / "outputs" / "apk" / "release" / "app-release.apk"
    out.unlink(missing_ok=True)
    # Android's tools take the debug key from ANDROID_USER_HOME: the kit's own folder.
    code = sh(BUILD_TURN, "scripts/dx", "./gradlew", "--no-daemon", ":app:assembleRelease",
              "-PnexusChannel=beta", "-PnexusOneHost=true", cwd=work, check=False, out=logs,
              env=queue_env("phone", DX_DOCKER_ARGS=f"-v {keys}:/walkkey -e ANDROID_USER_HOME=/walkkey"))
    if code or not out.exists():
        raise NotRun(f"the phone build of {commit[:8]} failed (exit {code}); log {logs}")
    if signer(out) != signer(None, keys):
        raise NotRun(f"the phone build of {commit[:8]} is not signed with the kit's throwaway key; not used")
    folder.mkdir(parents=True, exist_ok=True)
    shutil.copy2(out, apk)
    notes.append(f"phone APK built from {commit[:8]} in {time.monotonic() - started:.0f} s, one-host linking on, "
                 "signed with the kit's throwaway debug key")
    return apk


# ---- the run -----------------------------------------------------------------------------
def other_emulators():
    names = sh("docker", "ps", "--format", "{{.Names}}").stdout.split()
    return [n for n in names if n.startswith("nexus-emu-") and n != f"nexus-emu-{SLICE}-phone"]


def walk(exe, apk, image, kit, phone_repo, which, slot_minutes):
    """Runs walks/run of the commits under test; waits for an emulator slot first."""
    env = {**os.environ, "NEXUS_SLICE": SLICE, "NEXUS_WALKS_DIR": str(ROOT / "run"), "NEXUS_WALK_PORTS": PORTS,
           "NEXUS_EMU_PORT": EMU_PORT, "NEXUS_ANDROID_CACHE": str(ROOT / "emulator"), "NEXUS_PHONE_REPO": str(phone_repo)}
    deadline = time.monotonic() + slot_minutes * 60
    while True:
        busy = other_emulators()
        if len(busy) < 2:
            log(f"walking with {kit / 'run'}")
            child = subprocess.Popen([sys.executable, str(kit / "kit" / "run.py"), "--windows", str(exe), "--apk", str(apk),
                                      "--set", which, "--server-image", image], env=env, stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT, text=True)
            CHILDREN.append(child)
            said = []
            for line in child.stdout:
                print(line, end="", flush=True)
                said.append(line)
            code = child.wait()
            CHILDREN.remove(child)
            text = "".join(said)
            if code == 3 and "two emulators" in text:
                pass                      # taken between the look and the start: wait again
            else:
                report = re.findall(r"walk: (\S+/report\.md)", text)
                return code, Path(report[-1]) if report else None, text
        if time.monotonic() > deadline:
            raise NotRun(f"no emulator slot: two others were running for {slot_minutes} min ({', '.join(busy)})")
        log(f"two emulators are running ({', '.join(busy)}): waiting for a slot")
        time.sleep(60)


def tear_down(kit, phone_repo):
    """Whatever a run interrupted left: the walk's servers, Windows copy and emulator."""
    for child in list(CHILDREN):
        try:
            child.terminate()
            child.wait(timeout=60)
        except Exception:  # noqa: BLE001
            child.kill()
    for name in (f"nexus-{SLICE}-build", f"nexus-{SLICE}-dx"):
        subprocess.run(["docker", "rm", "-f", name], capture_output=True)
    env = {**os.environ, "NEXUS_SLICE": SLICE, "NEXUS_WALKS_DIR": str(ROOT / "run"), "NEXUS_WALK_PORTS": PORTS,
           "NEXUS_EMU_PORT": EMU_PORT, "NEXUS_ANDROID_CACHE": str(ROOT / "emulator")}
    if phone_repo and (Path(phone_repo) / "walks" / "emulator").exists():
        env["NEXUS_PHONE_REPO"] = str(phone_repo)
    if kit and (kit / "kit" / "run.py").exists():
        subprocess.run([sys.executable, str(kit / "kit" / "run.py"), "--down"], env=env, capture_output=True)


def tag(ref):
    """A commit's first eight characters; a name not yet resolved, made safe for a file name."""
    return re.sub(r"[^A-Za-z0-9.]+", "-", str(ref))[:8 if re.fullmatch(r"[0-9a-f]{40}", str(ref)) else 40]


def page(win, phone, body, notes, started):
    ROOT.mkdir(parents=True, exist_ok=True)
    path = ROOT / f"{tag(win)}-{tag(phone)}.md"
    head = [f"# Line walk: Windows {win[:8]} + phone {phone[:8]}", "",
            f"Windows `{win}`, phone `{phone}`; {time.strftime('%Y-%m-%d %H:%M %Z')}, "
            f"{(time.monotonic() - started) / 60:.0f} min from start to end.", ""]
    head += [f"- {n}" for n in notes] + [""]
    path.write_text("\n".join(head) + body)
    return path


def board(line):
    try:
        with BOARD.open("a") as f:
            f.write(f"- {time.strftime('%Y-%m-%dT%H:%M:%S%z')} {line}\n")
    except OSError:
        pass


KEEP_BUILDS = 6          # per kind (Windows exe, APK, backend image): the newest kept, older removed
KEEP_RUNS = 30           # run folders under <line dir>/run/runs (pages <win8>-<phone8>.md are all kept)


def tidy(keep_commits):
    """Removes all but the newest builds, backend images and run folders, so a nightly run
    does not fill the disk. Builds of the commits just run are always kept."""
    for kind in ("windows", "phone"):
        folders = sorted((ROOT / "builds").glob(f"{kind}-*"), key=lambda f: f.stat().st_mtime, reverse=True)
        for folder in folders[KEEP_BUILDS:]:
            if folder.name.split("-", 1)[1] not in {c[:12] for c in keep_commits}:
                shutil.rmtree(folder, ignore_errors=True)
    said = subprocess.run(["docker", "images", "--filter", "label=nexus.walks.line=1",
                           "--format", "{{.CreatedAt}}\t{{.Repository}}:{{.Tag}}"], capture_output=True, text=True).stdout
    images = sorted((line.split("\t") for line in said.splitlines() if "\t" in line), reverse=True)
    for _, image in images[KEEP_BUILDS:]:
        if not any(image.endswith(f"build-{c[:7]}") for c in keep_commits):
            subprocess.run(["docker", "rmi", image], capture_output=True)
    runs = sorted((ROOT / "run" / "runs").glob("*"), reverse=True)
    for folder in runs[KEEP_RUNS:]:
        shutil.rmtree(folder, ignore_errors=True)


def main(argv=None):
    parser = argparse.ArgumentParser(prog="walks/line", description=__doc__.split("\n\n")[1])
    parser.add_argument("--windows", default=LINES["windows"], help="Windows commit or branch (default: the line)")
    parser.add_argument("--phone", default=LINES["phone"], help="phone commit or branch (default: the line)")
    parser.add_argument("--set", default="all", choices=["local", "linking", "all"], dest="which")
    parser.add_argument("--slot-wait", type=int, default=90, help="minutes to wait for an emulator slot")
    parser.add_argument("--own-kit", action="store_true",
                        help="run this checkout's walks/ (and NEXUS_PHONE_REPO's), not the commits' own")
    args = parser.parse_args(argv)

    def stop(signum, frame):
        raise KeyboardInterrupt(f"signal {signum}")
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGHUP, stop)

    ROOT.mkdir(parents=True, exist_ok=True)
    lock = open(ROOT / "line.lock", "w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        log("another walks/line run holds the lock; not started")
        return 4
    started = time.monotonic()
    notes, win, phone, kit, phone_repo = [], args.windows, args.phone, None, None
    try:
        urls = origin_urls()
        repos = {name: mirror(name, url) for name, url in urls.items()}
        win, phone = resolve(repos["windows"], args.windows), resolve(repos["phone"], args.phone)
        log(f"Windows {win[:8]} ({args.windows}), phone {phone[:8]} ({args.phone})")
        exe, image = windows_build(repos["windows"], win, notes)
        apk = phone_build(repos["phone"], phone, notes)
        if args.own_kit:
            kit, phone_repo = KIT.parent, Path(os.environ.get("NEXUS_PHONE_REPO", ""))
        else:
            # The commits' own kit, so a change to a screen and to its driver go together.
            for name, commit in (("windows", win), ("phone", phone)):
                if not (ROOT / "work" / name / ".walks-commit").is_file() or \
                        (ROOT / "work" / name / ".walks-commit").read_text().strip() != commit:
                    source(repos[name], commit, ROOT / "work" / name)
            kit, phone_repo = ROOT / "work" / "windows" / "walks", ROOT / "work" / "phone"
            if not (kit / "kit" / "run.py").exists():
                kit = KIT.parent
                notes.append(f"Windows {win[:8]} has no walks/ kit: this checkout's was used")
            if not (phone_repo / "walks" / "phone.py").exists():
                raise NotRun(f"phone {phone[:8]} has no walks/ (the phone half of the kit)")
        notes.append(f"kit: {'this checkout' if args.own_kit else 'the commits’ own walks/'}; set {args.which}")
        code, report, text = walk(exe, apk, image, kit, phone_repo, args.which, args.slot_wait)
        if report is None or not report.exists():
            raise NotRun(f"walks/run ended (exit {code}) without a page: {text.strip().splitlines()[-1:] or ''}")
        body = report.read_text().split("\n", 1)[1]        # the run's page, under this page's title
        summary = re.search(r"\*\*(\d+ passed, \d+ failed, \d+ not run)", body)
        notes.append(f"run folder {report.parent}")
        path = page(win, phone, body, notes, started)
        board(f"walks: {win[:8]} + {phone[:8]}: {summary.group(1) if summary else 'no summary'}, {path}")
        log(f"page {path}")
        return 0 if code == 0 else 1
    except (NotRun, KeyboardInterrupt, Exception) as why:  # noqa: BLE001 - every end gets a page
        reason = str(why) if isinstance(why, NotRun) else (
            f"interrupted ({why})" if isinstance(why, KeyboardInterrupt) else f"the line runner failed: {type(why).__name__}: {why}")
        path = page(win, phone, f"**NOT RUN: {reason}**\n", notes, started)
        board(f"walks: {tag(win)} + {tag(phone)}: NOT RUN: {reason}, {path}")
        log(f"NOT RUN: {reason}; page {path}")
        return 4
    finally:
        tear_down(kit, phone_repo)
        try:
            tidy([c for c in (win, phone) if c])
        except Exception as why:  # noqa: BLE001 - tidying never changes the result
            log(f"tidying failed: {why}")
        lock.close()


if __name__ == "__main__":
    sys.exit(main())
