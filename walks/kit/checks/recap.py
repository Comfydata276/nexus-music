"""The recap set (C53): Windows alone, the recap notice left open at sign-in. R1 presses Accept
with the Nexus backend paused, keeps the pictures of what the dialog says, brings the backend
back, and times the return to accepted while pressing Accept every 7.5 s (as the walk that
found the fault did); then plays a song and looks for it in the backend's own data, in the new
form.

Verdicts come from what the app cannot fake by drawing: the backend's record of the account's
accepted notice version and its listening rows (copied out of the stand-in's data volume). The
screen is read for the dialog's words and to find Accept."""
import shutil
import sqlite3
import subprocess
import tempfile
import time
from pathlib import Path

from breaks import paused
from config import PEOPLE
from walk import Fail, NotRun, until
from windows import SIZE

PRESS_EVERY = 7.5          # seconds between presses on Accept, as in the walk that found the fault
SIZES = ((820, 560), (1143, 746))


def backend_data(w, query, *params):
    """One query on a copy of the stand-in backend's database (taken while it runs: WAL kept)."""
    with tempfile.TemporaryDirectory() as folder:
        tar = subprocess.run(["docker", "run", "--rm", "-v", f"{w.run.name('data')}:/data:ro", "alpine:3.20",
                              "tar", "-C", "/data", "-cf", "-", "."], capture_output=True, check=True).stdout
        subprocess.run(["tar", "-C", folder, "-xf", "-"], input=tar, check=True)
        found = list(Path(folder).rglob("nexus.db"))
        if not found:
            raise NotRun("no nexus.db in the backend's data")
        with sqlite3.connect(found[0]) as db:
            return db.execute(query, params).fetchall()


def recap_checks(w):
    pc = w.pc
    email = PEOPLE["wren"]["email"]

    def accepted_version():
        rows = backend_data(w, "SELECT recap_notice_version FROM accounts WHERE email = ?", email)
        return rows[0][0] if rows else None

    def recap_rows():
        rows = backend_data(w, "SELECT count(*) FROM listening_events e JOIN accounts a ON a.number = e.account "
                               "WHERE a.email = ? AND e.raw_event IS NOT NULL", email)
        return rows[0][0]

    def accept_while_away():
        folder = w.out / "evidence" / "R1"
        lines = pc.ocr()
        if not pc.recap_open(lines):
            raise NotRun("the recap notice is not open after sign-in")
        button = pc.recap_button(lines)
        if not button:
            raise NotRun("could not place the notice's Accept")
        if accepted_version() != 0:
            raise NotRun("the account had accepted a notice before the check")
        pc.shot(folder / "0-notice.png")
        w.arm()
        seen = []
        pause, resume = paused("backend")
        pause(w, w.args)
        try:
            pc.click(button, "the recap notice's Accept")
            said = until(lambda: pc.recap_words(button), 6, 0.5)
            seen.append(f"pressed with the backend paused: {said!r}")
            pc.shot(folder / "1-pressed.png")
            cant = until(lambda: "reach" in pc.recap_words(button) and pc.recap_words(button), 45, 1)
            if not cant:
                raise Fail("no word that the server couldn't be reached within 45 s of Accept, the backend paused: "
                           + "; ".join(seen))
            seen.append(f"then {cant!r}")
            for width, height in SIZES:
                pc.resize(width, height)
                pc.shot(folder / f"2-unreached-{width}x{height}.png")
            pc.resize(*SIZE)
            if pc.recap_button() != button:
                seen.append(f"(Accept read at {pc.recap_button()} after the sizes, {button} before)")
            # Again while still away: asks, says so, and says it couldn't reach again.
            pc.click(button, "the recap notice's Accept (still away)")
            again = until(lambda: pc.recap_words(button), 4, 0.5)
            pc.shot(folder / "3-pressed-again.png")
            seen.append(f"pressed again while away: {again!r}")
            if not pc.recap_open():
                raise Fail("the notice closed with the backend paused")
            # The harder return: nothing of the app's waits at the backend when it comes back
            # (its check from that press has failed too), so the next press must ask afresh.
            cant = until(lambda: "reach" in pc.recap_words(button) and pc.recap_words(button), 30, 1)
            if not cant:
                raise Fail("the second press did not end in the server couldn't be reached: " + "; ".join(seen))
            seen.append(f"then {cant!r} again")
        finally:
            resume(w, w.args)
        back = time.monotonic()
        presses, next_press, took = 0, back, None
        while time.monotonic() - back < 300:
            if not pc.recap_open():
                took = time.monotonic() - back
                break
            if time.monotonic() >= next_press:
                pc.click(button, "the recap notice's Accept (backend back)")
                presses += 1
                next_press += PRESS_EVERY
            time.sleep(0.3)
        if took is None:
            pc.shot(folder / "4-still-open.png")
            raise Fail(f"still open 300 s after the backend came back ({presses} presses): " + "; ".join(seen))
        pc.shot(folder / "4-accepted.png")
        version = until(accepted_version, 10, 1)
        if not version or version < 4:
            raise Fail(f"the notice closed {took:.1f} s after the backend came back, but the server's record says "
                       f"version {version}")
        seen.append(f"accepted {took:.1f} s after the backend came back ({presses} presses; server: version {version})")
        # One play, in the new form, on the stand-in.
        before = recap_rows()
        pc.open_album("Long Hours")
        pc.play_row("Hour One")
        if until(pc.song, 15) != "Hour One":
            raise Fail("Hour One did not sound after the notice was accepted: " + "; ".join(seen))
        rows = until(lambda: (n := recap_rows()) > before and n, 120, 5)
        pc.key("space", "pause")
        if not rows:
            raise Fail("no row in the new form reached the backend within 120 s of playing: " + "; ".join(seen))
        seen.append(f"{rows - before} row(s) in the new form on the backend after one play")
        (folder / "times.txt").write_text(f"back_to_accepted_s {took:.1f}\npresses {presses}\n")
        return "; ".join(seen)

    return [("R1", "Windows: recap Accept with the backend paused, then back", ["pc"], accept_while_away)]
