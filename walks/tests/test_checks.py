"""That the walks' own checks can fail: each is given an app that does the wrong thing, and must say so. Made-up
folders, a pretend app and made-up time (pretend.py)."""
import array
import asyncio
import contextlib
import io
import json
import math
import sys
import tempfile
import unittest
from collections import Counter
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path[:0] = [str(Path(__file__).resolve().parent)]
from pretend import App, JamApp, Timeless, house, nothing, words_of  # noqa: E402
import back  # noqa: E402
import hosting  # noqa: E402
import library  # noqa: E402
import windows  # noqa: E402
from checks import deeds  # noqa: E402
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

    def test_a_panel_gone_before_the_escape_proves_nothing(self):
        pc = JamApp(self, self.folder)
        keyed = pc.keyed
        pc.keyed = lambda keys: setattr(pc, "pane", None) if keys == "Tab" else keyed(keys)
        self.fails(lambda: self.walk(pc), "not read at 1143")

    def test_one_reading_that_misses_the_panel_is_not_its_closing(self):
        pc = JamApp(self, self.folder, escape=False)
        read, keyed, missed = pc.read_twice, pc.keyed, []
        pc.keyed = lambda keys: (keyed(keys), keys == "Escape" and missed.append(1))
        pc.read_twice = lambda place, must=False: [] if missed and missed.pop() else read(place, must)
        self.fails(lambda: self.walk(pc), "Escape", "1143")

    def test_an_escape_that_closes_it_passes(self):
        self.assertEqual(self.walk(JamApp(self, self.folder)), {"1143: Escape closes it": True, "820: Escape closes it": True})


class ByALetter(Check):
    """without.py: no letter with Ctrl opens a Jam. What is read is what tesseract said of the app's own picture of
    21 Dec (the start page at 1143x746, `readings/`): the whole screen as `words` reads it, and the panel in its two ways."""

    def setUp(self):
        super().setUp()
        self.shown, self.connect, self.deaf, self.capture = False, False, False, b"a picture"
        self.pc = without.Copy(Run(slice="made-up", root=self.folder, run_dir=self.folder / "state"), Path("none.exe"), "pc2", "Kitchen")
        self.pc.cmd = self.cmd
        self.enterContext(mock.patch.object(windows.subprocess, "run", self.tesseract))
        self.opens, self.shuts = set(), set()

    def cmd(self, *args, check=True):
        if args[0] == "import":
            return SimpleNamespace(stdout=self.capture and (b"panel" if "-crop" in args else b"whole"))
        if args[:2] == ("xdotool", "key") and not self.deaf:
            self.connect = (args[-1] == "ctrl+shift+d") is not self.connect if args[-1] in ("ctrl+shift+d", "Escape") else self.connect
            self.shown = args[-1] in self.opens or self.shown and args[-1] not in self.shuts
        return SimpleNamespace(stdout=b"")

    def tesseract(self, words, input=b"", **_):  # noqa: A002 - its name
        what = "start" if self.shown or input != b"panel" else "connect"
        text = (HERE / "readings" / f"{what}-{input.decode()}-{words[words.index('--psm') + 1]}.tsv").read_bytes()
        if what == "connect":   # (a server without Jams: the picture was taken with one that offers them)
            text = b"\n".join(line for line in text.split(b"\n") if not line.endswith((b"\tStart", b"\ta", b"\tJam")))
        return SimpleNamespace(stdout=text if self.shown or what == "connect" and self.connect else text.split(b"\n")[0] + b"\n", returncode=0)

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

    def test_one_that_stays_is_said_once_of_the_letter_that_opened_it(self):
        self.opens = {"ctrl+j"}
        self.assertEqual([one.split(":")[0] for one in self.seen()], ["after ctrl+j"])

    def test_a_window_that_cannot_be_read_is_not_one_without_a_jam(self):
        self.capture = b""
        self.fails(self.seen, "could not be read")

    def test_an_app_that_no_letter_reaches_is_not_one_without_a_jam(self):
        self.deaf = True
        self.fails(self.seen, "ctrl+shift+d", "Connect")

    def test_none_opened_none_said(self):
        self.assertEqual(self.seen(), [])


class NoPersonIsSoQuick(unittest.IsolatedAsyncioTestCase):
    """hosting.House.guest: the server closes a guest that sends five messages in a second (`GUEST_FRAMES_PER_SECOND`)."""

    async def test_a_heartbeat_among_a_scenes_messages_is_not_a_fifth_in_a_second(self):
        sent = []

        async def send(said):
            sent.append(asyncio.get_running_loop().time())
        guest = SimpleNamespace(line=SimpleNamespace(send=send))

        async def join(name):
            return guest
        with mock.patch.object(hosting, "Guest", lambda *_: SimpleNamespace(join=join)):
            await hosting.House.guest(SimpleNamespace(front=None, guests=[]), "a link", "Jo")

        async def beat():
            await asyncio.sleep(0.1)
            await guest.line.send({"beat": {}})
        beating = asyncio.create_task(beat())
        for said in ("steer", "search", "add", "search"):
            await guest.line.send(said)
        await beating
        self.assertEqual(len(sent), 5)
        self.assertGreater(sent[4] - sent[0], 1, sent)


class TwoBuilds(Check):
    """without.py: what two builds said is compared, but for what the clock decides."""

    def compared(self, new, old):
        """The walk's verdict on two builds that said these."""
        one = lambda said: dict(seen=[], asked=Counter({"GET /a": 1, "GET /rest/ping": said.get("up heartbeat", 1)}), headers=Counter({"names": 1}), said=Counter(said),
                                words=Counter({words: 1 for words in said}), panels={(820, 560): b"a", (1143, 746): b"b"})
        both = iter((one(new), one(old)))
        with mock.patch.object(without, "one", lambda *_: next(both)), mock.patch.object(sys, "argv", ["without.py", "--windows", "a", "--against", "b"]), \
                contextlib.redirect_stdout(io.StringIO()) as printed:
            return without.main(), printed.getvalue()

    def test_a_heartbeat_more_or_less_is_no_difference_and_is_printed(self):
        good, printed = self.compared({"down heartbeat": 6, "up heartbeat": 3}, {"down heartbeat": 5, "up heartbeat": 4})
        self.assertEqual(good, 0, printed)
        self.assertIn("6 times and 5", printed)
        self.assertIn("3 times and 4, as", next(line for line in printed.splitlines() if "/rest/ping" in line))

    def test_none_in_one_of_them_is(self):
        self.assertEqual(self.compared({"down heartbeat": 6}, {"down heartbeat": 5, "up heartbeat": 1})[0], 1)

    def test_one_more_of_anything_else_is(self):
        self.assertEqual(self.compared({"down heartbeat": 6, "up peer.kind": 3}, {"down heartbeat": 6, "up peer.kind": 2})[0], 1)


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
        (self.pc.home / "wine.log").write_text("what the app prints\n")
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

    def test_with_what_the_app_prints_not_there_it_was_not_looked_at(self):
        (self.pc.home / "wine.log").unlink()
        self.fails(self.look, "wine.log")

    def test_a_search_the_app_prints_or_keeps_is_found(self):
        self.record("said.jsonl", '["zzzz"]')
        self.fails(self.look, "said.jsonl")
        (self.data / "said.jsonl").unlink()
        (self.pc.home / "wine.log").write_text("looked for: marrow\n")
        self.fails(self.look, "wine.log")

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
        self.assertEqual(self.h.figures["searched for what was typed"], {"the server's output, letters": 16, "the app's logs": ["wine.log", "title-bar.log"]})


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

    def test_nor_does_one_above_it(self):
        pc = OfflineApp(self, self.folder)
        pc.lower, place = -22, pc.drawn
        pc.drawn = lambda: [(line, x, y + 22 if line == "Past Jams" else y, how) for line, x, y, how in place()]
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

    def test_no_song_is_named_by_fewer_than_four_readings(self):
        self.assertEqual([self.heard([220], pieces=pieces).song() for pieces in (3, 4)], [None, "Hour One"])

    def test_every_song_is_named_in_every_size_of_piece(self):
        for song in library.songs():
            for piece in (2880, 5760, 8640):
                self.assertEqual(self.heard([song["hertz"]], piece).song(), song["title"], piece)

    def test_a_tone_is_measured_well_within_what_a_song_is_told_by(self):
        for hertz in (220, 440, 988):
            self.assertLess(max(abs(one[3] - hertz) for one in self.heard([hertz], shift=0.3).samples), hertz * 0.003)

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

    def told(self, titles, more="", before=()):
        view = {"state": "playing", "queue": [{"entry": str(n), "title": title, "artist": "Slow Signal", "by": None} for n, title in enumerate(titles)], "more": 0}
        guest = SimpleNamespace(view=view, said=[*before, (0, "view", view), (0, "view", {"now": more})])
        asyncio.run(done(hosting.told_of_what_waits(guest)))

    def test_the_app_that_keeps_its_words_passes(self):
        self.told(self.ALBUM)

    def test_one_that_tells_before_it_sounds_fails(self):
        early = {"state": "changing", "queue": [{"entry": "1", "title": "Hour Two", "artist": "Slow Signal", "by": None}], "more": 0}
        self.fails(lambda: self.told(self.ALBUM, before=[(0, "view", early)]), "Hour Two", "before it sounds")

    def test_and_one_that_names_only_the_request_till_then_passes(self):
        self.told(self.ALBUM, before=[(0, "view", {"state": "waiting", "queue": [], "picks": [{"title": "Copper Two"}]}), (0, "found", {"title": "Hour Two"})])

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

    def __init__(self, test, folder, answered=0, on_page=False, never=False, devices=9999):
        super().__init__(test, folder)
        # (When the account's two devices come under "Your devices", 140 px, and the page's last row with them.)
        self.devices, self.late = test.now + devices, devices != 9999
        self.answered, self.never, self.open, self.tab, self.down, self.off = test.now + answered, never, on_page, "Account" if on_page else "Appearance", 0, set()

    def rows_now(self):
        there = self.test.now >= self.answered
        pushed = 140 if self.test.now >= self.devices else 0
        return [(line, y + pushed * (y > 435)) for line, y in self.ROWS if y < 602 or there and not (self.never and y in (661, 782) or self.late and not pushed and y == 906)]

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
        h = house(pc)
        work(h, pc, False)
        self.assertEqual(pc.off, {name})
        return h.figures

    def test_rows_that_come_with_the_servers_answer(self):
        for work, name in ((hosting.keeps, "jam_history_off"), (hosting.steer_setting, "jam_steer_off")):
            with self.subTest(name):
                self.switched(work, name, answered=40)

    def test_how_long_it_took_to_come_is_in_the_figures(self):
        for work, name, line in ((hosting.keeps, "jam_history_off", "Keep a history of my Jams"), (hosting.steer_setting, "jam_steer_off", "Guests can steer")):
            for answered, least, most in ((40, 25, 41), (0, 0, 9)):
                with self.subTest(name, answered=answered):
                    (row, seconds), = self.switched(work, name, answered=answered)["a setting found after, s"]
                    self.assertEqual(row, line)
                    self.assertTrue(least <= seconds <= most, seconds)

    def test_the_page_open_already(self):
        for work, name in ((hosting.keeps, "jam_history_off"), (hosting.steer_setting, "jam_steer_off")):
            with self.subTest(name):
                self.switched(work, name, on_page=True, answered=20)

    def test_from_the_top(self):
        for work, name in ((hosting.keeps, "jam_history_off"), (hosting.steer_setting, "jam_steer_off")):
            with self.subTest(name):
                self.switched(work, name)

    def test_a_row_that_is_pushed_down_once_it_was_found(self):
        """(On the rig, 23 Dec: the devices came just after it was read, and it stood below where it is looked for.)"""
        for work, name in ((hosting.keeps, "jam_history_off"), (hosting.steer_setting, "jam_steer_off")):
            late = [devices / 4 for devices in range(60)]
            wrong = {}
            for devices in late:
                try:
                    self.switched(work, name, devices=devices)
                except Exception as error:  # noqa: BLE001 - in whatever way it fails
                    wrong[devices] = f"{type(error).__name__}: {error}"[:60]
            with self.subTest(name):
                self.assertEqual(wrong, {})

    def test_a_setting_that_is_not_there_is_said(self):
        self.fails(lambda: self.switched(hosting.keeps, "", never=True), "no such setting")


class HistoryApp(App):
    """Songs played, Recently played beside them, the play log (a song once half of it or four minutes is heard), and
    Settings' Delete history with its two questions. What it does wrong is said by `wrong`."""

    def __init__(self, test, folder, wrong=""):
        super().__init__(test, folder)
        self.started, self.lost = False, {"every press lost": 999, "a press lost": 1}.get(wrong, 0)
        self.wrong, self.tab, self.page, self.asks, self.song_on, self.since, self.next_up, self.logged = wrong, "Queue", "Home", "", None, 0, [], True
        self.due = None   # (when a delete that is under way is done)
        self.config = self.home / "profile" / "config"
        self.config.mkdir(parents=True)
        self.recent, self.log = self.config / "history-nexus-1-aa.json", self.config / "plays-1-aa.log"
        self.recent.write_text("[]")
        if wrong == "keeps an older play":
            self.log.write_text('["id of long ago", 1]\n')

    # -- what it does ----
    def plays(self, title):
        self.song_on, self.since, self.logged = title, self.test.now, False
        self.recent.write_text(json.dumps([{"song": {"id": f"id of {title}", "title": title}}, *json.loads(self.recent.read_text())]))

    def time_passes(self):
        if self.due and self.test.now >= self.due and self.asks.startswith("Confirm"):
            self.keyed("Return")
        if self.song_on and not self.logged and self.test.now - self.since > 240 and self.wrong != "logs nothing":
            self.logged = True
            with open(self.log, "a") as file:
                file.write(json.dumps([f"id of {self.song_on}", int(self.test.now)]) + "\n")

    def open_album(self, album):
        self.page = album

    def play_row(self, title):
        titles = [song["title"] for song in library.songs() if song["album"] == self.page]
        self.next_up = titles[titles.index(title) + 1:]
        self.plays(title)

    def sounding(self, seconds=0.6):
        return bool(self.song_on)

    def accept_notice(self, recap="accept"):
        return False

    def keyed(self, keys):
        if keys == "ctrl+Right":
            self.plays(self.next_up.pop(0))
        elif keys == "ctrl+comma":
            self.page = "Settings"
        elif keys == "Return" and self.asks.startswith("Confirm") and self.wrong == "slow to delete" and not self.due:
            self.due = self.test.now + 12
        elif keys == "Return" and self.asks:
            self.asks = {"Delete your listening history?": "Confirm your password"}.get(self.asks, "Your listening history was deleted.")
            if self.asks.startswith("Your"):
                self.recent.write_text("[]")
                if self.wrong == "keeps an older play":
                    self.log.write_text(self.log.read_text().splitlines()[0] + "\n")
                elif self.wrong != "keeps the log":
                    self.log.unlink(missing_ok=True)

    def pressed(self, x, y):
        if (x, y) == (989, 93):
            self.lost -= 1
            if self.lost < 0 and not (self.started and "press lost after a start" in self.wrong):
                self.tab = "Recently played"
        elif self.page == "Settings" and abs(x - 735) < 50 and abs(y - 466) < 20:
            self.asks = "Delete your listening history?"

    def close(self):
        pass

    def start(self, say=print, keep_home=False):
        self.tab, self.page, self.asks, self.started = "Queue", "Home", "", True

    # -- what it shows ----
    def drawn(self):
        lines = [("Nexus Music", 131, 93, "plain"), ("Albums", 89, 188, "plain"), ("Queue", 885, 92, "plain")]
        if self.tab == "Queue" and self.song_on:
            lines += [("Now playing", 897, 134, "plain"), (self.song_on, 959, 174, "plain")]
        elif self.tab == "Queue":
            lines.append(("Nothing is playing. Pick an album or playlist", 987, 128, "plain"))
        if self.wrong != "tab unread" and not (self.wrong == "tab unread at the end" and "Four" in str(self.song_on)):
            lines.append(("Recently played", 989, 93, "plain"))
        if self.song_on:
            lines.append((self.song_on, 114, 715, "plain"))
        if self.tab == "Recently played" and self.wrong != "titles unread" and not (self.wrong == "nothing read after a start" and self.started):
            titles = [one["song"]["title"] for one in json.loads(self.recent.read_text())]
            if self.wrong == "still shown" and "deleted" in self.asks or "shown after a start" in self.wrong and self.started:
                titles = ["Hour One", "Hour Two"]
            titles = [title for title in titles if title != self.song_on and self.wrong != "always empty"]
            lines += [(title, 950, 140 + 64 * n, "plain") for n, title in enumerate(titles)]
            lines += [] if titles else [("Songs you play show up here, newest first.", 984, 128, "button")]   # (as faint: the panel's reader alone)
        if self.asks.startswith("Confirm"):
            lines += [("Confirm your password", 454, 316, "button")]
        if self.page == "Settings":
            lines += [("Settings", 340, 100, "plain"), ("Listening history", 350, 466, "plain"), ("Delete history…", 735, 466, "button")]   # (dark on red)
        return lines

    def cmd(self, *args, check=True):
        if args[0] == "import":
            # (The password's question is not read among the whole middle of the window, only in its own place.)
            return SimpleNamespace(stdout=("Home" if self.asks.startswith("Confirm") else self.asks or "Home").encode())
        return super().cmd(*args, check=check)


class DeletedInHand(Check):
    """deeds F1: a delete clears Recently played, its file and the play log, and they stay so after a start."""
    pc = None

    def pass_by(self, seconds):
        super().pass_by(seconds)
        if self.pc:
            self.pc.time_passes()

    def walk(self, wrong=""):
        self.pc = HistoryApp(self, self.folder, wrong)
        w = SimpleNamespace(pc=self.pc, run=self.pc.run, out=self.folder / "out")

        def tesseract(words, input=b"", **_):  # noqa: A002 - its name
            rows = ["\t".join(map(str, (5, 1, 1, 1, 1, n, 60 * n, 100, 50, 20, 90, word))) for n, word in enumerate(input.decode().split())]
            return SimpleNamespace(returncode=0, stdout="\n".join(["", *rows]).encode())
        with mock.patch.object(deeds.subprocess, "run", tesseract), mock.patch.object(deeds, "backend_data", lambda *_: [[3]]):
            return next(check for name, _, _, check in deeds.deeds_checks(w) if name == "F1")()

    def fails_as(self, kind, wrong, *words):
        with self.assertRaises(kind) as said:
            self.walk(wrong)
        for word in words:
            self.assertIn(word, str(said.exception))

    def test_a_play_log_that_is_kept_fails_it(self):
        self.fails_as(deeds.Fail, "keeps the log", "id of Hour Three", "plays-1-aa.log")

    def test_so_does_one_that_keeps_a_play_from_before_the_walk(self):
        self.fails_as(deeds.Fail, "keeps an older play", "id of long ago", "plays-1-aa.log")

    def test_a_panel_that_goes_on_showing_them_fails_it(self):
        self.fails_as(deeds.Fail, "still shown", "at once", "Hour Two")

    def test_and_one_that_shows_them_again_after_a_start(self):
        self.fails_as(deeds.Fail, "shown after a start", "panel shows old", "Hour Two")

    def test_the_queue_read_for_it_after_a_start_is_no_pass(self):
        self.fails_as(deeds.NotRun, "shown after a start, press lost after a start", "Recently played", "Now playing")

    def test_nor_is_the_queue_read_for_it_a_fault_of_the_app(self):
        self.fails_as(deeds.NotRun, "every press lost", "Recently played", "Now playing")

    def test_a_delete_that_takes_a_while_is_waited_for(self):
        """(Its question stays till then, "Deleting…": taken for closed on the rig, 23 Dec, as it was not read.)"""
        self.assertIn("the app: done 1", self.walk("slow to delete"))

    def test_a_press_lost_once_is_made_again(self):
        seen = self.walk("a press lost")
        self.assertIn("panel shows none of them", seen)
        self.assertIn("Recently played open after 2, 1, 1 presses of its tab", seen)

    def test_the_presses_are_told_with_a_failure_too(self):
        self.fails_as(deeds.Fail, "still shown", "open after 1, 1 presses")

    def test_the_empty_tabs_own_words_are_read_in_the_apps_own_picture(self):
        pc = hosting.Copy(Run(slice="made-up", root=self.folder, run_dir=self.folder / "state"), Path("none.exe"), "pc", "Porch", 0)
        pc.cmd = lambda *_, **__: SimpleNamespace(stdout=b"a picture")
        read = lambda words, **_: SimpleNamespace(stdout=(HERE / "readings" / f"recent-empty-{words[4]}.tsv").read_bytes())
        with mock.patch.object(windows.subprocess, "run", read):
            self.assertEqual(pc.seen_in(pc.panel_at(), "Songs you play show up here", "Now playing"), ["Songs you play show up here"])

    def test_with_nothing_ever_in_the_play_log_it_is_not_run(self):
        self.fails_as(deeds.NotRun, "logs nothing", "play log")

    def test_with_the_titles_never_read_it_is_not_run(self):
        self.fails_as(deeds.NotRun, "titles unread", "Recently played")

    def test_nor_with_nothing_read_in_it_after_a_start(self):
        self.fails_as(deeds.NotRun, "nothing read after a start", "would not open, or was not read")

    def test_an_app_that_never_lists_them_shows_nothing_by_an_empty_list(self):
        self.fails_as(deeds.NotRun, "always empty", "before the delete", "Hour Two")

    def test_with_the_tab_not_read_it_is_not_run(self):
        self.fails_as(deeds.NotRun, "tab unread", "Recently played")

    def test_nor_with_the_tab_not_read_at_the_end(self):
        self.fails_as(deeds.NotRun, "tab unread at the end", "Recently played")

    def test_one_that_clears_all_passes(self):
        self.assertIn("in the play log before: 1,", self.walk())
