"""How long a pretend PC or a pretend phone may stay on this machine, and who may delete it.

A walk makes homes: a Wine home for each Windows copy (0.7 GB) and an emulator's phone (1.2 to 1.9).
Each gets a **label** (`.nexus-home.json`, inside the home) that says which slice and run made it, when,
which containers use it, and until when it may stay: three days after its last start. A walk that ends
deletes its own. One that was killed, or kept on purpose (`--keep`, `--keep-homes`), leaves them, and
the **sweep** (at the end of the nightly walk, or `walks/run --sweep`) removes those whose time is over.
A home made by hand (`walks/homes make`) it only names: what else is in that folder, its maker knows.

The sweep removes a home only if every one of seven questions says yes (`why_not`), and what can't be told
counts as no. It never stops a container and never ends a process. A home without a label (every one made
before 23 Dec 2026) can't be swept at all.

    walks/homes make <folder> [<container> ...]   a labelled home of your own, for a script of yours
    walks/homes delete <folder>                   delete one of your slice's now, by the same questions but the time
    walks/homes list                              every labelled home, until when, and what holds it
    walks/homes sweep [--dry-run]                 as walks/run --sweep"""
import contextlib
import fcntl
import json
import os
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

LABEL = ".nexus-home.json"
KIND = "nexus walk home"
DAYS = 3
IMAGE_LOCK = ".walks-image.lock"     # (image.py's)


def docker_mounts():
    """Every container, running or stopped: [(name, running, [folders it mounts])]. Raises if docker can't say."""
    for turn in range(3):
        ids = subprocess.run(["docker", "ps", "-aq", "--no-trunc"], capture_output=True, text=True, timeout=60, check=True).stdout.split()
        if not ids:
            return []
        try:
            said = subprocess.run(["docker", "inspect", *ids], capture_output=True, text=True, timeout=60, check=True).stdout
            break
        except subprocess.CalledProcessError:      # (one of them ended in between: asked again)
            if turn == 2:
                raise
    return [(c["Name"].lstrip("/"), bool(c["State"]["Running"]), [m["Source"] for m in c["Mounts"] if m.get("Source")])
            for c in json.loads(said)]


@dataclass
class Places:
    """Where everything is. The tests hand in a made-up house; nothing here is read from anywhere else."""
    user: Path = field(default_factory=Path.home)
    mounts: object = docker_mounts
    now: object = time.time

    @property
    def cache(self): return self.user / ".cache"
    @property
    def main(self): return self.cache / "nexus-music-android"
    @property
    def shared(self): return Path(os.environ.get("NEXUS_WALK_SHARED") or self.cache / "nexus-walk-shared")
    @property
    def protect(self): return self.user / ".local" / "state" / "devbox-manager" / "protect.txt"
    @property
    def gate_lock(self): return self.main / "gates" / "one-gate.lock"
    @property
    def register(self): return self.shared / "homes"     # one line for each label made: only where to look


def inside(path, folder):
    return path == folder or folder in path.parents


def allowed(path, kind, places):
    """None if a home of this kind may be at `path`, or why not. By the form of the path alone: a home lies in
    a walks folder (`~/.cache/nexus-walk…`), in an experiment of somebody's, or in the nightly's run folder."""
    path = Path(path)
    if not path.is_absolute() or ".." in path.parts or ".git" in path.parts:
        return "not a plain whole path"
    parts = None
    with contextlib.suppress(ValueError):
        parts = path.relative_to(places.main / "experiments").parts[1:]
    if parts is None:
        with contextlib.suppress(ValueError):
            parts = path.relative_to(places.main / "walks" / "run").parts
    if parts is None:
        with contextlib.suppress(ValueError):
            first, *rest = path.relative_to(places.cache).parts
            if re.match(r"nexus-walks?(-|$)", first) and places.cache / first != places.shared:
                parts = tuple(rest)
    if not parts:
        return "not in a walks folder the kit knows"
    if kind == "pc" and (len(parts) < 2 or parts[-2] != "run-homes" or parts[-1].startswith(".")):
        return "not where a Windows home is"
    if kind == "phone" and (parts[-4:-1] != ("home", ".android", "avd") or not re.fullmatch(r"nexus-[a-z0-9]+\.avd", parts[-1])):
        return "not where an emulator's phone is"
    if kind not in ("pc", "phone", "own"):
        return "of a kind this kit doesn't know"
    return None


def when(moment):
    return time.strftime("%a %d %b %H:%M", time.localtime(moment))


def gate_running(places):
    """A gate holds the machine (one-gate.lock). Read from the kernel's list, so that looking can't get in a
    gate's way. True also if it can't be told."""
    try:
        st = os.stat(places.gate_lock)
        want = f"{os.major(st.st_dev):02x}:{os.minor(st.st_dev):02x}:{st.st_ino}"
        return any(want in line.split() for line in Path("/proc/locks").read_text().splitlines() if "->" not in line)
    except OSError:
        return True


# ---- the label ---------------------------------------------------------------------------
def write_label(path, kind, slice_name, run_name, containers, lock, places):
    """Labels the home at `path`, or renews its time at another start. Returns until when it may stay, or None
    where no home may be labelled (the nightly's own emulator, the machine's shared phones)."""
    path = Path(path)
    if allowed(path, kind, places) or path.is_symlink() or not path.is_dir() or path.resolve() != path:
        return None
    now = places.now()
    old = read_label(path)
    try:
        return put_label(path, places, {"what": KIND, "kind": kind, "path": str(path), "slice": slice_name, "run": run_name,
             "containers": sorted({*containers, *(old["containers"] if old and old["run"] == run_name else ())}), "lock": str(lock) if lock else "",
             "made": old["made"] if old else now, "started": now, "until": now + DAYS * 86400, "until_said": when(now + DAYS * 86400)})
    except OSError as error:
        print(f"homes: no label for {path} ({error.strerror}): the sweep will leave it", flush=True)
        return None     # (a walk never fails for its label)


def put_label(path, places, label):
    put(path / LABEL, json.dumps(label, indent=1) + "\n")
    places.register.mkdir(parents=True, exist_ok=True)
    put(places.register / (re.sub(r"[^A-Za-z0-9.]+", "-", str(path)).strip("-")[-200:] + ".path"), str(path) + "\n")
    return label["until"]


def put(file, text):
    half = file.with_name(file.name + f".{os.getpid()}.half")
    half.write_text(text)
    half.replace(file)


def read_label(path):
    """The home's label, or None if it has none that can be read whole."""
    try:
        file = Path(path) / LABEL
        if file.is_symlink():
            return None
        label = json.loads(file.read_text())
        if label["what"] != KIND or not all(isinstance(label[k], (int, float)) and not isinstance(label[k], bool) for k in ("made", "started", "until")) \
                or not all(isinstance(label[k], str) for k in ("kind", "path", "slice", "run", "lock")) or not isinstance(label["containers"], list):
            return None
        return label
    except (OSError, ValueError, KeyError, TypeError):
        return None


def used_until(path, label):
    """Until when it may stay for a use since its label without the kit (`scripts/emu start`, an older kit),
    which renews no label: that counts as a start. 0 if there was none, as after a walk that ended it."""
    used = max((item.lstat().st_mtime for item in path.iterdir() if item.name != LABEL and not item.is_dir()), default=0)
    return 0 if label.get("over") and used <= label["until"] else used + DAYS * 86400


def free_for(path, slice_name, places):
    """Whether a walk of this slice may call this home its own: none is there yet, or it is the slice's own, or
    another's whose time is over. One without a label was made by somebody's hand, or by an older kit: it stays."""
    if not os.path.lexists(path):
        return True
    label = read_label(path)
    return label is not None and (label["slice"] == slice_name or max(label["until"], used_until(path, label)) <= places.now())


def end_now(path, places):
    """Its time is over from now on: for a home that would be deleted, were no gate running."""
    label = read_label(path)
    if label:
        now = places.now()
        put(Path(path) / LABEL, json.dumps({**label, "until": now, "until_said": when(now), "over": True}, indent=1) + "\n")


# ---- the seven questions -------------------------------------------------------------------
def protected(path, places):
    """What of the protect list this path is in, under or above; the list unread or empty is a reason too."""
    try:
        lines = [line.split("#")[0].split() for line in places.protect.read_text().splitlines()]
    except (OSError, UnicodeDecodeError):
        return "the protect list can't be read"
    named = [Path(words[0]) for words in lines if words]
    if not named:
        return "the protect list is empty"
    for one in named:
        real = Path(os.path.realpath(one))
        if any(inside(path, other) or inside(other, path) for other in (one, real)):
            return f"on the protect list ({one})"
    return None


def used_by(path, places):
    """The container, running or stopped, that has this home, or anything in or above it, for its own."""
    try:
        for name, running, folders in places.mounts():
            for folder in folders:
                real = Path(os.path.realpath(folder))
                if inside(real, path) or inside(path, real):
                    return f"container {name} ({'running' if running else 'stopped'}) uses it"
    except Exception as error:  # noqa: BLE001 - what can't be told is a no
        return f"docker can't say who uses it ({type(error).__name__})"
    return None


def why_not(path, places, timed=True):
    """Why this home must stay, or None: the questions 1, 2, 3, 5, 6 and 7. (4, the lock, is `deleted`'s: it
    is taken, and held while the home goes.)"""
    path = Path(path)
    label = read_label(path)
    if label is None:
        return "no label of the kit's that can be read"                               # 1
    if label["path"] != str(path):
        return f"its label is another home's ({label['path']})"                        # 1
    now = places.now()
    if timed and label["started"] > now + 300:
        return "its label is from later than now: the clock went back"                 # 2
    if timed and label["until"] > now:
        return f"it may stay until {when(label['until'])}"                            # 2
    if timed and (used := used_until(path, label)) > now:
        return f"used since its label was written: it may stay until {when(used)}"    # 2
    if timed and label["kind"] == "own":
        return "its time is over, and only its maker knows what is in it: `walks/homes delete` it"
    wrong = allowed(path, label["kind"], places)
    if wrong:
        return wrong                                                                   # 3
    if path.is_symlink() or not path.is_dir() or Path(os.path.realpath(path)) != path:
        return "a link, or behind one"                                                 # 3
    if label["kind"] == "own" and any(".git" in dirs + files for _, dirs, files in os.walk(path)):
        return "a working copy of a repository is in it"
    return used_by(path, places) or protected(path, places) \
        or ("a gate is running" if gate_running(places) else None)                    # 5, 6, 7


@contextlib.contextmanager
def slice_lock(path, label, places, held):
    """4: the lock of whoever walks in this home, held while it's deleted. Yields why it can't be had, or None.
    `held`: the caller is that walk. The lock's place comes from the home's, never from the label's word."""
    if held or label["kind"] == "own":
        yield None
        return
    file = path.parent / f".{label['slice']}.lock" if label["kind"] == "pc" else path.parents[3] / IMAGE_LOCK
    if "/" in label["slice"] or (label["lock"] and label["lock"] != str(file)):
        yield "its label names another lock"
        return
    try:
        lock = open(file, "a+")
    except OSError as error:
        yield f"its lock can't be asked ({type(error).__name__})"
        return
    with lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            yield "a walk holds its lock"
            return
        yield None


def delete(path, places, timed=True, held=False, dry=False):
    """Deletes this one home if every answer is yes. Returns None once it's gone (`dry`: would be), or why it stays."""
    path = Path(path)
    label = read_label(path)
    if label is None:
        return "no label of the kit's that can be read"
    if (wrong := allowed(path, label["kind"], places)):
        return wrong
    with slice_lock(path, label, places, held) as taken:
        why = taken or why_not(path, places, timed)
        if why or dry:
            return why
        # The label goes last: a delete that is cut off leaves a home that can still be swept.
        try:
            for item in sorted(path.iterdir()):
                if item.name == LABEL:
                    continue
                if item.is_dir() and not item.is_symlink():
                    shutil.rmtree(item)          # (never follows a link: what `sdk` leads to stays)
                else:
                    item.unlink()
            (path / LABEL).unlink()
            path.rmdir()
        except OSError as error:
            return f"the delete failed: {error.strerror} ({error.filename})"
        if label["kind"] == "phone":
            path.with_suffix(".ini").unlink(missing_ok=True)
    return None


def labelled(places, tidy=False):
    """Every home the register knows that is still there. `tidy`: its lines of those gone are dropped."""
    found = []
    for line in sorted(places.register.glob("*.path")) if places.register.is_dir() else []:
        try:
            path = Path(line.read_text().strip())
            if path.is_absolute() and os.path.lexists(path):
                found.append(path)
            elif tidy:
                line.unlink(missing_ok=True)
        except (OSError, UnicodeDecodeError):
            continue
    return found


def sweep(places, dry=False, say=print):
    """Every home whose time is over goes, if all seven questions say yes; one line for each that is looked at."""
    gone = []
    for path in labelled(places, tidy=not dry):
        try:
            why = delete(path, places, dry=dry)
        except Exception as error:  # noqa: BLE001 - one home never stops the others, and stays itself
            why = f"it can't be told ({type(error).__name__}: {error})"
        if why is None:
            gone.append(path)
        say(f"sweep: {'would delete' if dry and why is None else 'deleted' if why is None else 'stays'} {path}" + (f": {why}" if why else ""))
    say(f"sweep: {len(gone)} home(s) {'would go' if dry else 'deleted'}")
    return gone


# ---- a walk's own ---------------------------------------------------------------------------
def phone_home(android_cache):
    """The phone `walks/emulator` starts in this folder."""
    return Path(os.path.abspath(android_cache)) / "home" / ".android" / "avd" / "nexus-phone.avd"


def end_of_walk(homes, slice_name, places, keep=""):
    """The end of a walk: its own homes deleted, `homes` being [(what, path)]. `keep` says why they are left
    this time. Its Windows home goes as it always did, wherever the walks folder is; a phone, whose folder
    can be anybody's, only by the questions. Returns the one line a hand-in copies."""
    gone, left, stays = [], [], ""
    for what, path in homes:
        path = Path(path)
        if not os.path.lexists(path):
            continue
        if path in (phone_home(places.main), phone_home(places.main / "walks" / "emulator")):
            stays = "; the phone stays, as it should (its folder is kept for good)"
            continue
        label = read_label(path)
        why = keep or None
        if why is None and path.parent.name == "run-homes" and not path.is_symlink():
            shutil.rmtree(path, ignore_errors=True)
            why = "the delete failed" if os.path.lexists(path) else None
        elif why is None and label is None:
            why = "it was not made by this walk (no label of the kit's in it)"
        elif why is None and label["slice"] != slice_name:
            why = f"it is slice {label['slice']}'s"
        elif why is None:
            why = delete(path, places, timed=False, held=True)
            if why == "a gate is running":
                end_now(path, places)
                label = read_label(path)
                why = "a gate is running: left to the sweep"
        if why is None:
            gone.append(what)
        else:
            left.append(f"{what} at {path}, {why}" + (f", until {when(label['until'])}" if label else ""))
    said = [f"homes deleted: {', '.join(gone)}"] if gone else []
    said += [f"homes LEFT: {'; '.join(left)}"] if left else []
    return ("; ".join(said) or "homes deleted: none were made") + stays


def main(words, places=None, say=print):
    places = places or Places()
    what, rest = (words[0], words[1:]) if words else ("", [])
    slice_name = os.environ.get("NEXUS_SLICE", "")
    if what == "make" and rest and slice_name:
        path = Path(os.path.abspath(rest[0]))
        if (wrong := allowed(path, "own", places)):
            say(f"homes: not made: {path}: {wrong}")
            return 1
        path.mkdir(parents=True, exist_ok=True)
        if read_label(path) is None and any(path.iterdir()):
            say(f"homes: not made: {path} is there already, with things in it and no label")
            return 1
        until = write_label(path, "own", slice_name, "own", rest[1:], None, places)
        say(f"homes: {path} may stay until {when(until)}" if until else f"homes: not made: {path} is behind a link")
        return 0 if until else 1
    if what == "delete" and len(rest) == 1:
        path = Path(os.path.abspath(rest[0]))
        label = read_label(path)
        why = f"it is slice {label['slice']}'s (NEXUS_SLICE says who you are)" if label and label["slice"] != slice_name \
            else delete(path, places, timed=False)
        say(f"homes LEFT: {rest[0]}, {why}" if why else f"homes deleted: {rest[0]}")
        return 1 if why else 0
    if what == "list" and not rest:
        for path in labelled(places):
            label = read_label(path)
            say(f"{path}: " + (f"{label['kind']} of {label['slice']}, until {when(label['until'])}" if label else "its label can't be read"))
        return 0
    if what == "sweep" and rest in ([], ["--dry-run"]):
        sweep(places, dry=bool(rest), say=say)
        return 0
    say("walks/homes make <folder> [<container> ...] | delete <folder> (both need NEXUS_SLICE) | list | sweep [--dry-run]")
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
