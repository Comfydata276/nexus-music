"""That the walks' own checks can fail: each is given an app that does the wrong thing, and must say so. Made-up
folders, a pretend app and made-up time (pretend.py)."""
import array
import asyncio
import math
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path[:0] = [str(Path(__file__).resolve().parent)]
from pretend import App, JamApp, Timeless, house, nothing, words_of  # noqa: E402
import back  # noqa: E402
import hosting  # noqa: E402
import library  # noqa: E402
import windows  # noqa: E402
import without  # noqa: E402
from config import Run  # noqa: E402

HERE = Path(__file__).resolve().parent


async def done(what):
    """(A check may have to wait, or not.)"""
    return await what if asyncio.iscoroutine(what) else what


class Check(Timeless):
    def setUp(self):
        super().setUp()
        there = tempfile.TemporaryDirectory(prefix="made-up-walk-", dir="/tmp")
        self.addCleanup(there.cleanup)
        self.folder = Path(there.name)

    def fails(self, work, *words):
        """`work` fails, and says these words."""
        with self.assertRaises(AssertionError) as said:
            work()
        for word in words:
            self.assertIn(word, str(said.exception))


class PanelByKeys(Check):
    """hosting.the_panel_by_keys: Escape closes the Jam panel, at both sizes."""

    def walk(self, pc):
        h = house(pc, wants=self.added)
        asyncio.run(hosting.the_panel_by_keys(h))
        return h.figures["by keys"]

    async def added(self, *_):
        return "added"

    def test_an_escape_that_does_nothing_fails_it(self):
        self.fails(lambda: self.walk(JamApp(self, self.folder, escape=False)), "Escape", "1143")

    def test_an_escape_that_does_nothing_at_the_small_size_fails_it(self):
        self.fails(lambda: self.walk(JamApp(self, self.folder, escape=1143)), "Escape", "820", "Before you start")

    def test_a_window_that_cannot_be_read_is_no_closed_panel(self):
        pc = JamApp(self, self.folder, escape=False)
        keyed = pc.keyed
        pc.keyed = lambda keys: (keyed(keys), keys == "Escape" and setattr(pc, "blind_till", self.now + 5))
        self.fails(lambda: self.walk(pc), "could not be read")

    def test_an_escape_that_closes_it_passes(self):
        self.assertEqual(self.walk(JamApp(self, self.folder)), {"1143: Escape closes it": True, "820: Escape closes it": True})


class ByALetter(Check):
    """without.py: no letter with Ctrl opens a Jam. What is read is what tesseract said of the app's own picture of
    21 Dec (the start page at 1143x746, `readings/`): the whole screen as `words` reads it, and the panel in its two ways."""

    def setUp(self):
        super().setUp()
        self.shown, self.capture = False, b"a picture"
        self.pc = without.Copy(Run(slice="made-up", root=self.folder, run_dir=self.folder / "state"), Path("none.exe"), "pc2", "Kitchen")
        self.pc.cmd = self.cmd
        self.enterContext(mock.patch.object(windows.subprocess, "run", self.tesseract))
        self.opens, self.shuts = set(), set()

    def cmd(self, *args, check=True):
        if args[0] == "import":
            return SimpleNamespace(stdout=self.capture and (b"panel" if "-crop" in args else b"whole"))
        if args[:2] == ("xdotool", "key"):
            self.shown = args[-1] in self.opens or self.shown and args[-1] not in self.shuts
        return SimpleNamespace(stdout=b"")

    def tesseract(self, words, input=b"", **_):  # noqa: A002 - its name
        read = HERE / "readings" / f"start-{input.decode()}-{words[words.index('--psm') + 1]}.tsv"
        text = read.read_bytes()
        return SimpleNamespace(stdout=text if self.shown else text.split(b"\n")[0] + b"\n", returncode=0)

    def seen(self):
        return [one for one in without.jam_by_a_letter(self.pc) if one]

    def test_the_main_button_is_read_where_one_is_open(self):
        self.opens = {"ctrl+shift+y"}
        self.assertIn("Start a Jam", str(self.seen()))

    def test_one_opened_by_a_letter_and_shut_by_the_next_is_seen_and_the_letter_named(self):
        self.opens, self.shuts = {"ctrl+j"}, {"ctrl+shift+j"}
        said = str(self.seen())
        self.assertIn("ctrl+j", said)
        self.assertNotIn("shift", said)

    def test_a_window_that_cannot_be_read_is_not_one_without_a_jam(self):
        self.capture = b""
        self.fails(self.seen, "could not be read")

    def test_none_opened_none_said(self):
        self.assertEqual(self.seen(), [])


class ConnectPixels(Check):
    """without.py: the Connect panel is the same in both builds, pixel by pixel."""

    def taken(self, picture):
        pc = without.Copy(Run(slice="made-up", root=self.folder, run_dir=self.folder / "state"), Path("none.exe"), "pc", "Porch")
        pc.cmd = lambda *args, **_: SimpleNamespace(stdout=picture)
        return pc.panel_pixels(820, 560)

    def test_no_picture_is_no_panel(self):
        self.fails(lambda: self.taken(b""), "0 bytes", "820x560")

    def test_part_of_a_picture_is_no_panel(self):
        self.fails(lambda: self.taken(b"\0" * 999), "999 bytes")

    def test_a_whole_one_is(self):
        self.assertEqual(len(self.taken(b"\7" * (308 * 428 * 3))), 308 * 428 * 3)


class TypedInASearch(Check):
    """hosting.typed_nowhere_kept: what a guest typed is neither in the server's output nor in the app's logs."""

    def setUp(self):
        super().setUp()
        self.pc = JamApp(self, self.folder)
        self.data = self.pc.home / "profile" / "data"
        self.data.mkdir(parents=True)
        self.h = house(self.pc)
        self.docker("echo 'the server is up' >&2")
        self.record("title-bar.log", "drawn")

    def docker(self, does):
        """A `docker` of the test's own, before the real one."""
        there = self.folder / "bin"
        there.mkdir(exist_ok=True)
        (there / "docker").write_text(f"#!/bin/sh\n{does}\n")
        (there / "docker").chmod(0o755)
        self.enterContext(mock.patch.dict("os.environ", PATH=f"{there}:/usr/bin:/bin"))

    def record(self, name, words):
        (self.data / name).write_text(words + "\n")

    def look(self):
        hosting.typed_nowhere_kept(self.h, self.pc)

    def test_a_server_whose_output_cannot_be_had_is_not_a_silent_one(self):
        self.docker("echo 'no such container' >&2; exit 1")
        with self.assertRaises(Exception):
            self.look()

    def test_a_server_that_said_nothing_at_all_was_not_looked_at(self):
        self.docker("exit 0")
        self.fails(self.look, "server's output")

    def test_an_app_with_no_logs_was_not_looked_at(self):
        (self.data / "title-bar.log").unlink()
        self.fails(self.look, "no log of the app's")

    def test_the_log_of_plays_alone_is_none(self):
        (self.data / "title-bar.log").unlink()
        self.record("plays.log", "an id")
        self.fails(self.look, "no log of the app's")

    def test_a_search_in_either_is_found(self):
        self.record("crash.log", "Copper Th")
        self.fails(self.look, "crash.log")
        (self.data / "crash.log").unlink()
        self.docker("echo 'searched: zzzz'")
        self.fails(self.look, "zzzz")

    def test_what_was_looked_at_is_said(self):
        self.look()
        self.assertEqual(self.h.figures["searched for what was typed"], {"the server's output, letters": 16, "the app's logs": ["title-bar.log"]})


class OfflineApp(JamApp):
    """With Settings, its Storage and the switch of offline mode, at the places the walk presses."""

    def __init__(self, test, folder, late=None):
        super().__init__(test, folder)
        self.late, self.on_settings, self.told, self.tried = late, False, None, []

    def drawn(self):
        lines = super().drawn()
        if self.offline and self.pane == "start":
            left, top, _, height = self.panel_at()
            lines.append(("Offline mode is on. A Jam needs your server.", left + 143, top + height - 56, "plain"))
        return lines + ([("Settings", 340, 100, "plain")] if self.on_settings else [])

    def settings(self):
        return {"offline": self.offline}

    def pressed(self, x, y):
        super().pressed(x, y)
        if (x, y) == (974, 32):
            self.on_settings = True
        elif (x, y) == (789, 231):
            self.offline = not self.offline
            self.told.closed = True
            self.pane = None

    def start_pressed(self):
        self.tried.append(self.test.now)
        if self.late is not None:
            self.begins = self.test.now + self.late


class BegunOffline(Check):
    """hosting.offline_mode: no Jam can be begun while offline."""

    def walk(self, pc):
        async def guest(*_):
            pc.told = SimpleNamespace(closed=False)
            return pc.told
        h = house(pc, guest=guest, opens=lambda copy: None if copy.pane else copy.side("Jam"))
        return asyncio.run(hosting.offline_mode(h))

    def test_one_that_begins_two_seconds_after_the_press_is_seen(self):
        self.fails(lambda: self.walk(OfflineApp(self, self.folder, late=2)), "begun offline")

    def test_a_press_beside_the_button_proves_nothing(self):
        pc = OfflineApp(self, self.folder)
        pc.button = lambda: (JamApp.button(pc)[0] - 70, JamApp.button(pc)[1])
        place = pc.drawn
        pc.drawn = lambda: [(line, pc.panel_at()[0] + 190 if line == "Past Jams" else x, y, how) for line, x, y, how in place()]
        self.fails(lambda: self.walk(pc), "not where", "Start a Jam")

    def test_where_the_button_is_beside_past_jams_in_the_apps_own_picture(self):
        pc = hosting.Copy(Run(slice="made-up", root=self.folder, run_dir=self.folder / "state"), Path("none.exe"), "pc", "Porch", 0)
        pc.cmd = lambda *_, **__: SimpleNamespace(stdout=b"a picture")
        read = lambda words, **_: SimpleNamespace(stdout=(HERE / "readings" / f"start-panel-{words[4]}.tsv").read_bytes())
        with mock.patch.object(windows.subprocess, "run", read):
            button, beside = pc.find("Start a Jam"), pc.find("Past Jams")
        self.assertLess(abs(beside[0] - 118 - button[0]), 20, (button, beside))   # (9: well within the button's 114)
        self.assertLess(abs(beside[1] - button[1]), 4, (button, beside))

    def test_a_dim_button_that_begins_none_passes(self):
        pc = OfflineApp(self, self.folder)
        self.assertIn("none can be begun while offline", self.walk(pc))
        self.assertEqual(len(pc.tried), 1)


class NoJamsOffered(Check):
    """back.offers_no_jams: the older server put back offers no Jams."""

    def test_an_answer_that_does_not_say_what_it_has_fails(self):
        self.fails(lambda: back.offers_no_jams({"nexus": "0.1"}), "does not say")
        self.fails(lambda: back.offers_no_jams({"has": []}), "does not say")

    def test_one_with_jams_fails(self):
        self.fails(lambda: back.offers_no_jams({"has": ["plays", "jam_host"]}), "jam_host")

    def test_one_with_other_things_passes(self):
        back.offers_no_jams({"has": ["accounts", "plays"]})


class NamedByItsTone(Check):
    """windows.Sound: which song sounds, from the file Wine's sound goes to, read in the pieces the rig has (7,200 frames
    a tenth of a second, sometimes less or more)."""

    def heard(self, tones, piece=7200, shift=0.0, pieces=9):
        """The sound of these tones one after the other, `pieces` of each, as `Sound` reads it: a `Sound` with its samples."""
        there = self.folder / "audio.raw"
        there.write_bytes(b"")
        sound = windows.Sound(there)
        waiting, phase = [], shift
        for hertz in tones:
            for _ in range(pieces):
                left = [0.3 * math.sin(2 * math.pi * (phase + n * hertz / 48000)) for n in range(piece)]
                phase += piece * hertz / 48000
                waiting.append(array.array("f", [value for one in left for value in (one, one)]).tobytes())

        def tick(seconds):
            self.pass_by(seconds)
            if waiting:
                with open(there, "ab") as file:
                    file.write(waiting.pop(0))
            else:
                sound.stop = True
        with mock.patch.object(windows.time, "sleep", tick):
            sound.run()
        sound.samples = [one for one in sound.samples if one[1]]   # (the last look found no more)
        self.now = sound.samples[-1][0]
        return sound

    def test_hour_one_is_named_wherever_its_waves_fall(self):
        for shift in (0.0, 0.25, 0.5, 0.75, 0.999):
            sound = self.heard([220], shift=shift)
            self.assertEqual((sound.song(), [round(one[3]) for one in sound.samples]), ("Hour One", [220] * 9), f"shifted by {shift} of a wave")

    def test_every_song_is_named_in_every_size_of_piece(self):
        for song in library.songs():
            for piece in (2880, 5760, 8640):
                self.assertEqual(self.heard([song["hertz"]], piece).song(), song["title"], piece)

    def test_a_change_of_song_names_neither_nor_a_third(self):
        sound = self.heard([494, 311], pieces=5)
        self.assertEqual(sound.song(), None)
        sound.samples[4:6] = [(at, frames, level, 360.0) for at, frames, level, _ in sound.samples[4:6]]   # (as once read)
        self.assertEqual(sound.song(), None)

    def test_a_tone_of_no_song_and_a_tone_beside_one_are_named_nothing(self):
        self.assertEqual([self.heard([hertz]).song() for hertz in (150, 212, 229, 240)], [None] * 4)


class ToldOfThePausedAlbum(Check):
    """hosting.told_of_what_waits: once a request plays, guests see everything queued, the host's paused album too, by
    title: what the app's own words say (ui/jam.slint, the Start notice; docs/JAMS.md, "While nothing plays")."""
    ALBUM = ["Hour One", "Hour Two", "Hour Three", "Hour Four"]

    def told(self, titles, more=""):
        view = {"state": "playing", "queue": [{"entry": str(n), "title": title, "artist": "Slow Signal", "by": None} for n, title in enumerate(titles)], "more": 0}
        guest = SimpleNamespace(view=view, said=[(0, "view", view), (0, "view", {"now": more})])
        asyncio.run(done(hosting.told_of_what_waits(guest)))

    def test_the_app_that_keeps_its_words_passes(self):
        self.told(self.ALBUM)

    def test_one_that_hides_what_is_queued_fails(self):
        self.fails(lambda: self.told([]), "Hour One")

    def test_one_that_tells_another_order_fails(self):
        self.fails(lambda: self.told(self.ALBUM[::-1]), "Hour Four")

    def test_one_that_tells_the_albums_name_fails(self):
        self.fails(lambda: self.told(self.ALBUM, more="Long Hours"), "Long Hours")


class SettingsApp(App):
    """Settings' Account page as the rig's pictures of 21 Dec have it: rows down the page, 503 px of it in the window, a
    notch of the wheel 125 px. The rows of Jams come once the server has answered, and with them the page grows."""
    ROWS = [("Device name", 309), ("Your devices", 435), ("Change password", 522), ("Listening history", 602), ("Keep a history of my Jams", 661),
            ("Guests can steer", 782), ("Import playlists from Spotify", 906)]

    def __init__(self, test, folder, answered=0, on_page=False, never=False):
        super().__init__(test, folder)
        self.answered, self.never, self.open, self.tab, self.down, self.off = test.now + answered, never, on_page, "Account" if on_page else "Appearance", 0, set()

    def rows_now(self):
        there = self.test.now >= self.answered
        return [row for row in self.ROWS if row[1] < 602 or there and not (self.never and row[1] in (661, 782))]

    def drawn(self):
        foot = max(0, (self.rows_now()[-1][1] + 60) - 690)
        self.down = min(self.down, foot)
        lines = [("Nexus Music", 131, 93, "plain"), ("Queue", 885, 92, "plain")]
        if self.open:
            lines += [("Settings", 340, 100, "plain"), *((tab, x, 154, "dim" if tab == self.tab else "plain") for tab, x in (("Appearance", 344), ("Storage", 594), ("Account", 676)))]
        if self.open and self.tab == "Account":
            lines += [(line, 384, y - self.down, "plain") for line, y in self.rows_now() if 187 < y - self.down < self.size[1] - 56]
        return lines

    def scrolled(self, down):
        self.down = max(0, self.down + 125 * down)

    def settings(self):
        return {name: True for name in self.off}

    def pressed(self, x, y):
        if (x, y) == (974, 32):
            self.open = True
        elif abs(x - 676) < 30 and abs(y - 154) < 10:
            self.tab, self.down = "Account", 0
        for line, name, below in (("Keep a history of my Jams", "jam_history_off", 36), ("Guests can steer", "jam_steer_off", 19)):
            if x == 790 and dict(self.rows_now()).get(line, -999) - self.down + below == y:
                self.off ^= {name}


class FoundInSettings(Check):
    """hosting.keeps and hosting.steer_setting: a setting is scrolled to, whenever its row comes."""

    def switched(self, work, name, **how):
        pc = SettingsApp(self, self.folder, **how)
        work(house(pc), pc, False)
        self.assertEqual(pc.off, {name})

    def test_rows_that_come_with_the_servers_answer(self):
        for work, name in ((hosting.keeps, "jam_history_off"), (hosting.steer_setting, "jam_steer_off")):
            with self.subTest(name):
                self.switched(work, name, answered=40)

    def test_the_page_open_already(self):
        for work, name in ((hosting.keeps, "jam_history_off"), (hosting.steer_setting, "jam_steer_off")):
            with self.subTest(name):
                self.switched(work, name, on_page=True, answered=20)

    def test_from_the_top(self):
        for work, name in ((hosting.keeps, "jam_history_off"), (hosting.steer_setting, "jam_steer_off")):
            with self.subTest(name):
                self.switched(work, name)

    def test_a_setting_that_is_not_there_is_said(self):
        self.fails(lambda: self.switched(hosting.keeps, "", never=True), "no such setting")
