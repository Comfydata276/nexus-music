"""Whose Windows home it is. Each run has its own: `<walks dir>/run-homes/<slice>-<run>/` (the
run's folder name, a time), made by that run when its Windows copy starts and removed by that
run's tear-down, never by another's. (Before 7 Dec every slice's home was `<walks dir>/homes/pc`,
and every tear-down deleted `homes/`: two slices walking at once wiped each other's profile.
`run-homes/` is a different folder, so an older kit's tear-down cannot reach it either.)

Two runs in one slice would also share container names (`nexus-<slice>-pc`), so a run holds
its slice's lock (`run-homes/.<slice>.lock`, an flock) for its whole life, and before it starts
it asks two things, stopping at once in one line (exit 5, as for an emulator image) if either
says the slice is taken:

- is the slice's lock held by a live run (it wrote who it is into the file);
- is a container of the slice's Windows copies running (`nexus-<slice>-pc*`: a `--keep` run
  whose process has ended, or an older kit), whose home it then names.

`walks/run --down` removes only its own slice's homes, after the slice's containers."""
import fcntl
import json
import os
import re
import shutil
import subprocess
import time
from pathlib import Path

import homes
from image import Held

FOLDER = "run-homes"


def slice_lock(run):
    return Path(run.root) / FOLDER / f".{run.slice}.lock"


def homes_of_slice(run):
    return sorted((Path(run.root) / FOLDER).glob(f"{run.slice}-*"))


def windows_containers(run):
    """Running containers of this slice's Windows copies, with the home each mounts."""
    names = subprocess.run(["docker", "ps", "--filter", f"name=^nexus-{run.slice}-pc", "--format", "{{.Names}}"],
                           capture_output=True, text=True).stdout.split()
    found = []
    for name in names:
        mounts = subprocess.run(["docker", "inspect", "--format",
                                 "{{range .Mounts}}{{if eq .Destination \"/walk\"}}{{.Source}}{{end}}{{end}}", name],
                                capture_output=True, text=True).stdout.strip()
        found.append(f"{name} (home {mounts or 'unknown'})")
    return found


class HomeClaim:
    """The slice's lock, held until `release()` (or the process ends)."""

    def __init__(self, run):
        self.run = run
        self.file = None

    def take(self, who):
        path = slice_lock(self.run)
        path.parent.mkdir(parents=True, exist_ok=True)
        self.file = open(path, "a+")
        try:
            fcntl.flock(self.file, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            self.file.seek(0)
            said = self.file.read()
            self.file.close()
            self.file = None
            try:
                said = json.loads(said or "{}")
            except ValueError:
                said = {}
            raise Held(f"slice {self.run.slice}'s Windows home {said.get('home', '')} is in use by "
                       f"{said.get('who', 'another walk')}; not started") from None
        running = windows_containers(self.run)
        if running:
            self.release()
            raise Held(f"slice {self.run.slice}'s Windows copy is still running: {', '.join(running)}; "
                       f"not started (a kept run? `walks/run --down` with NEXUS_SLICE={self.run.slice})")
        self.who = f"{who} (pid {os.getpid()}, since {time.strftime('%Y-%m-%d %H:%M %Z')})"
        self.write(home="")
        return self

    def write(self, home):
        self.file.seek(0)
        self.file.truncate()
        self.file.write(json.dumps({"who": self.who, "home": str(home)}))
        self.file.flush()

    def release(self):
        if self.file is not None:
            try:
                self.file.seek(0)
                self.file.truncate()
                fcntl.flock(self.file, fcntl.LOCK_UN)
            finally:
                self.file.close()
                self.file = None


def remove_slice(run):
    """`--down`: the homes this slice's runs left (after its containers are gone)."""
    for home in homes_of_slice(run):
        # (`walk-*` is also what slice `walk-b` calls its homes. The label says whose it is; without one, as
        # an older kit leaves them, only a name that is this slice's and then a run's.)
        label = homes.read_label(home)
        mine = label["slice"] == run.slice if label else re.fullmatch(r"\d{8}-\d{6}|state|none", home.name[len(run.slice) + 1:])
        kept = mine and homes.protected(home, homes.Places())
        if kept:
            print(f"homes LEFT: {home}, {kept}", flush=True)
        elif mine:
            shutil.rmtree(home, ignore_errors=True)
