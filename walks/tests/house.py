"""A made-up house: a temporary folder in the shape of the real one, with a stand-in for docker. No test here
may use a real folder: `House` refuses one."""
import fcntl
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE.parent / "kit")]
import homes  # noqa: E402

sys.dont_write_bytecode = True
os.environ["PYTHONDONTWRITEBYTECODE"] = "1"       # (nor by the commands the tests start)
REAL = Path(os.path.expanduser("~")).resolve()
DAY = 86400


class House(unittest.TestCase):
    def setUp(self):
        os.environ.pop("NEXUS_WALK_SHARED", None)
        self.there = tempfile.TemporaryDirectory(prefix="made-up-house-", dir="/tmp")
        self.addCleanup(self.there.cleanup)
        user = Path(self.there.name).resolve() / "user"
        assert REAL not in user.parents and user != REAL, "a test must never use the real house"
        self.clock = time.time()         # (the files are of now, and `later` leaves them behind)
        self.containers = []
        self.p = homes.Places(user=user, mounts=lambda: self.containers, now=lambda: self.clock)
        self.write(self.p.protect, f"# kept\n{self.p.main}/trees/kept 2027-01-31T00:00  # [stale ok] somebody's\n")
        self.write(self.p.gate_lock)
        self.said = []

    def write(self, path, text="x\n"):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    def hold(self, path):
        """The lock at `path` held, as another process would, until the test ends or lets go."""
        path.parent.mkdir(parents=True, exist_ok=True)
        file = open(path, "a+")
        fcntl.flock(file, fcntl.LOCK_EX)
        self.addCleanup(file.close)
        return file

    def pc(self, folder="nexus-walk-hosting-a", slice_name="a", run="20261220-101010", label=True):
        root = self.p.cache / folder
        home = root / "run-homes" / f"{slice_name}-{run}"
        self.write(home / "pc" / "wine" / "system.reg")
        self.write(root / "runs" / run / "report.md")
        if label:
            self.assertTrue(homes.write_label(home, "pc", slice_name, home.name, [f"nexus-{slice_name}-pc"], home.parent / f".{slice_name}.lock", self.p))
        return home

    def phone(self, folder=None, slice_name="a", label=True):
        """A phone's folder as `scripts/emu` leaves it, its `sdk` a link to the shared one."""
        cache = folder or self.p.main / "experiments" / slice_name / "emu"
        home = homes.phone_home(cache)
        self.write(home / "userdata-qemu.img.qcow2")
        self.write(home.with_suffix(".ini"))
        self.write(cache / "shots" / "one.png")
        self.write(self.p.main / "sdk" / "system-images" / "system.img")
        if not (cache / "sdk").exists():
            (cache / "sdk").symlink_to(self.p.main / "sdk")
        if label:
            homes.write_label(home, "phone", slice_name, "r", [f"nexus-emu-{slice_name}-phone"], cache / homes.IMAGE_LOCK, self.p)
        return home

    def everything(self):
        """Every path in the house, but the register's and the locks'."""
        return {str(path.relative_to(self.p.user)) for path in self.p.user.rglob("*")
                if self.p.register not in path.parents and path != self.p.register and not path.name.endswith(".lock")}

    def later(self, days=3.1):
        self.clock += days * DAY

    def sweep(self, dry=False):
        self.said = []
        return homes.sweep(self.p, dry=dry, say=self.said.append)

    def stays(self, home, word):
        """The sweep leaves this home, whole, and says why with this word."""
        before = self.everything()
        self.assertEqual(self.sweep(), [])
        self.assertEqual(self.everything(), before)
        line = next(line for line in self.said if str(home) in line)
        self.assertIn("stays", line)
        self.assertIn(word, line)
