"""walks/line: the full set on the line itself, not only on delivered files. See walks/README.md.

    walks/line [--windows <commit or ref>] [--phone <commit or ref>]
               [--set everything|all|local|linking|presses|recap|car|backend] [--slot-wait <minutes>] [--own-kit]

For the heads of both lines (or the two commits given): builds the Windows app and the phone
APK the way a beta is built, with one-host linking on (`scripts/package-windows --one-host`;
Gradle `:app:assembleRelease -PnexusChannel=beta -PnexusOneHost=true`, signed with a
throwaway debug key of the kit's own, never the project's key), and the backend image from
the Windows commit; each build through the machine's queue (`build-turn`), and reused when one
was already made for the same commit; the car probe (the phone repository's `tools/carprobe`)
is built beside the APK from the phone kit's own sources. Then runs the set with the kit of the
commits under test (their `walks/`), writes the page to `<line dir>/<windows8>-<phone8>.md` and
adds one line to the board. The default set, `everything`, is `all`, `presses`, `car`,
`car-record`, `recap` and `backend`, one after another on one emulator (kept from set to set,
stopped before `recap`; `recap` and `backend` are Windows only). `car-record` is the car set's C8 alone, on the car record
build (the debug type with the release's R8 renaming, -PnexusMinifiedDebug=true, which keeps
the rig's car stand-in); `car` leaves C8 out. The page's first line gives the counts and the
exit, and why when it is not 0; the board line gives the counts of each set and in total, and
a set that could not run says why in one line.

Safe with no one watching: all waiting is inside (the build queue; an emulator slot, waited
for up to --slot-wait minutes, after which the page says NOT RUN: no emulator slot); a lock so
two runs never overlap, and a lock on its emulator image (`<line dir>/emulator`) for the whole
run, which names who holds it, so no other walk can start an emulator on that image meanwhile;
full tear-down on any exit, SIGTERM and SIGHUP included.

Exit status: 0 every check passed; 1 a check failed or did not run; 4 not run at all (lock
held, no emulator slot, a build failed, too little disk). Never a release script, never the
project's signing key, nothing under the project's private configuration."""
import argparse
import fcntl
import hashlib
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
sys.path.insert(0, str(KIT))
import cores                                   # noqa: E402 - beside this file
import homes                                   # noqa: E402
from image import Held, ImageLock              # noqa: E402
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


def phone_build(repo, commit, notes, record=False):
    """The APK as a beta is built, one-host linking on, signed with the throwaway key. With
    `record`, the car record build instead (K1): the debug type with the release's R8 renaming
    (-PnexusMinifiedDebug=true), which keeps the rig's car stand-in; for C8 alone."""
    folder = ROOT / "builds" / f"phone-{commit[:12]}"
    kind, task = ("debug", ":app:assembleDebug") if record else ("release", ":app:assembleRelease")
    apk = folder / ("app-debug-minified.apk" if record else "app-release.apk")
    if apk.exists():
        notes.append(f"phone {'car record ' if record else ''}APK reused (built before from {commit[:8]})")
        return apk
    need_disk("the phone build")
    work = ROOT / "work" / "phone"
    logs = ROOT / "logs" / f"phone-{commit[:12]}.log"
    logs.parent.mkdir(parents=True, exist_ok=True)
    source(repo, commit, work)
    if record and "nexusMinifiedDebug" not in (work / "app" / "build.gradle.kts").read_text():
        raise NotRun(f"phone {commit[:8]} has no car record build (-PnexusMinifiedDebug)")
    keys = debug_key()
    log(f"building the phone app {commit[:8]} ({kind}, one-host linking on, throwaway key); log {logs}")
    started = time.monotonic()
    out = work / "app" / "build" / "outputs" / "apk" / kind / f"app-{kind}.apk"
    out.unlink(missing_ok=True)
    # Android's tools take the debug key from ANDROID_USER_HOME: the kit's own folder.
    code = sh(BUILD_TURN, "scripts/dx", "./gradlew", "--no-daemon", task, "-PnexusChannel=beta", "-PnexusOneHost=true",
              *(["-PnexusMinifiedDebug=true"] if record else []), cwd=work, check=False, out=logs,
              env=queue_env("phone", DX_DOCKER_ARGS=f"-v {keys}:/walkkey -e ANDROID_USER_HOME=/walkkey"))
    if code or not out.exists():
        raise NotRun(f"the phone build of {commit[:8]} failed (exit {code}); log {logs}")
    if signer(out) != signer(None, keys):
        raise NotRun(f"the phone build of {commit[:8]} is not signed with the kit's throwaway key; not used")
    folder.mkdir(parents=True, exist_ok=True)
    shutil.copy2(out, apk)
    notes.append(f"phone {'car record APK (debug type, R8 renaming) ' if record else 'APK '}built from {commit[:8]} in "
                 f"{time.monotonic() - started:.0f} s, one-host linking on, signed with the kit's throwaway debug key")
    return apk


def probe_build(phone_repo, notes):
    """The car probe from the phone kit's own sources (`tools/carprobe`), signed with the kit's
    throwaway key; kept by a digest of its sources, so it is built once per change. Returns the
    APK, or raises NotRun (the car set then says why)."""
    tools = Path(phone_repo) / "tools"
    sources = sorted(p for p in (tools / "carprobe").rglob("*") if p.is_file() and "build" not in p.relative_to(tools).parts)
    if not sources:
        raise NotRun(f"the phone kit at {phone_repo} has no car probe (tools/carprobe)")
    digest = hashlib.sha256()
    for path in sources + [tools / "settings.gradle.kts", tools / "build.gradle.kts", Path(phone_repo) / "gradle" / "libs.versions.toml"]:
        if path.is_file():
            digest.update(str(path.relative_to(phone_repo)).encode() + b"\0" + path.read_bytes())
    folder = ROOT / "builds" / f"carprobe-{digest.hexdigest()[:12]}"
    apk = folder / "carprobe.apk"
    if apk.exists():
        notes.append(f"car probe reused ({folder.name})")
        return apk
    need_disk("the car probe build")
    keys = debug_key()
    logs = ROOT / "logs" / f"{folder.name}.log"
    logs.parent.mkdir(parents=True, exist_ok=True)
    log(f"building the car probe ({folder.name}); log {logs}")
    started = time.monotonic()
    out = tools / "carprobe" / "build" / "outputs" / "apk" / "debug" / "carprobe-debug.apk"
    out.unlink(missing_ok=True)
    code = sh(BUILD_TURN, "scripts/dx", "./gradlew", "--no-daemon", "-p", "tools", ":carprobe:assembleDebug",
              cwd=phone_repo, check=False, out=logs,
              env=queue_env("phone", DX_DOCKER_ARGS=f"-v {keys}:/walkkey -e ANDROID_USER_HOME=/walkkey"))
    if code or not out.exists():
        raise NotRun(f"the car probe build failed (exit {code}); log {logs}")
    folder.mkdir(parents=True, exist_ok=True)
    shutil.copy2(out, apk)
    notes.append(f"car probe built in {time.monotonic() - started:.0f} s ({folder.name})")
    return apk


# ---- the run -----------------------------------------------------------------------------
def other_emulators():
    names = sh("docker", "ps", "--format", "{{.Names}}").stdout.split()
    return [n for n in names if n.startswith("nexus-emu-") and n != f"nexus-emu-{SLICE}-phone"]


# car-record: the car set's C8 alone, on the car record build (K1); the car set leaves C8 out.
SETS = {"everything": ["all", "presses", "car", "car-record", "recap", "backend"]}
PHONE_SETS = {"local", "linking", "all", "presses", "car", "car-record"}


def run_env(phone_repo):
    return {**os.environ, "NEXUS_SLICE": SLICE, "NEXUS_WALKS_DIR": str(ROOT / "run"), "NEXUS_WALK_PORTS": PORTS,
            "NEXUS_EMU_PORT": EMU_PORT, "NEXUS_ANDROID_CACHE": str(ROOT / "emulator"), "NEXUS_PHONE_REPO": str(phone_repo)}


def walk(exe, apk, image, kit, phone_repo, which, slot_minutes, extra=(), env_extra=None):
    """Runs walks/run of the commits under test; waits for an emulator slot first."""
    env = {**run_env(phone_repo), **(env_extra or {})}
    deadline = time.monotonic() + slot_minutes * 60
    while True:
        busy = other_emulators() if which in PHONE_SETS else []
        if len(busy) < 2:
            log(f"walking the {which} set with {kit / 'run'}")
            child = subprocess.Popen([sys.executable, str(kit / "kit" / "run.py"), "--windows", str(exe), "--apk", str(apk),
                                      "--set", "car" if which == "car-record" else which, "--server-image", image, *extra], env=env, stdout=subprocess.PIPE,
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


def emulator_down(phone_repo):
    """The kept emulator stopped (after the last set that needs it)."""
    tool = Path(phone_repo) / "walks" / "emulator"
    if tool.exists():
        subprocess.run([str(tool), "down"], env=run_env(phone_repo), capture_output=True, timeout=120)


ROW = re.compile(r"^\| (\S+) \| .*? \| (FAIL|NOT RUN|RIG) \|", re.M)


def top_line(results, bodies, code):
    """One line a person can read: the counts, and why the exit is not 0 when it is not."""
    c = tuple(sum(r[1][k] for r in results if r[1]) for k in range(5))
    why = [f"{name} could not run ({reason})" for name, counts_, reason, _ in results if counts_ is None]
    why += [f"{check} {status}" for body in bodies for check, status in ROW.findall(body)]
    return (f"**Result: {c[0]} passed, {c[1]} failed, {c[2]} not run — exit {code}"
            + (f": {'; '.join(why)}**" if code else ": every check passed**"))


COUNTS = re.compile(r"\*\*(\d+) passed, (\d+) failed, (\d+) not run(?:, (\d+) rig)?(?:, (\d+) recorded)?")


def counts(body):
    """(passed, failed, not run, rig, recorded) from a run's page, or None."""
    found = COUNTS.search(body)
    return tuple(int(n or 0) for n in found.groups()) if found else None


def say_counts(c):
    passed, failed, not_run, rig, recorded = c
    return (f"{passed} passed, {failed} failed, {not_run} not run" + (f", {rig} rig" if rig else "")
            + (f", {recorded} recorded" if recorded else ""))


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
    env = {k: v for k, v in run_env(phone_repo or "").items() if k != "NEXUS_IMAGE_LOCK"}
    if not (phone_repo and (Path(phone_repo) / "walks" / "emulator").exists()):
        env.pop("NEXUS_PHONE_REPO", None)
    if kit and (kit / "kit" / "run.py").exists():
        subprocess.run([sys.executable, str(kit / "kit" / "run.py"), "--down"], env=env, capture_output=True)


def tag(ref):
    """A commit's first eight characters; a name not yet resolved, made safe for a file name."""
    return re.sub(r"[^A-Za-z0-9.]+", "-", str(ref))[:8 if re.fullmatch(r"[0-9a-f]{40}", str(ref)) else 40]


def page(win, phone, body, notes, started, top=None):
    ROOT.mkdir(parents=True, exist_ok=True)
    path = ROOT / f"{tag(win)}-{tag(phone)}.md"
    head = [f"# Line walk: Windows {win[:8]} + phone {phone[:8]}", "", *([top, ""] if top else []),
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
    for folder in sorted((ROOT / "builds").glob("carprobe-*"), key=lambda f: f.stat().st_mtime, reverse=True)[KEEP_BUILDS:]:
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


def tidy_homes(places):
    """The end of the night: old copies of the shared core, then the homes whose time is over. Neither ever
    changes the walk's result: a failure is one line in the log."""
    def stays(path):
        return homes.protected(path, places) or ("a gate is running" if homes.gate_running(places) else None)
    for name, work in (("old cores", lambda: cores.tidy_cores(ROOT / "work" / "phone", stays, say=log)),
                       ("the sweep", lambda: homes.sweep(places, say=log))):
        try:
            work()
        except Exception as why:  # noqa: BLE001
            log(f"{name} failed: {type(why).__name__}: {why}")


def main(argv=None):
    parser = argparse.ArgumentParser(prog="walks/line", description=__doc__.split("\n\n")[1])
    parser.add_argument("--windows", default=LINES["windows"], help="Windows commit or branch (default: the line)")
    parser.add_argument("--phone", default=LINES["phone"], help="phone commit or branch (default: the line)")
    parser.add_argument("--set", default="everything", dest="which",
                        help="which set, or several with commas (default everything: all, presses, car, car-record "
                             "recap and backend; others: local, linking)")
    parser.add_argument("--slot-wait", type=int, default=90, help="minutes to wait for an emulator slot")
    parser.add_argument("--own-kit", action="store_true",
                        help="run this checkout's walks/ (and NEXUS_PHONE_REPO's), not the commits' own")
    args = parser.parse_args(argv)
    known = {"everything", "all", "local", "linking", "presses", "recap", "car", "car-record", "backend"}
    if not set(args.which.split(",")) <= known:
        parser.error(f"--set: {args.which!r} is not among {', '.join(sorted(known))}")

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
    image_lock = None
    try:
        # The emulator image, held for the whole run (C): whoever holds it is named.
        try:
            image_lock = ImageLock(ROOT / "emulator").take(
                f"walks/line (slice {SLICE}, ports {PORTS}, emulator {EMU_PORT}, set {args.which})",
                f"nexus-emu-{SLICE}-phone")
        except Held as why:
            raise NotRun(str(why)) from None
        os.environ["NEXUS_IMAGE_LOCK"] = image_lock.token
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
        sets = SETS.get(args.which, args.which.split(","))
        notes.append(f"kit: {'this checkout' if args.own_kit else 'the commits’ own walks/'}; set {args.which}"
                     + (f" ({', '.join(sets)})" if len(sets) > 1 else ""))
        last_phone = max((i for i, name in enumerate(sets) if name in PHONE_SETS), default=-1)
        results, bodies, worst = [], [], 0
        for i, name in enumerate(sets):
            set_started = time.monotonic()
            try:
                extra, set_apk = [], apk
                if name in ("car", "car-record"):
                    if not (kit / "kit" / "checks" / "car.py").exists():
                        raise NotRun("this Windows kit has no car set (walks/kit/checks/car.py)")
                    if not (Path(phone_repo) / "walks" / "car.py").exists():
                        raise NotRun("this phone kit has no car driver (walks/car.py)")
                    extra = ["--probe", str(probe_build(phone_repo, notes))]
                    extra += ["--skip", "C8"] if name == "car" else ["--only", "C8"]
                    if name == "car-record":
                        set_apk = phone_build(repos["phone"], phone, notes, record=True)
                keep = {"NEXUS_KEEP_EMULATOR": "1"} if name in PHONE_SETS and i < last_phone else {}
                code, report, text = walk(exe, set_apk, image, kit, phone_repo, name, args.slot_wait, extra, keep)
                if i == last_phone:
                    emulator_down(phone_repo)
                if report is None or not report.exists():
                    said = [l.strip().removeprefix("walk: ") for l in text.strip().splitlines() if l.strip()]
                    raise NotRun(f"walks/run ended (exit {code}) without a page: " + ("; ".join(said[-4:]) or "nothing said"))
                body = report.read_text().split("\n", 1)[1]
                c = counts(body) or (0, 0, 0, 0, 0)
                results.append((name, c, None, time.monotonic() - set_started))
                bodies.append(f"## Set {name}\n\nRun folder {report.parent}\n{body}")
                worst = max(worst, 0 if code == 0 else 1)
            except NotRun as why:
                results.append((name, None, str(why), time.monotonic() - set_started))
                bodies.append(f"## Set {name}\n\n**NOT RUN: {why}**\n")
                worst = max(worst, 1)
                log(f"set {name}: NOT RUN: {why}")
        total = tuple(sum(c[k] for _, c, _, _ in results if c) for k in range(5))
        lines = ["| Set | Result | Minutes |", "|---|---|---|"]
        for name, c, why, took in results:
            lines.append(f"| {name} | {say_counts(c) if c else 'NOT RUN: ' + why} | {took / 60:.0f} |")
        lines.append(f"| **total** | **{say_counts(total)}** | {(time.monotonic() - started) / 60:.0f} |")
        overall = f"**{say_counts(total)}**" + (f" — {sum(1 for r in results if r[1] is None)} set(s) could not run"
                                                  if any(r[1] is None for r in results) else "")
        path = page(win, phone, "\n".join([overall, "", *lines, "", *bodies]), notes, started,
                    top_line(results, bodies, worst))
        per = "; ".join(f"{name} {say_counts(c) if c else 'NOT RUN: ' + why}" for name, c, why, _ in results)
        board(f"walks: {win[:8]} + {phone[:8]}: {say_counts(total)} ({per}), "
              f"{(time.monotonic() - started) / 60:.0f} min, {path}")
        log(f"page {path}")
        return worst
    except (NotRun, KeyboardInterrupt, Exception) as why:  # noqa: BLE001 - every end gets a page
        reason = str(why) if isinstance(why, NotRun) else (
            f"interrupted ({why})" if isinstance(why, KeyboardInterrupt) else f"the line runner failed: {type(why).__name__}: {why}")
        path = page(win, phone, f"**NOT RUN: {reason}**\n", notes, started, f"**Result: not run — exit 4: {reason}**")
        board(f"walks: {tag(win)} + {tag(phone)}: NOT RUN: {reason}, {path}")
        log(f"NOT RUN: {reason}; page {path}")
        return 4
    finally:
        tear_down(kit, phone_repo)
        if image_lock is not None:
            image_lock.release()
        try:
            tidy([c for c in (win, phone) if c])
        except Exception as why:  # noqa: BLE001 - tidying never changes the result
            log(f"tidying failed: {why}")
        tidy_homes(homes.Places())
        lock.close()


if __name__ == "__main__":
    sys.exit(main())
