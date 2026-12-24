"""The fresh set's own eyes (kit/checks/fresh.py): what it says of the app's files, of a request to the web and of two
APKs' signers; its stand-in for the picture sites; the gate's way of sending a cover on; and where the 0.x servers are."""
import hashlib
import http.client
import json
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import time
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path[:0] = [str(Path(__file__).resolve().parent)]
import pretend  # noqa: E402,F401 - (puts the kit on the path)
import apk  # noqa: E402
import old_servers  # noqa: E402
from checks import fresh  # noqa: E402
from config import KIT, Run  # noqa: E402
from walk import Fail  # noqa: E402

HASH = "a" * 64


def shown(files, folders=("files", "cache")):
    """What the phone's shell prints for these files."""
    return "".join(["./\n", *(f"./{name}/\n" for name in folders), "==\n", *(f"{size} {at} ./{name}\n" for name, (size, at, _) in files.items()),
                    "==\n", *(f"{digest}  ./{name}\n" for name, (_, _, digest) in files.items())])


class Files(unittest.TestCase):
    OLD = {"files/settings.json": (10, 5, HASH), "files/accounts/k/Hour One.mp3": (700, 6, HASH), "cache/c.webp": (9, 7, HASH)}

    def after(self, more=(), **change):
        files = {name: value for name, value in {**self.OLD, **dict(more), **change}.items() if value}
        return fresh.changed(fresh.read_listing(shown(self.OLD)), fresh.read_listing(shown(files)))

    def test_1x_in_its_own_places_is_no_change(self):
        self.assertEqual(self.after({"files/v1/settings.json": (1, 9, HASH), "databases/v1.db-wal": (1, 9, HASH), "files/debug-car.txt": (1, 9, HASH)}), ([], []))

    def test_each_kind_of_change_is_named(self):
        for change, said in (({"files/settings.json": (10, 5, "b" * 64)}, "changed"), ({"files/settings.json": (10, 8, HASH)}, "another time"),
                             ({"files/accounts/k/Hour One.mp3": None}, "is gone"), ({"files/v1.json": (1, 9, HASH)}, "is new"),
                             ({"databases/exoplayer_internal.db-wal": (1, 9, HASH)}, "is new")):
            mine, _ = self.after(change)
            self.assertEqual(len(mine), 1, change)
            self.assertIn(said, mine[0])

    def test_a_new_empty_folder_counts(self):
        before, after = (fresh.read_listing(shown(self.OLD, folders)) for folders in (("files",), ("files", "app_webview")))
        self.assertEqual(fresh.changed(before, after)[0], ["app_webview/ is new"])

    def test_androids_own_are_told_apart(self):
        self.assertEqual([len(part) for part in self.after({"files/profileInstalled": (24, 9, HASH), "cache/oat_primary/x86_64/base.art": (9, 9, HASH)})], [0, 2])

    def test_the_verdict(self):
        with tempfile.TemporaryDirectory(prefix="made-up-fresh-") as folder:
            (Path(folder) / "evidence").mkdir()
            texts = {"files": shown(self.OLD)}
            phone = SimpleNamespace(sh=lambda command, **_: texts["files"] if command.startswith("cd ") else "/dev 9G 4G 5G 40% /data")
            w = SimpleNamespace(phone=phone, out=Path(folder), old_files=fresh.read_listing(texts["files"]))
            self.assertIn("all 3 files", fresh.compared(w, "same"))
            texts["files"] = shown({name: value for name, value in self.OLD.items() if not name.startswith("cache/")})
            with self.assertRaisesRegex(Fail, "cache/c.webp is gone.*free now"):
                fresh.compared(w, "short")


class Library(unittest.TestCase):
    def test_the_chosen_part_is_read_under_its_chip(self):
        tree = ET.fromstring('<h><node selected="true" text=""><node text="Artists"/></node><node selected="true" content-desc="Library"/><node text="Songs"/></h>')
        phone = SimpleNamespace(home=lambda: None, tap=lambda _: None, nodes=lambda: list(tree.iter("node")))
        with mock.patch.object(fresh.time, "sleep"):
            self.assertEqual(fresh.part_of_library(phone), "Artists")

    def test_the_old_words_are_not_the_artist_they_begin(self):
        for shown, come in ((["Juniper Static", "Glasswork"], []), (["Search", "juniper sta"], ["juniper sta"])):
            self.assertEqual(fresh.old_words(SimpleNamespace(labels=lambda shown=shown: shown)), come)


class Web(unittest.TestCase):
    def test_what_a_request_gives_away(self):
        plain = dict(host="coverartarchive.org", path="/release-group/x/front-500", headers={"Host": "coverartarchive.org", "User-Agent": "NexusMusic"})
        self.assertEqual(fresh.gives_away(plain, ("tester", "wren@example.org")), "")
        self.assertIn("cookie", fresh.gives_away({**plain, "headers": {"Cookie": "a"}}))
        self.assertIn("t", fresh.gives_away({**plain, "path": "/x?t=1&v=2"}))
        self.assertIn("tester", fresh.gives_away({**plain, "headers": {"Referer": "https://music/?name=Tester"}}, ("tester",)))

    def test_the_stand_in_sends_on_and_writes_down(self):
        with tempfile.TemporaryDirectory(prefix="made-up-fresh-") as folder, socket.socket() as free:
            state = Path(folder)
            (state / "evidence").mkdir()
            free.bind(("127.0.0.1", 0))
            port = free.getsockname()[1]
            free.close()
            pem, key = state / "a.pem", state / "a.key"
            subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-keyout", key, "-out", pem, "-subj", "/CN=walk",
                            "-addext", "subjectAltName=DNS:coverartarchive.org,DNS:archive.org"], check=True, capture_output=True)
            site = subprocess.Popen([sys.executable, "-I", KIT / "standins" / "outside.py", state, str(port), pem, key, "230,200,30"])
            try:
                def ask(host, path):
                    context, end = ssl.create_default_context(cafile=pem), time.monotonic() + 10
                    while True:
                        try:
                            line = http.client.HTTPSConnection(host, port, context=context, timeout=5)
                            line.sock = context.wrap_socket(socket.create_connection(("127.0.0.1", port), 5), server_hostname=host)
                            line.request("GET", path, headers={"Host": host, "Connection": "close"})
                            answer = line.getresponse()
                            body = answer.read()
                            line.close()
                            return answer.status, answer.headers["Location"], body
                        except ConnectionRefusedError:
                            if time.monotonic() > end:
                                raise
                            time.sleep(.05)
                status, where, _ = ask("coverartarchive.org", "/release-group/x/front-500")
                self.assertEqual((status, where), (307, "https://archive.org/download/walk/front.png"))
                status, _, body = ask("archive.org", "/download/walk/front.png")
                self.assertEqual((status, body[:8]), (200, b"\x89PNG\r\n\x1a\n"))
            finally:
                site.terminate()
                site.wait(10)
            rows = fresh.asked_outside(SimpleNamespace(run=SimpleNamespace(evidence=state / "evidence")))
            self.assertEqual([row["host"] for row in rows], ["coverartarchive.org", "archive.org"])


class Signers(unittest.TestCase):
    def made(self, certificate):
        """The end of an APK: a signing block with one v2 signer, then an empty directory."""
        long = lambda body: struct.pack("<I", len(body)) + body
        signed = long(long(b"digest")) + long(long(certificate))
        block = struct.pack("<I", 0x7109871a) + long(long(long(signed)))
        pair = struct.pack("<Q", len(block)) + block
        size = struct.pack("<Q", len(pair) + 24)
        start = b"files"
        body = start + size + pair + size + b"APK Sig Block 42"
        return body + b"PK\x05\x06" + b"\0" * 12 + struct.pack("<I", len(body)) + b"\0\0"

    def test_read_from_the_file(self):
        with tempfile.TemporaryDirectory(prefix="made-up-fresh-") as folder:
            file = Path(folder) / "a.apk"
            file.write_bytes(self.made(b"a certificate"))
            self.assertEqual(apk.signer(file), hashlib.sha256(b"a certificate").hexdigest())
            for nothing in (b"", b"PK\x05\x06" + b"\0" * 18, b"not one at all"):
                file.write_bytes(nothing)
                self.assertIsNone(apk.signer(file))


class OldServers(unittest.TestCase):
    def test_apart_from_the_1x_ones(self):
        with tempfile.TemporaryDirectory(prefix="made-up-fresh-") as folder:
            run = Run(slice="made-up", base=7600, root=Path(folder), run_dir=Path(folder) / "runs" / "one")
            old = old_servers.Old(run)
            ours = {value for name in dir(Run) if isinstance(value := getattr(run, name), int)}
            self.assertFalse(ours & {old.base + n for n in range(11, 28)})
            self.assertNotEqual(old.name("data"), run.name("data"))
            self.assertFalse(old.state.is_relative_to(run.state))
            old.evidence.mkdir(parents=True)
            (old.evidence / "front.log").write_text("5.0 127.0.0.1 x GET /nexus/api/hello id= 200\n9.0 127.0.0.1 x POST /nexus/api/signin id= 200\n")
            (old.evidence / "music.log").write_text("5.0 0.1 phone stream id=a passed\n9.0 0.1 phone getCoverArt id=b passed\n")
            self.assertEqual(old.nexus(6), ["/nexus/api/signin"])
            self.assertEqual(len(old.music(0, "stream", "download")), 1)
            self.assertEqual(old.music(6, "stream"), [])


if __name__ == "__main__":
    unittest.main()
