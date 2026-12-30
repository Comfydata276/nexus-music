"""Bring-up and tear-down of the stand-in servers: Aurral with the walk library, the Nexus
backend (from the image built from this repository's `server/`), its accounts, the front
proxy, the relay tap, the music gate and the Wine copy's pacer. Every one is a named container `nexus-<slice>-*` or a
user unit `nexus-<slice>-*`, so that it can be stopped by name; nothing is stopped by a
process id. Nothing here reaches anything off this machine.

Made from X15's `rig.sh`, `configure-nav.py` (Navidrome's, gone with 1.x) and `admin.py` (experiments/x15).

    python3 rig.py up|down|status
"""
import hashlib
import json
import re
import secrets
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

import aurral
import front
import library
from config import KIT, PEOPLE, SPEAKS, Run

NGINX_IMAGE = "nginx:alpine"
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))
UNITS = ("tap", "gate", "pacer", "deeds", "breaker", "outside")   # the last three: the deeds, backend and fresh sets' own
CONTAINERS = ("front", "backend")     # and the music server, aurral-<slice> (aurral.py)


class RigError(RuntimeError):
    pass


def sh(*args, check=True, **kw):
    return subprocess.run([str(a) for a in args], check=check, capture_output=True, text=True, **kw)


def running(name):
    out = sh("docker", "inspect", "--format", "{{.State.Running}}", name, check=False).stdout.strip()
    return out == "true"


def wait(what, test, seconds, step=0.5):
    """Asks `test` until it gives something true, or says what never became so."""
    end = time.monotonic() + seconds
    last = None
    while time.monotonic() < end:
        try:
            value = test()
            if value:
                return value
        except Exception as error:  # noqa: BLE001 - a readiness probe may fail any way
            last = error
        time.sleep(step)
    raise RigError(f"{what}: not ready after {seconds:.0f} s" + (f" ({last})" if last else ""))


def get(url, headers=None, timeout=5):
    with OPENER.open(urllib.request.Request(url, headers=headers or {}), timeout=timeout) as reply:
        return reply.read()


def post(url, body, headers=None, timeout=15):
    ask = urllib.request.Request(url, data=json.dumps(body).encode(),
                                 headers={"Content-Type": "application/json", **(headers or {})})
    try:
        with OPENER.open(ask, timeout=timeout) as reply:
            return json.loads(reply.read() or b"{}")
    except urllib.error.HTTPError as error:
        raise RigError(f"{url.rsplit('/', 1)[-1]}: HTTP {error.code} {error.read()[:200]!r}") from None


# ---- the server image --------------------------------------------------------------------
def server_image(run: Run):
    """The backend image: as given, or the one built from this commit's `server/` and `core/`."""
    if run.server_image:
        image = run.server_image
    else:
        head = sh("git", "-C", KIT, "rev-parse", "--short=7", "HEAD").stdout.strip()
        image = f"nexus-music-server:build-{head}"
    if sh("docker", "image", "inspect", image, check=False).returncode:
        raise RigError(f"no backend image {image}. Build it (one build at a time on this machine):\n"
                       f"  NEXUS_SLICE={run.slice} ~/.cache/nexus-music-android/bin/build-turn "
                       f"docker build -f server/Dockerfile -t {image} .\n"
                       "or name an existing one with --server-image")
    return image


# ---- up ------------------------------------------------------------------------------------
def backend_env(run):
    return ["-e", "NEXUS_DATA=/data", "-e", "NEXUS_STATE=/state", "-e", "NEXUS_PROXY=127.0.0.1",
            "-e", f"NEXUS_LISTEN=127.0.0.1:{run.backend}", "-e", f"NEXUS_MUSIC_SERVER=http://127.0.0.1:{run.gate}",
            "-e", f"NEXUS_PUBLIC_ORIGIN={run.nexus_origin}", *(["-e", "NEXUS_JAMS=on"] if run.jams else []),
            *(["-e", f"NEXUS_COMPARISONS={run.comparisons}"] if run.comparisons else []),
            "-e", "NEXUS_LINKING=on"]


def start_backend(run: Run, image=None):
    """The backend container on its data, as at bring-up; also after a check stopped it."""
    sh("docker", "run", "-d", "--rm", "--memory", "512m", "--name", run.name("backend"), "--network", "host",
       "--tmpfs", "/tmp:rw,noexec,nosuid,size=64m", "-v", f"{run.name('data')}:/data",
       "-v", f"{run.name('store')}:/state", "--user", "65532:65532", *backend_env(run),
       "-e", "NEXUS_LIVE_LINES=64", image or server_image(run))
    wait("Nexus backend", lambda: get(f"http://127.0.0.1:{run.backend}/nexus/api/hello", HEADERS), 40)


def stop_backend(run: Run):
    """The backend container stopped (and so removed): the front answers 502 for it."""
    subprocess.run(["docker", "stop", "-t", "5", run.name("backend")], capture_output=True)
    subprocess.run(["docker", "rm", "-f", run.name("backend")], capture_output=True)
    wait("the backend gone", lambda: subprocess.run(["docker", "inspect", run.name("backend")],
                                                     capture_output=True).returncode != 0 or None, 20)


def set_recap_notice(run: Run, email, version=0):
    """The account's accepted recap notice set to `version` (0: not accepted) in the stand-in
    backend's own data, as an admin would: the backend stopped meanwhile, then started again."""
    edit_account(run, "UPDATE accounts SET recap_notice_version = ? WHERE email = ?", (version, email))


def reset_recap_choice(run: Run, email):
    """A2: the account back to never told (no OK, no Switch off, no Accept), as on a fresh
    server, in the stand-in backend's own data, as `set_recap_notice` does."""
    edit_account(run, "UPDATE accounts SET recap_told_ms = NULL, recap_off_ms = NULL, recap_notice_version = 0, "
                      "recap_notice_accepted_ms = NULL WHERE email = ?", (email,))


def edit_account(run: Run, statement, params):
    """One change to the stand-in backend's own data, as an admin would: the backend stopped
    meanwhile, then started again."""
    import sqlite3
    import tempfile
    stop_backend(run)
    vol = run.name("data")
    with tempfile.TemporaryDirectory() as folder:
        tar = subprocess.run(["docker", "run", "--rm", "-v", f"{vol}:/data", "alpine:3.20", "tar", "-C", "/data", "-cf",
                              "-", "."], capture_output=True, check=True).stdout
        subprocess.run(["tar", "-C", folder, "-xf", "-"], input=tar, check=True)
        db = next(Path(folder).rglob("nexus.db"))
        c = sqlite3.connect(db)
        c.execute(statement, params)
        c.commit()
        # (WAL: the change folded into the file itself, which alone is put back.)
        c.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        c.close()
        rel = db.relative_to(folder)
        subprocess.run(["docker", "run", "--rm", "-i", "-v", f"{vol}:/data", "alpine:3.20", "sh", "-c",
                        f"cat > /data/{rel} && rm -f /data/{rel}-wal /data/{rel}-shm && chown 65532:65532 /data/{rel}"],
                       input=db.read_bytes(), check=True)
    start_backend(run)


def front_status(run: Run, path="/nexus/api/hello"):
    """The status line and first bytes the front gives for `path`: what the app is answered."""
    import socket
    import ssl
    context = ssl.create_default_context(cafile=str(run.tls / "front.pem"))
    with socket.create_connection(("127.0.0.1", run.nexus_front), timeout=10) as raw:
        with context.wrap_socket(raw, server_hostname="nexus.example.org") as tls:
            tls.sendall(f"GET {path} HTTP/1.1\r\nHost: nexus.example.org\r\nConnection: close\r\n\r\n".encode())
            answer = b""
            while len(answer) < 400 and (part := tls.recv(400)):
                answer += part
    head, _, body = answer.partition(b"\r\n\r\n")
    return head.split(b"\r\n")[0].decode(errors="replace"), body[:60]


def up(run: Run, say=print, breaker=False):
    for folder in (run.state, run.controls, run.evidence, run.homes, run.cache):
        folder.mkdir(parents=True, exist_ok=True)
    image = server_image(run)
    pem = front.certificate(run)
    music = library.make(run.library)
    (run.state / "front.conf").write_text(front.config(run, breaker=breaker))
    say(f"servers: backend image {image}, library {sum(1 for _ in library.songs())} songs")

    # Aurral, which scans the walk library once; then the two people's music users.
    aurral.start(run, music)
    aurral.add_user(run, *PEOPLE["wren"]["music"])
    count = wait("Aurral's scan of the walk library", lambda: scanned(run), 90)

    # The backend's two folders, new for every run.
    for volume in ("data", "store"):
        sh("docker", "volume", "create", run.name(volume))
    sh("docker", "run", "--rm", "--name", run.name("init"), "--memory", "64m",
       "-v", f"{run.name('data')}:/data", "-v", f"{run.name('store')}:/state", "alpine:3.20",
       "sh", "-c", "chown 65532:65532 /data /state && chmod 700 /data /state")
    env = backend_env(run)
    setup = sh("docker", "run", "--rm", "--name", run.name("setup"), "--memory", "256m", "--network", "none",
               "-v", f"{run.name('data')}:/data", "-v", f"{run.name('store')}:/state", "--user", "65532:65532",
               *env, image, "set-up", PEOPLE["wren"]["email"], PEOPLE["wren"]["name"]).stdout
    start_backend(run, image)

    # The stand-ins on the music and live paths, then the front.
    units = [("gate", "gate.py", (run.state, run.gate, aurral.address(run))),
             ("pacer", "pacer.py", (run.state, PACER, run.nexus_front, run.music_front)),
             ("tap", "tap.py", (run.state, run.tap, run.backend))]
    if breaker:
        units.append(("breaker", "breaker.py", (run.state, run.breaker, run.backend, run.tap)))
    for unit, script, args in units:
        start_unit(run, unit, KIT / "standins" / script, *args)
    sh("docker", "run", "-d", "--rm", "--memory", "128m", "--name", run.name("front"), "--network", "host",
       "--user", uid(), "-v", f"{run.tls}:/tls:ro", "-v", f"{run.state}:/state",
       NGINX_IMAGE, "nginx", "-g", "daemon off;", "-c", "/state/front.conf")
    wait("front proxy", lambda: tls_answers(run, run.nexus_front), 20)

    # Accounts: the backend's admin, its music server and Aurral's admin sign-in, and Wren's music login.
    accounts(run, setup)
    (run.state / "ready.json").write_text(json.dumps({"songs": count, "image": image}))
    say(f"servers: up, {count} songs scanned, accounts made")
    return count


PACER = "127.0.0.6"   # where the Wine copy finds both names (windows.py)
HEADERS = {"X-Nexus-Peer": "127.0.0.1", "X-Nexus-Scheme": "https"}


def tls_answers(run, port):
    import socket
    import ssl
    context = ssl.create_default_context(cafile=str(run.tls / "front.pem"))
    with socket.create_connection(("127.0.0.1", port), timeout=3) as raw:
        with context.wrap_socket(raw, server_hostname="nexus.example.org"):
            return True


def subsonic(run, method, **params):
    """One call as Wren."""
    user, password = PEOPLE["wren"]["music"]
    salt = secrets.token_hex(8)            # (a password sent plainly is refused: Aurral's code 40)
    return subsonic_as(run, dict(u=user, t=hashlib.md5((password + salt).encode()).hexdigest(), s=salt), method, **params)


def subsonic_as(run, login, method, **params):
    from urllib.parse import urlencode
    query = urlencode(dict(**login, v="1.16.1", c="walk", f="json", **params), doseq=True)
    answer = json.loads(get(f"http://{aurral.address(run)}/rest/{method}?{query}"))["subsonic-response"]
    if answer.get("status") != "ok":
        raise RigError(f"{method}: {answer.get('error')}")
    return answer


def scanned(run):
    status = subsonic(run, "getScanStatus")["scanStatus"]
    want = sum(1 for _ in library.songs())
    return not status.get("scanning") and status.get("count") == want and want


def song_ids(run):
    """Title -> Aurral id, for every song of the walk library."""
    found = subsonic(run, "search3", query="", songCount=500, albumCount=0, artistCount=0)
    return {song["title"]: song["id"] for song in found["searchResult3"].get("song", [])}


# The car set's lists on the server (checks/car.py): Liked songs, and a playlist in an order of
# its own (not by title, not by album), so that an order chosen in the car shows.
CAR_LIKED = ["Hour Two", "Copper Four", "Glass Lantern"]
CAR_PLAYLIST = ("Night Drive", ["Copper Three", "Hour Two", "Glass Meadow", "Copper One", "Hour Four"])


def car_library(run):
    """Stars CAR_LIKED and makes the playlist, as Wren (the music login both apps use); returns
    the playlist's id and the albums' ids by name."""
    ids = song_ids(run)
    for title in CAR_LIKED:
        subsonic(run, "star", id=ids[title])
    name, titles = CAR_PLAYLIST
    subsonic(run, "createPlaylist", name=name, songId=[ids[t] for t in titles])
    found = subsonic(run, "getPlaylists")["playlists"].get("playlist", [])
    playlist = next(p["id"] for p in found if p["name"] == name)
    albums = subsonic(run, "getAlbumList2", type="alphabeticalByName", size=50)["albumList2"].get("album", [])
    return {"playlist": playlist, "albums": {a["name"]: a["id"] for a in albums}}


def accounts(run, setup_output):
    """The admin from the set-up code, the music server, and Wren's music login."""
    base = f"http://127.0.0.1:{run.backend}/nexus/api/"
    page = {**HEADERS, "X-Nexus-Admin": "1", "Origin": run.nexus_origin}
    wren = PEOPLE["wren"]
    code = re.search(r"\b[A-Z0-9]{6}-[A-Z0-9]{6}\b", setup_output)
    if not code:
        raise RigError(f"the backend's set-up printed no code: {setup_output[:300]!r}")
    # `set-up <email> <name>` made the first admin with a one-time code: the first sign-in
    # with it chooses the password.
    post(base + "signin", {"credential": {"code": {"code": code[0].replace("-", ""), "new_password": wren["password"]}},
                           "device_secret": secrets.token_hex(32), "device_name": "Walk kit",
                           "device_kind": "pc", "app_version": "1.0.0", "speaks": SPEAKS, "restore": None}, page)
    owner, *session = on_backend(run)
    admin_change(run, session, "set-music-server", {"set_music_server": run.music_origin}, {"public": run.music_origin})
    keep_music_admin(run, session)
    number, (user, password) = owner["person"]["id"], wren["music"]
    admin_change(run, session, "set-music-login", {"set_music_login": number},
                 {"account": number, "name": user, "password": password})


def music_change(run, session, what):
    """One change to what Nexus does at Aurral (1.x's `change-music-admin`): `save`, `add`, `create`…"""
    return admin_change(run, session, "change-music-admin", {"music": what}, what)


def keep_music_admin(run, session):
    """Aurral's admin sign-in given to the Nexus server, as its page does: with it the server makes people's
    Aurral users and asks for music."""
    name, password = aurral.ADMIN
    said = music_change(run, session, {"save": {"name": name, "password": password}})
    if '"music": null' not in json.dumps(said):
        raise RigError(f"the Nexus server did not take Aurral's admin sign-in: {said}")


def another_account(run, who):
    """Somebody else of PEOPLE on this server, with a music login of their own: as the admin's page makes one."""
    person = PEOPLE[who]
    user, password = person["music"]
    aurral.add_user(run, user, password)
    _, *session = on_backend(run)
    made = admin_change(run, session, "create-account", {"create_account": person["email"]}, {"email": person["email"], "name": person["name"]})
    number = first_sign_in(run, made, person)["person"]["id"]
    admin_change(run, session, "set-music-login", {"set_music_login": number}, {"account": number, "name": user, "password": password})


CODE = r"\b[A-Z0-9]{6}-?[A-Z0-9]{6}\b"


def without_code(made):
    return re.sub(CODE, "(a code)", json.dumps(made))


def first_sign_in(run, made, person):
    """A new person's first sign-in, with the one-time code in the admin's answer `made`: they choose their password."""
    code = re.search(CODE, json.dumps(made))
    if not code:
        raise RigError("the new account came with no code")
    return post(f"http://127.0.0.1:{run.backend}/nexus/api/signin",
                 {"credential": {"code": {"code": code[0].replace("-", ""), "new_password": person["password"]}},
                  "device_secret": secrets.token_hex(32), "device_name": "Walk kit", "device_kind": "pc", "app_version": "1.0.0",
                  "speaks": SPEAKS, "restore": None}, HEADERS)["done"]["result"]


def on_backend(run, name="Walk kit", kind="pc", admin=True):
    """Wren signed in on the backend directly, as the admin's page (or another device): result, head, headers."""
    page = {**HEADERS, **({"X-Nexus-Admin": "1", "Origin": run.nexus_origin} if admin else {})}
    wren = PEOPLE["wren"]
    done = post(f"http://127.0.0.1:{run.backend}/nexus/api/signin",
                {"credential": {"password": {"email": wren["email"], "password": wren["password"]}},
                 "device_secret": secrets.token_hex(32), "device_name": name, "device_kind": kind,
                 "app_version": "1.0.0", "speaks": SPEAKS, "restore": None}, page)["done"]["result"]
    return done, {"speaks": SPEAKS, "restore": done["restore"]}, {**page, "Authorization": "Bearer " + done["session"]}


def admin_change(run, session, path, action, change):
    """One admin change, with the grant for it, in an admin session from on_backend."""
    (head, signed), base, rid = session, f"http://127.0.0.1:{run.backend}/nexus/api/admin/", secrets.randbits(62) + 1
    grant = post(base + "grant", {"head": head, "change": {"request_id": rid, "action": action},
                                  "password": PEOPLE["wren"]["password"]}, signed)["done"]["grant"]
    return post(base + path, {"head": head, "request_id": rid, "change": change, "grant": grant}, signed)


def start_unit(run, unit, script, *args):
    name = run.name(unit)
    sh("systemctl", "--user", "reset-failed", f"{name}.service", check=False)
    sh("systemd-run", "--user", "--unit", name, "--collect", "-q",
       f"--property=StandardOutput=append:{run.evidence / (unit + '.out')}",
       f"--property=StandardError=append:{run.evidence / (unit + '.out')}",
       sys.executable, "-I", script, *args)


def stop_unit(run, unit):
    sh("systemctl", "--user", "stop", f"{run.name(unit)}.service", check=False)


def unit_active(run, unit):
    return sh("systemctl", "--user", "is-active", f"{run.name(unit)}.service", check=False).stdout.strip() == "active"


def uid():
    import os
    return f"{os.getuid()}:{os.getgid()}"


# ---- down ----------------------------------------------------------------------------------
def down(run: Run, say=print):
    """Stops every server of this run by name and removes the backend's folders. Safe to call
    twice, and after a bring-up that stopped half-way."""
    for unit in UNITS:
        stop_unit(run, unit)
    names = [run.name(c) for c in CONTAINERS + ("setup", "init")]
    sh("docker", "rm", "-f", *names, check=False)
    sh("docker", "volume", "rm", "-f", run.name("data"), run.name("store"), check=False)
    aurral.stop(run)
    home = run.state / "aurral"
    if home.exists():
        shutil.rmtree(home, ignore_errors=True)
    say("servers: down")


def status(run: Run):
    return {"music": running(run.music_name), **{c: running(run.name(c)) for c in CONTAINERS}, **{u: unit_active(run, u) for u in UNITS}}


if __name__ == "__main__":
    which = sys.argv[1] if len(sys.argv) > 1 else "status"
    r = Run()
    if len(sys.argv) > 2:
        r.server_image = sys.argv[2]
    {"up": up, "down": down}.get(which, lambda run: print(status(run)))(r)
