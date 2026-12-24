"""The M1 set's servers without an app: brought up, asked what the apps will ask, and taken down. For trying a new
server image (or this kit) before there is an app to walk.

    python3 m1_servers.py <server image>

It signs in and calls through the front, as an app does; prints a line per check; exit 0 if all passed."""
import http.client
import json
import socket
import ssl
import sys
import time
from hashlib import md5
from urllib.parse import urlencode

import library
import rig
from checks import m1
from config import MUSIC_HOST, NEXUS_HOST, PEOPLE, SPEAKS, Run
from walk import Fail, NotRun, Walk


def through_the_front(run, host, port, path, body=None, headers=None):
    """(status, headers, bytes) of one call at the public name, over TLS, as an app makes it."""
    context = ssl.create_default_context(cafile=str(run.tls / "front.pem"))
    line = http.client.HTTPSConnection(host, port, context=context, timeout=60)
    line.sock = context.wrap_socket(socket.create_connection(("127.0.0.1", port), 60), server_hostname=host)
    line.request("GET" if body is None else "POST", path, None if body is None else json.dumps(body),
                 {"Content-Type": "application/json", "Connection": "close", **(headers or {})})
    answer = line.getresponse()
    return answer.status, answer.headers, answer.read()


def checks(w):
    run, got = w.run, {}

    def login():
        """As an app signs in: at the Nexus server's name with an email and a password; then the music login it hands out."""
        wren = PEOPLE["wren"]
        status, _, body = through_the_front(run, NEXUS_HOST, run.nexus_front, "/nexus/api/signin", {
            "credential": {"password": {"email": wren["email"], "password": wren["password"]}}, "device_secret": "ab" * 32,
            "device_name": "Servers' check", "device_kind": "pc", "app_version": "1.0.0", "speaks": SPEAKS, "restore": None})
        if status != 200:
            raise Fail(f"signing in through the front: HTTP {status}")
        done = json.loads(body)["done"]["result"]
        status, _, body = through_the_front(run, NEXUS_HOST, run.nexus_front, "/nexus/api/music-login",
                                            {"head": {"speaks": SPEAKS, "restore": done["restore"]}}, {"Authorization": "Bearer " + done["session"]})
        got["login"] = m1.found(json.loads(body), "salt")
        if status != 200 or not got["login"]:
            raise Fail(f"the music login: HTTP {status}")
        if got["login"]["address"] != run.music_origin:
            raise Fail(f"the music address it hands out is {got['login']['address']}")
        return "signed in at the public name; a music login and its address came with it"

    def ask(method, **params):
        login = got.get("login")
        if not login:
            raise NotRun("no music login")
        query = urlencode(dict(u=login["name"], t=login["token"], s=login["salt"], v="1.16.1", c="walk", f="json", **params), doseq=True)
        return through_the_front(run, MUSIC_HOST, run.music_front, f"/rest/{method}?{query}")

    def covers():
        for album in json.loads(ask("getAlbumList2", type="alphabeticalByName", size=50)[2])["subsonic-response"]["albumList2"]["album"]:
            status, headers, body = ask("getCoverArt", id=album["coverArt"], size=300)
            if status != 200 or not headers["Content-Type"].startswith("image/") or len(body) < 100:
                raise Fail(f"{album['name']}'s cover: HTTP {status}, {headers['Content-Type']}, {len(body)} bytes")
        return "each album has a cover"

    def sounds(title, converted):
        def check():
            how = dict(format="mp3", maxBitRate=m1.KBPS) if converted else dict(format="raw")
            status, headers, body = ask("stream", id=w.song_ids[title], **how)
            if status != 200 or not headers["Content-Type"].startswith("audio/"):
                raise Fail(f"{title}: HTTP {status}, {headers['Content-Type']}")
            song = library.by_title(title)
            file = (run.library / "music" / song["path"]).read_bytes()
            if not converted and md5(body).digest() != md5(file).digest():
                raise Fail(f"{title} as it is: not the file's own bytes ({len(body)} of {len(file)})")
            rate = len(body) * 8 / 1000 / song["seconds"]
            if converted and not (headers["Content-Type"] == "audio/mpeg" and .8 * m1.KBPS < rate < 1.2 * m1.KBPS):
                raise Fail(f"{title} converted: {headers['Content-Type']}, {rate:.0f} kbps for the song's length")
            return m1.streamed(w, "phone", title, converted) + f", {len(body)} bytes" + ("" if not converted else f" ({rate:.0f} kbps)")
        return check

    return [*m1.server_checks(w), ("A2", "Server: sign-in and music login through the front", ["servers"], login),
            ("A3", "Aurral: covers through the front", ["servers"], covers),
            ("A4", "Aurral: a song as it is", ["servers"], sounds(m1.PLAIN[1], False)),
            ("A5", "Aurral: a song converted", ["servers"], sounds(m1.CONVERTED[1], True))]


def main(image):
    run = Run(server_image=image)
    out = run.root / "runs" / (time.strftime("%Y%m%d-%H%M%S") + "-servers")
    out.mkdir(parents=True)
    run.run_dir = out
    w = Walk(out=out, run=run)
    w.wine_in, w.began = False, time.time()
    rig.down(run, say=lambda *_: None)
    try:
        if w.gate("servers", lambda: rig.up(run) and None):
            w.song_ids = rig.song_ids(run)
            if not w.gate("m1-playlist", lambda: m1.prepare(w)):
                print("servers: " + w.gates["m1-playlist"])
        else:
            print("servers: not up: " + w.gates["servers"])
        for id, name, needs, body in checks(w):
            result = w.check(id, name, needs, body)
            print(f"  {id:4} {result.status:7} {name}: {result.seen}", flush=True)
    finally:
        rig.down(run)
    return 0 if w.gates.get("m1-playlist", "") is None and all(result.status == "PASS" for result in w.results) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
