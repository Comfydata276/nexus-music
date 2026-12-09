"""The car set: the phone as Android Auto sees it, through the car probe (the phone repository's
`tools/carprobe`, driven by its `walks/car.py`): a separate app that connects to the phone app's
media service as Android Auto does. The phone's screen is off and the app is not in front unless
a check says otherwise; the car-connection provider says a car is plugged in.

The server holds, for this set (`rig.car_library`): Liked songs (Hour Two, Copper Four, Glass
Lantern) and the playlist Night Drive (Copper Three, Hour Two, Glass Meadow, Copper One, Hour
Four: its own order, which is not by title).

- C1: the car connects with the app not running: its tabs, Home (Liked songs, "3 songs", and
  the three albums under Recently added) and Playlists (Night Drive) within 10 s of asking.
- C2: the P73 case: the music server out of reach (paused) as the car connects, screen off,
  nothing playing, Home kept open; held 45 s, then let go. Home first shows only what is on
  the phone; within 20 s of the server's return the car is sent Home again with the server's
  lists, by itself, the phone untouched (its screen still asleep).
- C3: Night Drive opened in the car, its second song chosen: the phone's player plays it (its
  media session, Android's record that it sounds, and the music server's record of the stream);
  Next plays the playlist's next song; Pause stops it.
- C4: the order row ("Order: ..."), a plain row at the top of Night Drive and of Liked songs:
  there; choosing it and then Title makes Night Drive's Play all start with the first song by
  title, and Next go on by title. Put back to the playlist's own order afterwards.
- C5: Glasswork downloaded on the phone ("Download on Wi-Fi only" switched off first: the
  emulator is on mobile data); then, with the music server out of reach for the whole
  check and the app not running as the car connects, the car's Downloads lists it, Home (once
  the first ask is given up) lists it and no album with nothing to play in it, and a downloaded
  song chosen in the car plays.
- C7: the car's search finds the Copper songs; with the server out of reach, a search finds the
  downloaded Glasswork songs, from the phone.
- C8: the car record (P77) in Settings, About, Diagnostics, What is sent: after a car session in
  which the car probe connects and opens Home, and then one (the app running, in front) in which
  the car is plugged in for 40 s and the probe never binds, the page's "Car" section shows both,
  newest first: the second with "Car apps: NONE connected ..." and the line "in the car for 30 s
  and no car app has connected ...", the first with the probe connected, the top folder and Home
  asked for, and its end; and the app's detailed log under it.
- C6 (a record, not a pass or fail): one-host linking, the PC playing and the phone following:
  what the car shows, and what Play and Next from the car do (the PC's sound, the phone's
  player, the phone's commands on the live line).

Verdicts come from what was seen: the lists the car was given (the probe's data), the phone's
player (its media session and `dumpsys audio`), the music gate's own log (`music.log`: which
songs were streamed, and that nothing reached the server while it was out of reach)."""
import json
import re
import subprocess
import time

from config import PC_NAME
import library
from rig import CAR_PLAYLIST
from walk import Fail, NotRun, Record, until

PLAYLIST = "Night Drive"
PLAYLIST_SONGS = ["Copper Three", "Hour Two", "Glass Meadow", "Copper One", "Hour Four"]
LIKED = ["Hour Two", "Copper Four", "Glass Lantern"]
ALBUMS = ["Long Hours", "Copper Rooms", "Glasswork"]
DOWNLOAD = "Glasswork"
DOWNLOADED = ["Glass Harbour", "Glass Lantern", "Glass Meadow"]
TABS = ["Home", "Playlists", "Library", "Downloads"]
HOME_WITHIN = 10          # s: C1's N
HOLD = 45                 # s: C2's outage
BACK_WITHIN = 20          # s: C2's limit after the server returns
NEEDS = ["phone", "car"]


def car_checks(w):
    ph = w.phone

    class Later:
        """w.car, looked up when a check runs (a check whose gate failed never gets this far)."""
        def __getattr__(self, name):
            return getattr(w.car, name)
    car = Later()

    def evidence(name, text):
        folder = w.out / "evidence" / w.current
        folder.mkdir(parents=True, exist_ok=True)
        with (folder / name).open("a") as f:
            f.write(text if text.endswith("\n") else text + "\n")

    def trip(steps, **kw):
        t = car.run(steps, **kw)
        evidence("car.txt", f"--- steps: {'; '.join(steps)}\n{t.text}")
        if t.failed:
            raise NotRun(f"the car probe could not do it: {t.failed[:200]}")
        return t

    def quiet_phone():
        """The app stopped (not running), the screen asleep, nothing playing."""
        ph.stop_app()
        ph.screen_off()
        if not until(lambda: not running(), 8, .5):
            raise NotRun("the phone app is still running after being stopped")
        if not until(lambda: asleep(), 8, .5):
            raise NotRun(f"the phone's screen did not go to sleep ({wakefulness()})")

    def asleep():
        return wakefulness() == "Asleep"

    def wakefulness():
        line = ph.sh("dumpsys power | grep -m1 mWakefulness=").strip()
        return line.split("=", 1)[1] if "=" in line else line

    def running():
        return bool(ph.sh("pidof org.medianexus.music").strip())

    def screen_off():
        ph.screen_off()
        until(asleep, 6, .5)

    def music_log(since, lane="phone", method=None):
        """The music gate's own records since `since` (wall time): (when, method, id, outcome)."""
        try:
            lines = (w.run.evidence / "music.log").read_text().splitlines()
        except OSError:
            return []
        out = []
        for line in lines:
            parts = line.split(" ", 5)
            if len(parts) < 6:
                continue
            try:
                came = float(parts[0])
            except ValueError:
                continue
            if came >= since and parts[2] == lane and (method is None or parts[3] == method):
                out.append((came, parts[3], parts[4].removeprefix("id="), parts[5]))
        return out

    def streamed(since):
        names = {v: k for k, v in w.song_ids.items()}
        return [names.get(ident, ident) for _, _, ident, outcome in music_log(since, method="stream")]

    def plays(title, seconds=12):
        """The phone's player plays `title`: its media session and Android's record of sound."""
        return until(lambda: (s := ph.session())["title"] == title and s["state"] == "playing" and ph.sounding(), seconds, .5)

    def player():
        s = ph.session()
        return f"{s['title']!r} {s['state']}, {'sounding' if ph.sounding() else 'silent'}"

    def stop_playing():
        if ph.session()["state"] == "playing":
            car.run(["pause"])
            until(lambda: not ph.sounding(), 5, .5)

    def nav(paused):
        subprocess.run(["docker", "pause" if paused else "unpause", w.run.name("nav")], capture_output=True,
                       check=paused)
        ph.note(f"music server {'paused (out of reach)' if paused else 'let go'}")

    def titles(rows):
        return [r["title"] for r in rows or []]

    def ids(rows):
        return [r["id"] for r in rows or []]

    def server_home(rows):
        """Home as the server's lists make it: Liked songs (3 songs) and the three albums
        under Recently added (ids `new~album/...`)."""
        rows = rows or []
        liked = next((r for r in rows if r["id"] == "liked"), None)
        added = [r["title"] for r in rows if r["id"].startswith("new~album/")]
        return liked is not None and liked["subtitle"] == f"{len(LIKED)} songs" and sorted(added) == sorted(ALBUMS)

    def describe(rows):
        return "[" + ", ".join(f"{r['title']}" + (f" ({r['subtitle']})" if r.get("subtitle") else "") for r in rows or []) + "]"

    playlist = f"playlist/{(w.car_library or {}).get('playlist')}"

    # ---- C1 ------------------------------------------------------------------------------
    def cold_home():
        quiet_phone()
        asked = car.clock()
        t = trip(["titles:root", "watch:home", "watch:playlists", f"wait:{HOME_WITHIN * 1000}"])
        tabs = titles(t.titles.get("root"))
        homes = [(at, r) for at, _, folder, r in t.loads if folder == "home"]
        lists = [(at, r) for at, _, folder, r in t.loads if folder == "playlists"]
        good_home = next(((at, r) for at, r in homes if server_home(r)), None)
        good_lists = next(((at, r) for at, r in lists if PLAYLIST in titles(r)), None)
        cold = f"the app was not running and the screen {('asleep' if asleep() else 'awake: ' + wakefulness())}"
        seen = (f"tabs {tabs}; connected in {t.connect_ms} ms; Home loads {[describe(r) for _, r in homes]}; "
                f"Playlists {[titles(r) for _, r in lists]}; {cold}")
        if tabs != TABS:
            raise Fail(f"the car's tabs are {tabs}, not {TABS}. {seen}")
        if good_home is None or good_lists is None:
            raise Fail(f"within {HOME_WITHIN} s the car was {'not given Home with Liked songs (3 songs) and Recently added' if good_home is None else 'not shown Night Drive under Playlists'}. {seen}")
        late = max(good_home[0], good_lists[0]) - asked
        if late > HOME_WITHIN * 1000:
            raise Fail(f"the lists came {late / 1000:.1f} s after the car asked, over {HOME_WITHIN} s. {seen}")
        return f"Home and Playlists as the server has them {late / 1000:.1f} s after asking (limit {HOME_WITHIN} s): Home {describe(good_home[1])}, Playlists {titles(good_lists[1])}; {seen}"

    # ---- C2 (P73) ------------------------------------------------------------------------
    def server_returns():
        have = trip(["titles:downloads-songs"]).titles.get("downloads-songs", [])
        if [r for r in have if r["id"].startswith("track/")]:
            raise NotRun(f"songs are downloaded already ({titles(have)}): C2 needs nothing on the phone")
        quiet_phone()
        since = time.time()
        nav(True)
        try:
            started = car.clock()
            running_trip = car.start(["mark:start", "watch:home", f"wait:{(HOLD + BACK_WITHIN + 30) * 1000}"],
                                     timeout=HOLD + BACK_WITHIN + 120)
            time.sleep(HOLD)
            back_at = car.clock()          # (read just before the let-go: a load after it came after it)
        finally:
            nav(False)
        t = running_trip.wait()
        evidence("car.txt", t.text)
        awake = wakefulness()
        loads = [(at, n, r) for at, n, folder, r in t.loads if folder == "home"]
        story = "; ".join(f"+{(at - started) / 1000:.1f} s {describe(r)}" for at, n, r in loads)
        after = [(at, r) for at, _, r in loads if at >= back_at]
        offline = next(((at, r) for at, n, r in loads if at < back_at and r is not None and not server_home(r)
                        and not any(x["id"].startswith("new~") or x["id"] == "liked" for x in r)), None)
        log = [f"+{came - since:.1f} s {method} {outcome}" for came, method, _, outcome in music_log(since)]
        seen = (f"server let go at +{(back_at - started) / 1000:.1f} s; Home loads: {story or 'none'}; "
                f"screen after: {awake}; music requests: {', '.join(log[-8:]) or 'none'}")
        if offline is None:
            raise NotRun(f"the car never showed only the phone's lists while the server was out of reach "
                         f"(the first ask was not given up?): {seen}")
        back = next(((at, r) for at, r in after if server_home(r)), None)
        if back is None:
            raise Fail(f"the server's lists never came back to the car by themselves "
                       f"({len(after)} loads after the server's return): {seen}")
        took = (back[0] - back_at) / 1000
        if took > BACK_WITHIN:
            raise Fail(f"the server's lists came back {took:.1f} s after the server, over {BACK_WITHIN} s: {seen}")
        if awake != "Asleep":
            raise Fail(f"the phone's screen woke ({awake}): {seen}")
        return (f"only the phone's lists at +{(offline[0] - started) / 1000:.1f} s ({describe(offline[1])}); "
                f"the car sent Home again with the server's lists {took:.1f} s after its return, untouched, "
                f"screen asleep: {seen}")

    # ---- C3 ------------------------------------------------------------------------------
    def play_from_playlist():
        screen_off()
        t = trip([f"open:playlists|{PLAYLIST}"])
        opened = t.opened[0] if t.opened else (None, None, None)
        if opened[1] != playlist:
            raise NotRun(f"the car could not open {PLAYLIST} from Playlists ({opened[1]})")
        # (In the order the phone shows the list in: its own choice for the list, "newest first"
        # unless one was chosen. The songs must be the playlist's, in whatever order.)
        songs = [r["title"] for r in opened[2] if r["id"].startswith("track/")]
        if sorted(songs) != sorted(PLAYLIST_SONGS):
            raise Fail(f"{PLAYLIST} in the car lists {songs}, not the playlist's {PLAYLIST_SONGS} (rows {titles(opened[2])})")
        pick, after = songs[1], songs[2]
        since = time.time()
        t = trip([f"choose:{playlist}|{pick}"])
        chosen = t.chose[0][1] if t.chose else None
        if not chosen:
            raise NotRun(f"no row {pick} to choose in {PLAYLIST}")
        if not plays(pick):
            raise Fail(f"choosing {pick} ({chosen}) in the car: the phone's player is {player()}")
        # (The server's record of the stream is evidence, not a condition: a song played before is
        # kept whole on the phone and asks nothing.)
        sent = streamed(since)
        trip(["next"])
        if not plays(after):
            raise Fail(f"after the car's Next the phone's player is {player()}, not {after} playing "
                       f"(the car lists {songs}; chose {pick}: streamed {sent})")
        trip(["pause"])
        stopped = until(lambda: ph.session()["state"] == "paused" and not ph.sounding(), 8, .5)
        if not stopped:
            raise Fail(f"after the car's Pause the phone's player is {player()}")
        return (f"{PLAYLIST} listed {songs} (rows {titles(opened[2])[:3]}...); chose {pick}: the phone played it "
                f"({'the server streamed ' + ', '.join(sent) if sent else 'nothing streamed: kept on the phone'}); "
                f"Next: {after}; Pause: paused and silent")

    # ---- C4 ------------------------------------------------------------------------------
    def order_row():
        screen_off()
        t = trip([f"open:playlists|{PLAYLIST}", "open:home|Liked songs"])
        lists = {ident: r for _, ident, r in t.opened if ident}
        night, liked = lists.get(playlist), lists.get("liked")
        if night is None or liked is None:
            raise NotRun(f"the car could not open {PLAYLIST} and Liked songs ({list(lists)})")
        heads = {name: (r[0] if r else None) for name, r in ((PLAYLIST, night), ("Liked songs", liked))}
        missing = [name for name, head in heads.items()
                   if not head or not head["title"].startswith("Order: ") or not head["id"].startswith("order/")]
        if missing:
            raise Fail(f"no order row at the top of {', '.join(missing)}: tops are "
                       f"{ {n: (h['title'] if h else None) for n, h in heads.items()} }")
        row = heads[PLAYLIST]["title"]
        was = [r["title"] for r in night if r["id"].startswith("track/")]
        by_title = sorted(PLAYLIST_SONGS)
        if was == by_title:
            raise NotRun(f"{PLAYLIST} is shown by title already ({row}): choosing Title would change nothing")
        current = []
        try:
            t = trip([f"open:{playlist}|{row}", f"open:order/{playlist}|Title", "queueall"])
            menu = next((r for _, ident, r in t.opened if ident == f"order/{playlist}"), None)
            current = [r["title"] for r in menu or [] if r.get("subtitle") == "Current"]
            choice = next(((ident, r) for _, ident, r in t.opened if ident and ident.startswith("order-choice/")), None)
            if menu is None:
                raise Fail(f"choosing {row!r} opened no order choices ({[i for _, i, _ in t.opened]})")
            if choice is None:
                raise Fail(f"no order choice was taken (choices {describe(menu)})")
            shown = [r["title"] for r in choice[1] if r["id"].startswith("track/")]
            since = time.time()
            trip([f"media:play/{playlist}"])
            first = plays(by_title[0])
            first_seen = player()
            trip(["next"])
            second = plays(by_title[1])
            second_seen = player()
            stop_playing()
            seen = (f"order row {row!r}, the car listing {was}; choices {describe(menu)}; after Title the car lists {shown}; Play all "
                    f"played {first_seen}, then Next {second_seen}; streams asked {streamed(since)}")
            if not first or not second:
                raise Fail(f"Play all did not go by title ({by_title[0]}, then {by_title[1]}): {seen}")
            return seen
        finally:
            # The order that was current before, for whatever runs next.
            if current and current[0] != "Title":
                back = car.run([f"open:{playlist}|Order: by title", f"open:order/{playlist}|{current[0]}"])
                evidence("car.txt", f"--- put back to {current[0]}\n{back.text}")
            stop_playing()

    # ---- C5 ------------------------------------------------------------------------------
    def offline_downloads():
        have = downloaded()
        if sorted(have) != sorted(DOWNLOADED):
            ph.launch()
            # (The emulator is on mobile data: "Download on Wi-Fi only", on from the start,
            # would keep the download waiting. Switched off, as a person in a car would.)
            ph.set_wifi_only(False)
            ph.download_album(DOWNLOAD)
            have = until(lambda: (d := downloaded()) and sorted(d) == sorted(DOWNLOADED) and d, 90, 3) or downloaded()
            ph.home()
            if sorted(have) != sorted(DOWNLOADED):
                raise NotRun(f"{DOWNLOAD} did not download within 90 s (the car's Downloads lists {have})")
        stop_playing()
        # The app not running as the car connects with no server (a car park with no signal):
        # it learns the server is out of reach on its first ask, given up in about 4 s. (With the
        # app already running, a server that takes connections and never answers is found out
        # only as its requests time out, 30 s each: not this check's case.)
        quiet_phone()
        since = time.time()
        nav(True)
        try:
            t = trip(["titles:downloads", "watch:home", "wait:12000", "titles:downloads-songs"])
            tab = titles(t.titles.get("downloads"))
            songs = [r for r in t.titles.get("downloads-songs", []) if r["id"].startswith("track/")]
            home = [r for _, _, folder, r in t.loads if folder == "home" and r is not None]
            last = home[-1] if home else []
            seen = f"Downloads tab {tab}; its songs {titles(songs)}; Home last given {describe(last)}"
            if DOWNLOAD not in tab or sorted(titles(songs)) != sorted(DOWNLOADED):
                raise Fail(f"offline, the car's Downloads does not list {DOWNLOAD} and its songs: {seen}")
            if len(home) < 2:
                raise Fail(f"the car was never told Home changed once the server was found out of reach "
                           f"({len(home)} load in 12 s): {seen}")
            if DOWNLOAD not in titles(last):
                raise Fail(f"offline, the car's Home does not list {DOWNLOAD}: {seen}")
            # Offline, every album Home lists must hold something that plays (downloaded, or kept
            # whole from an earlier play): opened in the car, it lists those songs only.
            albums = [r["title"] for r in last if "album/" in r["id"]]
            inside = trip([f"open:home|{a}" for a in albums])
            empty = [a for a, (_, ident, r) in zip(albums, inside.opened)
                     if not [x for x in r or [] if x["id"].startswith("track/")]]
            seen += "; offline albums open to " + "; ".join(
                f"{a}: {[x['title'] for x in r or [] if x['id'].startswith('track/')]}" for a, (_, _, r) in zip(albums, inside.opened))
            if empty:
                raise Fail(f"offline, the car's Home lists albums with nothing that plays: {empty}: {seen}")
            album = next(r["id"] for r in t.titles["downloads"] if r["title"] == DOWNLOAD)
            t = trip([f"choose:{album}|{DOWNLOADED[1]}"])
            if t.chose and not t.chose[0][1]:
                raise NotRun(f"no row {DOWNLOADED[1]} in the car's {DOWNLOAD} under Downloads")
            if not plays(DOWNLOADED[1]):
                raise Fail(f"offline, choosing {DOWNLOADED[1]} in the car's Downloads: the phone's player is "
                           f"{player()}: {seen}")
            reached = [f"{m} {o}" for _, m, _, o in music_log(since) if o.startswith("200")]
            return f"{seen}; chose {DOWNLOADED[1]}: the phone plays it, the music server out of reach " \
                   f"(answered requests meanwhile: {reached or 'none'})"
        finally:
            nav(False)
            stop_playing()

    def downloaded():
        t = car.run(["titles:downloads-songs"])
        return [r["title"] for r in t.titles.get("downloads-songs", []) if r["id"].startswith("track/")]

    # ---- C7 ------------------------------------------------------------------------------
    def search():
        screen_off()
        t = trip(["find:copper"])
        found = t.found[0][2] if t.found else None
        copper = sorted(r["title"] for r in found or [] if r["plays"] and r["title"].startswith("Copper "))
        want = sorted(s for s in w.song_ids if s.startswith("Copper "))
        online = f"online 'copper': {describe(found)}"
        if copper != want or "Copper Rooms" not in titles(found):
            raise Fail(f"the car's search for 'copper' did not find the five Copper songs and Copper Rooms: {online}")
        if sorted(downloaded()) != sorted(DOWNLOADED):
            raise NotRun(f"{online}; the offline half needs {DOWNLOAD} downloaded (C5)")
        nav(True)
        try:
            time.sleep(6)          # (the first ask given up: the app knows the server is out of reach)
            t = trip(["find:glass"])
        finally:
            nav(False)
        found = t.found[0][2] if t.found else None
        glass = sorted(r["title"] for r in found or [] if r["plays"] and r["title"].startswith("Glass "))
        offline = f"offline 'glass': {describe(found)}"
        if glass != sorted(DOWNLOADED):
            raise Fail(f"with the server out of reach, the car's search for 'glass' did not find the downloaded "
                       f"songs: {online}; {offline}")
        return f"{online}; {offline}"

    # ---- C6 (a record) -------------------------------------------------------------------
    def following():
        pc = w.pc
        trace = w.run.evidence / "live.jsonl"

        def mark():
            try:
                return len(trace.read_text().splitlines())
            except OSError:
                return 0

        def sent(since):
            out = []
            for line in trace.read_text().splitlines()[since:]:
                try:
                    f = json.loads(line)
                except ValueError:
                    continue
                if f.get("lane") != "phone" or f.get("side") != "up":
                    continue
                if f.get("event") == "peer" and isinstance(f.get("payload"), dict) and "do" in f["payload"]:
                    out.append(f"command {f.get('verb') or f['payload'].get('do')}")
                elif f.get("event") == "sound":
                    out.append(f"sound(sounding={f.get('sounding')}, car={f.get('car')})")
                elif f.get("event") == "peer" and f.get("verb") == "state":
                    applied = (f.get("payload") or {}).get("applied") or {}
                    out.append(f"state {names.get(applied.get('song'), applied.get('song'))} {applied.get('sound')}")
            return out

        names = {v: k for k, v in w.song_ids.items()}

        def state():
            s = ph.session()
            return (f"PC {'sounding ' + str(pc.song()) if pc.sounding(1) else 'quiet'}; phone player "
                    f"{s['title']!r} {s['state']}, {'sounding' if ph.sounding() else 'silent'}")

        def live_ready():
            if not trace.exists():
                return False
            rows = [json.loads(x) for x in trace.read_text().splitlines() if x.strip()]
            phone = [r for r in rows if r.get("lane") == "phone" and r["event"] == "ready" and PC_NAME in (r.get("places") or [])]
            closed = {r["line"] for r in rows if r["event"] == "close"}
            return any(r["line"] not in closed for r in phone)

        setup = []
        ph.launch()
        ph.home()
        if not live_ready():
            if not until(live_ready, 45, 1):
                raise NotRun(f"the phone's live line did not come up listing {PC_NAME} within 45 s")
            setup.append("waited for phone live line")
        if ph.sounding():
            try:
                ph.play_on(PC_NAME)
            except Exception:  # noqa: BLE001 - judged below
                pass
            until(lambda: not ph.sounding(), 12, .5)
            setup.append(f"handed active phone playback to {PC_NAME}")
        if not (pc.sounding(1) and pc.song() in ("Hour One", "Hour Two", "Hour Three")):
            pc.open_album("Long Hours")
            pc.play_row("Hour One")
            setup.append("started Hour One on PC")
            if not until(lambda: pc.song() == "Hour One", 10):
                # The phone is the host (it played last, in C3 to C5): the PC's play went to it
                # ("Playing on <phone>"). Taken to the PC with Connect's This computer.
                pc.connect("This computer")
                time.sleep(1)
                pc.close_connect()
                setup.append("took host on PC via Connect")
                if not until(lambda: pc.sounding(1) and pc.song() in ("Hour One", "Hour Two"), 15):
                    raise NotRun(f"could not start Long Hours on the PC ({pc.song() or 'quiet'}; the phone "
                                 f"{ph.session()})")
        else:
            setup.append(f"PC already playing {pc.song()}")
        if not until(lambda: ph.now_playing()["line"] == f"Playing on {PC_NAME}", 12, 1):
            # Phone stayed on its own local session (e.g. after C5's offline play): explicitly
            # follow the PC from the phone's Devices list, then ensure Long Hours plays on the PC.
            try:
                ph.play_on(PC_NAME)
                setup.append(f"picked {PC_NAME} on phone Devices")
            except Exception:  # noqa: BLE001 - judged below
                pass
            if not until(lambda: ph.now_playing()["line"] == f"Playing on {PC_NAME}", 20, 1):
                raise NotRun(f"the phone does not show 'Playing on {PC_NAME}' ({ph.now_playing()})")
            if not (pc.sounding(1) and pc.song() in ("Hour One", "Hour Two", "Hour Three")):
                pc.open_album("Long Hours")
                pc.play_row("Hour One")
                if not until(lambda: pc.sounding(1) and pc.song() in ("Hour One", "Hour Two"), 15):
                    raise NotRun(f"could not start Long Hours on the PC after phone Devices switch ({pc.song() or 'quiet'})")
                setup.append("restarted Hour One on PC")
        setup.append(f"phone following {PC_NAME}")
        ph.home()
        screen_off()
        before = state()
        m = mark()
        t = trip(["titles:root", "titles:home", "queue", "wait:1000"])
        shown = (f"the car's player: {t.steps[-1][2] if t.steps else 'nothing said'}; Home "
                 f"{titles(t.titles.get('home'))}")
        t = trip(["play", "wait:3000"])
        after_play = state()
        play_sent = sent(m)
        m = mark()
        was = pc.song()
        t2 = trip(["next", "wait:4000"])
        after_next = state()
        next_sent = sent(m)
        record = (f"setup: {', '.join(setup)}; before: {before}; {shown}; car Play -> {after_play}; the phone's live line meanwhile: "
                  f"{', '.join(play_sent) or 'nothing'}; car Next (PC was on {was or 'nothing'}) -> {after_next}; live "
                  f"line: {', '.join(next_sent) or 'nothing'}; the car saw after Next: {t2.steps[-1][2] if t2.steps else '-'}")
        try:
            pc.key("space", "pause the PC after the record") if pc.sounding(1) else None
            stop_playing()
        except Exception:  # noqa: BLE001 - a record is kept whatever the tidying does
            pass
        raise Record(record)

    # ---- C8 (P77) ------------------------------------------------------------------------
    PROBE = "org.medianexus.carprobe"
    SILENT_FOR = 40           # s: the car plugged in with nothing bound (the record says so at 30 s)

    def car_section():
        """The Diagnostics page's "Car" section, as the person would read it."""
        ph.home()
        ph.tap("Home")
        ph.tap("Settings", 6)
        # The tabs scroll sideways, About last: the row swiped to its end first.
        if ph.find("About", 2) is None:
            tab = ph.find("Storage", 6)
            if tab is not None:
                _, y = ph.point(tab)
                ph.sh(f"input swipe 900 {y} 100 {y} 300")
                time.sleep(1)
        ph.tap("About", 6)
        time.sleep(1)
        if ph.find("What is sent", 3) is None:
            ph.sh("input swipe 500 1600 500 400 300")
            time.sleep(1)
        ph.tap("What is sent", 10)
        node = ph.find("Car (kept on this phone", 15, contains=True)
        text = (node.get("text") or "") if node is not None else ""
        evidence("diagnostics-page.txt", text or "(no Car section on the page)")
        ph.back()
        time.sleep(.5)
        ph.back()
        return text

    def sessions(text):
        """The sessions in the section, newest first, each its own lines."""
        out, current = [], None
        for line in text.splitlines():
            if line.startswith("  Session "):
                current = [line]
                out.append(current)
            elif current is not None and line.startswith("    "):
                current.append(line)
            elif not line.startswith("    "):
                current = None
        return out

    def stand_in(name):
        """A debug build's stand-in for Android Auto (playback/DebugHosts): the app takes the
        probe's car-connection answer as Android Auto's. A release build has none, and never
        sees the rig's car (only Android Auto's own provider is believed)."""
        said = ph.sh(f"am broadcast -n org.medianexus.music/.playback.DebugControl --es car_controller '{name}'")
        return "car stand-in:" in said

    def car_record():
        if not stand_in(PROBE):
            raise NotRun("the phone app is a release build: it believes only Android Auto's own car-connection "
                         "provider, so it never sees the rig's car. C8 is walked on the car record build "
                         "(-PnexusMinifiedDebug=true; walks/line's car-record set).")
        try:
            return car_record_seen()
        finally:
            # Unplug while the stand-in is still trusted so CarPresence reads NOT_CONNECTED
            # before the stand-in is cleared; then restore the rig's car-connection provider.
            car.connected(False)
            time.sleep(1)
            stand_in(" ")
            car.connected(True)

    def car_record_seen():
        car.connected(False)
        time.sleep(3)
        # One: the car plugged in, the probe connects and opens Home; unplugged.
        ph.launch()
        time.sleep(2)
        car.connected(True)
        time.sleep(2)
        trip(["titles:root", "titles:home", "wait:2000"])
        time.sleep(2)
        car.connected(False)
        time.sleep(3)
        # Two: the car plugged in, the app running (in front), and nothing binds for 40 s.
        ph.launch()
        time.sleep(2)
        car.connected(True)
        time.sleep(SILENT_FOR)
        car.connected(False)
        time.sleep(3)
        text = car_section()
        if not text:
            raise Fail("no 'Car (kept on this phone ...' section on the Diagnostics page")
        found = sessions(text)
        if len(found) < 2:
            raise Fail(f"{len(found)} car session(s) in the section, not at least 2: {text[:600]}")
        silent, bound = "\n".join(found[0]), "\n".join(found[1])
        wants = [
            ("the silent session", silent, "Car apps: NONE connected to Nexus Music or asked for its library in this session"),
            ("the silent session", silent, "no car app has connected to Nexus Music or asked for its library"),
            ("the silent session", silent, "car session ended after"),
            ("the probe's session", bound, f"connection from {PROBE}: let in"),
            ("the probe's session", bound, f"the library's top folder asked for by {PROBE}"),
            ("the probe's session", bound, f"folder Home asked for by {PROBE}: answered with"),
            ("the probe's session", bound, "car session ended after"),
            ("the page", text, "The app's detailed log, kept on this phone across updates"),
        ]
        missing = [f"{where}: {want!r}" for where, part, want in wants if want not in part]
        if "no car app has connected" in bound:
            missing.append("the probe's session says no car app connected")
        # P81: a folder's line says what its slowest call waited on.
        if "its slowest call: " not in bound:
            missing.append("the probe's session: no folder's 'its slowest call: ...' line")
        # Nothing private or of the code: no class name, no address, no title of the library.
        titles = {name for artist, album, _, tracks in library.ALBUMS for name in (artist, album, *(t[0] for t in tracks))}
        titles.add(CAR_PLAYLIST[0])
        private = re.compile(r"\b(?:[a-z_][a-z0-9_]*\.)+[A-Z][\w$]*|\b\w+(?:Exception|Error)\b|https?://|\blocalhost\b|"
                             r"\b\d{1,3}(?:\.\d{1,3}){3}\b|\b[\w-]+\.(?:org|com|net|lan|local|internal)\b|\w@\w|"
                             + "|".join(rf"\b{re.escape(t)}\b" for t in sorted(titles)))
        leaks = [f"{line.strip()!r} ({hit.group(0)!r})" for session in found for line in session
                 if (hit := private.search(line))]
        if leaks:
            missing.append("lines holding a class name, an address or a title: " + "; ".join(leaks[:5]))
        if missing:
            raise Fail(f"the Car section is not right ({'; '.join(missing)}): {text[:900]}")
        slowest = next(line.strip() for line in found[1] if "its slowest call: " in line)
        return (f"the Car section shows the silent session and the probe's, newest first: {found[0][0].strip()} / "
                f"{found[1][0].strip()}; {slowest!r}; no class name, address or title in its "
                f"{sum(len(x) for x in found)} lines")

    return [
        ("C1", "The car connects with the app not running: Home and Playlists", NEEDS, cold_home),
        ("C2", "Server out of reach as the car connects, back 45 s later: lists return by themselves (P73)", NEEDS, server_returns),
        ("C3", "A song chosen in a playlist in the car plays; Next and Pause", NEEDS, play_from_playlist),
        ("C4", "The order row in the car changes the order played", NEEDS, order_row),
        ("C5", "Offline: the car shows the downloads and plays one", NEEDS, offline_downloads),
        ("C7", "The car's search: online, and from the phone when offline", NEEDS, search),
        ("C6", "Record: the car while the phone follows the PC (one-host linking)", NEEDS + ["pc", "linked"], following),
        ("C8", "The car record on the Diagnostics page: a session with the car app, and one where it never binds", NEEDS, car_record),
    ]
