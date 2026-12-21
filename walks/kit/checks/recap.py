"""The recap set: Windows alone, the yearly recap notice left open at sign-in.

At a server that takes recap choices (A2, the line's since 20 Dec 2026) the notice is "Your
yearly recap", with Read what is recorded, Switch off and OK (KIT-RECAP-WIN, O6, 21 Dec; C53's
Later / Accept notice, which the set walked before, is never offered there). Verdicts come from
what the app cannot fake by drawing: the backend's own record of the account's choice (told,
off) and its listening rows (copied out of the stand-in's data volume). The screen is read for
the notice's words and to place its buttons.

R2 (first, the account never told): OK with the backend paused (calls hang to their deadlines).
The press must end within 75 s: the notice saying it was not saved, or the notice gone while
the state is not known. With the backend back, within 60 s the screen must agree with the
server's record: told, and the notice gone; or not told, and the notice open.

R1: OK with the backend stopped behind the front (the front answers 502, as the owner's proxy
does): the notice must say it couldn't be saved, within 75 s, and stay open (pictures also at
820x560 and 1143x746); OK again while away says so again. With the backend back, OK every 7.5 s
until the notice goes (300 s at most): the server's record must say told, and one song played
after it must reach the backend in the new (recap) form.

R3 (last): the account set back to never told in the stand-in's data, and Settings, About open
until the app shows the notice again. Read what is recorded opens what is recorded and settles
nothing: Done brings the notice back, the record still never told. Then Switch off: the notice
goes, the record says off (never told), and one song played after it reaches the backend in the
old form only."""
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

PRESS_EVERY = 7.5          # seconds between presses on OK once the backend is back
SIZES = ((820, 560), (1143, 746))
# Core's RECAP_NOT_SAVED, "That couldn't be saved, so nothing has changed. ...", as read: the
# apostrophe comes out either way, so only words the body never says are looked for.
NOT_SAVED = "be saved"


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

    def record():
        """The server's record of the account's choice: (told, off), each a time or None."""
        rows = backend_data(w, "SELECT recap_told_ms, recap_off_ms FROM accounts WHERE email = ?", email)
        return rows[0] if rows else (None, None)

    def said_record():
        told, off = record()
        return "never told" if (told, off) == (None, None) else f"told {told}, off {off}"

    def rows(old_form):
        """The account's listening rows on the backend: in the old form only (no recap row), or in
        the new (recap) form."""
        test = "IS NULL" if old_form else "IS NOT NULL"
        found = backend_data(w, "SELECT count(*) FROM listening_events e JOIN accounts a ON a.number = e.account "
                                f"WHERE a.email = ? AND e.raw_event {test}", email)
        return found[0][0]

    def not_open(why):
        """NOT RUN for A2's notice not open, with the reason: an older server's C53 notice, if that
        is what is open."""
        if pc.recap_open():
            return NotRun("this server offers C53's recap notice (Later / Accept), not A2's 'Your yearly recap' "
                          "these checks press: an older server")
        return NotRun(why)

    def open_untold(seen):
        """The notice open over a never-told account: set back in the stand-in's data if it was
        told (as an admin would), Settings, About opened so the app reads it again (every 15 s
        while in view), and waited for."""
        if record() != (None, None):
            rig.reset_recap_choice(w.run, email)
            seen.append("the account set back to never told")
            pc.key("Escape")
            pc.key("ctrl+comma", "Settings")
            about = until(lambda: pc.words("About"), 10, 0.5)
            if about:
                pc.click(about, "About (Settings)")
        if not until(lambda: pc.choice_open(), 90, 2):
            raise not_open("the yearly recap notice is not open")
        if record() != (None, None):
            raise NotRun(f"the account was not never told before the check ({said_record()})")

    def play_one(seen, what):
        pc.key("Escape")
        pc.open_album("Long Hours")
        pc.play_row("Hour One")
        if until(pc.song, 15) != "Hour One":
            raise Fail(f"Hour One did not sound after {what}: " + "; ".join(seen))

    def held_while_hanging():
        folder = w.out / "evidence" / "R2"
        seen = []
        if not until(lambda: pc.choice_open(), 10, 0.5):
            raise not_open("the yearly recap notice is not open after sign-in")
        if record() != (None, None):
            raise NotRun(f"the account was not never told before the check ({said_record()})")
        w.arm()
        pause, resume = paused("backend")
        pause(w, w.args)
        try:
            pc.choice_press("OK", why="(backend hanging)")
            pressed = time.monotonic()
            ended, last, changes = None, None, []
            while time.monotonic() - pressed < 75:
                lines = pc.ocr_notice()
                is_open = pc.choice_open(lines) or not pc.choice_gone()
                now = pc.choice_said(lines).split("listening data.")[-1].strip() if is_open else "(notice gone)"
                if now != last:
                    changes.append(f"{time.monotonic() - pressed:.1f} s {now!r}")
                    last = now
                if NOT_SAVED in now or not is_open:
                    ended = now
                    break
                time.sleep(0.5)
            pc.shot(folder / "1-ended.png")
            seen.append("; ".join(changes))
            if not ended:
                raise Fail("the press did not end within 75 s, the backend hanging: " + "; ".join(seen))
            (folder / "times.txt").write_text(f"press_to_end_s {time.monotonic() - pressed:.1f}\n" + "\n".join(changes) + "\n")
        finally:
            resume(w, w.args)
        back = time.monotonic()

        def agree():
            told, _ = record()
            showing = not pc.choice_gone()
            return (told is not None and not showing) or (told is None and showing)
        agreed = until(agree, 60, 3)
        told, off = record()
        showing = not pc.choice_gone()
        pc.shot(folder / "2-after.png")
        seen.append(f"{time.monotonic() - back:.0f} s after the backend came back: the server's record "
                    f"{said_record()}; the notice {'open' if showing else 'gone'}")
        (folder / "seen.txt").write_text("\n".join(seen) + "\n")
        if not agreed:
            raise Fail("the screen and the server's record disagree 60 s after the backend came back: " + "; ".join(seen))
        return "; ".join(seen)

    def ok_while_away():
        folder = w.out / "evidence" / "R1"
        seen = []
        open_untold(seen)
        pc.shot(folder / "0-notice.png")
        w.arm()
        stop, start = stopped("backend")
        stop(w, w.args)
        try:
            front = rig.front_status(w.run)
            seen.append(f"the front answers {front[0]!r} {front[1][:24]!r}")
            pc.choice_press("OK", why="(backend stopped)")
            pressed = time.monotonic()
            pc.shot(folder / "1-pressed.png")
            cant = until(lambda: NOT_SAVED in (s := pc.choice_said()) and s, 75, 0.5)
            if not cant:
                raise Fail("no word that it couldn't be saved within 75 s of OK, the backend stopped: "
                           + "; ".join(seen))
            seen.append(f"{cant[-80:]!r} {time.monotonic() - pressed:.1f} s after the press")
            for width, height in SIZES:
                pc.resize(width, height)
                pc.shot(folder / f"2-not-saved-{width}x{height}.png")
            pc.resize(*SIZE)
            pc.choice_press("OK", why="(still away)")
            time.sleep(4)
            pc.shot(folder / "3-pressed-again.png")
            if pc.choice_gone():
                raise Fail("the notice closed with the backend stopped: " + "; ".join(seen))
            cant = until(lambda: NOT_SAVED in pc.choice_said(), 30, 1)
            if not cant:
                raise Fail("the second press did not end in it couldn't be saved: " + "; ".join(seen))
            seen.append("pressed again while away: not saved again")
            if record() != (None, None):
                raise Fail(f"the server's record changed while it was away: {said_record()}; " + "; ".join(seen))
        finally:
            start(w, w.args)
        back = time.monotonic()
        presses, next_press, took = 0, back, None
        while time.monotonic() - back < 300:
            lines = pc.ocr_notice()
            if not pc.choice_open(lines) and pc.choice_gone():
                took = time.monotonic() - back
                break
            if time.monotonic() >= next_press:
                pc.choice_press("OK", lines, "(backend back)")
                presses += 1
                next_press += PRESS_EVERY
            time.sleep(0.3)
        if took is None:
            pc.shot(folder / "4-still-open.png")
            raise Fail(f"still open 300 s after the backend came back ({presses} presses): " + "; ".join(seen))
        pc.shot(folder / "4-saved.png")
        told = until(lambda: record()[0], 10, 1)
        if not told or record()[1] is not None:
            raise Fail(f"the notice went {took:.1f} s after the backend came back, but the server's record says "
                       f"{said_record()}")
        seen.append(f"saved {took:.1f} s after the backend came back ({presses} presses; server: told)")
        before = rows(old_form=False)
        play_one(seen, "OK")
        new = until(lambda: (n := rows(old_form=False)) > before and n, 120, 5)
        pc.key("space", "pause")
        if not new:
            raise Fail("no row in the new form reached the backend within 120 s of playing: " + "; ".join(seen))
        seen.append(f"{new - before} row(s) in the new form on the backend after one play")
        (folder / "times.txt").write_text(f"back_to_saved_s {took:.1f}\npresses {presses}\n")
        return "; ".join(seen)

    def read_then_switch_off():
        folder = w.out / "evidence" / "R3"
        seen = []
        open_untold(seen)
        w.arm()
        # Read what is recorded: the text opens, settles nothing, and Done brings the notice back.
        pc.choice_press("Read what is recorded")
        sheet = until(lambda: pc.words("What this server records") and pc.choice_gone(), 10, 0.5)
        pc.shot(folder / "1-read.png")
        if not sheet:
            raise Fail("Read what is recorded did not open what is recorded: " + pc.text()[:160])
        pc.key("Escape", "Done (what is recorded)")
        back = until(lambda: pc.choice_open(), 15, 0.5)
        pc.shot(folder / "2-back.png")
        if not back:
            raise Fail("the notice did not come back after Done on what is recorded: " + pc.text()[:160])
        if record() != (None, None):
            raise Fail(f"Read what is recorded changed the server's record: {said_record()}")
        seen.append("Read what is recorded opened the text; Done brought the notice back; still never told")
        # Switch off: the notice goes, the record says off, and a play goes in the old form only.
        pc.choice_press("Switch off")
        ended = until(lambda: "not saved" if NOT_SAVED in pc.choice_said() else pc.choice_gone() and "gone", 20, 0.5)
        if ended == "not saved":
            # Straight after the backend came back (R1 ended so), the server's check is out of
            # date: the press is not held, the notice says it couldn't be saved, and core asks
            # the check as a person waits (C32), at most once per 15 s. A person presses again.
            pc.shot(folder / "3-not-saved.png")
            seen.append("the first Switch off said it couldn't be saved (the server just back); pressed again 16 s later")
            time.sleep(16)
            pc.choice_press("Switch off", why="(again)")
            ended = until(lambda: pc.choice_gone() and "gone", 20, 0.5)
        gone = ended == "gone"
        pc.shot(folder / "3-switched-off.png")
        if not gone:
            raise Fail("the notice stayed open 20 s after Switch off: " + "; ".join(seen))
        off = until(lambda: record()[1], 10, 1)
        if not off or record()[0] is not None:
            raise Fail(f"after Switch off the server's record says {said_record()}: " + "; ".join(seen))
        seen.append("Switch off: the notice went; the server's record says off, never told")
        old, new = rows(old_form=True), rows(old_form=False)
        play_one(seen, "Switch off")
        arrived = until(lambda: rows(old_form=True) > old, 120, 5)
        pc.key("space", "pause")
        added = rows(old_form=False) - new
        if not arrived:
            raise Fail("no row in the old form reached the backend within 120 s of playing: " + "; ".join(seen))
        if added:
            raise Fail(f"{added} row(s) in the new form reached the backend after Switch off: " + "; ".join(seen))
        seen.append("one play after it: a row in the old form, none in the new")
        (folder / "seen.txt").write_text("\n".join(seen) + "\n")
        return "; ".join(seen)

    return [("R2", "Windows: the yearly recap notice's OK with the backend hanging ends, and the screen agrees "
                   "with the server after", ["pc"], held_while_hanging),
            ("R1", "Windows: the yearly recap notice's OK with the backend stopped (the front answers 502), then back",
             ["pc"], ok_while_away),
            ("R3", "Windows: the yearly recap notice's Read what is recorded settles nothing; Switch off records off",
             ["pc"], read_then_switch_off)]
