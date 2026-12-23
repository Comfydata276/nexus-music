#!/usr/bin/env python3
"""Going back from a server of form 10 to one of form 9, by hand, as `server/README.md` ("Going
back to an older server") says it; and the other way, the newer server's `put-back` from a
nightly copy the older one made.

    walks/jam/back.py --old <image of a form 9 server> --new <image> [--folder <folder>]

The two images are run as containers on two folders of the walk's own, with made-up people and
made-up plays sent as a device sends them. Each step prints what it did, and what the server
said. All of it is removed at the end."""
import argparse
import contextlib
import datetime
import json
import os
import re
import secrets
import shutil
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

PORT = int(os.environ.get("NEXUS_WALK_PORTS", "8400")) + 8
NAME = f"nexus-{os.environ.get('NEXUS_SLICE', 'jam')}-back"
HOST, ORIGIN = "nexus.example.org", "https://nexus.example.org"
WREN = ("wren@example.org", "Wren", "wren-walk-fixture-1234")
PEOPLE = {"rook": ("rook@example.org", "Rook", "rook-walk-fixture-1234"), "lark": ("lark@example.org", "Lark", "lark-walk-fixture-1234")}


def say(words):
    print(f"{datetime.datetime.now():%H:%M:%S}  {words}", flush=True)


def docker(*words, check=True):
    ran = subprocess.run(["docker", *map(str, words)], capture_output=True, text=True)
    assert ran.returncode == 0 or not check, ran.stdout + ran.stderr
    return ran


def shell(words, folder):
    """A step of the README's, as a person types it."""
    print(f"          $ {words}", flush=True)
    subprocess.run(["bash", "-ec", words], cwd=folder, check=True)


class Backend:
    def __init__(self, folder):
        self.folder, self.data, self.state = folder, folder / "data", folder / "state"
        self.data.mkdir(parents=True), self.state.mkdir()

    def words(self):
        env = {"NEXUS_PROXY": "127.0.0.1", "NEXUS_LISTEN": f"127.0.0.1:{PORT}", "NEXUS_MUSIC_SERVER": "http://127.0.0.1:9",
               "NEXUS_PUBLIC_ORIGIN": ORIGIN, "NEXUS_LINKING": "on"}
        return ["--network", "host", "--user", str(os.getuid()), "-v", f"{self.data}:/data", "-v", f"{self.state}:/state",
                *(word for pair in env.items() for word in ("-e", "=".join(pair)))]

    def command(self, image, *words, right=True):
        ran = docker("run", "--rm", "--name", NAME + "-command", *self.words(), image, *words, check=False)
        assert (ran.returncode == 0) is right, ran.stdout + ran.stderr
        return (ran.stdout + ran.stderr).strip()

    def start(self, image):
        docker("rm", "-f", NAME, check=False)
        docker("run", "-d", "--name", NAME, *self.words(), image)
        end = time.monotonic() + 60
        while time.monotonic() < end:
            with contextlib.suppress(OSError):
                self.ask("hello")
                break
            running = docker("inspect", "--format", "{{.State.Running}}", NAME).stdout.strip() == "true"
            assert running, self.log()
            time.sleep(0.1)
        return self.log()

    def log(self):
        ran = docker("logs", NAME)
        return re.sub(r"\b[A-Z0-9]{6}-[A-Z0-9]{6}\b", "<code>", (ran.stdout + ran.stderr).strip())

    def stop(self):
        docker("stop", NAME)

    def ask(self, path, body=None, who=None, page=False):
        head = {"Host": HOST, "X-Nexus-Scheme": "https", "Content-Type": "application/json"}
        if page:
            head |= {"X-Nexus-Admin": "1", "Origin": ORIGIN}
        if who:
            head["Authorization"] = "Bearer " + who["session"]
        ask = urllib.request.Request(f"http://127.0.0.1:{PORT}/nexus/api/{path}", headers=head, data=None if body is None else json.dumps(body).encode())
        try:
            return 200, json.loads(urllib.request.urlopen(ask, timeout=20).read())
        except urllib.error.HTTPError as error:
            said = error.read()
            return error.code, json.loads(said) if said else None

    def right(self, *words, **more):
        status, said = self.ask(*words, **more)
        assert status == 200, (words[0], status, said)
        return said["done"]

    def sign_in(self, email, password, code=None, page=False, name="Porch"):
        given = {"code": {"code": code.replace("-", ""), "new_password": password}} if code else {"password": {"email": email, "password": password}}
        return self.ask("signin", {"credential": given, "device_secret": secrets.token_hex(32), "device_name": name, "device_kind": "pc",
                                   "app_version": "0.41.30", "speaks": [1, 1], "restore": None}, page=page)

    def signed(self, *words, **more):
        status, said = self.sign_in(*words, **more)
        assert status == 200, (status, said)
        return said["done"]["result"]

    def person(self, admin, who):
        """An account made by the admin, and signed in to on a device of its own."""
        email, name, password = PEOPLE[who]
        rid, head = secrets.randbits(62) + 1, self.head(admin)
        grant = self.right("admin/grant", {"head": head, "change": {"request_id": rid, "action": {"create_account": email}}, "password": WREN[2]}, admin, page=True)["grant"]
        made = json.dumps(self.right("admin/create-account", {"head": head, "request_id": rid, "change": {"email": email, "name": name}, "grant": grant}, admin, page=True))
        return self.signed(email, password, re.search(r'"issued": "([A-Z0-9-]+)"', made)[1])

    @staticmethod
    def head(who):
        return {"speaks": [1, 1], "restore": who["restore"]}

    def plays(self, who, number, count, first):
        """Plays as the app sends them: what the server said of each."""
        now = int(time.time() * 1000)
        sent = [{"id": secrets.token_hex(16), "at_ms": now - (count - n) * 1000, "sequence": first + n, "event": {
            "kind": "start", "song_id": secrets.token_hex(11), "title": f"Made-up title {first + n}", "artist": "Made-up artist", "album": "Made-up album",
            "from": {"kind": "queue"}, "began": "pressed_here", "sound": "streamed", "position_ms": 0}} for n in range(count)]
        return sent, self.send(who, number, sent)

    def send(self, who, number, sent):
        status, said = self.ask("events/send", {"head": self.head(who), "life": self.row("SELECT life FROM accounts WHERE number = ?", number), "events": sent}, who)
        if status != 200:
            return status, said
        return [answer["outcome"] for answer in said["done"]["result"]["answers"]]

    def delete_history(self, who, number, password):
        rid, revision = secrets.randbits(62) + 1, self.row("SELECT revision FROM accounts WHERE number = ?", number)
        grant = self.right("grant", {"head": self.head(who), "change": {"delete_listening_data": {"account": number, "target_revision": revision, "request_id": rid}},
                                     "password": password}, who)["result"]["grant"]
        return self.right("delete-listening-data", {"head": self.head(who), "request_id": rid, "change": {"account": number, "target_revision": revision}, "grant": grant}, who)

    def row(self, query, *given, file=None):
        with contextlib.closing(sqlite3.connect(f"file:{file or self.data / 'nexus.db'}?mode=ro", uri=True)) as data:
            found = data.execute(query, given).fetchone()
            return found[0] if found and len(found) == 1 else found

    def held(self):
        """What the data holds: its form, and how many plays of each account."""
        return self.row("PRAGMA user_version"), {name: self.row("SELECT count(*) FROM listening_events JOIN accounts ON accounts.number = account WHERE email = ?", email)
                                                 for name, (email, _, _) in {"wren": WREN, **PEOPLE}.items()}


def filled(folder, old):
    """A form 9 server with two people's plays, its nightly copy made of all of them."""
    home = Backend(folder)
    said = home.command(old, "set-up", WREN[0], WREN[1])
    home.start(old)
    admin = home.signed(WREN[0], WREN[2], re.search(r"\b[A-Z0-9]{6}-[A-Z0-9]{6}\b", said)[0], page=True, name="Desk")
    admin = home.signed(WREN[0], WREN[2], page=True, name="Desk")
    wren = home.signed(WREN[0], WREN[2])
    rook = home.person(admin, "rook")
    numbers = wren["person"]["id"], rook["person"]["id"]
    for who, number, count in ((wren, numbers[0], 40), (rook, numbers[1], 25)):
        took = home.plays(who, number, count, 1)[1]
        assert took == ["taken"] * count, took
    return home, admin, wren, rook, numbers


def by_hand(folder, old, new):
    print("\n== Going back by hand ==", flush=True)
    home, admin, wren, rook, (first, second) = filled(folder / "hand", old)
    say(f"the older server, form and plays: {home.held()}")
    home.stop()
    said = home.start(new)
    assert home.held() == (10, {"wren": 40, "rook": 25, "lark": 0}), home.held()
    say("updated. The newer server's log:\n" + said)
    # What is done on the newer server, all of it lost by going back.
    later, took = home.plays(wren, first, 3, 41)
    assert took == ["taken"] * 3, took
    lark = home.person(admin, "lark")
    assert home.plays(lark, lark["person"]["id"], 2, 1)[1] == ["taken"] * 2
    home.delete_history(rook, second, PEOPLE["rook"][2])
    newest = home.plays(rook, second, 1, 26)[1]
    say(f"on the newer server: Wren played 3 more; Lark's account was made, 2 plays; Rook deleted the listening history and played 1 ({newest}). Form and plays: {home.held()}")

    say("the steps:")
    shell(f"docker stop {NAME}", folder / "hand")
    shell("ls -l data data/copies", folder / "hand")
    shell("mkdir set-aside", folder / "hand")
    shell('for file in nexus.db nexus.db-wal nexus.db-shm; do if [ -e "data/$file" ]; then mv -v "data/$file" set-aside/; fi; done', folder / "hand")
    shell("cp -pv data/copies/before-form-10-9-*.db data/nexus.db", folder / "hand")
    shell("ls -l data", folder / "hand")
    said = home.start(old)
    say("the older server's log:\n" + said)
    say(f"form and plays: {home.held()}")
    assert home.held() == (9, {"wren": 40, "rook": 25, "lark": 0}), home.held()

    # What each device then sees.
    say(f"Wren's device, as it was signed in: {home.ask('devices', {'head': home.head(wren), 'after': None}, wren)}")
    status, said = home.sign_in(WREN[0], WREN[2])
    assert status == 200, (status, said)
    wren = said["done"]["result"]
    say(f"Wren signs in again: {status}; restore number {wren['restore']}")
    say(f"the 3 plays the newer server had taken, sent again by a device that still has them: {home.send(wren, first, later)}")
    say(f"a new play of Wren's: {home.plays(wren, first, 1, 50)[1]}")
    say(f"Lark (made on the newer server) signs in: {home.sign_in(PEOPLE['lark'][0], PEOPLE['lark'][2])}")
    status, said = home.sign_in(PEOPLE["rook"][0], PEOPLE["rook"][2])
    say(f"Rook signs in: {status}")
    rook = said["done"]["result"]
    say(f"Rook's data is held: {home.row('SELECT history_held, life FROM accounts WHERE number = ?', second)}; a new play of Rook's: {home.plays(rook, second, 1, 60)[1]}")
    say(f"Rook deletes the history again: {'receipt' in home.delete_history(rook, second, PEOPLE['rook'][2])}")
    say(f"and then a new play of Rook's: {home.plays(rook, second, 1, 61)[1]}")
    say(f"form and plays: {home.held()}")
    home.stop()

    said = home.start(new)
    say(f"updated again. Form and plays: {home.held()}. The log:\n{said}")
    assert home.held()[0] == 10 and home.held()[1]["wren"] == 44
    home.stop()


def offers_no_jams(hello):
    """(Every server says that it has accounts, at least: an answer without a list, or with an empty one, says nothing.)"""
    assert hello.get("has"), f"the server does not say what it has: {hello}"
    assert "jam" not in json.dumps(hello["has"]), hello


def put_back(folder, old, new):
    print("\n== The newer server's put-back, from the older one's nightly copy, Jams off ==", flush=True)
    home, _, wren, _, (first, _) = filled(folder / "put", old)
    # The nightly copy is looked for at the start and every ten minutes: one of all the plays.
    shutil.rmtree(home.data / "copies", ignore_errors=True)
    home.stop()
    home.start(old)
    end = time.monotonic() + 60
    while not (nightly := sorted((home.data / "copies").glob("nightly-*.db"))):
        assert time.monotonic() < end, "no nightly copy"
        time.sleep(0.2)
    home.stop()
    nightly = nightly[-1]
    with_plays = home.row("SELECT count(*) FROM listening_events", file=nightly)
    say(f"the nightly copy: {nightly.name}, form {home.row('PRAGMA user_version', file=nightly)}, {with_plays} plays")
    assert with_plays == 65
    home.start(new)
    later = home.plays(wren, first, 3, 41)[1]
    say(f"updated; 3 more plays {later}; form and plays: {home.held()}")
    say("the command while it serves: " + home.command(new, "put-back", f"/data/copies/{nightly.name}", right=False))
    home.stop()
    say("put-back with nothing after it:\n" + home.command(new, "put-back"))
    say("put-back:\n" + home.command(new, "put-back", f"/data/copies/{nightly.name}"))
    say("the server's log:\n" + home.start(new))
    say(f"form and plays: {home.held()}")
    assert home.held() == (10, {"wren": 40, "rook": 25, "lark": 0}), home.held()
    status, hello = home.ask("hello")
    offers_no_jams(hello)
    wren = home.signed(WREN[0], WREN[2])
    say(f"Wren signs in again, and a new play: {home.plays(wren, first, 1, 50)[1]}")
    home.stop()


def main():
    words = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    words.add_argument("--old", required=True)
    words.add_argument("--new", required=True)
    words.add_argument("--folder", type=Path, default=Path.home() / ".cache" / f"nexus-walk-back-{os.environ.get('NEXUS_SLICE', 'jam')}")
    asked = words.parse_args()
    shutil.rmtree(asked.folder, ignore_errors=True)
    asked.folder.mkdir(parents=True)
    try:
        by_hand(asked.folder, asked.old, asked.new)
        put_back(asked.folder, asked.old, asked.new)
        say("PASS")
        return 0
    finally:
        docker("rm", "-f", NAME, check=False)
        shutil.rmtree(asked.folder, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
