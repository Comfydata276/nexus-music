"""The backend set (K2, in place of tests/e13a): Windows alone, the breaker (`standins/breaker.py`)
before every Nexus call from bring-up. B1 to B6 break the backend's side one way each; B7 changes
the music login while it can't be reached; B8 (last: it ends signed out) signs this PC out from
another device while in Offline mode. Verdicts: the breaker's log of the calls it met, the music
log, the backend's data and the sound; the screen for the words a person reads."""
import json
import re
import time
import urllib.request

import rig
from checks.recap import backend_data
from config import PC_NAME, PEOPLE
from walk import Fail, NotRun, until

BREAKS = [("B1", "refused", "the proxy's 502 page"), ("B2", "absent", "another site's 404 page"),
          ("B3", "ended", "a 401 page for every call"), ("B4", "saturated", "a 503 after 10 s, its body slow"),
          ("B5", "half", "a body cut short"), ("B6", "stalled", "calls taken and never answered")]
ROW = re.compile(r"Nexus server: (connected|not reachable since \d\d:\d\d)")
WITHIN = 90                                   # seconds to notice, and to be connected again
HOURS = ["Hour One", "Hour Two", "Hour Three", "Hour Four"]
CHIPS = {"Appearance": 344, "Playback": 440, "Sound": 519, "Storage": 594, "Account": 676, "About": 752}
SESSIONS = ("SELECT d.id, s.id FROM sessions s JOIN devices d ON d.id = s.device JOIN accounts a "
            "ON a.number = d.account WHERE a.email = ? AND d.name = ?")


def backend_checks(w):
    pc, run, wren = w.pc, w.run, PEOPLE["wren"]
    api = f"http://127.0.0.1:{run.backend}/nexus/api/"

    def set_mode(mode):
        (run.controls / "breaker-mode").write_text(mode)
        time.sleep(0.5)

    def met(since, mode=""):
        log = run.evidence / "breaker.log"
        rows = [line.split() for line in log.read_text().splitlines()] if log.exists() else []
        return [r[3] for r in rows if len(r) > 3 and float(r[0]) >= since and r[1] != "mode" and r[1].startswith(mode)]

    def settings(section):
        """Settings (Ctrl+,) at `section`: its chip placed from whichever chip is read."""
        opened = lambda: pc.words("Settings", box=(260, 40, 600, 130))  # noqa: E731
        pc.key("Escape")
        for _ in range(3):
            if not opened():
                pc.key("ctrl+comma", "Settings")
                until(opened, 4, 0.5)
        lines = pc.ocr()
        found = [(name, at) for name in CHIPS if (at := pc.words(name, box=(260, 130, 900, 180), lines=lines))]
        if not found:
            raise NotRun(f"Settings did not open with its sections (for {section})")
        pc.click((CHIPS[section] + found[0][1][0] - CHIPS[found[0][0]], found[0][1][1]), f"Settings: {section}")
        time.sleep(1.5)

    def row():
        found = ROW.search(pc.text())
        return found[0] if found else ""

    def connected(what):
        settings("Account")
        if not until(lambda: row().endswith("connected"), WITHIN, 2):
            raise NotRun(f"not connected {what}: {row() or pc.text()[:120]!r}")

    def signed_in():
        return "Signed in as" in (text := pc.text()) and "Sign in to Nexus Music" not in text

    def broken(mode, what):
        def check():
            now = pc.song() if pc.sounding() else None
            if now not in HOURS[:-1]:
                pc.open_album("Long Hours")
                pc.play_row("Hour One")
                if not until(lambda: pc.song() == "Hour One", 20, 0.5):
                    raise NotRun("Hour One did not start before the break")
                now = "Hour One"
            connected("before the break")
            since, want = time.time(), HOURS[HOURS.index(now) + 1]
            set_mode(mode)
            try:
                pc.key("ctrl+Right", "Next")
                sounded = until(lambda: pc.song() == want, 20, 0.5)
                down = until(lambda: "not reachable" in row(), WITHIN, 2)
                took, said, signed = time.time() - since, row(), signed_in()
                pc.shot(w.out / "evidence" / w.current / "1-broken.png")
            finally:
                set_mode("pass")
            back = time.time()
            again = until(lambda: row().endswith("connected"), WITHIN, 2)
            pc.shot(w.out / "evidence" / w.current / "2-back.png")
            seen = (f"{what}: {len(met(since, mode))} calls met it; said {said!r} {took:.0f} s after; {want} "
                    f"{'sounded' if sounded else 'did NOT sound'}; {'still' if signed else 'NOT'} signed in; "
                    + (f"connected {time.time() - back:.0f} s after it was back" if again else "not connected again"))
            if not met(since, mode):
                raise NotRun("the breaker met no call while broken: " + seen)
            if not (down and sounded and signed and again):
                raise Fail(seen)
            return seen
        return check

    def new_music_password(old, new):
        def nd(method, path, body, token=""):
            with rig.OPENER.open(urllib.request.Request(f"http://127.0.0.1:{run.navidrome}{path}", json.dumps(body).encode()
                                 if body else None, {"Content-Type": "application/json", "x-nd-authorization": f"Bearer {token}"},
                                 method=method)) as answer:
                return json.loads(answer.read() or b"null")
        user = wren["music"][0]
        token = nd("POST", "/auth/login", {"username": user, "password": old})["token"]
        me = next(u for u in nd("GET", "/api/user", None, token) if u["userName"] == user)
        nd("PUT", f"/api/user/{me['id']}", {**me, "password": new, "currentPassword": old, "changePassword": True}, token)
        owner, *session = rig.on_backend(run)
        number = owner["person"]["id"]
        rig.admin_change(run, session, "set-music-login", {"set_music_login": number},
                         {"account": number, "name": user, "password": new})

    def music_login():
        connected("before the break")
        since = time.time()
        set_mode("refused")
        try:
            if not until(lambda: "not reachable" in row(), WITHIN, 2):
                raise NotRun(f"the row did not say the backend can't be reached: {row()!r}")
            pc.open_album("Copper Rooms")             # never played: it must ask the music server
            new_music_password(wren["music"][1], "Tester-walk-renewed-1")
            pc.play_row("Copper One")
            settings("Account")
            renewing, signed = until(lambda: "needs renewing" in pc.text(), 60, 2), signed_in()
            pc.shot(w.out / "evidence" / w.current / "1-renewing.png")
        finally:
            set_mode("pass")
        back = time.time()
        again = until(lambda: row().endswith("connected") and "needs renewing" not in pc.text(), WITHIN, 2)
        asks = [path for path in met(back) if path == "/nexus/api/music-login"]
        pc.open_album("Glasswork")
        pc.play_row("Glass Harbour")
        sounded = until(lambda: pc.song() == "Glass Harbour", 20, 0.5)
        pc.shot(w.out / "evidence" / w.current / "2-renewed.png")
        seen = (f"while it could not be reached ({len(met(since, 'refused'))} calls met the 502): "
                f"{'said' if renewing else 'did NOT say'} it needs renewing, {'still' if signed else 'NOT'} signed in; "
                f"back: {'connected, the words gone' if again else 'NOT connected or still renewing'}, the music login "
                f"asked for {len(asks)} times, Glass Harbour {'sounded' if sounded else 'did NOT sound'}")
        if not (renewing and signed and again and len(asks) == 1 and sounded):
            raise Fail(seen)
        return seen

    def offline(on):
        settings("Storage")
        title = until(lambda: pc.words("Offline mode", box=pc.PAGE), 6, 0.5)
        if not title:
            raise NotRun("no Offline mode row in Settings, Storage")
        pc.click((789, title[1] + 20), f"Offline mode {'on' if on else 'off'}")   # its switch
        if not until(lambda: pc.settings().get("offline") is on, 10, 0.5):
            raise NotRun(f"Offline mode did not turn {'on' if on else 'off'} (settings.json)")

    def offline_forced_out():
        connected("before Offline mode")
        offline(True)
        since, ours = time.time(), backend_data(w, SESSIONS, wren["email"], PC_NAME)
        if not ours:
            raise NotRun("this PC holds no session on the backend")
        _, head, signed = rig.on_backend(run, "Walk phone", "phone", admin=False)
        rig.post(api + "force-out", {"head": head, "device": ours[0][0], "session": ours[0][1]}, signed)
        if backend_data(w, SESSIONS, wren["email"], PC_NAME):
            raise NotRun("the backend still holds this PC's session after the other device's force-out")
        time.sleep(30)
        music = [line for line in (run.evidence / "music.log").read_text().splitlines()
                 if float(line.split()[0]) >= since and line.split()[2] == "pc"]
        nexus, kept = met(since), "Sign in to Nexus Music" not in pc.text()
        pc.shot(w.out / "evidence" / w.current / "1-offline.png")
        offline(False)
        told = until(lambda: "was signed out of Nexus Music" in pc.text(), 60, 1)
        downloads = "downloads are still here" in pc.text()
        pc.shot(w.out / "evidence" / w.current / "2-told.png")
        seen = (f"offline 30 s after the force-out: {len(nexus)} Nexus calls {nexus[:3]}, {len(music)} music calls, "
                f"{'nothing changed' if kept else 'the sign-in form shown'}; Offline off: "
                f"{'told' if told else 'NOT told'} it was signed out" + ("" if downloads else ", NOT that downloads stay"))
        if nexus or music or not (kept and told and downloads):
            raise Fail(seen)
        return seen

    return [(id, f"Windows: the backend's side broken ({what}): plays, says so, stays signed in, comes back", ["pc"],
             broken(mode, what)) for id, mode, what in BREAKS] + [
        ("B7", "Windows: the music login changed while the backend can't be reached: says so, renewed once when back",
         ["pc"], music_login),
        ("B8", "Windows: signed out by another device in Offline mode: nothing sent; told when Offline goes off",
         ["pc"], offline_forced_out)]
