"""The shared starting copy (kit/windows.py) and the ends of walks (kit/run.py, the Jam walks), in a made-up house."""
import argparse
import asyncio
import contextlib
import hashlib
import os
import subprocess
import sys
import threading
import time
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path[:0] = [str(Path(__file__).resolve().parent)]
from house import DAY, House, homes  # noqa: E402
sys.path.insert(1, str(Path(__file__).resolve().parents[1] / "jam"))
import hosting  # noqa: E402
import line  # noqa: E402
import run as walk_run  # noqa: E402
import windows  # noqa: E402
from config import Run  # noqa: E402

DATA = "/data/data/made.up.app"


class StartingCopy(House):
    def setUp(self):
        super().setUp()
        self.image, self.made, self.ended = "0123456789ab", [], []
        self.enterContext(mock.patch.object(windows, "sh", self.docker))

    def docker(self, *words, **how):
        words = [str(word) for word in words]
        if words[:3] == ["docker", "rm", "-f"]:
            self.ended.append((words[3], how.get("timeout")))
        if words[:3] == ["docker", "image", "inspect"]:
            return SimpleNamespace(stdout=f"sha256:{self.image}{'0' * 52}\n".encode())
        if words[:2] == ["docker", "run"]:
            template = Path(words[words.index("-v") + 1].split(":")[0])
            time.sleep(0.2)
            self.made.append(template.name.removesuffix(".making"))
            self.write(template / "wine" / "system.reg", "r" * 1_100_000)
            self.write(template / "wine" / "drive_c" / "file")
        return SimpleNamespace(stdout=b"")

    def use(self, slice_name="a"):
        return windows.template_home(Run(slice=slice_name, root=self.p.cache / f"nexus-walks-{slice_name}"), lambda _: None, self.p)

    def test_two_at_once_one_makes_it_and_both_copy(self):
        seen, both = [], threading.Barrier(2, timeout=5)

        def one(slice_name):
            with self.use(slice_name) as template:
                both.wait()                      # (both are in here together: copying is shared)
                seen.append(template)
        threads = [threading.Thread(target=one, args=(name,)) for name in "ab"]
        [thread.start() for thread in threads]
        [thread.join(10) for thread in threads]
        self.assertEqual(self.made, ["wine-template-0123456789ab"])
        self.assertEqual(seen, [self.p.shared / "wine-template-0123456789ab"] * 2)

    def test_making_another_waits_for_who_copies_and_two_are_kept(self):
        for n, image in enumerate(("aaaaaaaaaaaa", "bbbbbbbbbbbb")):
            self.image = image
            with self.use() as template:
                os.utime(template, (n + 1, n + 1))
        other = self.write(self.p.shared / "wine-template-notes" / "x")
        self.image, done = "bbbbbbbbbbbb", []

        def another():
            self.image = "cccccccccccc"
            with self.use("b"):
                done.append(1)
        with self.use():
            thread = threading.Thread(target=another)
            thread.start()
            time.sleep(0.5)
            self.assertEqual((done, len(self.made)), ([], 2))
            self.assertTrue((self.p.shared / "wine-template-aaaaaaaaaaaa").exists())
        thread.join(10)
        self.assertEqual(done, [1])
        self.assertEqual(sorted(path.name[-1] for path in self.p.shared.glob("wine-template-*")), ["b", "c", "s"])
        self.assertTrue(other.exists())

    def test_a_maker_killed_halfway_leaves_nothing_to_copy_from(self):
        """Wine writes its registry half a minute into the making: its size alone says nothing."""
        def killed(*words, **_):
            self.docker(*words)
            if [str(word) for word in words[:2]] == ["docker", "run"]:
                raise KeyboardInterrupt
            return self.docker(*words) if "inspect" in words else SimpleNamespace(stdout=b"")
        with mock.patch.object(windows, "sh", killed), self.assertRaises(KeyboardInterrupt), self.use():
            pass
        self.assertFalse((self.p.shared / "wine-template-0123456789ab").exists())
        with self.use("b") as template:
            self.assertEqual(template, self.p.shared / "wine-template-0123456789ab")
        self.assertEqual(self.made, [self.made[0]] * 2)
        self.assertEqual([path.name for path in self.p.shared.glob("wine-template-*")], ["wine-template-0123456789ab"])

    def test_who_makes_it_ends_a_maker_left_behind_by_any_slice(self):
        for image, slice_name in (("aaaaaaaaaaaa", "a"), ("bbbbbbbbbbbb", "b")):
            self.image = image
            with self.use(slice_name):
                pass
        self.assertEqual(len(self.ended), 2)
        self.assertEqual(len({name for name, _ in self.ended}), 1)
        self.assertTrue(all(limit for _, limit in self.ended))       # (docker hanging would hold every slice)

    def test_no_old_one_goes_while_a_gate_runs(self):
        gate = self.hold(self.p.gate_lock)
        for n, image in enumerate(("aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc")):
            self.image = image
            with self.use() as template:
                os.utime(template, (n + 1, n + 1))
        self.assertEqual(len(list(self.p.shared.glob("wine-template-*"))), 3)
        gate.close()
        self.image = "dddddddddddd"
        with self.use():
            pass
        self.assertEqual(sorted(path.name[-1] for path in self.p.shared.glob("wine-template-*")), ["c", "d"])

    def test_ten_copies_leave_it_as_it_was(self):
        def sums(folder):
            return {str(path.relative_to(folder)): hashlib.sha256(path.read_bytes()).hexdigest() for path in folder.rglob("*") if path.is_file()}
        with self.use() as template:
            before = sums(template)
        for n in range(10):
            run = Run(slice="a", root=self.p.cache / "nexus-walks-a", run_dir=Path(f"r{n}"))
            copy = windows.Windows(run, Path("none.exe"))
            with mock.patch.object(windows.homes, "Places", lambda: self.p):
                copy.make_home(lambda _: None)
            (copy.home / "wine" / "system.reg").write_text("changed")
        self.assertEqual(sums(self.p.shared / "wine-template-0123456789ab"), before)

    def test_an_old_kits_copy_is_neither_used_nor_removed(self):
        old = self.write(self.p.cache / "nexus-walks-a" / "cache" / "wine-template-0123456789ab" / "wine" / "system.reg", "r" * 1_100_000)
        with self.use():
            pass
        self.assertEqual(len(self.made), 1)
        self.assertTrue(old.exists())


class AWalk(House):
    """One walk of run.py's, with stand-ins for the servers and the phone's own command."""

    def setUp(self):
        super().setUp()
        self.order, self.lines = [], []
        self.run_ = Run(slice="a", root=self.p.cache / "nexus-walks-a", run_dir=self.p.cache / "nexus-walks-a" / "runs" / "20261220-101010")
        self.home = self.pc("nexus-walks-a")
        self.phone_ = self.phone(self.p.cache / "nexus-walks-a" / "cache" / "emulator")
        self.assertEqual(self.home, self.run_.homes)
        self.write(self.home / "pc" / "wine.log", "said")
        self.enterContext(mock.patch.dict(os.environ))
        os.environ.pop("NEXUS_ANDROID_CACHE", None)
        os.environ.pop("NEXUS_KEEP_EMULATOR", None)
        for name, stand_in in (("take_out_all", lambda *_: None), ("say", self.lines.append),
                               ("emulator", lambda repo, run, what: self.order.append(f"emulator {what}"))):
            self.enterContext(mock.patch.object(walk_run, name, stand_in))
        self.enterContext(mock.patch.object(walk_run.rig, "down", lambda *_, **__: self.order.append("servers down")))
        self.enterContext(mock.patch.object(walk_run.homes, "Places", lambda: self.p))
        self.enterContext(mock.patch.dict(sys.modules, {"phone": SimpleNamespace(DATA=DATA, Phone=lambda _: self.walk.phone)}))
        self.walk = SimpleNamespace(
            out=self.run_.run_dir, gates={"emulator": None}, pc=SimpleNamespace(home=self.home / "pc", folder=lambda part: self.home / "pc" / "profile" / part / "v1", close=lambda: self.order.append("PC closed")),
            phone=SimpleNamespace(adb=self.adb, sh=self.adb_shell), old=None)
        self.on_the_phone = {}

    def adb(self, *words):
        self.order.append("phone log")
        return self.on_the_phone[words[2]] if words[:2] == ("exec-out", "cat") else b"a line\n"

    def adb_shell(self, command):
        return "\n".join(path for path in self.on_the_phone if command.startswith("ls ") and any(path.startswith(word.rstrip('*')) for word in command.split()[1:]))

    def end(self, **words):
        walk_run.tear_down(self.walk, self.run_, True, argparse.Namespace(phone_repo=None, keep_homes=words.get("keep_homes", False)))
        return next(line for line in self.lines if "homes" in line)


class Ends(AWalk):
    def test_records_first_then_the_homes(self):
        self.assertEqual(self.end(), "walk: homes deleted: PC, phone")
        self.assertEqual(self.order, ["PC closed", "phone log", "phone log", "emulator down", "servers down"])
        self.assertFalse(self.home.exists() or self.phone_.exists())
        evidence = self.run_.run_dir / "evidence"
        self.assertEqual(((evidence / "windows" / "wine.log").read_text(), (evidence / "phone" / "crashes.txt").read_text()), ("said", "a line\n"))

    def test_the_phone_apps_own_records(self):
        self.on_the_phone = {f"{DATA}/files/diagnostics.txt": b"diagnostics", "/data/anr/anr_2026-12-23": b"stuck"}      # (and no car record)
        self.end()
        kept = self.run_.run_dir / "evidence" / "phone"
        self.assertEqual({path.name: path.read_bytes() for path in kept.iterdir()},
                         {"logcat.txt": b"a line\n", "crashes.txt": b"a line\n", "diagnostics.txt": b"diagnostics", "anr_2026-12-23": b"stuck"})

    def test_records_that_cannot_be_copied_keep_the_homes(self):
        def dead(*_):
            raise RuntimeError("no phone")
        self.walk.phone.adb = dead
        self.assertIn("could not be copied", self.end())
        self.assertTrue(self.home.exists() and self.phone_.exists())

    def test_keep_homes_holds_for_a_phone_of_several_walks_too(self):
        os.environ["NEXUS_KEEP_EMULATOR"] = "1"
        self.assertIn("kept (--keep-homes), until", self.end(keep_homes=True))
        self.assertTrue(self.home.exists() and self.phone_.exists())

    def test_keep_homes_stops_everything_and_leaves_them(self):
        self.assertIn("kept (--keep-homes), until", self.end(keep_homes=True))
        self.assertTrue(self.home.exists() and self.phone_.exists())
        self.assertIn("emulator down", self.order)

    def test_one_phone_for_several_walks(self):
        os.environ["NEXUS_KEEP_EMULATOR"] = "1"
        self.assertIn("the phone stays for the next walk", self.end())
        self.assertTrue(self.phone_.exists() and not self.home.exists())
        self.assertNotIn("emulator down", self.order)

    def test_the_nightlys_own_phone_stays(self):
        nightly = self.phone(self.p.main / "walks" / "emulator", "walks", label=False)
        os.environ["NEXUS_ANDROID_CACHE"] = str(nightly.parents[3])
        walk_run.label_phone(self.run_)
        self.assertEqual(self.end(), "walk: homes deleted: PC; the phone stays, as it should (its folder is kept for good)")
        self.assertTrue(nightly.exists() and not self.home.exists())

    def test_the_label_of_a_phone_that_started(self):
        (self.phone_ / homes.LABEL).unlink()
        walk_run.label_phone(self.run_)
        self.assertEqual(homes.read_label(self.phone_)["containers"], ["nexus-emu-a-phone"])

    def test_down_leaves_another_slices_home(self):
        others = [self.pc("nexus-walks-a", "a-b"), self.pc("nexus-walks-a", "a-c", label=False), self.pc("nexus-walks-a", "a-c", "state", label=False)]
        mine = [self.home, self.pc("nexus-walks-a", run="20261207-101010", label=False), self.pc("nexus-walks-a", run="state", label=False)]
        walk_run.home.remove_slice(self.run_)
        self.assertEqual([home.exists() for home in others + mine], [True] * 3 + [False] * 3)

    def test_down_leaves_a_protected_home(self):
        self.p.protect.write_text(f"{self.home} 2027-01-31T00:00\n")
        walk_run.home.remove_slice(self.run_)
        self.assertTrue(self.home.exists())


class BringUp(AWalk):
    """run.py's `bring_up`: whose phone it is, looked at before the emulator starts, labelled whatever comes."""

    def setUp(self):
        super().setUp()
        homes.delete(self.phone_, self.p, timed=False, held=True)
        self.comes = lambda: self.phone(self.phone_.parents[3], label=False)
        for name in ("up", "song_ids"):
            self.enterContext(mock.patch.object(walk_run.rig, name, lambda *_, **__: None))
        self.enterContext(mock.patch.object(walk_run, "put_in", lambda *_: None))
        self.enterContext(mock.patch.object(walk_run, "emulator", lambda *_: self.comes() and None))
        self.enterContext(mock.patch.object(walk_run, "Windows", lambda *_, **__: self.walk.pc))
        self.walk.gates = {}
        self.walk.gate = self.gate

    def gate(self, name, test):
        self.walk.gates[name] = test() if name in ("servers", "emulator") else "not in this test"
        return self.walk.gates[name] is None

    def bring_up(self):
        walk_run.bring_up(self.walk, self.run_, argparse.Namespace(which="local", windows=Path("none.exe"), seed=None, phone_repo=None, breaks=[], apk=None), True, self.run_.run_dir)

    def test_a_phone_that_came_is_this_walks(self):
        self.bring_up()
        self.assertEqual(homes.read_label(self.phone_)["slice"], "a")
        self.assertEqual(self.end(), "walk: homes deleted: PC, phone")

    def test_a_phone_prepared_by_hand_stays(self):
        self.phone(self.phone_.parents[3], label=False)
        self.bring_up()
        self.assertIn("homes LEFT: phone", self.end())
        self.assertTrue(self.phone_.exists())

    def test_a_phone_another_slice_kept_stays_theirs_until_its_time(self):
        self.phone(self.phone_.parents[3], "b")
        self.bring_up()
        self.assertIn("slice b's", self.end())
        self.assertEqual(homes.read_label(self.phone_)["slice"], "b")
        self.later()
        self.pc("nexus-walks-a")
        self.lines.clear()
        self.bring_up()
        self.assertEqual(self.end(), "walk: homes deleted: PC, phone")


    def cut_off(self):
        self.phone(self.phone_.parents[3], label=False)
        raise KeyboardInterrupt("Ctrl+C while the emulator starts")

    def test_the_phone_of_a_start_cut_off_is_this_walks(self):
        self.comes = self.cut_off
        with self.assertRaises(KeyboardInterrupt):
            self.bring_up()
        self.assertEqual(homes.read_label(self.phone_)["slice"], "a")

    def test_the_pc_home_is_labelled_before_the_copying(self):
        copy = windows.Windows(Run(slice="c", root=self.p.cache / "nexus-walks-c", run_dir=Path("20261220-111111")), Path("none.exe"))
        template = self.write(self.p.user / "template" / "wine" / "system.reg").parents[1]

        def killed(*_, **__):
            raise KeyboardInterrupt
        with mock.patch.object(windows, "template_home", lambda *_: contextlib.nullcontext(template)), \
                mock.patch.object(windows.shutil, "copytree", killed), self.assertRaises(KeyboardInterrupt):
            copy.make_home(lambda _: None)
        self.assertTrue(copy.run.homes.is_dir())
        self.later()
        self.assertIn(copy.run.homes, self.sweep())


class Started(House):
    def test_a_copy_started_again_in_its_home_has_three_days_again(self):
        run = Run(slice="c", root=self.p.cache / "nexus-walks-c", run_dir=Path("20261220-111111"))
        self.enterContext(mock.patch.object(windows.homes, "Places", lambda: self.p))
        self.enterContext(mock.patch.object(windows, "Sound", mock.Mock()))
        self.enterContext(mock.patch.object(windows, "sh", mock.Mock()))
        self.write(run.tls / "front.pem")
        copy = windows.Windows(run, self.write(self.p.user / "app.exe"))
        self.enterContext(mock.patch.object(copy, "running", lambda: True))
        self.enterContext(mock.patch.object(copy, "words", lambda _: True))
        copy.home.mkdir(parents=True)
        copy.start(keep_home=True)
        self.assertEqual(homes.read_label(run.homes)["until"], self.clock + 3 * DAY)
        self.later(2)
        copy.start(keep_home=True)
        self.assertEqual(homes.read_label(run.homes)["until"], self.clock + 3 * DAY)


class Nightly(House):
    """The end of walks/line."""

    def setUp(self):
        super().setUp()
        self.enterContext(mock.patch.object(line, "ROOT", self.p.main / "walks"))
        self.enterContext(mock.patch.object(line, "log", self.said.append))
        release = line.ROOT / "work/phone/app/build/core/target/x86_64-linux-android/release"
        for n in range(1, 5):
            home = release / "build/nexus-core" / f"{n:016x}"
            os.utime(self.write(home / "fingerprint/lib-nexus_core", (1000 + n).to_bytes(8, "little").hex()), (n, n))
        neighbour = release / "build/nexus-core-android" / f"{9:016x}"
        self.write(neighbour / "fingerprint/lib-x.json", '{"deps": [[1, "nexus_core", false, 1004]]}')
        os.link(self.write(neighbour / "out/libnexus_core_android.so"), release / "libnexus_core_android.so")
        self.cores = release / "build/nexus-core"
        self.old = self.pc()
        self.later()

    def test_old_cores_and_old_homes_go(self):
        line.tidy_homes(self.p)
        self.assertEqual(len(list(self.cores.iterdir())), 2)
        self.assertFalse(self.old.exists())

    def test_nothing_goes_while_a_gate_runs_or_if_protected(self):
        gate = self.hold(self.p.gate_lock)
        line.tidy_homes(self.p)
        gate.close()
        self.p.protect.write_text(f"{self.p.cache}\n")
        line.tidy_homes(self.p)
        self.assertEqual(len(list(self.cores.iterdir())), 4)
        self.assertTrue(self.old.exists())

    def test_one_that_fails_stops_neither_the_other_nor_the_night(self):
        with mock.patch.object(line.cores, "tidy_cores", side_effect=RuntimeError("no")):
            line.tidy_homes(self.p)
        self.assertFalse(self.old.exists())
        self.assertTrue(any("old cores failed" in one for one in self.said))

    def test_every_night_ends_with_it(self):
        order = []
        with mock.patch.multiple(line, tear_down=lambda *_: order.append("down"), tidy=lambda _: order.append("tidy"), board=lambda _: None,
                                 page=lambda *_, **__: "page", ImageLock=mock.Mock(side_effect=line.Held("taken")), tidy_homes=lambda _: order.append("homes")):
            self.assertEqual(line.main([]), 4)
        self.assertEqual(order, ["down", "tidy", "homes"])


class Words(House):
    def house_of_an_old_home(self):
        """A made-up house for a real command: its protect list, its gate's lock, and a home whose time is over."""
        self.clock -= 10 * DAY
        home = self.pc()
        docker = self.write(self.p.user / "bin" / "docker", "#!/bin/sh\nexit 0\n")      # (no containers at all)
        docker.chmod(0o755)
        return home, {**os.environ, "HOME": str(self.p.user), "PATH": f"{docker.parent}:{os.environ['PATH']}"}

    def test_the_sweeps_words(self):
        for listing, doing in ((("run", "--sweep", "--dry-run"), ("run", "--sweep")), (("homes", "sweep", "--dry-run"), ("homes", "sweep"))):
            home, env = self.house_of_an_old_home()
            for words, there in ((listing, True), (doing, False)):
                said = subprocess.run([str(Path(__file__).resolve().parents[1] / words[0]), *words[1:]], capture_output=True, text=True, env=env, timeout=60)
                self.assertEqual((said.returncode, home.exists()), (0, there), said.stdout + said.stderr)
                self.assertIn(("would delete " if there else "deleted ") + str(home), said.stdout)
            self.clock += 10 * DAY

    def test_the_jam_walks_keep_homes(self):
        run = Run(slice="j", root=self.p.cache / "nexus-walk-hosting-j", run_dir=Path("state"))
        self.enterContext(mock.patch.dict(os.environ, NEXUS_SLICE="j", HOME=str(self.p.user)))
        self.enterContext(mock.patch.object(hosting.homes, "Places", lambda: self.p))
        self.enterContext(mock.patch.object(hosting.front, "certificate", lambda _: None))
        self.enterContext(mock.patch.object(hosting.rig, "down", lambda *_: None))
        self.enterContext(mock.patch.object(hosting, "House", mock.Mock()))
        self.enterContext(mock.patch("builtins.print"))
        for words, there in ((["--down", "--keep-homes"], True), (["--down"], False)):
            home = self.pc("nexus-walk-hosting-j", "j", "state")
            self.assertEqual(home, run.homes)
            with mock.patch.object(sys, "argv", ["hosting.py", *words]):
                asyncio.run(hosting.main())
            self.assertEqual(home.exists(), there)

    def test_every_command_says_its_options(self):
        walks = Path(__file__).resolve().parents[1]
        for words in (["run", "--help"], ["jam/hosting.py", "--help"], ["line", "--help"]):
            said = subprocess.run([str(walks / words[0]) if words[0] != "jam/hosting.py" else sys.executable, *([str(walks / words[0])] if "." in words[0] else []), words[1]],
                                  capture_output=True, text=True, env={**os.environ, "HOME": str(self.p.user)}, timeout=60)
            self.assertEqual(said.returncode, 0, said.stderr)
            self.assertTrue(words[0] == "line" or "--keep-homes" in said.stdout)
