"""Labels, the seven questions, the sweep and the end of a walk (kit/homes.py), in a made-up house.

    python3 -I -m unittest discover -s walks/tests -v        (from the repository; about a second)"""
import json
import os
import subprocess
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path[:0] = [str(Path(__file__).resolve().parent), str(Path(__file__).resolve().parents[1] / "jam")]
from house import DAY, House, homes  # noqa: E402
import joining  # noqa: E402


class Sweep(House):
    def test_all_yes_and_exactly_that_one_goes(self):
        old, before = self.pc(), self.everything()
        self.later()
        young = self.pc("nexus-walks", "b")
        added = self.everything() - before
        self.assertEqual(self.sweep(), [old])
        self.assertFalse(old.exists())
        self.assertTrue(young.exists())
        lost = (before | added) - self.everything()
        self.assertTrue(lost and all(path.startswith(str(old.relative_to(self.p.user))) for path in lost), lost)

    def test_a_phone_goes_and_what_is_beside_it_stays(self):
        home = self.phone()
        self.later()
        self.assertEqual(self.sweep(), [home])
        self.assertFalse(home.exists() or home.with_suffix(".ini").exists())
        cache = home.parents[3]
        self.assertTrue((cache / "shots" / "one.png").exists() and (cache / "sdk").is_symlink())
        self.assertTrue((self.p.main / "sdk" / "system-images" / "system.img").exists())

    def test_listing_changes_nothing(self):
        home = self.pc()
        self.later()
        before = self.everything()
        self.assertEqual(self.sweep(dry=True), [home])
        self.assertEqual(self.everything(), before)
        self.assertIn("would delete", self.said[0])

    # 1. the label
    def test_1_no_label(self):
        home = self.pc()
        (home / homes.LABEL).unlink()
        self.later()
        self.stays(home, "no label")

    def test_1_a_label_that_cannot_be_read(self):
        home = self.pc()
        good = json.loads((home / homes.LABEL).read_text())
        self.later()
        for text in ("", "{", "[]", json.dumps({**good, "what": "x"}), json.dumps({**good, "until": "soon"}), json.dumps({**good, "until": True}),
                     json.dumps({k: v for k, v in good.items() if k != "slice"})):
            (home / homes.LABEL).write_text(text)
            self.stays(home, "no label")

    def test_1_another_homes_label(self):
        home, other = self.pc(), self.pc(slice_name="b")
        (home / homes.LABEL).write_text((other / homes.LABEL).read_text())
        self.later()
        self.assertEqual(self.sweep(), [other])
        self.assertTrue((home / "pc" / "wine" / "system.reg").exists())

    def test_1_a_label_that_is_a_link(self):
        home = self.pc()
        (home / homes.LABEL).rename(home / "elsewhere")
        (home / homes.LABEL).symlink_to(home / "elsewhere")
        self.later()
        self.stays(home, "no label")

    def test_a_label_that_cannot_be_written_stops_no_walk(self):
        home = self.pc(label=False)
        home.chmod(0o500)
        self.addCleanup(home.chmod, 0o700)
        self.assertIsNone(homes.write_label(home, "pc", "a", "r", [], None, self.p))

    # 2. the time
    def test_2_its_time_is_not_over(self):
        home = self.pc()
        self.later(2.9)
        self.stays(home, "may stay until")

    def test_2_another_start_gives_it_three_days_again(self):
        home = self.pc()
        self.later(2)
        self.pc()
        self.later(2)
        self.stays(home, "may stay until")

    def test_2_used_by_hand_since(self):
        """`scripts/emu start` and older kits use the same phone and renew no label."""
        home = self.phone()
        self.later(5)
        used = home / "userdata-qemu.img.qcow2"
        os.utime(used, (self.clock - DAY,) * 2)
        self.stays(home, "used since")
        self.later(2.1)
        self.assertEqual(self.sweep(), [home])

    def test_2_used_by_hand_after_a_gate_left_it_to_the_sweep(self):
        home = self.phone()
        homes.end_now(home, self.p)
        used = home / "userdata-qemu.img.qcow2"
        self.clock += DAY
        os.utime(used, (self.clock - 60,) * 2)
        self.stays(home, "used since")

    def test_another_slices_phone_used_by_hand_since_is_still_theirs(self):
        home = self.phone()
        self.later(5)
        self.assertTrue(homes.free_for(home, "b", self.p))
        os.utime(home / "userdata-qemu.img.qcow2", (self.clock - DAY,) * 2)
        self.assertFalse(homes.free_for(home, "b", self.p))
        self.assertTrue(homes.free_for(home, "a", self.p))

    def test_2_the_clock_gone_back(self):
        home = self.pc()
        label = json.loads((home / homes.LABEL).read_text())
        (home / homes.LABEL).write_text(json.dumps({**label, "until": self.clock - 30 * DAY}))
        self.clock -= 20 * DAY
        self.stays(home, "clock")

    # 3. the place
    def test_3_places_no_home_is_labelled_in(self):
        for path in (self.p.main / "home/.android/avd/nexus-phone.avd", self.p.main / "walks/emulator/home/.android/avd/nexus-phone.avd",
                     self.p.shared / "wine-template-0123456789ab", self.p.cache / "nexus-walks" / "runs" / "x", self.p.main / "trees/x/run-homes/a-1",
                     self.p.user / ".config/nexus-music-android", self.p.cache / "nexus-walks" / "run-homes", self.p.main / "experiments" / "x"):
            path.mkdir(parents=True, exist_ok=True)
            for kind in ("pc", "phone"):
                self.assertIsNone(homes.write_label(path, kind, "a", "r", [], None, self.p), path)
            self.assertFalse((path / homes.LABEL).exists())

    def test_3_a_label_put_there_by_hand_does_not_help(self):
        good = json.loads((self.pc() / homes.LABEL).read_text())
        for n, (kind, path) in enumerate((("phone", self.p.main / "home/.android/avd/nexus-phone.avd"),
                                          ("phone", self.p.main / "walks/emulator/home/.android/avd/nexus-phone.avd"),
                                          ("pc", self.p.main / "walks/work/run-homes/a-1"), ("own", self.p.main / "briefs/trial"),
                                          ("own", self.p.main / "walk-kept/home-A"), ("own", self.p.main / "sdk"), ("strange", self.p.cache / "nexus-walks/run-homes/a-2"))):
            self.write(path / "thing")
            (path / homes.LABEL).write_text(json.dumps({**good, "kind": kind, "path": str(path)}))
            self.write(self.p.register / f"by-hand-{n}.path", str(path))
        self.later()
        self.sweep()
        for line in self.said[:-1]:
            if "nexus-walk-hosting-a" not in line:
                self.assertIn("stays", line)
        self.assertEqual(sum(1 for path in self.p.user.rglob("thing")), 7)

    def test_3_a_link(self):
        home = self.pc()
        home.rename(self.p.user / "away")
        home.symlink_to(self.p.user / "away")
        self.later()
        self.stays(home, "link")

    def test_3_behind_a_link(self):
        home = self.pc()
        folder = self.p.cache / "nexus-walk-hosting-a"
        folder.rename(self.p.user / "away")
        folder.symlink_to(self.p.user / "away")
        self.later()
        self.stays(home, "link")

    # 4. the lock
    def test_4_a_walk_holds_the_slices_lock(self):
        home = self.pc()
        self.later()
        lock = self.hold(home.parent / ".a.lock")
        self.stays(home, "lock")
        lock.close()
        self.assertEqual(self.sweep(), [home])

    def test_4_a_walk_holds_the_phones_lock(self):
        home = self.phone()
        self.later()
        self.hold(home.parents[3] / homes.IMAGE_LOCK)
        self.stays(home, "lock")

    def test_4_a_label_that_names_another_lock(self):
        home = self.pc()
        label = json.loads((home / homes.LABEL).read_text())
        (home / homes.LABEL).write_text(json.dumps({**label, "lock": "/tmp/none.lock"}))
        self.later()
        self.stays(home, "another lock")

    # 5. containers
    def test_5_a_container_uses_it(self):
        home = self.pc()
        self.later()
        for running in (True, False):
            for folder in (home / "pc", home, home.parents[1]):
                self.containers = [("nexus-a-pc", running, [str(folder)])]
                self.stays(home, "running" if running else "stopped")
        self.containers = [("nexus-other", True, [str(home) + "-b"])]
        self.assertEqual(self.sweep(), [home])

    def test_5_a_container_that_has_it_through_a_link(self):
        home = self.pc()
        link = self.p.user / "link"
        link.symlink_to(home)
        self.containers = [("nexus-a-pc", True, [str(link)])]
        self.later()
        self.stays(home, "nexus-a-pc")

    def test_5_docker_does_not_say(self):
        home = self.pc()

        def dead():
            raise OSError("no docker")
        self.p.mounts = dead
        self.later()
        self.stays(home, "docker can't say")

    # 6. the protect list
    def test_6_protected(self):
        home = self.pc()
        self.later()
        kept = self.p.protect.read_text()
        for path in (home, home / "pc", home.parents[1]):
            self.p.protect.write_text(kept + f"{path} 2020-01-01T00:00  # even one that is past\n")
            self.stays(home, "protect list")

    def test_6_the_list_cannot_be_read(self):
        home = self.pc()
        self.later()
        self.p.protect.write_text("# nothing\n")
        self.stays(home, "protect list")
        self.p.protect.unlink()
        self.stays(home, "protect list")

    # 7. a gate
    def test_7_a_gate_runs(self):
        home = self.pc()
        self.later()
        gate = self.hold(self.p.gate_lock)
        self.stays(home, "gate")
        gate.close()
        self.assertEqual(self.sweep(), [home])

    def test_7_it_cannot_be_told(self):
        home = self.pc()
        self.later()
        self.p.gate_lock.unlink()
        self.stays(home, "gate")

    def test_a_home_that_vanishes_midway(self):
        first, second = self.pc(), self.pc(slice_name="b")
        self.later()
        real, asked = self.p.mounts, []

        def mounts():
            if not asked:
                first.rename(self.p.user / "gone")
            asked.append(1)
            return real()
        self.p.mounts = mounts
        self.sweep()
        self.assertFalse(second.exists())

    def test_a_delete_that_fails_keeps_the_label(self):
        home = self.pc()
        shut = home / "pc" / "wine"
        shut.chmod(0o500)
        self.addCleanup(lambda: shut.exists() and shut.chmod(0o700))
        self.later()
        self.assertEqual(self.sweep(), [])
        self.assertIn("delete failed", self.said[0])
        self.assertIsNotNone(homes.read_label(home))
        shut.chmod(0o700)
        self.assertEqual(self.sweep(), [home])


class EndOfWalk(House):
    def end(self, *those, keep="", slice_name="a"):
        return homes.end_of_walk([("phone" if home.name.endswith(".avd") else "PC", home) for home in those], slice_name, self.p, keep)

    def test_both_go(self):
        pc, phone = self.pc(), self.phone()
        self.hold(phone.parents[3] / homes.IMAGE_LOCK)       # (the walk's own)
        self.assertEqual(self.end(pc, phone), "homes deleted: PC, phone")
        self.assertFalse(pc.exists() or phone.exists())
        self.assertTrue((pc.parents[1] / "runs" / "20261220-101010" / "report.md").exists())
        self.assertTrue((self.p.main / "sdk" / "system-images" / "system.img").exists())

    def test_a_walk_of_two_servers_ends_both_its_homes(self):
        """jam/joining.py: the host's copy and the joining one are of two runs, each with its own slice's label."""
        def runs():
            return [SimpleNamespace(slice=name, homes=self.pc("nexus-walk-joining-a", name)) for name in ("a", "a-b")]
        kept = runs()
        self.assertEqual(joining.homes_end(kept, self.p, "kept (--keep-homes)").count("homes LEFT: "), 2)
        self.assertTrue(all((run.homes / homes.LABEL).exists() for run in kept))
        self.assertEqual(joining.homes_end(kept, self.p), "homes deleted: the host's PC; homes deleted: the joining PC")
        self.assertFalse(any(run.homes.exists() for run in kept))

    def test_kept(self):
        pc, phone = self.pc(), self.phone()
        said = self.end(pc, phone, keep="kept (--keep-homes)")
        self.assertTrue(pc.exists() and phone.exists())
        self.assertIn(f"until {homes.when(self.clock + 3 * DAY)}", said)
        self.assertIn("homes LEFT", said)
        self.later()
        self.assertEqual(set(self.sweep()), {pc, phone})

    def test_a_gate_leaves_the_phone_to_the_sweep(self):
        pc, phone = self.pc(), self.phone()
        self.later(0.001)                        # (the files are of the real now: the walk ends after them, not in the same instant)
        gate = self.hold(self.p.gate_lock)
        self.assertIn("left to the sweep", self.end(pc, phone))
        self.assertTrue(phone.exists() and not pc.exists())
        gate.close()
        self.assertEqual(self.sweep(), [phone])

    def test_a_phone_this_walk_may_not_delete(self):
        self.assertIn("homes LEFT", self.end(mine := self.phone(label=False)))
        for home in (self.phone(self.p.main), self.phone(self.p.main / "walks" / "emulator")):
            self.assertEqual(self.end(home), "homes deleted: none were made; the phone stays, as it should (its folder is kept for good)")
            self.assertTrue(home.exists() and mine.exists())
        stray = self.phone(self.p.main / "trees" / "x" / "emu", label=False)
        self.assertIn("homes LEFT", self.end(stray))
        theirs = self.phone(self.p.cache / "nexus-walks" / "cache" / "emulator", "b")
        self.assertIn("slice b's", self.end(theirs))
        self.assertTrue(theirs.exists())

    def test_a_walks_folder_anywhere_has_its_pc_home_deleted_as_before(self):
        home = self.p.user / "elsewhere" / "run-homes" / "a-1"
        self.write(home / "pc" / "wine.log")
        self.assertEqual(self.end(home), "homes deleted: PC")
        self.assertFalse(home.exists())

    def test_nothing_was_made(self):
        self.assertEqual(self.end(self.p.cache / "nexus-walks" / "run-homes" / "a-9"), "homes deleted: none were made")


class Own(House):
    def run_it(self, *words, slice_name="a"):
        self.said = []
        os.environ["NEXUS_SLICE"] = slice_name
        self.addCleanup(os.environ.pop, "NEXUS_SLICE", None)
        return homes.main(list(words), self.p, self.said.append)

    def test_make_list_delete(self):
        home = self.p.main / "experiments" / "a" / "emu"
        self.assertEqual(self.run_it("make", str(home)), 0)
        self.phone(home, label=False)
        results = self.write(self.p.main / "experiments" / "a" / "results.txt")
        self.assertEqual(self.run_it("list"), 0)
        self.assertIn(str(home), self.said[0])
        self.assertEqual(self.run_it("delete", str(home)), 0)
        self.assertFalse(home.exists())
        self.assertTrue(results.exists() and (self.p.main / "sdk" / "system-images" / "system.img").exists())

    def test_the_sweep_never_takes_one(self):
        """`scripts/emu` puts its pictures in this very folder: only its maker knows what is in it."""
        home = self.p.main / "experiments" / "a" / "emu"
        self.run_it("make", str(home))
        inside = self.phone(home)
        self.later(10)
        self.assertEqual(self.sweep(), [inside])          # (a walk's own phone in it goes by its own label)
        self.assertTrue((home / "shots" / "one.png").exists())
        self.assertIn("walks/homes delete", next(line for line in self.said if f"{home}:" in line))

    def test_not_made(self):
        full = self.write(self.p.main / "experiments" / "a" / "work" / "notes.md").parent
        for path in (full, self.p.main, self.p.main / "experiments" / "a", self.p.user, self.p.main / "trees" / "x", self.p.cache / "nexus-walks"):
            self.assertEqual(self.run_it("make", str(path)), 1, path)
            self.assertFalse((path / homes.LABEL).exists())

    def test_never_a_working_copy(self):
        home = self.p.main / "experiments" / "a" / "emu"
        self.run_it("make", str(home))
        self.write(home / "deep" / "copy" / ".git", "gitdir: x\n")
        self.assertEqual(self.run_it("delete", str(home)), 1)
        self.assertIn("working copy", self.said[0])
        self.assertTrue(home.exists())

    def test_not_another_slices(self):
        kept = self.pc("nexus-walks", "b")
        self.assertEqual(self.run_it("delete", str(kept)), 1)
        self.assertIn("slice b's", self.said[0])
        self.assertTrue(kept.exists())
        self.assertEqual(self.run_it("delete", str(kept), slice_name="b"), 0)
        self.assertFalse(kept.exists())

    def test_wrong_words(self):
        for words in ((), ("delete",), ("make",), ("sweep", "--now"), ("list", "x")):
            self.assertEqual(self.run_it(*words), 2)


class Docker(unittest.TestCase):
    """`docker_mounts` against docker's own form of answer."""
    ANSWER = json.dumps([{"Name": "/nexus-a-pc", "State": {"Running": True}, "Mounts": [{"Type": "bind", "Source": "/x/pc", "Destination": "/walk"}, {"Type": "tmpfs", "Source": ""}]},
                         {"Name": "/old", "State": {"Running": False}, "Mounts": []}])

    def asked(self, *answers):
        answers = list(answers)

        def run(words, **_):
            if words[1] == "ps":
                self.assertIn("-aq", words)
                return subprocess.CompletedProcess(words, 0, "1\n2\n")
            one = answers.pop(0)
            if one is None:
                raise subprocess.CalledProcessError(1, words)
            return subprocess.CompletedProcess(words, 0, one)
        with mock.patch.object(homes.subprocess, "run", run):
            return homes.docker_mounts()

    def test_running_and_stopped(self):
        self.assertEqual(self.asked(self.ANSWER), [("nexus-a-pc", True, ["/x/pc"]), ("old", False, [])])

    def test_a_container_that_ended_between_the_two_questions(self):
        self.assertEqual(len(self.asked(None, self.ANSWER)), 2)
        with self.assertRaises(subprocess.CalledProcessError):
            self.asked(None, None, None)


class TheTestsThemselves(unittest.TestCase):
    def test_no_real_folder_is_named(self):
        for file in Path(__file__).parent.glob("*.py"):
            for name in ("/home" + "/", "Path.home" + "()", "expand" + "user"):
                self.assertTrue(name not in file.read_text().replace("/home" + "/.android", "") or file.name == "house.py", f"{name} in {file.name}")


if __name__ == "__main__":
    unittest.main()
