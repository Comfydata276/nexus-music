"""The deeds set (C61): Windows alone. Delete listening history with the right password while the
answers around it are spoiled, as an owner's proxy can:

- D1, D2, D5: the delete is done by the backend and its answer held back a few seconds;
  meanwhile the next other call (after Ctrl+Right starts a song; on the rig, the read of recent
  starts) is answered with a 404 page (D1) or a proxy's 502 page (D2), each declaring its true
  length, or a body cut short (D5: it declares more than it sends). Before C61 the delete's
  answer then came back "not current": the dialog closed with nothing said (Windows) or said
  "sign in again" (the phone).
- D3: the delete is done and its own answer replaced by a proxy's 502 page (R5): the app must
  find out from the server and say it was deleted.
- D4: the delete is answered with a proxy's 502 page and never reaches the backend (R5): the
  app must say what it saw ("nothing deleted yet") and never that it was deleted.
- D6: the delete is done and its answer held back; meanwhile the network is cut (the pacer, the
  Wine copy's only way to the servers, stopped: every connection closed, every new one refused,
  as when the Wi-Fi drops). The delete was written and its result lost (K2, K5): the app must
  end in words that say it is not known ("couldn't confirm"), or that it was done when another
  answer had already told core the life moved; never "nothing was deleted", and never stay at
  "Deleting…".

Each check after the first also shows that a song started after a delete is recorded: its
`history()` needs listening rows on the server within 60 s of a song starting (the closing
round's question on the old build, where D3 found none after D2).

All go through the deeds stand-in (`standins/deeds.py`), put before the backend for this set
only. Verdicts come from what the app cannot fake by drawing: the backend's own record of the
account's life and listening rows. The screen is read for the words the app says."""
import subprocess
import time

import rig
from checks.recap import backend_data
from config import PEOPLE
from walk import Fail, NotRun, until
from windows import SIZE

SIZES = ((820, 560), (1143, 746))
HOLD_S = 8     # the delete's answer held back: under core's 15 s bound for a call


def deeds_checks(w):
    pc = w.pc
    email = PEOPLE["wren"]["email"]
    log = w.run.evidence / "deeds.log"

    def life():
        rows = backend_data(w, "SELECT life FROM accounts WHERE email = ?", email)
        return rows[0][0] if rows else None

    def rows():
        found = backend_data(w, "SELECT count(*) FROM listening_events e JOIN accounts a ON a.number = e.account "
                                "WHERE a.email = ?", email)
        return found[0][0]

    def route(through):
        """The front's Nexus calls through the deeds stand-in (or straight to the backend again)."""
        import front
        if through and not rig.unit_active(w.run, "deeds"):
            rig.start_unit(w.run, "deeds", rig.KIT / "standins" / "deeds.py", w.run.state, w.run.deeds, w.run.backend)
            if not until(lambda: rig.unit_active(w.run, "deeds"), 10, 0.5):
                raise NotRun("the deeds stand-in did not start")
        (w.run.state / "front.conf").write_text(front.config(w.run, deeds=through))
        rig.sh("docker", "exec", w.run.name("front"), "nginx", "-s", "reload", "-c", "/state/front.conf")
        time.sleep(1)

    def control(name, text=""):
        w.run.controls.mkdir(parents=True, exist_ok=True)
        (w.run.controls / name).write_text(text)

    def clear_controls():
        for name in ("deed-hold", "deed-spoil-404", "deed-spoil-502", "deed-spoil-cut", "deed-own-502-done",
                     "deed-own-502-unsent"):
            (w.run.controls / name).unlink(missing_ok=True)

    def logged(since, words):
        if not log.exists():
            return None
        lines = [line for line in log.read_text().splitlines() if float(line.split(" ", 1)[0]) >= since]
        return next((line for line in lines if words in line), None)

    def history():
        """Some listening history on the server to delete, and a song playing (so that Ctrl+Right
        starts another, which sends events: the "other call" of D1 and D2)."""
        # Hour One again whenever a song must start: the album's other songs then follow it in
        # the queue, so the Ctrl+Right of D1, D2 and D5 always has a next song to start (six
        # checks run the four songs out).
        if not pc.sounding(1) or rows() == 0:
            pc.key("Escape")
            pc.open_album("Long Hours")
            pc.play_row("Hour One")
            if not until(lambda: pc.sounding(1), 15):
                raise NotRun("no sound 15 s after a double-click on Hour One")
        if not until(lambda: rows() > 0, 60, 2):
            raise NotRun("no listening rows on the server 60 s after a song started")

    # The middle of the window (the page, its sheets and the toast), read at twice the size:
    # the kit's usual whole-screen reading skips the password sheet's words altogether.
    MIDDLE = (150, 140, 850, 560)   # left, top, width, height on the screen

    def middle_tsv():
        pc.pin()
        x, y, width, height = MIDDLE
        img = pc.cmd("import", "-window", "root", "-crop", f"{width}x{height}+{x}+{y}", "+repage",
                     "-colorspace", "Gray", "-resize", "200%", "png:-", check=False).stdout
        if not img:
            return []
        out = subprocess.run(["tesseract", "stdin", "stdout", "--psm", "11", "tsv"], input=img, capture_output=True)
        words = []
        for row in out.stdout.decode(errors="replace").splitlines()[1:]:
            cells = row.split("\t")
            if len(cells) >= 12 and cells[11].strip():
                left, top, w_, h_ = (int(c) for c in cells[6:10])
                words.append((x + (left + w_ // 2) // 2, y + (top + h_ // 2) // 2 - pc.dy, cells[11].strip()))
        return words

    def screen_text():
        return " ".join(word for _, _, word in middle_tsv())

    def place_big(word):
        """Where `word` is (its middle, in the kit's click coordinates), or None."""
        return next(((x, y) for x, y, found in middle_tsv() if found.strip("|()") == word), None)

    def password_open():
        text = screen_text()
        return "Confirm your password" in text or "password to delete your listening history" in text

    def open_delete():
        """Settings (Ctrl+,), its Account section, Delete history…, then the password typed."""
        pc.key("Escape")
        # Ctrl+, opens Settings, or leaves it when it is open: pressed until its heading shows.
        sections = (260, 40, 900, 200)

        def settings():
            return pc.words("Settings", box=(260, 40, 600, 130))
        storage = settings()
        for turn in range(3):
            if storage:
                break
            if turn:
                # After a sheet closes, the window may hold no keyboard focus: a click on the
                # side bar's Home gives it back, as a person's would.
                home = pc.words("Home", box=(0, 100, 260, 260))
                if home:
                    pc.click(home, "Home (for the keyboard)")
                    time.sleep(0.8)
            pc.key("ctrl+comma", "Settings")
            storage = until(settings, 4, 0.5)
        if not storage:
            raise NotRun("Settings did not open (no sections read) after Ctrl+,")
        def found():
            # The label ends in "…", which the reading keeps on the word (or reads as "...").
            lines = pc.ocr()
            return next(filter(None, (pc.words(label, box=pc.PAGE, lines=lines) for label in
                                      ("Delete history…", "Delete history...", "Delete history"))), None)
        button = found()
        if not button:
            # The chips are not all read every time (a selected one seldom): Account is placed
            # from whichever is, as the row lays them out (middles 82 px after Storage, 77 before
            # About).
            lines = pc.ocr()
            chip = pc.words("Account", box=sections, lines=lines)
            if not chip and (near := pc.words("About", box=sections, lines=lines)):
                chip = (near[0] - 77, near[1])
            if not chip and (near := pc.words("Storage", box=sections, lines=lines)):
                chip = (near[0] + 82, near[1])
            if not chip:
                raise NotRun("could not place Settings' Account section")
            pc.click(chip, "Settings: Account")
            button = until(found, 6, 0.5)
        for _ in range(4):
            if button:
                break
            # The row may be below the fold at a small size: the wheel, over the page.
            pc.cmd("xdotool", "mousemove", "550", "400", "click", "--repeat", "5", "5", check=False)
            button = until(found, 3, 0.5)
        if not button:
            raise NotRun("no Delete history in Settings, Account")
        pc.click(button, "Delete history…")
        # First "Delete your listening history?" with its own Delete history, then the password.
        title = until(lambda: pc.words("Delete your listening"), 6, 0.5)   # ("history?": the "?" stays on the word)
        if not title:
            raise NotRun("no \"Delete your listening history?\" after Delete history…")
        time.sleep(0.5)
        # The buttons' words are not read on this dialog: it is answered as a person does
        # with the keyboard (a danger prompt: Tab selects Delete history, Return presses it).
        pc.key("Tab", "the confirmation: select Delete history")
        pc.key("Return", "the confirmation: Delete history")
        if not until(lambda: password_open(), 6, 0.5):
            raise NotRun("the password dialog did not open")
        field = pc.words("Nexus password")
        if field:
            pc.click(field, "the password field")
        pc.type(PEOPLE["wren"]["password"], secret=True)

    def said(seconds):
        """What the app says of the delete within `seconds`: ("done" | "not yet" | "unconfirmed" |
        "error" | "closed" | None, the words read, seconds taken)."""
        start = time.monotonic()
        last = ""
        while time.monotonic() - start < seconds:
            text = screen_text()
            last = text
            low = text.lower()
            took = time.monotonic() - start
            if "history was deleted" in low:
                return "done", "Your listening history was deleted.", took
            if "nothing deleted yet" in low:
                return "not yet", text, took
            if "couldn't confirm" in low:
                return "unconfirmed", text, took
            for bad in ("sign in again", "couldn't reach", "couldn't complete", "nothing was deleted"):
                if bad in low:
                    return "error", text, took
            if "Confirm your password" not in text and "to delete your listening history" not in text and took > 3:
                # The sheet closes as the toast is drawn: a moment more for the toast.
                toast = until(lambda: "history was deleted" in screen_text().lower(), 5, 0.2)
                if toast:
                    return "done", "Your listening history was deleted.", time.monotonic() - start
                return "closed", text, took
            time.sleep(0.2)
        return None, last, seconds

    def cancel_place():
        """The sheet's Cancel: read (loosely: the reading may keep an edge of the button on the
        word), or else placed from the sheet's last line of words. The sheet is centred in the
        window, 580 px wide; Cancel sits 207 px left of its right edge, 43 px below its last
        line (measured on the rig's pictures)."""
        words = middle_tsv()
        read = next(((x, y) for x, y, found in words if "ancel" in found), None)
        if read:
            return read
        # The sheet's own lines: from its "Enter your Nexus password…" line down, each next
        # line within 90 px of the last (the field, read or not, then the words under it); the page's words
        # below the sheet lie further off (93 px on the rig).
        rows = sorted({y for x, y, found in words if 300 <= x <= 850
                       and found.strip("|()….") not in ("Delete", "history", "Deleting")})
        enter = next((y for x, y, found in words if found == "Enter" and 300 <= x <= 850), None)
        if enter is None:
            return (659, 479)
        last = enter
        for y in rows:
            if y <= last:
                continue
            if y - last > 90:
                break
            last = y
        return (575 + 290 - 207, last + 43)

    def close_dialog():
        # After the pictures at other sizes the window is drawn again: a moment before reading,
        # then Cancel until the sheet is gone (one reading can miss the sheet or its button).
        time.sleep(2)
        for _ in range(4):
            if not until(password_open, 2, 0.5):
                return
            pc.click(cancel_place(), "Cancel")
            if until(lambda: not password_open(), 5, 0.5):
                return
        pc.note("(the delete's sheet would not close with Cancel: the next check finds it open)")

    def written_while_another_is_spoiled(id, kind):
        def check():
            folder = w.out / "evidence" / id
            folder.mkdir(parents=True, exist_ok=True)
            history()
            before, had = life(), rows()
            route(True)
            try:
                clear_controls()
                control("deed-hold", str(HOLD_S))
                control(f"deed-spoil-{kind}")
                open_delete()
                w.arm()
                since = time.time()
                pc.key("Return", "Delete history")
                if not until(lambda: logged(since, "answer held"), 30, 0.5):
                    raise NotRun("the delete did not reach the stand-in within 30 s")
                # Another call while the delete's answer is held: a song's start makes some.
                pc.key("ctrl+Right", "next (another call while the delete's answer is held)")
                spoiled = until(lambda: logged(since, f"answered with a {kind} page"), HOLD_S, 0.3)
                what, words, took = said(45)
                pc.shot(folder / "1-said.png")
                after, left = life(), rows()
                seen = (f"life {before} → {after}, rows {had} → {left}; "
                        f"another call: {spoiled or 'none during the hold'}; the app: {what} {words[:160]!r} "
                        f"{took:.1f} s after the press")
                if not spoiled:
                    raise NotRun("no other call came during the hold, so nothing was spoiled: " + seen)
                if after is None or before is None or after <= before or left != 0:
                    raise Fail("the backend did not delete: " + seen)
                if what != "done":
                    raise Fail("the backend deleted, but the app did not say so: " + seen)
                return seen
            finally:
                clear_controls()
                close_dialog()
                route(False)
        return check

    def network_cut_while_held(id):
        def check():
            folder = w.out / "evidence" / id
            folder.mkdir(parents=True, exist_ok=True)
            history()
            before, had = life(), rows()
            route(True)
            cut = False
            try:
                clear_controls()
                control("deed-hold", str(HOLD_S))
                open_delete()
                w.arm()
                since = time.time()
                pc.key("Return", "Delete history")
                if not until(lambda: logged(since, "answer held"), 30, 0.5):
                    raise NotRun("the delete did not reach the stand-in within 30 s")
                rig.stop_unit(w.run, "pacer")
                cut = True
                pc.note("the network cut (the pacer stopped)")
                what, words, took = said(45)
                pc.shot(folder / "1-said.png")
                if what == "unconfirmed":
                    for width, height in SIZES:
                        pc.resize(width, height)
                        pc.shot(folder / f"2-words-{width}x{height}.png")
                    pc.resize(*SIZE)
                after, left = life(), rows()
                seen = (f"life {before} → {after}, rows {had} → {left}; stand-in: "
                        f"{logged(since, 'answer held') or 'no hold'}; the app: {what} {words[:200]!r} "
                        f"{took:.1f} s after the press")
                if after is None or before is None or after <= before or left != 0:
                    raise Fail("the backend did not delete: " + seen)
                if what is None:
                    raise Fail("the delete was written and the network cut; the app said nothing within 45 s: " + seen)
                # The truth either way: "couldn't confirm" (nothing told core the life moved), or
                # "deleted" when another answer had already carried the new life to core before
                # the cut (core then knows it was done). Never a guess of "nothing deleted",
                # "couldn't reach", or a sheet closed with no words.
                if what not in ("unconfirmed", "done"):
                    raise Fail("the delete was written and its result lost; the app said neither that it is not "
                               "known nor that it was done: " + seen)
                return seen
            finally:
                if cut:
                    rig.start_unit(w.run, "pacer", rig.KIT / "standins" / "pacer.py", w.run.state, rig.PACER,
                                   w.run.nexus_front, w.run.music_front)
                    until(lambda: rig.unit_active(w.run, "pacer"), 10, 0.5)
                    time.sleep(2)
                clear_controls()
                close_dialog()
                route(False)
        return check

    def own_answer_spoiled(id, done):
        def check():
            folder = w.out / "evidence" / id
            folder.mkdir(parents=True, exist_ok=True)
            history()
            before, had = life(), rows()
            route(True)
            try:
                clear_controls()
                control("deed-own-502-done" if done else "deed-own-502-unsent")
                open_delete()
                w.arm()
                since = time.time()
                pc.key("Return", "Delete history")
                what, words, took = said(45)
                pc.shot(folder / "1-said.png")
                if not done and what in ("not yet", "unconfirmed"):
                    for width, height in SIZES:
                        pc.resize(width, height)
                        pc.shot(folder / f"2-words-{width}x{height}.png")
                    pc.resize(*SIZE)
                after, left = life(), rows()
                seen = (f"life {before} → {after}, rows {had} → {left}; stand-in: "
                        f"{logged(since, 'delete-listening-data') or 'no delete'}; the app: {what} {words[:200]!r} "
                        f"{took:.1f} s after the press")
                if done:
                    if not (after > before and left == 0):
                        raise Fail("the backend did not delete: " + seen)
                    if what != "done":
                        raise Fail("the backend deleted, the delete's own answer was a 502 page, and the app did not "
                                   "say it was deleted: " + seen)
                else:
                    # Rows may rise meanwhile (the song playing is recorded): only a moved life or
                    # fewer rows would be the delete's doing.
                    if after != before or left < had:
                        raise Fail("the backend changed though the delete never reached it: " + seen)
                    if what != "not yet":
                        raise Fail("the delete never reached the backend, and the app did not say what it saw "
                                   "(nothing deleted yet): " + seen)
                return seen
            finally:
                clear_controls()
                close_dialog()
                route(False)
        return check

    return [("D1", "Windows: a delete done while another call's answer is a 404 page", ["pc"],
             written_while_another_is_spoiled("D1", "404")),
            ("D2", "Windows: a delete done while another call's answer is a proxy's 502 page", ["pc"],
             written_while_another_is_spoiled("D2", "502")),
            ("D3", "Windows: a delete done whose own answer is a proxy's 502 page says deleted", ["pc"],
             own_answer_spoiled("D3", True)),
            ("D4", "Windows: a delete that never reached the server, its answer a 502 page, says nothing deleted yet",
             ["pc"], own_answer_spoiled("D4", False)),
            ("D5", "Windows: a delete done while another call's answer is a body cut short", ["pc"],
             written_while_another_is_spoiled("D5", "cut")),
            ("D6", "Windows: a delete done whose answer is lost to a network cut says it is not known", ["pc"],
             network_cut_while_held("D6"))]
