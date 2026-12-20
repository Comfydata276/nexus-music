"""The recap set (C53): Windows alone, the recap notice left open at sign-in. R1 presses Accept
with the Nexus backend stopped behind the front (so the front answers 502, as the owner's proxy
does), keeps the pictures of what the dialog says, starts the backend again, and times the return to accepted while pressing Accept every 7.5 s (as the walk that
found the fault did); then plays a song and looks for it in the backend's own data, in the new
form.

R3 (C61, K4) is Accept, then Later while it works: the backend stopped (one press ends in
"couldn't reach", so the address must be checked again), then the front frozen (the check
hangs, so the Accept is held behind it), Accept, and Later at once. With everything back, the
server's record must still say no notice accepted. Later closes the notice, which R1 and R2
need open, so R3 comes last; R1 before it accepts, so R3 first sets the account back to "not
accepted" in the stand-in backend's data, opens Settings, About (whose row is read again every
15 s while in view) and waits for the app to open the notice again.

Verdicts come from what the app cannot fake by drawing: the backend's record of the account's
accepted notice version and its listening rows (copied out of the stand-in's data volume). The
screen is read for the dialog's words and to find Accept."""
import shutil
import sqlite3
import subprocess
import tempfile
import time
from pathlib import Path

import rig
from breaks import paused, stopped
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

    def not_open(why):
        """NOT RUN for C53's notice not open. At a server that takes recap choices (A2) it never
        is: there the reason says so, read off the notice that is open instead."""
        if pc.choice_open():
            return NotRun("this server takes recap choices (A2): its notice is 'Your yearly recap', which has "
                          "no Accept, and C53's notice that these checks press is never offered (the set must be "
                          "written again for A2's notice)")
        return NotRun(why)

    def accept_while_away():
        folder = w.out / "evidence" / "R1"
        lines = pc.ocr()
        if not pc.recap_open(lines):
            raise not_open("the recap notice is not open after sign-in")
        button = pc.recap_button(lines)
        if not button:
            raise NotRun("could not place the notice's Accept")
        if accepted_version() != 0:
            raise NotRun("the account had accepted a notice before the check")
        pc.shot(folder / "0-notice.png")
        w.arm()
        seen = []
        stop, start = stopped("backend")
        stop(w, w.args)
        try:
            front = rig.front_status(w.run)
            seen.append(f"the front answers {front[0]!r} {front[1][:24]!r}")
            pc.click(button, "the recap notice's Accept")
            pressed = time.monotonic()
            said = until(lambda: pc.recap_words(button), 6, 0.5)
            seen.append(f"pressed with the backend stopped: {said!r}")
            pc.shot(folder / "1-pressed.png")
            cant = until(lambda: "reach" in pc.recap_words(button) and pc.recap_words(button), 75, 0.5)
            if not cant:
                raise Fail("no word that the server couldn't be reached within 75 s of Accept, the backend stopped: "
                           + "; ".join(seen))
            seen.append(f"then {cant!r} {time.monotonic() - pressed:.1f} s after the press")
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
                raise Fail("the notice closed with the backend stopped")
            # The harder return: nothing of the app's waits at the backend when it comes back
            # (its check from that press has failed too), so the next press must ask afresh.
            cant = until(lambda: "reach" in pc.recap_words(button) and pc.recap_words(button), 30, 1)
            if not cant:
                raise Fail("the second press did not end in the server couldn't be reached: " + "; ".join(seen))
            seen.append(f"then {cant!r} again")
        finally:
            start(w, w.args)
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

    def held_while_hanging():
        """R2: the backend paused (answers never come; each call ends at its own deadline): one
        press, then hands off. The press must end in words within the hold's 60 s limit, and
        nothing may be accepted, also after the backend is back."""
        folder = w.out / "evidence" / "R2"
        button = pc.recap_button()
        if not pc.recap_open() or not button:
            raise not_open("the recap notice is not open with Accept placed")
        if accepted_version() != 0:
            raise NotRun("the account had accepted a notice before the check")
        w.arm()
        pause, resume = paused("backend")
        pause(w, w.args)
        seen = []
        try:
            pc.click(button, "the recap notice's Accept (backend hanging)")
            pressed = time.monotonic()
            words, last, changes = None, None, []
            while time.monotonic() - pressed < 75:
                now = pc.recap_words(button)
                if now != last:
                    changes.append(f"{time.monotonic() - pressed:.1f} s {now!r}")
                    last = now
                if "reach" in now:
                    words = now
                    break
                time.sleep(0.5)
            pc.shot(folder / "1-ended.png")
            seen.append("; ".join(changes))
            if not words:
                raise Fail("the press did not end in words within 75 s, the backend hanging: " + "; ".join(seen))
            took = time.monotonic() - pressed
            (folder / "times.txt").write_text(f"press_to_words_s {took:.1f}\n" + "\n".join(changes) + "\n")
        finally:
            resume(w, w.args)
        time.sleep(20)
        version = accepted_version()
        if version != 0:
            raise Fail(f"accepted (version {version}) with no press after the backend came back: " + "; ".join(seen))
        if not pc.recap_open():
            raise Fail("the notice closed with nothing accepted: " + "; ".join(seen))
        seen.append(f"ended {took:.1f} s after the press; backend back 20 s, nothing accepted (version 0)")
        return "; ".join(seen)

    def later_while_it_works():
        """R3 (K4): an Accept made for a press that Later has ended is never written."""
        folder = w.out / "evidence" / "R3"
        seen = []
        if accepted_version() != 0:
            # (R1 accepted it.) As an admin would; the app reads the notice again while About's
            # row is in view (C64, every 15 s), and opens the notice by itself.
            rig.set_recap_notice(w.run, email, 0)
            seen.append("the account set back to not accepted")
            pc.key("Escape")
            pc.key("ctrl+comma", "Settings")
            about = until(lambda: pc.words("About"), 10, 0.5)
            if about:
                pc.click(about, "About (Settings)")
        if not until(lambda: pc.recap_open() and pc.recap_button(), 90, 2):
            raise not_open("the recap notice is not open with Accept placed")
        button = pc.recap_button()
        if accepted_version() != 0:
            raise NotRun("the account had accepted a notice before the check")
        w.arm()
        stop, start = stopped("backend")
        freeze, thaw = paused("front")
        stopped_now = frozen = False
        try:
            # 1. One press with the backend stopped: the front's 502 ends it in words, and the
            # address must be checked again before anything more is sent.
            stop(w, w.args)
            stopped_now = True
            pc.click(button, "the recap notice's Accept (backend stopped)")
            cant = until(lambda: "reach" in pc.recap_words(button) and pc.recap_words(button), 75, 0.5)
            if not cant:
                raise NotRun("the first press, the backend stopped, did not end in words within 75 s")
            seen.append(f"first press, backend stopped: {cant!r}")
            # A person's wait asks at most one check per 15 s (C32): the next press asks afresh.
            time.sleep(16)
            # 2. The front frozen: the check the next press asks hangs; the Accept is held.
            freeze(w, w.args)
            frozen = True
            pc.click(button, "the recap notice's Accept (front frozen)")
            time.sleep(1.5)
            working = pc.recap_words(button)
            pc.shot(folder / "1-working.png")
            seen.append(f"pressed, the check hanging: {working!r}")
            if "reach" in working:
                raise NotRun("the press ended before Later could be pressed: " + "; ".join(seen))
            lines = pc.ocr()
            later = pc.words("Later", box=(575 - 340, button[1] - 20, button[0] - 20, button[1] + 20), lines=lines)
            pc.click(later or (button[0] - 120, button[1]), "the recap notice's Later (while it works)")
            closed = until(lambda: not pc.recap_open(), 5, 0.5)
            pc.shot(folder / "2-later.png")
            seen.append("Later " + ("closed the notice" if closed else "left the notice open"))
        finally:
            if frozen:
                thaw(w, w.args)
            if stopped_now:
                start(w, w.args)
        back = time.monotonic()
        time.sleep(30)
        version = accepted_version()
        seen.append(f"everything back {time.monotonic() - back:.0f} s: server's accepted version {version}")
        (folder / "seen.txt").write_text("\n".join(seen) + "\n")
        if version != 0:
            raise Fail("Later was pressed while the Accept was held, and the server's record says accepted: "
                       + "; ".join(seen))
        if not closed:
            raise Fail("Later did not close the notice: " + "; ".join(seen))
        return "; ".join(seen)

    return [("R2", "Windows: one Accept with the backend hanging ends in words, within the 60 s hold", ["pc"],
             held_while_hanging),
            ("R1", "Windows: recap Accept with the backend stopped (the front answers 502), then back", ["pc"],
             accept_while_away),
            ("R3", "Windows: recap Accept, then Later while it works: nothing is accepted", ["pc"],
             later_while_it_works)]
