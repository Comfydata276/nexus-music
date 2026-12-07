"""Who holds an emulator image. Two emulators started on one image folder (NEXUS_ANDROID_CACHE)
cannot both run: the second waits for the image's write lock until it gives up (7 Dec: 420 s,
then 41 checks NOT RUN). So before an emulator is started the kit asks two things, and stops at
once, in one line, if either says the image is taken:

- is a running container using the folder (any container whose mounts include its `home`,
  where the emulator's files are: an engineer's `scripts/emu` as much as a walk);
- is the folder's lock file (`.walks-image.lock`, an flock) held by a walk run or `walks/line`,
  which hold it for their whole run and write who they are into it.

`walks/line` takes the lock before anything starts and passes its token to the runs it starts
(`NEXUS_IMAGE_LOCK`), which then do not take it again."""
import fcntl
import json
import os
import secrets
import subprocess
import time
from pathlib import Path

LOCK = ".walks-image.lock"
HELD = 5            # walks/run's exit status when the image is held: not a failed check


class Held(Exception):
    """The image is in use: one plain line that names the image and the holder."""


def emulator_cache(run=None):
    """The emulator's folder a walk would use: NEXUS_ANDROID_CACHE, else the run's own."""
    given = os.environ.get("NEXUS_ANDROID_CACHE")
    return Path(given) if given else Path(run.cache) / "emulator"


def containers_using(cache, own=None):
    """The running containers that mount the image folder's `home` (or the folder itself)."""
    targets = {str(Path(cache).resolve()), str((Path(cache) / "home").resolve())}
    ids = subprocess.run(["docker", "ps", "-q"], capture_output=True, text=True).stdout.split()
    if not ids:
        return []
    said = subprocess.run(["docker", "inspect", "--format", "{{.Name}}|{{range .Mounts}}{{.Source}};{{end}}", *ids],
                          capture_output=True, text=True).stdout
    found = []
    for line in said.splitlines():
        name, _, mounts = line.partition("|")
        name = name.lstrip("/")
        if name == own:
            continue
        for source in filter(None, mounts.split(";")):
            try:
                real = str(Path(source).resolve())
            except OSError:
                real = source
            if real in targets:
                found.append(name)
                break
    return found


def holder(cache):
    """Who wrote the lock file (their own words), or ""."""
    try:
        said = json.loads((Path(cache) / LOCK).read_text() or "{}")
    except (OSError, ValueError):
        return ""
    return said.get("who", "")


class ImageLock:
    """The image folder's lock, held until `release()` (or the process ends)."""

    def __init__(self, cache):
        self.cache = Path(cache)
        self.file = None
        self.token = None

    def take(self, who, own_container=None):
        """Takes the lock for `who` (words: what holds it). Raises Held if the image is in use.
        A token from NEXUS_IMAGE_LOCK that matches the file's means the caller's parent (walks/line)
        holds it already: nothing more is taken."""
        self.cache.mkdir(parents=True, exist_ok=True)
        path = self.cache / LOCK
        inherited = os.environ.get("NEXUS_IMAGE_LOCK")
        if inherited:
            try:
                if json.loads(path.read_text() or "{}").get("token") == inherited:
                    self.check_containers(own_container)
                    return self
            except (OSError, ValueError):
                pass
        self.file = open(path, "a+")
        try:
            fcntl.flock(self.file, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            self.file.close()
            self.file = None
            raise Held(f"the emulator image {self.cache} is held by {holder(self.cache) or 'another walk'}"
                       + self.users(own_container) + "; not started") from None
        try:
            self.check_containers(own_container)
        except Held:
            self.release()
            raise
        self.token = secrets.token_hex(8)
        self.file.seek(0)
        self.file.truncate()
        self.file.write(json.dumps({"who": f"{who} (pid {os.getpid()}, since {time.strftime('%Y-%m-%d %H:%M %Z')})",
                                    "token": self.token}))
        self.file.flush()
        return self

    def users(self, own):
        names = containers_using(self.cache, own)
        return f", in use by container {', '.join(names)}" if names else ""

    def check_containers(self, own):
        names = containers_using(self.cache, own)
        if names:
            raise Held(f"the emulator image {self.cache} is in use by container {', '.join(names)}"
                       f"{' (' + holder(self.cache) + ')' if holder(self.cache) else ''}; not started")

    def release(self):
        if self.file is not None:
            try:
                self.file.seek(0)
                self.file.truncate()
                fcntl.flock(self.file, fcntl.LOCK_UN)
            finally:
                self.file.close()
                self.file = None
