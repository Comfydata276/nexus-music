"""The M1 set's checks (kit/checks/m1.py) against a made-up app and a made-up Aurral, right and wrong; the gate's
second log; and what the Windows driver says of 0.x's files."""
import http.server
import io
import json
import os
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.request
from pathlib import Path
from types import SimpleNamespace
from unittest import mock
from xml.etree import ElementTree

sys.path[:0] = [str(Path(__file__).resolve().parent)]
from pretend import Timeless  # noqa: E402
import library  # noqa: E402
import rig  # noqa: E402
import run as m1run  # noqa: E402
import windows  # noqa: E402
from checks import m1  # noqa: E402
from config import KIT, Run  # noqa: E402
from walk import Fail, NotRun  # noqa: E402


class MadeUp:
    """An app and Aurral in one: what is pressed is done, but for what `wrong` names."""
    lane, name, gate = "pc", "Windows", "pc"

    def __init__(self, wrong=""):
        self.wrong, self.liked, self.held, self.rows, self.in_queue = wrong, set(), list(m1.HELD), [], []

    def subsonic(self, run, method, **params):
        songs = lambda titles: [{"id": f"id of {title}", "title": title} for title in titles]
        return {"getStarred2": lambda: {"starred2": {"song": songs(self.liked)}},
                "getPlaylists": lambda: {"playlists": {"playlist": [{"id": "p", "name": m1.PLAYLIST}]}},
                "getPlaylist": lambda: {"playlist": {"entry": songs(self.held)}}}[method]()

    def play(self, album, title):
        how = {"format": "raw"} if album == "Long Hours" else {"format": "mp3", "maxBitRate": str(m1.KBPS)}
        if self.wrong == "always converted":
            how = {"format": "mp3", "maxBitRate": str(m1.KBPS)}
        if self.wrong == "always as it is":
            how = {"format": "raw"}
        if self.wrong != "never asked":
            self.rows.append(dict(at=time.time(), lane="pc", method="stream", id=f"id of {title}", outcome="passed",
                                  status="404" if self.wrong == "refused" else "200", **how))
        return "sounds"

    def cover(self, album):
        self.rows.append(dict(at=time.time(), lane="pc", method="getCoverArt", id="c", outcome="passed", status="200"))
        pixels = [library.COVERS["Long Hours" if self.wrong == "one cover for all" else album]] * 90 + [(10, 10, 10)] * 10
        return (part := m1.share(pixels, album)) > 0.25 and part

    def search(self, words):
        pass

    def finds(self, words):
        return self.wrong != "finds nothing"

    def menu(self, title, item):
        if item == "Add to Liked songs" and self.wrong != "likes nothing":
            self.liked.add(title)
        if item == "Remove from Liked songs" and self.wrong != "likes for good":
            self.liked.discard(title)
        if item == "Add to queue" and self.wrong != "queues nothing":
            self.in_queue.append(title)

    def adds(self, title):
        self.held.insert(0 if self.wrong == "adds at the top" else len(self.held), title)

    def takes_out(self, title):
        self.held.remove(self.held[0] if self.wrong == "takes out another" else title)

    def queued(self, title):
        return title in self.in_queue


class Checks(Timeless):
    def walk(self, wrong=""):
        folder = tempfile.TemporaryDirectory(prefix="made-up-m1-")
        self.addCleanup(folder.cleanup)
        app, run = MadeUp(wrong), Run(slice="made-up", root=Path(folder.name), run_dir=Path(folder.name))
        self.enterContext(mock.patch.object(rig, "subsonic", app.subsonic))
        w = SimpleNamespace(run=run, began=self.now, gates={}, song_ids={song["title"]: f"id of {song['title']}" for song in library.songs()})
        self.enterContext(mock.patch.object(m1, "asked", lambda w, since, lane, method, **what: [
            row for row in app.rows if row["at"] >= since and row["method"] == method and all(row.get(k) == v for k, v in what.items())]))
        return {id: body for id, _, _, body in m1.app_checks(w, app, "W", "Copper Two")}

    def test_all_right(self):
        checks = self.walk()
        said = {id: checks[id]() for id in checks if id != "W1"}
        self.assertEqual(sorted(said), [f"W{n}" for n in range(2, 9)])
        self.assertIn("raw", said["W3"])
        self.assertIn(f"mp3 at {m1.KBPS}", said["W4"])
        self.assertIn("['Copper Three', 'Glass Meadow', 'Copper Two']", said["W7"])

    def test_the_phone_finds_a_node_that_has_no_children(self):
        node = ElementTree.fromstring('<node text="Glasswork"/>')
        phone = m1.Phone(SimpleNamespace(phone=SimpleNamespace(find=lambda words, seconds: node if words == "Glasswork" else None)))
        self.assertIs(phone.finds("Glasswork"), True)
        self.assertIs(phone.finds("Copper Rooms"), False)

    def test_each_wrong_is_a_fail_of_its_own_check(self):
        for wrong, id in (("one cover for all", "W2"), ("always converted", "W3"), ("always as it is", "W4"), ("refused", "W3"),
                          ("never asked", "W4"), ("finds nothing", "W5"), ("likes nothing", "W6"), ("likes for good", "W6"),
                          ("adds at the top", "W7"), ("takes out another", "W7"), ("queues nothing", "W8")):
            with self.subTest(wrong), self.assertRaises(Fail):
                self.walk(wrong)[id]()

    def test_a_like_that_was_there_is_not_judged(self):
        checks = self.walk("likes for good")
        with self.assertRaises(Fail):
            checks["W6"]()
        with self.assertRaises(NotRun):
            checks["W6"]()

    def test_the_covers_colours_are_apart(self):
        for album in library.COVERS:
            for other, colour in library.COVERS.items():
                self.assertEqual(m1.share([colour], album), float(album == other))

    def test_the_phones_picture(self):
        body = b"".join(bytes((x, y, 9, 255)) for y in range(8) for x in range(8))
        for head in (struct.pack("<III", 8, 8, 1), struct.pack("<IIII", 8, 8, 1, 0)):
            phone = m1.Phone(SimpleNamespace(phone=SimpleNamespace(adb=lambda *_: head + body)))
            self.assertEqual(phone.picture(), [(0, 0, 9), (4, 0, 9), (0, 4, 9), (4, 4, 9)])


class PhoneAlone(unittest.TestCase):
    """The m1 set with no Windows exe: the phone alone; any other set needs one."""
    def told(self, *args):
        with mock.patch("sys.stderr", new=io.StringIO()) as said, mock.patch.object(m1run, "preflight", lambda *_: ["stopped here"]):
            try:
                return m1run.main(list(args)), said.getvalue()
            except SystemExit as end:
                return end.code, said.getvalue()

    def test_which_sets_go_without_windows(self):
        self.assertEqual(self.told("--set", "m1", "--apk", "a.apk")[0], 3)
        for args in (("--set", "m1", "--no-phone"), ("--set", "local", "--apk", "a.apk"), ("--set", "all", "--apk", "a.apk")):
            code, said = self.told(*args)
            self.assertEqual(code, 2)
            self.assertIn("--windows is needed", said)


class OldSeries(unittest.TestCase):
    def test_what_is_said_of_0x_files(self):
        with tempfile.TemporaryDirectory(prefix="made-up-m1-") as folder:
            pc = windows.Windows(Run(slice="made-up", root=Path(folder), run_dir=Path(folder)), Path("none.exe"))
            pc.old_series()
            (pc.folder("config")).mkdir(parents=True)
            (pc.folder("config") / "settings.json").write_text("{}")
            self.assertEqual(pc.old_series_changed(), [])
            (pc.profile() / "config" / "settings.json").write_text("{}")
            (pc.profile() / "data" / "crash.log").unlink()
            os.utime(pc.profile() / "cache" / "songs" / "old.mp3")
            (pc.profile() / "cache" / "new.json").write_text("{}")
            self.assertEqual(len(pc.old_series_changed()), 4)


class Gate(unittest.TestCase):
    def test_the_second_log(self):
        class Answer(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(404 if "gone" in self.path else 200)
                self.send_header("Content-Length", "5")
                self.end_headers()
                self.wfile.write(b"sound")

            def log_message(self, *_):
                pass
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Answer)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        with tempfile.TemporaryDirectory(prefix="made-up-m1-") as folder, socket.socket() as free:
            state = Path(folder)
            (state / "controls").mkdir()
            (state / "evidence").mkdir()
            free.bind(("127.0.0.1", 0))
            port = free.getsockname()[1]
            free.close()
            gate = subprocess.Popen([sys.executable, "-I", KIT / "standins" / "gate.py", state, str(port), f"127.0.0.1:{server.server_port}"])
            try:
                def ask(path):
                    end = time.monotonic() + 10
                    while True:
                        try:
                            request = urllib.request.Request(f"http://127.0.0.1:{port}/rest/{path}", headers={"X-Walk-Lane": "pc", "Connection": "close"})
                            with rig.OPENER.open(request, timeout=5) as answer:
                                return answer.status
                        except urllib.error.HTTPError as error:
                            return error.code
                        except OSError:
                            if time.monotonic() > end:
                                raise
                            time.sleep(.05)
                self.assertEqual(ask("stream?u=wren&t=SECRET&s=SALT&id=song%3Aa%2520b&format=mp3&maxBitRate=128"), 200)
                self.assertEqual(ask("stream?u=wren&t=SECRET&s=SALT&id=gone&format=raw"), 404)
                (state / "controls" / "refuse-ping").touch()
                self.assertEqual(ask("ping"), 404)
                (state / "controls" / "redirect-getCoverArt").write_text(f"http://127.0.0.1:{port}/rest/elsewhere\n")
                self.assertEqual(ask("getCoverArt?id=album"), 200)      # (followed to the address in the file)
                end = time.monotonic() + 10
                while len(text := (state / "evidence" / "music.jsonl").read_text()) and text.count("\n") < 5 and time.monotonic() < end:
                    time.sleep(.05)
            finally:
                gate.terminate()
                gate.wait(10)
                server.shutdown()
                server.server_close()
            rows = [json.loads(line) for line in text.splitlines()]
            keep = [{key: row.get(key) for key in ("lane", "method", "id", "format", "maxBitRate", "status", "outcome")} for row in rows]
            self.assertIn(dict(lane="pc", method="stream", id="song:a%20b", format="mp3", maxBitRate="128", status="200", outcome="passed"), keep)
            self.assertIn(dict(lane="pc", method="stream", id="gone", format="raw", maxBitRate=None, status="404", outcome="passed"), keep)
            self.assertEqual([row["outcome"] for row in rows if row["method"] == "ping"], ["refused"])
            self.assertEqual([row["outcome"] for row in rows if row["method"] in ("getCoverArt", "elsewhere")], ["sent on", "passed"])
            self.assertNotIn("SECRET", text)
            self.assertNotIn("SALT", text)


if __name__ == "__main__":
    unittest.main()
