"""The phone's fresh start: 1.x installed over a signed-in 0.9.x that has songs, a queue, an unsent play and a download
waiting. Nothing of 0.x's is read, changed or deleted; what the first start says; and, on a test build, going back.

The rows have the numbers of the twelve steps in the reader's paper (O11, 24 Dec) but are walked in the order a phone
would meet them: F1, F8 (a headset's Play before the app was ever opened), F2, F4, F7, F12, F9, F3, F5, F6, F10, F11.
Each goes on from the one before it.

What decides: every file in the app's folders with its size, time and hash (`listing`); what each of the two sets of
servers was asked (the 0.x ones are the kit's as it was then, `old_servers.py`); Android's player and crash record."""
import json
import re
import subprocess
import time
from types import SimpleNamespace

import rig
from checks import m1
from checks.recap import backend_data
from config import PEOPLE
from walk import Fail, NotRun, Record, until

APP = "org.medianexus.music"
DATA = f"/data/user/0/{APP}"
JOB = 4201                                       # 0.9.x's and 1.x's download job (downloads/Keeper.kt)
SONGS, WAITING, WAITING_SONGS = ("Glasswork", ["Glass Harbour", "Glass Lantern", "Glass Meadow"]), "Copper Rooms", 5
OLD_WORDS = "juniper sta"                        # typed in 0.9.x only
SIGN_IN = "Sign in to Nexus Music"
FRESH = "This version starts fresh."
TOO_OLD = "Your Nexus server is too old for this copy of Nexus Music."
PICTURE = "https://coverartarchive.org/release-group/00000000-0000-4000-8000-000000000001/front"
YELLOW = (230, 200, 30)                          # that picture: none of library.COVERS
WEB = "203.0.113.9"                              # an address nobody has (RFC 5737), which the app takes for a public one
# Written by Android's own profile library at an update, in both series: nobody's data.
ANDROIDS = {"files/profileInstalled", "files/profileinstaller_profileWrittenFor_lastUpdateTime.dat"}
ANDROIDS_FOLDER = "cache/oat_primary/"          # the picture of the app's started memory that Android's runtime keeps


# ---- the app's folders --------------------------------------------------------------------
def listing(ph):
    """Every file and folder the app has: {path: (size, time, hash)}, a folder's name ending in "/"."""
    text = ph.sh(f"cd {DATA} && find . -type d | sed 's/$/\\//' ; echo ==; find . -type f -exec stat -c '%s %Y %n' {{}} +; echo ==; "
                 "find . -type f -exec sha256sum {} +", timeout=180)
    return read_listing(text)


def read_listing(text):
    folders, sizes, hashes = text.split("==\n")
    said = {line[2:]: "folder" for line in folders.splitlines() if line.startswith("./") and line != ".//"}
    size = {name[2:]: (int(n), int(at)) for n, at, name in (line.split(" ", 2) for line in sizes.splitlines() if line.strip())}
    digest = {name.strip()[2:]: value for value, name in (line.split(" ", 1) for line in hashes.splitlines() if line.strip())}
    return {**said, **{name: (*size[name], digest.get(name, "?")) for name in size}}


def new_series(path):
    """1.x's own places, a debug build's switches, and compiled code: none of them 0.x's."""
    return path.startswith(("files/v1/", "cache/v1/", "no_backup/v1/", "databases/v1.db", "files/debug-", "code_cache/", "lib/"))


def changed(before, after):
    """(what differs outside 1.x's places, what only Android's own library wrote), as words."""
    mine, androids = [], []
    for path in sorted({*before, *after}):
        if new_series(path) or before.get(path) == after.get(path):
            continue
        was, now = before.get(path), after.get(path)
        said = (f"{path} is gone" if now is None else f"{path} is new" if was is None else
                f"{path} {'changed' if was[2] != now[2] else 'has another time'} ({was[0]} to {now[0]} bytes)")
        (androids if path in ANDROIDS or path.startswith(ANDROIDS_FOLDER) else mine).append(said)
    return mine, androids


def compared(w, when):
    """The app's folders as 0.9.x left them, or a Fail that names what is not."""
    after = listing(w.phone)
    (w.out / "evidence" / f"files-{when}.json").write_text(json.dumps(after, indent=0, sort_keys=True))
    mine, androids = changed(w.old_files, after)
    if mine:
        cache = all(line.startswith("cache/") and line.endswith("is gone") for line in mine)
        raise Fail(f"{len(mine)} of 0.9.x's files or folders are not as they were: " + "; ".join(mine[:6])
                   + (f" (only cache files are gone: Android may clear those when short of room; free now: {room(w.phone)})" if cache else ""))
    files = sum(value != "folder" for value in w.old_files.values())
    return f"all {files} files of 0.9.x are as they were (size, time, hash)" + \
        (f"; Android itself wrote {len(androids)} of its own" if androids else "")


def room(ph):
    return ph.sh("df -h /data | tail -1").split()[3:4]


def songs_in(ph, folder):
    """The downloaded songs' files under a folder: whole songs only (the smallest here is 700 KB)."""
    return ph.sh(f"find {DATA}/{folder} -type f -size +500k 2>/dev/null").split()


# ---- installing, stopping, what Android holds ---------------------------------------------
def install_over(ph, apk, *more):
    """The APK over what is there, its data kept. Android's own words if it refuses, "" if it took it."""
    with open(apk, "rb") as file:
        subprocess.run(["docker", "exec", "-i", ph.container, "sh", "-c", "cat > /tmp/over.apk"], stdin=file, check=True)
    said = subprocess.run(["docker", "exec", ph.container, "adb", "-s", f"emulator-{ph.port}", "install", "-r", *more, "/tmp/over.apk"],
                          capture_output=True, text=True, timeout=180)
    ph.note(f"install {apk.name} over what is there {' '.join(more)}")
    words = said.stdout + said.stderr
    return "" if "Success" in words else " ".join(words.split())[-200:]


def number(ph):
    found = re.search(r"versionCode=(\d+)", ph.sh(f"dumpsys package {APP}"))
    return int(found[1]) if found else None


def leave(ph):
    """The app left as a person leaves it, then ended without its waiting job (`force-stop` would end that too)."""
    ph.sh("input keyevent KEYCODE_HOME")
    time.sleep(2)
    ph.sh(f"am stop-app {APP}")
    if not until(lambda: not ph.sh(f"pidof {APP}").strip(), 15, 1):
        raise NotRun("the app did not end (am stop-app)")


def job(ph):
    return ph.sh(f"cmd jobscheduler get-job-state {APP} {JOB}").strip().replace("\n", " ") or "no answer"


def crashes(ph):
    return ph.sh("logcat -b crash -d").count(f"Process: {APP}")


def notices(ph):
    """The titles of the app's notifications."""
    text = ph.sh("dumpsys notification --noredact")
    return re.findall(rf"pkg={re.escape(APP)}.*?android\.title=\w+ \((.*?)\)", text, re.S)


def wifi(ph, on):
    ph.sh(f"svc wifi {'enable' if on else 'disable'}")
    if on:
        # (By name: Android goes back by itself to no network it once found without internet, as this one is.)
        time.sleep(3)
        ph.sh("cmd wifi connect-network AndroidWifi open")
    if not until(lambda: ("Wifi is connected" in ph.sh("cmd wifi status")) == on, 45, 2):
        raise NotRun(f"the phone's Wi-Fi did not go {'on' if on else 'off'}: " + ph.sh("cmd wifi status")[:120])


def reach_old(w, on):
    """The 0.x Nexus server's port passed back to this machine, or not: a server that cannot be reached. (Its music
    server stays there.)"""
    port = w.old.nexus_front
    if on:
        w.phone.adb("reverse", f"tcp:{port}", f"tcp:{port}")
    else:
        w.phone.adb("reverse", "--remove", f"tcp:{port}")


def held_play(w):
    """How many starts of the play held in F1 the 0.x server has: by its time, as the phone said it."""
    begun, ended = w.held
    return backend_data(SimpleNamespace(run=w.old), "SELECT count(*) FROM listening_events WHERE is_start = 1 AND at_ms BETWEEN ? AND ?",
                        int(begun * 1000), int(ended * 1000))[0][0]


def library_there(ph, folder):
    """A whole copy of the library under a cache folder, its fetching over."""
    copy = ph.sh(f"find {DATA}/{folder} -path '*/library/copy.bin' {'' if folder.endswith('v1') else '-not -path */v1/*'} 2>/dev/null").split()
    return bool(copy) and not ph.sh(f"ls {copy[0].rsplit('/', 1)[0]}/fetching 2>/dev/null").strip()


def web_ready(w):
    """The phone sends what is meant for the picture sites on the web to the kit's stand-in, and nowhere else."""
    run, ph, emulator = w.run, w.phone, w.phone.container
    pem, key = run.state / "outside.pem", run.state / "outside.key"
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "30", "-keyout", str(key), "-out", str(pem),
                    "-subj", "/CN=coverartarchive.org", "-addext", "subjectAltName=DNS:coverartarchive.org,DNS:archive.org",
                    "-addext", "basicConstraints=critical,CA:TRUE"], check=True, capture_output=True)
    rig.start_unit(run, "outside", rig.KIT / "standins" / "outside.py", run.state, run.outside, pem, key, ",".join(map(str, YELLOW)))
    name = subprocess.run(["openssl", "x509", "-noout", "-subject_hash_old", "-in", str(pem)], capture_output=True, text=True, check=True).stdout.strip()
    there = f"/data/misc/user/0/cacerts-added/{name}.0"
    subprocess.run(["docker", "exec", "-i", emulator, "adb", "-s", f"emulator-{ph.port}", "shell",
                    f"cat > {there} && chmod 644 {there} && restorecon {there}"], input=pem.read_bytes(), check=True, capture_output=True)
    ph.adb("reverse", f"tcp:{run.outside}", f"tcp:{run.outside}")
    ph.sh(f"""set -e
        hosts=/data/local/tmp/walk-hosts
        grep -q coverartarchive.org $hosts || printf '\\n{WEB} coverartarchive.org archive.org\\n' >> $hosts
        grep -q coverartarchive.org /system/etc/hosts
        iptables -C WALK_ONLY -d 127.0.0.1 -j RETURN 2>/dev/null || iptables -I WALK_ONLY 1 -d 127.0.0.1 -j RETURN
        iptables -t nat -C OUTPUT -d {WEB} -p tcp --dport 443 -j REDIRECT --to-ports {run.outside} 2>/dev/null ||
            iptables -t nat -A OUTPUT -d {WEB} -p tcp --dport 443 -j REDIRECT --to-ports {run.outside}""", check=True)


def asked_outside(w, since=0):
    try:
        rows = [json.loads(line) for line in (w.run.evidence / "outside.jsonl").read_text().splitlines()]
    except OSError:
        return []
    return [row for row in rows if row["at"] >= since]


SECRETS = {"authorization", "cookie", "x-api-key", "proxy-authorization"}


def gives_away(row, words=()):
    """What of a sign-in a request to the web carried, or ""."""
    query = {part.split("=", 1)[0] for part in row["path"].partition("?")[2].split("&") if part}
    found = sorted(SECRETS & {name.lower() for name in row["headers"]}) + sorted(query & {"u", "t", "s", "p", "apiKey"})
    whole = json.dumps(row).lower()
    return ", ".join(found + [word for word in words if word.lower() in whole])


# ---- the rows ------------------------------------------------------------------------------
def fresh_checks(w):
    ph, run, old, wren = w.phone, w.run, w.old, PEOPLE["wren"]
    new_apk, old_apk = w.args.apk, w.args.old_apk
    w.offline = False

    def before():
        ph.install(old_apk)
        w.old_number = number(ph)
        wifi(ph, False)
        ph.sign_in(old.origin, wren["email"], wren["password"])
        ph.clear_notices()
        if not until(lambda: library_there(ph, "cache"), 90, 2):
            raise NotRun("0.9.x has no whole copy of its library after 90 s")
        # A song's number as a car knows it.
        from car import Car
        w.car = Car(ph, w.probe)
        w.car.install()
        trip = w.car.run(["find:Glass Harbour"])
        w.old_id = next((row["id"] for _, _, found in trip.found for row in found or [] if row.get("title") == "Glass Harbour" and row.get("id")), None)
        if w.old_id is None:
            raise NotRun("the stand-in car got no number for Glass Harbour from 0.9.x " + trip.failed)
        # Three songs on the phone; then an album that waits for Wi-Fi.
        ph.set_wifi_only(False)
        ph.download_album(SONGS[0])
        if not until(lambda: len(songs_in(ph, "files/accounts")) >= len(SONGS[1]), 90, 3):
            raise NotRun(f"{SONGS[0]} did not download in 0.9.x within 90 s")
        ph.set_wifi_only(True)
        ph.download_album(WAITING)
        w.old_job = until(lambda: "waiting" in (said := job(ph)) and said, 20, 2)
        if not w.old_job:
            raise NotRun(f"no download job is waiting for Wi-Fi in Android ({job(ph)}); on screen: {ph.labels()[:10]}")
        # A play the 0.x server never hears of: it cannot be reached meanwhile.
        reach_old(w, False)
        begun = time.time()
        ph.open_album(SONGS[0])
        ph.tap("Play " + SONGS[0])
        if not until(ph.sounding, 20, .5):
            raise NotRun("0.9.x does not play its downloaded album")
        time.sleep(40)                           # (a play counts from 30 s)
        ph.sh("input keyevent KEYCODE_MEDIA_PAUSE")
        until(lambda: not ph.sounding(), 10, .5)
        w.held = (begun - 30, time.time() + 30)
        ph.search(OLD_WORDS)
        leave(ph)
        w.old_job = job(ph)
        if held_play(w):
            raise NotRun("the play was not held: the 0.x server has it")
        w.old_files = listing(ph)
        (w.out / "evidence" / "files-before.json").write_text(json.dumps(w.old_files, indent=0, sort_keys=True))
        for part in ("files/settings.json", "no_backup/nexus-signin.sealed", "no_backup/nexus-listening", "databases/exoplayer_internal.db"):
            if not any(path.startswith(part) for path in w.old_files):
                raise NotRun(f"0.9.x left no {part}")
        w.gates["before"] = None
        return (f"0.9.x ({w.old_number}) signed in at its own servers: {len(SONGS[1])} songs down, a queue, a play held, {WAITING} waiting for "
                f"Wi-Fi (job: {w.old_job}), words typed; {sum(v != 'folder' for v in w.old_files.values())} files listed; free: {room(ph)}")

    def headset():
        refused = install_over(ph, new_apk, "-g")
        if refused:
            raise Fail("1.x does not go over 0.9.x: " + refused)
        w.new_number = number(ph)
        w.gates["over"] = None
        kept = job(ph)
        time.sleep(3)
        ph.sh("input keyevent KEYCODE_MEDIA_PLAY")
        ph.sh("cmd media_session dispatch play")
        if until(ph.sounding, 15, 1):
            raise Fail("a headset's Play right after the update starts something: " + str(ph.session()))
        ph.sh("cmd statusbar expand-notifications")
        time.sleep(2)
        shade = ph.labels()
        card = next((title for title in SONGS[1] if title in shade), None)
        if card and "Play" in shade:
            ph.tap("Play")
            sounds = until(ph.sounding, 15, 1)
        else:
            sounds = False
        ph.shot(w.out / "evidence" / "F8" / "shade.png")
        ph.sh("cmd statusbar collapse")
        if sounds:
            raise Fail(f"Android's card for {card} plays after the update")
        return (f"a headset's Play starts nothing; " + (f"Android's card still names {card}, its Play starts nothing" if card else "no card of the old song")
                + f"; 0.9.x's job after the update: {kept}")

    def first_start():
        ph.launch()
        if ph.find(SIGN_IN, 20) is None:
            raise Fail("the first start does not show the sign-in screen: " + " | ".join(ph.labels()[:10]))
        screen = ph.labels()
        ph.shot(w.out / "evidence" / "F2" / "first-start.png")
        left = [node.get("text") for node in ph.nodes() if node.get("class") == "android.widget.EditText" and "example.org" in (node.get("text") or "")]
        if left:
            raise Fail(f"a field of the sign-in screen is filled from 0.9.x: {left}")
        if not any(FRESH in line for line in screen):
            raise Fail("the sign-in screen does not say that this version starts fresh: " + " | ".join(screen[:10]))
        time.sleep(5)
        ph.sh("input keyevent KEYCODE_HOME")
        return "an empty sign-in screen that says this version starts fresh; " + compared(w, "first-start")

    def waiting_download():
        since = time.time()
        try:
            wifi(ph, True)
            time.sleep(60)
            shown, now = notices(ph), job(ph)
        finally:
            ph.sh("svc wifi disable")
        fetched = old.music(since, "stream", "download") + m1.asked(w, since, "phone", "stream") + m1.asked(w, since, "phone", "download")
        if fetched:
            raise Fail(f"{len(fetched)} songs were asked for after the update, signed out: {fetched[:2]}")
        return f"a minute of Wi-Fi: nothing downloaded; notifications: {shown or 'none'}; the job: {now}; " + compared(w, "wifi")

    def old_address():
        reach_old(w, True)
        since = time.time()
        try:
            ph.sign_in(old.origin, wren["email"], wren["password"], timeout=12)
            raise Fail("1.x signed in at the 0.x server")
        except Fail:
            raise
        except Exception:  # noqa: BLE001 - (the driver's PhoneError: it did not reach Home, which is right here)
            pass
        said = next((line for line in ph.labels() if TOO_OLD in line), None)
        asked = old.nexus(since)
        if said is None:
            raise Fail("at the 0.x server's address 1.x does not say that the server is too old: " + " | ".join(ph.labels()[:12]))
        if any(path.endswith("/signin") for path in asked):
            raise Fail("the password was sent to the 0.x server")
        return f"it says: {said} The 0.x server was asked only for {sorted(set(asked)) or 'nothing'}"

    def outside_cover():
        controls, person = run.controls, wren["music"][0]
        web_ready(w)
        try:
            (controls / "refuse-getCoverArt").touch()         # (no cover known at all until Offline mode is on)
            ph.sign_in(run.nexus_origin, wren["email"], wren["password"])
            ph.clear_notices()
            if not until(lambda: library_there(ph, "cache/v1"), 90, 2):
                raise Fail("1.x has no whole copy of its library 90 s after signing in")
            w.gates["signed-in"] = None
            w.fresh_part = part_of_library(ph)
            # (Offline shows only what is on the phone: the album is downloaded first, with no cover to be had.)
            ph.set_wifi_only(False)
            ph.download_album(SONGS[0])
            if not until(lambda: len(songs_in(ph, "files/v1")) >= len(SONGS[1]), 90, 3):
                raise Fail(f"{SONGS[0]} did not download in 1.x within 90 s")
            ph.set_offline(True)
            w.offline = True
            (controls / "redirect-getCoverArt").write_text(PICTURE)
            (controls / "refuse-getCoverArt").unlink()
            since = time.time()
            ph.open_album(SONGS[0])
            time.sleep(8)
            if asked_outside(w, since):
                raise Fail("in Offline mode a picture was asked for on the web")
            since = time.time()                               # (Home asks for its covers the moment Offline mode goes off)
            ph.set_offline(False)
            w.offline = False
            ph.stop_app()
            ph.launch()
            ph.find("Home", 20)
            ph.open_album(SONGS[0])
            drawn = until(lambda: m1.part_of(m1.Phone(w).picture(), YELLOW) > .03, 25, 2)
            rows = asked_outside(w, since)
            if not rows:
                raise Fail("Aurral named a picture on the web and the phone did not ask for it")
            bad = [gives_away(row, (person, wren["email"], "example.org")) for row in rows]
            if any(bad):
                raise Fail("a request to the web carried: " + next(filter(None, bad)))
            if not drawn:
                raise Fail(f"the picture was fetched ({len(rows)} requests) but is not on the album's page")
            # Again in Offline mode, its own copy of the picture gone.
            ph.set_offline(True)
            w.offline = True
            ph.stop_app()
            ph.sh(f"rm -rf {DATA}/cache/v1/nexus-web-covers")
            ph.launch()
            ph.find("Home", 20)
            since = time.time()
            ph.open_album(SONGS[0])
            time.sleep(8)
            again = asked_outside(w, since)
            ph.set_offline(False)
            w.offline = False
            if again:
                raise Fail("in Offline mode the picture was asked for on the web again")
            headers = sorted({name for row in rows for name in row["headers"]})
            return (f"{len(rows)} requests to {sorted({row['host'] for row in rows})}, with only {headers}: no sign-in; the picture is on the page; "
                    "none in Offline mode")
        finally:
            for control in ("refuse-getCoverArt", "redirect-getCoverArt"):
                (controls / control).unlink(missing_ok=True)
            if w.offline:                                     # (left on, it would spoil every row after this one)
                ph.set_offline(False)
                w.offline = False

    def car_number():
        if ph.sounding():
            raise NotRun("something played before the car asked")
        trip = w.car.run([f"media:{w.old_id}", "wait:8000"])
        if trip.failed:
            raise NotRun("the stand-in car: " + trip.failed)
        now = trip.steps[-1][2] if trip.steps else "nothing"
        if ph.sounding():
            raise Fail(f"0.9.x's number for Glass Harbour plays something in 1.x: {ph.session()}")
        return f"0.9.x's number for Glass Harbour plays nothing; the car sees: {now}"

    def used():
        phone = m1.Phone(w)
        phone.play(*m1.PLAIN)
        ph.sh("input keyevent KEYCODE_MEDIA_PAUSE")
        ph.set_wifi_only(False)
        had = len(songs_in(ph, "files/v1"))
        ph.download_album(WAITING)
        if not until(lambda: len(songs_in(ph, "files/v1")) >= had + WAITING_SONGS, 90, 3):
            raise Fail(f"{WAITING} did not download in 1.x within 90 s")
        clear_cache(ph)
        ph.sign_out()
        w.gates["signed-in"] = "signed out again by F3"
        ph.stop_app()
        ph.launch()
        if ph.find(SIGN_IN, 20) is None:
            raise Fail("started again after signing out, it does not show the sign-in screen")
        again = any(FRESH in line for line in ph.labels())
        ph.sh("input keyevent KEYCODE_HOME")
        time.sleep(3)
        w.gates["used"] = None
        said = "signed in, played, downloaded, cache cleared, signed out, started again: " + compared(w, "used")
        if again:
            raise Fail("the sign-in screen says a second time that this version starts fresh")
        return said

    def back():
        if held_play(w):
            raise Fail("1.x sent the play 0.9.x had held")
        ph.stop_app()
        refused = install_over(ph, old_apk, "-d", "-g")
        if refused:
            raise NotRun("Android did not take 0.9.x back over 1.x (adb install -r -d): " + refused)
        reach_old(w, True)
        ph.launch()
        if ph.find("Library", 25) is None or ph.has(SIGN_IN):
            raise Fail("0.9.x is not signed in after going back: " + " | ".join(ph.labels()[:10]))
        w.gates["back"] = None
        ph.set_offline(True)
        title = ph.now_playing()["title"]
        ph.tap("Queue")
        queue = [song for song in SONGS[1] if ph.find(song, 4) is not None]
        ph.back()
        if title not in SONGS[1] or len(queue) < 2:
            raise Fail(f"0.9.x's queue is not there: {title}, {queue}")
        ph.open_album(SONGS[0])
        ph.tap("Play " + SONGS[0])
        if not until(ph.sounding, 20, .5):
            raise Fail("0.9.x's downloaded songs do not play in Offline mode")
        ph.sh("input keyevent KEYCODE_MEDIA_PAUSE")
        ph.set_offline(False)
        if not until(lambda: held_play(w), 90, 5):
            raise Fail("0.9.x is back and online, but its held play has not reached its server after 90 s")
        # What F4 looked for in vain, seen here: on this Wi-Fi 0.9.x's waiting album does come down.
        had = len(songs_in(ph, "files/accounts"))
        try:
            wifi(ph, True)
            came = until(lambda: len(songs_in(ph, "files/accounts")) >= had + WAITING_SONGS, 90, 3)
        finally:
            ph.sh("svc wifi disable")
        if not came:
            raise Fail(f"0.9.x's waiting album did not come down on Wi-Fi within 90 s ({len(songs_in(ph, 'files/accounts')) - had} of its songs; "
                       f"job: {job(ph)}); so F4 proves nothing either")
        return (f"0.9.x is signed in, its queue is there ({title} first), its songs play in Offline mode, its held play was sent, "
                f"and with Wi-Fi {WAITING} came down as it had been waiting to")

    def old_screens():
        ph.library_tab("Artists")
        ph.search(OLD_WORDS)
        ph.sh("input keyevent KEYCODE_HOME")
        time.sleep(2)
        refused = install_over(ph, new_apk, "-g")
        if refused:
            raise NotRun("1.x did not go over 0.9.x: " + refused)
        ph.sh("input keyevent KEYCODE_APP_SWITCH")
        time.sleep(2)
        ph.shot(w.out / "evidence" / "F6" / "recents.png")
        width, height = map(int, re.findall(r"(\d+)x(\d+)", ph.sh("wm size"))[-1])
        ph.tap_xy(width // 2, height * 45 // 100, what="the app's card in the recent apps")
        opened = ph.find(SIGN_IN, 15) is not None
        first = " | ".join(ph.labels()[:6])
        ph.sign_in(run.nexus_origin, wren["email"], wren["password"])
        ph.clear_notices()
        if not opened:
            raise NotRun("1.x did not open from the recent apps: " + first)
        come = old_words(ph)
        ph.tap("Search")
        time.sleep(2)
        ph.shot(w.out / "evidence" / "F6" / "search.png")
        come += old_words(ph)
        part = part_of_library(ph)
        w.gates["signed-in"] = None
        if part == "none marked" and not come:
            raise NotRun("no old words came back, but which part Library opens on could not be read")
        if come or part == "Artists":
            raise Fail(f"0.9.x's screens came back: words {come or 'none'}, Library opens on {part}")
        return f"opened from the recent apps on its sign-in screen; after signing in no old words, and Library opens on {part}"

    def refused_back():
        if w.new_number <= w.old_number:
            raise NotRun(f"1.x's build says number {w.new_number} and 0.9.x's {w.old_number}: Android would take it. A 1.x made with its own "
                         "version (1.0.0) is needed")
        said = install_over(ph, old_apk)
        if not said:
            raise Fail(f"Android took 0.9.x ({w.old_number}) over 1.x ({w.new_number})")
        if "DOWNGRADE" not in said:
            raise Fail("refused, but not for its lower number: " + said)
        return f"0.9.x ({w.old_number}) over 1.x ({w.new_number}) is refused: {said[-90:]}"

    def gone():
        ph.sh(f"pm uninstall {APP}")
        left = ph.sh(f"ls -d /data/user/0/{APP} /data/user_de/0/{APP} /sdcard/Android/data/{APP} /sdcard/Android/media/{APP} "
                     f"/sdcard/Android/obb/{APP} 2>/dev/null").split()
        if left or f"package:{APP}\n" in ph.sh("pm list packages") + "\n":
            raise Fail(f"after uninstalling there is still {left or 'the app'}")
        return "uninstalled: no folder of the app is left, 0.9.x's neither"

    def unharmed(body):
        """No check passes if the app crashed while it ran."""
        def check():
            count = crashes(ph)
            try:
                said = body()
            except (Fail, NotRun, Record):
                if crashes(ph) > count:
                    ph.note("the app crashed in this check")
                raise
            if crashes(ph) > count:
                raise Fail(f"the app crashed ({ph.sh('logcat -b crash -d')[-300:]}); otherwise: {said}")
            return said
        return check

    rows = [
        ("F1", "0.9.x as a person has it, every file listed", ["servers", "old-servers", "emulator"], before),
        ("F8", "Headset Play and Android's card right after the update", ["before"], headset),
        ("F2", "The first start of 1.x", ["over"], first_start),
        ("F4", "0.9.x's waiting download, with Wi-Fi", ["over"], waiting_download),
        ("F7", "The 0.x server's address typed in 1.x", ["over"], old_address),
        ("F12", "A cover from the web: no sign-in with it, none Offline", ["over"], outside_cover),
        ("F9", "The car asks for a number from 0.9.x", ["over", "signed-in"], car_number),
        ("F3", "1.x used: 0.9.x's files stay as they were", ["over", "signed-in"], used),
        ("F5", "Going back to 0.9.x (test builds only)", ["over"], back),
        ("F6", "Updated with a search open, opened from the recent apps", ["back", "used"], old_screens),
        ("F10", "0.9.x over 1.x is refused", ["over"], refused_back),
        ("F11", "1.x uninstalled: nothing left", ["over"], gone),
    ]
    return [(id, "Phone: " + name, needs, unharmed(body)) for id, name, needs, body in rows]


def old_words(ph):
    """The words typed in 0.9.x, where they stand by themselves on the screen. (Juniper Static's own name is on Home.)"""
    return [line for line in ph.labels() if line.strip().lower() == OLD_WORDS]


def part_of_library(ph):
    """Which of Library's parts it opens on (the chip marked as chosen)."""
    ph.home()
    ph.tap("Library")
    time.sleep(1.5)
    chosen = [label for node in ph.nodes() if "true" in (node.get("selected"), node.get("checked"))
              for part in node.iter("node") for label in [part.get("text") or part.get("content-desc")] if label and label != "Library"]
    return chosen[0] if chosen else "none marked"


def clear_cache(ph):
    ph.settings_tab("Storage")
    for _ in range(6):
        if ph.has("Clear cache"):
            break
        ph.sh("input swipe 540 1600 540 800 300")
        time.sleep(.6)
    ph.tap("Clear cache", 2)
    time.sleep(1.5)
    buttons = [node for node in ph.nodes() if (node.get("text") or "") == "Clear cache"]
    ph.tap_xy(*ph.point(buttons[-1]), what="Clear cache (confirm)")
    if ph.find("Cache cleared", 8) is None:
        raise NotRun("the cache was not cleared: " + " | ".join(ph.labels()[:10]))
    ph.home()
