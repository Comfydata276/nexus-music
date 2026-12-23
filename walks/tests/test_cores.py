"""Old copies of the shared core (kit/cores.py), in a made-up phone checkout."""
import json
import os
import sys
from pathlib import Path

sys.path[:0] = [str(Path(__file__).resolve().parent)]
from house import House, homes  # noqa: E402
import cores  # noqa: E402


class Cores(House):
    def setUp(self):
        super().setUp()
        self.phone_repo = self.p.main / "walks" / "work" / "phone"
        for target in cores.TARGETS:
            for triple in cores.TRIPLES:
                self.make(self.phone_repo, target, triple)

    def make(self, repo, target, triple, last=13):
        """Thirteen builds, one a day; the neighbour of build n is made with core n. `last` is the one built last."""
        release = repo / "app" / "build" / "core" / target / triple / "release"
        for n in range(1, 14):
            for name, record in ((cores.CORE, "lib-nexus_core"), (cores.NEIGHBOUR, "lib-nexus_core_android")):
                home = release / "build" / name / f"{n:016x}"
                self.write(home / "fingerprint" / record, (1000 + n).to_bytes(8, "little").hex())
                self.write(home / "fingerprint" / f"{record}.json", json.dumps({"deps": [[1, "jni", False, 5], [2, "nexus_core", False, 1000 + n]] if name == cores.NEIGHBOUR else []}))
                self.write(home / "out" / ("libnexus_core_android.so" if name == cores.NEIGHBOUR else "libnexus_core.rlib"), str(n))
                for file in home.rglob("*"):
                    os.utime(file, (1_700_000_000 + n * 86400,) * 2)
                os.utime(home, (1_700_000_000 - n * 86400,) * 2)      # (the folder's own time says the opposite)
        self.write(release / "build" / "serde" / "0000000000000001" / "out" / "x")
        self.now_built(release, last)
        return release

    def now_built(self, release, n):
        (release / "libnexus_core_android.so").unlink(missing_ok=True)
        os.link(release / "build" / cores.NEIGHBOUR / f"{n:016x}" / "out" / "libnexus_core_android.so", release / "libnexus_core_android.so")

    def tidy(self, gate=lambda: False, dry=False):
        self.said = []
        return cores.tidy_cores(self.phone_repo, lambda path: homes.protected(path, self.p) or ("a gate is running" if gate() else None), dry, self.said.append)

    def left(self, target="target", triple=cores.TRIPLES[0], name=cores.CORE):
        return sorted(int(path.name, 16) for path in (self.phone_repo / "app/build/core" / target / triple / "release/build" / name).iterdir())

    def test_the_two_newest_of_each_stay_and_only_whole_folders_go(self):
        other = self.make(self.p.main / "trees" / "nexus-x", "target", cores.TRIPLES[0])
        before = self.everything()
        old = self.tidy()
        self.assertEqual(len(old), 2 * 3 * 2 * 11)
        for target in cores.TARGETS:
            for triple in cores.TRIPLES:
                self.assertEqual((self.left(target, triple), self.left(target, triple, cores.NEIGHBOUR)), ([12, 13], [12, 13]))
        gone = {str(path.relative_to(self.p.user)) for path in old}
        self.assertTrue(all(any(path == one or path.startswith(one + "/") for one in gone) for path in before - self.everything()))
        self.assertEqual(len(list((other / "build" / cores.CORE).iterdir())), 13)
        self.assertEqual(self.tidy(), [])

    def test_the_last_built_stays_however_old(self):
        release = self.phone_repo / "app/build/core/target" / cores.TRIPLES[0] / "release"
        self.now_built(release, 4)
        self.tidy()
        self.assertEqual((self.left(), self.left(name=cores.NEIGHBOUR)), ([4, 12, 13], [4, 12, 13]))

    def test_all_stay_where_the_last_built_cannot_be_told(self):
        release = self.phone_repo / "app/build/core/target" / cores.TRIPLES[0] / "release"
        (release / "libnexus_core_android.so").unlink()
        self.tidy()
        self.assertEqual((len(self.left()), len(self.left(name=cores.NEIGHBOUR))), (13, 13))
        self.assertEqual(self.left("target-plain"), [12, 13])
        self.assertIn("can't be told", self.said[0])

    def test_a_folder_of_another_name_or_a_link_is_left_alone(self):
        where = self.phone_repo / "app/build/core/target" / cores.TRIPLES[0] / "release/build" / cores.CORE
        os.utime(self.write(where / "notes" / "x"), (1, 1))
        os.utime(where / "notes", (1, 1))
        away = self.p.user / "away"
        (where / f"{1:016x}").rename(away)
        (where / f"{1:016x}").symlink_to(away)
        self.tidy()
        self.assertTrue((where / "notes" / "x").exists() and (where / f"{1:016x}").is_symlink() and (away / "out").is_dir())
        self.assertEqual({path.name for path in where.iterdir()}, {"notes", f"{1:016x}", f"{12:016x}", f"{13:016x}"})

    def test_a_gate_stops_it(self):
        before = self.everything()
        self.tidy(gate=lambda: True)
        self.assertEqual(self.everything(), before)
        asked = []
        self.tidy(gate=lambda: asked.append(1) or len(asked) > 4)
        for name in (cores.CORE, cores.NEIGHBOUR):      # (three went, whole, before the gate began)
            self.assertFalse(list(self.phone_repo.rglob(f"{name}/.old-*")))
        self.assertEqual(sum(1 for path in self.phone_repo.rglob("fingerprint")), 2 * 3 * 2 * 13 - 3)
        self.assertIn("left for the next night", self.said[-2])

    def test_a_protected_build_stays(self):
        self.p.protect.write_text(f"{self.phone_repo}/app 2027-01-31T00:00\n")
        before = self.everything()
        self.tidy()
        self.assertEqual(self.everything(), before)
        self.assertIn("protect list", self.said[0])

    def test_a_build_folder_behind_a_link_is_left_alone(self):
        away = self.make(self.p.main / "trees" / "nexus-y", "target", cores.TRIPLES[0])
        release = self.phone_repo / "app/build/core/target" / cores.TRIPLES[0] / "release"
        release.rename(self.p.user / "was")
        release.symlink_to(away)
        self.tidy()
        self.assertEqual(len(list((away / "build" / cores.CORE).iterdir())), 13)

    def test_listing_changes_nothing(self):
        before = self.everything()
        self.assertEqual(len(self.tidy(dry=True)), 132)
        self.assertEqual(self.everything(), before)

    def test_what_an_earlier_night_was_cut_off_in_goes(self):
        half = self.phone_repo / "app/build/core/target" / cores.TRIPLES[0] / "release/build" / cores.CORE / ".old-0000000000000001"
        self.write(half / "out" / "x")
        self.tidy()
        self.assertFalse(half.exists())
