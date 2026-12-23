"""That the walks' own checks can fail: each is given an app that does the wrong thing, and must say so. Made-up
folders, a pretend app and made-up time (pretend.py)."""
import asyncio
import io
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path[:0] = [str(Path(__file__).resolve().parent)]
from pretend import App, JamApp, Timeless, house, nothing, words_of  # noqa: E402
import hosting  # noqa: E402
import windows  # noqa: E402

HERE = Path(__file__).resolve().parent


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
