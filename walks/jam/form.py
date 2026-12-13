#!/usr/bin/env python3
"""A server's data brought from form 9 to form 10, by the servers themselves, on a made-up file
as large as years of listening make one.

    walks/jam/form.py --old <image of a form 9 server> --new <image> [--rows 1400000] [--folder <folder>]

The two programs are taken out of their images and run here on folders of their own, with Jams
switched off: that the form changes whether or not they are on is a part of it. Then: the older
program on the new file; the new one cut off in the copy that is made first, and in the change
itself; a disk with no room for the copy; and how large an evening of a Jam is. All of it, some
four times the file, is removed at the end."""
import argparse
import contextlib
import json
import os
import secrets
import shutil
import sqlite3
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

PORT = int(os.environ.get("NEXUS_WALK_PORTS", "8400")) + 7
EMAIL = "wren@example.org"
FILE = "nexus.db"


def mb(path):
    try:
        return path.stat().st_size / 1e6
    except FileNotFoundError:
        return 0


def program(image, into):
    """The server's one file, out of its image."""
    made = subprocess.run(["docker", "create", image], capture_output=True, text=True, check=True).stdout.strip()
    try:
        subprocess.run(["docker", "cp", "-q", f"{made}:/nexus-music-server", str(into)], check=True)
    finally:
        subprocess.run(["docker", "rm", made], capture_output=True)
    return into


class Home:
    """A server's two folders."""

    def __init__(self, folder):
        self.folder, self.data, self.state = folder, folder / "data", folder / "state"
        self.copies = self.data / "copies"

    def copied(self, name):
        shutil.rmtree(self.folder.parent / name, ignore_errors=True)
        shutil.copytree(self.folder, self.folder.parent / name)
        return Home(self.folder.parent / name)

    def gone(self):
        shutil.rmtree(self.folder, ignore_errors=True)

    def env(self):
        return {"PATH": os.environ["PATH"], "NEXUS_DATA": str(self.data), "NEXUS_STATE": str(self.state), "NEXUS_PROXY": "127.0.0.1",
                "NEXUS_LISTEN": f"127.0.0.1:{PORT}", "NEXUS_MUSIC_SERVER": "http://127.0.0.1:9", "NEXUS_PUBLIC_ORIGIN": "https://nexus.example.org",
                "NEXUS_LINKING": "on", "TMPDIR": str(self.folder)}

    def start(self, exe):
        return subprocess.Popen([str(exe)], env=self.env(), stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def serves(self, exe):
        """Started until it answers, and stopped: how long that took, and what it said."""
        began = time.monotonic()
        server = self.start(exe)
        while True:
            assert server.poll() is None, server.stdout.read()
            try:
                ask = urllib.request.Request(f"http://127.0.0.1:{PORT}/nexus/api/hello", headers={"Host": "nexus.example.org", "X-Nexus-Scheme": "https"})
                said = json.loads(urllib.request.urlopen(ask, timeout=2).read())
                break
            except OSError:
                time.sleep(0.01)
        took = time.monotonic() - began
        server.terminate()
        try:
            server.wait(10)
        except subprocess.TimeoutExpired:
            server.kill()
        server.stdout.close()
        return took, said

    def refuses(self, exe):
        server = self.start(exe)
        words = server.communicate(timeout=120)[0]
        assert server.returncode != 0, "it started"
        return words.strip()

    def ask(self, query):
        with contextlib.closing(sqlite3.connect(f"file:{self.data / FILE}?mode=ro", uri=True)) as data:
            return data.execute(query).fetchone()[0]

    def form(self):
        return self.ask("PRAGMA user_version")

    def made_first(self):
        return sorted(self.copies.glob("before-form-*")) if self.copies.exists() else []

    def left(self):
        return sorted(self.copies.glob(".making-*")) if self.copies.exists() else []


def fill(home, rows):
    """As many plays, in lines as long as the app's."""
    with contextlib.closing(sqlite3.connect(home.data / FILE)) as data:
        data.execute("PRAGMA synchronous = OFF")
        account = data.execute("SELECT number FROM accounts").fetchone()[0]

        def plays():
            for n in range(rows):
                event = secrets.token_hex(16)
                line = json.dumps({"id": event, "at_ms": 1_600_000_000_000 + n * 60_000, "sequence": n, "event": {
                    "kind": "start", "song_id": secrets.token_hex(11), "title": f"A made-up title {n % 9_000}", "artist": f"A made-up artist {n % 700}",
                    "album": f"A made-up album {n % 2_000}", "from": {"kind": "queue"}, "began": "pressed_here", "sound": "streamed", "position_ms": 0}})
                yield account, event, 1_600_000_000_000 + n * 60_000, line, line, 1_600_000_000_000 + n * 60_000
        data.executemany("INSERT INTO listening_events (account, device, event_id, at_ms, is_start, line, raw_event, received_ms) VALUES (?, 1, ?, ?, 1, ?, ?, ?)", plays())
        data.commit()
        data.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    os.sync()


def evening(home):
    """What an evening adds: ten guests, two hundred and fifty things done; and the most one Jam can."""
    with contextlib.closing(sqlite3.connect(home.data / FILE)) as data:
        data.execute("PRAGMA synchronous = OFF")
        account, life = data.execute("SELECT number, life FROM accounts").fetchone()

        def used():
            return data.execute("SELECT (p.page_count - f.freelist_count) * s.page_size FROM pragma_page_count p, pragma_freelist_count f, pragma_page_size s").fetchone()[0]

        def jams(count, people, events, wide):
            name, title, artist, number = (("N" * 24, "T" * 120, "A" * 120, "i" * 128) if wide else
                                           ("Guest name", "A title of thirty characters ok", "An artist of twenty", None))
            for _ in range(count):
                jam = secrets.token_bytes(16)
                data.execute("INSERT INTO jams VALUES (?, ?, ?, 1, 1800000000000, 1800010000000, 'ended', 1)", (account, jam, life))
                data.executemany("INSERT INTO jam_people VALUES (?, ?, ?, ?, 1800000000000, 1800010000000, 'ended')", ((account, jam, n, name) for n in range(1, people + 1)))
                data.executemany("INSERT INTO jam_events VALUES (?, ?, ?, 1800000000000, 'played', ?, ?, ?, ?, ?, ?, 10, 11)",
                                 ((account, jam, n, n % 10, n % 10 + 1, secrets.token_bytes(16), number or secrets.token_hex(11), title, artist) for n in range(1, events + 1)))
            data.commit()
        before = used()
        jams(100, 10, 250, False)
        plain = (used() - before) / 100
        before = used()
        jams(4, 1_000, 4_000, True)
        widest = (used() - before) / 4
        began = time.monotonic()
        for table in ("jam_events", "jam_people", "jams"):
            data.execute(f"DELETE FROM {table} WHERE account = ?", (account,))
        data.commit()
        return plain, widest, time.monotonic() - began


def cut(home, exe, when):
    """Started, and killed at the moment `when` says."""
    server = home.start(exe)
    end = time.monotonic() + 120
    while not when(home):
        assert server.poll() is None and time.monotonic() < end, "it was never there"
    server.kill()
    server.wait()
    server.stdout.close()


def no_room(home, image, size):
    """The same program, in its container, on a disk of its own of so many KB: with no room for a
    copy, or for the change that comes after it."""
    name = f"nexus-{os.environ.get('NEXUS_SLICE', 'jam')}-form"
    subprocess.run(["docker", "rm", "-f", name], capture_output=True)
    subprocess.run(["docker", "volume", "rm", name], capture_output=True)
    subprocess.run(["docker", "volume", "create", "--driver", "local", "--opt", "type=tmpfs", "--opt", "device=tmpfs", "--opt", f"o=size={size}k,uid={os.getuid()}", name],
                   check=True, capture_output=True)
    try:
        # (It is there as long as something holds it.)
        subprocess.run(["docker", "run", "-d", "--name", name, "--user", str(os.getuid()), "-v", f"{name}:/data", "-v", f"{home.data}:/from:ro", "alpine:3.20", "sleep", "900"],
                       check=True, capture_output=True)
        subprocess.run(["docker", "exec", name, "cp", f"/from/{FILE}", f"/data/{FILE}"], check=True)

        def inside(*words):
            return subprocess.run(["docker", "exec", name, *words], check=True, capture_output=True, text=True).stdout.strip()
        before = inside("sha256sum", f"/data/{FILE}")
        env = {**home.env(), "NEXUS_DATA": "/data", "NEXUS_STATE": "/state"}
        env.pop("PATH"), env.pop("TMPDIR")
        ran = subprocess.run(["docker", "run", "--rm", "--network", "none", "--user", str(os.getuid()), "-v", f"{name}:/data", "-v", f"{home.state}:/state",
                              *(word for pair in env.items() for word in ("-e", "=".join(pair))), image], capture_output=True, text=True, timeout=300)
        assert ran.returncode != 0, "it started"
        after = inside("sha256sum", f"/data/{FILE}")
        return (ran.stdout + ran.stderr).strip(), before == after, inside("find", "/data", "-type", "f").split()
    finally:
        subprocess.run(["docker", "rm", "-f", name], capture_output=True)
        subprocess.run(["docker", "volume", "rm", name], capture_output=True)


def main():
    words = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    words.add_argument("--old", required=True)
    words.add_argument("--new", required=True)
    words.add_argument("--rows", type=int, default=1_400_000)
    words.add_argument("--folder", type=Path, default=Path.home() / ".cache" / f"nexus-walk-form-{os.environ.get('NEXUS_SLICE', 'jam')}")
    asked = words.parse_args()
    folder = asked.folder
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    try:
        old, new = program(asked.old, folder / "old"), program(asked.new, folder / "new")
        small = Home(folder / "small")
        small.data.mkdir(parents=True), small.state.mkdir()
        subprocess.run([str(old), "set-up", EMAIL, "Wren"], env=small.env(), check=True, stdout=subprocess.DEVNULL)
        small.serves(old)
        # (It may have been stopped in the middle of its first night's copy.)
        shutil.rmtree(small.copies, ignore_errors=True)
        assert small.form() == 9, small.form()
        big = small.copied("big")
        fill(small, 5_000)
        fill(big, asked.rows)
        size, plays = mb(big.data / FILE), big.ask("SELECT count(*) FROM listening_events")
        print(f"made by the older server, form 9: {size:.0f} MB, {plays} plays", flush=True)

        # Cut off in the copy; then started again.
        one = big.copied("one")
        cut(one, new, lambda home: any(mb(path) > size / 3 for path in home.left()))
        assert (one.form(), one.made_first()) == (9, []) and one.left(), (one.form(), one.made_first(), one.left())
        print(f"PASS  killed in the copy, {mb(one.left()[0]):.0f} MB of it made: form 9, no copy taken for a whole one", flush=True)
        took, said = one.serves(new)
        assert not any("jam" in word for word in said["has"]), "Jams are on"
        assert (one.form(), len(one.made_first()), one.left()) == (10, 1, []), (one.form(), one.made_first(), one.left())
        assert one.ask("SELECT count(*) FROM listening_events") == plays and [one.ask(f"SELECT count(*) FROM {table}") for table in ("jams", "jam_people", "jam_events")] == [0, 0, 0]
        with contextlib.closing(sqlite3.connect(one.made_first()[0])) as first:
            assert first.execute("PRAGMA user_version").fetchone()[0] == 9 and first.execute("SELECT count(*) FROM listening_events").fetchone()[0] == plays
        again, _ = one.serves(new)
        assert len(one.made_first()) == 1
        print(f"PASS  started again, with Jams off: form 10 and every play there; it answers after {took:.1f} s, and after {again:.1f} s at the start after that. "
              f"The copy made first: {one.made_first()[0].name}, {mb(one.made_first()[0]):.0f} MB, form 9", flush=True)

        # The older one on it.
        before = subprocess.run(["sha256sum", one.data / FILE], capture_output=True, text=True).stdout.split()[0]
        said = one.refuses(old)
        assert "form 10" in said and "form 9" in said and "Nothing was read from it or changed" in said, said
        assert subprocess.run(["sha256sum", one.data / FILE], capture_output=True, text=True).stdout.split()[0] == before
        print(f"PASS  the older server on it stops, and the file is the same to the byte. It says: {said}", flush=True)

        plain, widest, gone = evening(one)
        print(f"      an evening of ten guests and 250 things done: {plain / 1000:.0f} KB; the most one Jam can be: {widest / 1e6:.1f} MB; "
              f"104 such Jams deleted in {gone:.2f} s", flush=True)
        one.gone()

        # No room.
        said, same, files = no_room(big, asked.new, int(size * 1.4 * 1000))
        assert same and sorted(files) == ["/data/lock", f"/data/{FILE}"] and f"the disk is full; it needs {int(size) + 1} MB free" in said, (said, same, files)
        print(f"PASS  a disk with {size * 0.4:.0f} MB free: not changed to the byte, nothing left on it. It says: {said}", flush=True)
        big.gone()

        # Room for the copy, and none for the change: so little that it is looked for.
        bytes_there = (small.data / FILE).stat().st_size
        for spare in range(8, 400, 8):
            said, same, files = no_room(small, asked.new, 2 * bytes_there // 1024 + spare)
            if "couldn't be brought from form 9 to form 10" in said:
                break
        needs = 2 * bytes_there // 1_000_000 + 1
        assert "the disk is full. That step changed nothing" in said and f"It needs {needs} MB free at /data: the next start makes another copy" in said, said
        assert any("/before-form-10-9-" in file for file in files), files
        print(f"PASS  a disk with room for the copy and {spare} KB: the change is not made. It says: {said}", flush=True)

        # Cut off in the change itself, which is some thousandths of a second: so many times.
        ends = {"before it": 0, "in it": 0, "after it": 0}
        for n in range(60):
            it = small.copied("it")
            at = [None]

            def when(home, late=n / 60 * 0.03):
                if at[0] is None and home.made_first():
                    at[0] = time.monotonic()
                return at[0] is not None and time.monotonic() - at[0] >= late
            cut(it, new, when)
            look, wal = it.copied("look"), it.data / (FILE + "-wal")
            form = look.form()
            begun = wal.exists() and wal.stat().st_size > 0
            ends["after it" if form == 10 else "in it" if begun else "before it"] += 1
            assert form in (9, 10) and look.ask("SELECT count(*) FROM sqlite_schema WHERE name LIKE 'jam%'") == (5 if form == 10 else 0), f"form {form}, and not whole"
            it.serves(new)
            assert it.form() == 10 and it.ask("SELECT count(*) FROM listening_events") == 5_000
        print(f"PASS  killed at 60 moments of the change: {ends}; form 9 or form 10 whole each time, and right at the next start", flush=True)
        return 0
    finally:
        shutil.rmtree(folder, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
