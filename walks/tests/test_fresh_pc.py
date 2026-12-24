"""What Windows' fresh set (kit/checks/fresh_pc.py) says of a profile and of Wine's credentials, and how one copy becomes
the other series in the same home."""
import json
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from io import StringIO
from pathlib import Path
from types import SimpleNamespace

sys.path[:0] = [str(Path(__file__).resolve().parent)]
import pretend  # noqa: E402,F401 - (puts the kit on the path)
import run as kit_run  # noqa: E402
import windows  # noqa: E402
from checks import fresh_pc  # noqa: E402
from config import Run  # noqa: E402
from walk import Fail  # noqa: E402

REGISTRY = r'''WINE REGISTRY Version 2

[Software\\Wine\\Credential Manager] 1798087372
#time=1dc000000000000
"EncryptionKey"=hex:01,02

[Software\\Wine\\Credential Manager\\Generic: secret:nexus-device.Nexus Music] 1798087372
#time=1dc000000000001
"Password"=hex:0a,0b,\
  0c
"UserName"="secret:nexus-device"

[Software\\Wine\\Debug] 1798087372
"x"="y"
'''
MORE = r'''
[Software\\Wine\\Credential Manager\\Generic: secret:v1:nexus-device.Nexus Music] 1798087399
"Password"=hex:0d
'''


class Profile(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="made-up-fresh-pc-")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        (self.root / "evidence").mkdir()
        (self.root / "wine").mkdir()
        self.registry(REGISTRY)
        for name in ("config/settings.json", "data/downloads/a.flac", "cache/covers/a"):
            self.put(name, "as it was")
        self.w = SimpleNamespace(out=self.root, pc=SimpleNamespace(home=self.root, profile=lambda: self.root / "profile"))
        self.before = fresh_pc.Seen(self.w.pc)

    def registry(self, text):
        (self.root / "wine" / "user.reg").write_text(text)

    def put(self, name, text):
        path = self.root / "profile" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

    def wrong(self, new=False):
        with self.assertRaises(Fail) as why:
            fresh_pc.compared(self.w, self.before, "after", new)
        return str(why.exception)

    def test_1x_beside_it_is_no_change(self):
        self.put("config/v1/settings.json", "1.x's")
        self.put("cache/v1/covers/a", "1.x's")
        self.registry(REGISTRY + MORE)
        self.assertIn("all 3 files (size, time, hash) and 1 credentials of 0.41.x", fresh_pc.compared(self.w, self.before, "after"))

    def test_each_change_is_named(self):
        self.put("data/downloads/a.flac", "as it is ")
        self.assertIn("data/downloads/a.flac was changed", self.wrong())

    def test_another_time_alone_is_a_change(self):
        os.utime(self.root / "profile" / "cache/covers/a", (1, 1))
        self.assertIn("cache/covers/a was changed", self.wrong())

    def test_a_file_gone_and_one_new(self):
        (self.root / "profile" / "cache/covers/a").unlink()
        self.put("config/v1.json", "outside 1.x's folder")
        said = self.wrong()
        self.assertIn("cache/covers/a is gone", said)
        self.assertIn("config/v1.json is new", said)

    def test_credentials(self):
        self.registry(REGISTRY.replace("0a,0b", "0a,0f"))
        self.assertIn("the credential Generic: secret:nexus-device.Nexus Music was changed", self.wrong())
        self.registry(REGISTRY.split("[Software\\\\Wine\\\\Credential Manager\\\\Generic")[0])
        self.assertIn("is gone", self.wrong())

    def test_the_other_way_round(self):
        self.put("config/v1/settings.json", "1.x's")
        self.registry(REGISTRY + MORE)
        self.before = fresh_pc.Seen(self.w.pc)
        self.put("config/settings.json", "0.41.x went on")
        self.assertIn("all 1 files (size, time, hash) and 1 credentials of 1.x", fresh_pc.compared(self.w, self.before, "after", new=True))
        self.put("config/v1/settings.json", "by 0.41.x")
        self.assertIn("config/v1/settings.json was changed", self.wrong(new=True))


class OneHomeTwoSeries(unittest.TestCase):
    def test_becomes(self):
        with tempfile.TemporaryDirectory(prefix="made-up-fresh-pc-") as folder:
            pc = windows.Windows(Run(slice="made-up", root=Path(folder), run_dir=Path(folder) / "one"), Path("none.exe"))
            pc.become("old.exe", "", "https://nexus.example.org:1")
            self.assertEqual(pc.folder("config"), pc.profile() / "config")
            self.assertFalse(pc.home.exists())                 # (its first start makes the home)
            old = pc.folder("config") / "settings.json"
            old.parent.mkdir(parents=True)
            old.write_text("0.41.x's")
            pc.become("new.exe", "v1", "https://nexus.example.org:2")
            self.assertEqual(json.loads((pc.profile() / "config" / "v1" / "settings.json").read_text()), pc.QUIET)
            self.assertEqual(old.read_text(), "0.41.x's")
            (pc.folder("config") / "settings.json").write_text('{"volume":0.2}')
            pc.become("new.exe", "v1", "https://nexus.example.org:2")
            self.assertEqual(pc.settings(), {"volume": 0.2})

    def test_the_library_copy_of_either_series(self):
        with tempfile.TemporaryDirectory(prefix="made-up-fresh-pc-") as folder:
            pc = windows.Windows(Run(slice="made-up", root=Path(folder), run_dir=Path(folder) / "one"), Path("none.exe"))
            for series, copy in (("", {"songs": [1, 2], "count": 2}), ("v1", {"songs": [1, 2], "stamp": {"count": 2, "changed_ms": 7}})):
                pc.series = series
                file = pc.folder("cache") / "pages" / "a" / "library.json"
                file.parent.mkdir(parents=True)
                file.write_text(json.dumps(copy))
                self.assertEqual(pc.library_copy(), (2, 2))

    def test_one_app_at_a_time(self):
        for wrong in ([], ["--windows", "a", "--old-apk", "b"], ["--windows", "a"], ["--apk", "a"],
                      ["--windows", "a", "--old-windows", "b", "--apk", "c"], ["--apk", "a", "--old-apk", "b", "--windows", "c"]):
            with redirect_stderr(StringIO()), self.assertRaises(SystemExit) as why:
                kit_run.main(["--set", "fresh", *wrong])
            self.assertEqual(why.exception.code, 2, wrong)


if __name__ == "__main__":
    unittest.main()
