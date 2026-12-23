"""A pretend app for the tests of the walks' own checks: what is drawn is a list of words with their places, it is read
through the kit's own `words`, `says`, `find` and `press`, and time is made up, so a walk of minutes takes none. How
each reader sees a thing is taken from the rig's pictures of 21 Dec: the main button's dark words on the accent are
seen by the panel's reader alone ("button"), and by none while it is dimmed ("dim")."""
import asyncio
import sys
import time
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE.parent / "kit"), str(HERE.parent / "jam")]
import hosting  # noqa: E402
import windows  # noqa: E402
from config import Run  # noqa: E402

REAL_SLEEP = asyncio.sleep


class Timeless(unittest.TestCase):
    """Every wait is over at once, and the clock says it was not."""

    def setUp(self):
        self.now = 1_800_000_000.0
        self.enterContext(mock.patch.object(time, "sleep", self.pass_by))
        self.enterContext(mock.patch.object(time, "monotonic", lambda: self.now))
        self.enterContext(mock.patch.object(time, "time", lambda: self.now))
        self.enterContext(mock.patch.object(asyncio, "sleep", self.pass_by_too))

    def pass_by(self, seconds):
        self.now += max(seconds, 0.001)

    async def pass_by_too(self, seconds, result=None):
        self.now += max(seconds, 0.001)
        await REAL_SLEEP(0)
        return result


def words_of(line, x, y):
    """A line's words with their places, its middle at x, y: seven pixels a letter."""
    left, found = x - len(line) * 7 // 2, []
    for word in line.split(" "):
        found.append((left, y - 7, len(word) * 7, 14, word))
        left += (len(word) + 1) * 7
    return found


class App(hosting.Copy):
    """What a test's app is made of: `drawn()` gives (words, x, y, how) of all it shows; `pressed` and `keyed` are its own."""

    def __init__(self, test, folder):
        super().__init__(Run(slice="made-up", root=Path(folder), run_dir=Path(folder) / "state"), Path("none.exe"), "pc", "Porch", 0)
        self.test, self.blind_till, self.done, self.at_last = test, 0, [], (0, 0)

    @property
    def blind(self):
        """(The window's capture gives nothing.)"""
        return self.test.now < self.blind_till

    def drawn(self):
        return []

    def play_album(self, album):
        self.test.pass_by(3)

    def pressed(self, x, y):
        pass

    def scrolled(self, down):
        pass

    def keyed(self, keys):
        pass

    # -- read ----
    def read_twice(self, place, must=False):
        self.test.pass_by(0.6)
        assert not (must and self.blind), "the window could not be read at all"
        left, top, width, height = place
        rows = []
        for line, x, y, how in [] if self.blind else self.drawn():
            if how != "dim" and left <= x < left + width and top <= y < top + height:
                rows.append((line, x, y, [(a - left, b - top, w, h, word) for a, b, w, h, word in words_of(line, x, y)]))
        return sorted(rows, key=lambda row: row[2])

    def ocr(self):
        self.test.pass_by(0.9)
        return self.rows([word for line, x, y, how in ([] if self.blind else self.drawn()) if how == "plain" for word in words_of(line, x, y)])

    def shot(self, path):
        return path

    # -- pressed ----
    def cmd(self, *args, check=True):
        args = [str(arg) for arg in args]
        if args[:2] == ["xdotool", "mousemove"]:
            self.at_last = int(args[2]), int(args[3])
            for button in [args[at + 1] if args[at + 1] != "--repeat" else args[at + 3] for at, arg in enumerate(args) if arg == "click"]:
                self.done.append((button, *self.at_last))
                {"1": lambda: self.pressed(*self.at_last), "4": lambda: self.scrolled(-1), "5": lambda: self.scrolled(1)}[button]()
        elif args[:2] == ["xdotool", "key"]:
            self.done.append(args[-1])
            self.keyed(args[-1])
        return SimpleNamespace(stdout=b"")

    def resize(self, width, height):
        self.size = (width, height)
        self.test.pass_by(1.5)


class JamApp(App):
    """The Jam panel: shut, on its start page, or with a Jam on."""

    def __init__(self, test, folder, escape=True):
        super().__init__(test, folder)
        self.pane, self.escape, self.offline, self.lower, self.begins, self.now_on = None, escape, False, 0, None, None

    def button(self):
        left, top, _, height = self.panel_at()
        return left + 72, top + height - 20 + self.lower

    def drawn(self):
        left, top, _, _ = self.panel_at()
        x, y = self.button()
        if self.begins is not None and self.test.now >= self.begins:
            self.pane, self.begins = "on", None
        lines = [("Nexus Music", 131, 93, "plain"), ("Albums", 89, 188, "plain"), ("Jam", 79, 524, "plain")]
        if self.pane == "start":
            lines += [("Jam", left + 31, top + 24, "plain"), ("Before you start", left + 74, top + 150, "plain"),
                      ("Start a Jam", x, y, "dim" if self.offline else "button"), ("Past Jams", x + 118, y, "plain")]
        elif self.pane == "on":
            lines += [("Copy link", left + 60, top + 60, "plain"), ("Hide code", left + 60, top + 90, "plain"), ("End", left + 280, top + 24, "plain"),
                      ("Requests", left + 60, top + 200, "plain"), ("People", left + 160, top + 200, "plain")]
        elif self.size[0] > 1000:
            lines += [("Queue", left + 46, top + 26, "plain"), ("Nothing is playing", left + 90, top + 62, "plain")]
        return lines

    def pressed(self, x, y):
        if abs(x - 79) < 40 and abs(y - 524) < 10:
            self.pane = None if self.pane else "start"
        elif self.pane == "start" and abs(x - self.button()[0]) < 57 and abs(y - self.button()[1]) < 20:
            self.start_pressed()

    def start_pressed(self):
        if not self.offline:
            self.pane = "on"

    def keyed(self, keys):
        if keys == "Escape" and (self.escape is True or self.escape == self.size[0]):
            self.pane = None


async def nothing(*_, **__):
    return None


def house(pc, **more):
    """A stand-in for `hosting.House`, with this app."""
    async def starts(copy):
        copy.pane = "on"
        return "a link"

    def ends(copy):
        copy.pane = "start"
    said = dict(pc=pc, figures={}, run=pc.run, shots=None, chromium="", picture=lambda *_: None, starts=starts, ends=ends, sounds=nothing, guest=nothing)
    return SimpleNamespace(**{**said, **more})
