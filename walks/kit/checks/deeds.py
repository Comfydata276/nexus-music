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

- D7, D8 (C63): a song started, and the batch of its listening rows answered with a proxy's 502
  page; then every call answered with that page for 45 s (D7) or none (D8), and nothing touched.
  The rows must be on the server within about half a minute of it being reachable again. The
  checks seen meanwhile are written down: the rows' own pace (one per 15 s) is the core test's
  to show (`waiting_rows_reach_the_server_within_half_a_minute_of_its_return_with_nothing_pressed`),
  since other work held for the check (the Requests list's poll) asks for one too, and the
  stand-in cannot tell who asked.
- H0 to H4 (the second closing round): the deeds with the server healthy, straight to the
  backend: the yearly recap notice's OK at sign-in (H0: A2's notice, as the kit's sign-in answers it), a delete that works (H1), another device
  signed out (H2: a made-up phone signed in through the API), sign out and in again (H3), and the
  password changed (H4: last, since the password then differs). Run them by themselves
  (`--only H0,H1,H2,H3,H4`).
- F1 (last fixes): a delete with the server healthy clears Recently played, its file and the play
  log at once; one more song; quit and start again: only that song is there. Run it alone
  (`--only F1`), once with `--seed <kept 0.40.x profile>` (carried over by signing in) and once
  without (a fresh profile).

All but H0 to H4 go through the deeds stand-in (`standins/deeds.py`), put before the backend for
this set only. Verdicts come from what the app cannot fake by drawing: the backend's own record of the
account's life and listening rows. The screen is read for the words the app says."""
import subprocess
import time

import rig
from checks.recap import backend_data
from config import PC_NAME, PEOPLE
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
                     "deed-own-502-unsent", "rows-away", "rows-away-json"):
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
    # the kit's usual whole-screen reading skips the password sheet's words altogether. And the
    # sheet in its own place too: among the page around it, the reader took the whole of it for a
    # picture on 23 Dec. (Its middle stays where it is as words come to it, 222 px high without.)
    MIDDLE = (150, 140, 850, 560)   # left, top, width, height on the screen
    SHEET = (290, 257, 572, 262)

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
        x, y, width, height = SHEET
        return words + [(x + left + w_ // 2, y + top + h_ // 2, word)
                        for *_, row in pc.read_twice((x, y + pc.dy, width, height)) for left, top, w_, h_, word in row]

    def screen_text():
        return " ".join(word for _, _, word in middle_tsv())

    def place_big(word):
        """Where `word` is (its middle, in the kit's click coordinates), or None."""
        return next(((x, y) for x, y, found in middle_tsv() if found.strip("|()") == word), None)

    def password_open():
        text = screen_text()
        return "Confirm your password" in text or "password to delete your listening history" in text

    def on_account(labels, what):
        """Settings (Ctrl+,), its Account section, and the first of `labels` found on it
        (scrolled to if it must be): its place."""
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
            lines = pc.ocr()
            return next(filter(None, (pc.words(label, box=pc.PAGE, lines=lines) for label in labels)), None)
        button = found()
        lines = pc.ocr()
        # Already on the Account section (its chip, once selected, is seldom read): its rows say so.
        on_page = any(pc.words(label, box=pc.PAGE, lines=lines) for label in
                      ("Change password", "Listening history", "Your devices", "Nexus server", "Device name"))
        if not button and not on_page:
            # The chips are not all read every time (a selected one seldom): Account is placed
            # from whichever is, as the row lays them out (middles 82 px after Storage, 77 before
            # About, 331 after Appearance).
            chip = pc.words("Account", box=sections, lines=lines)
            if not chip and (near := pc.words("About", box=sections, lines=lines)):
                chip = (near[0] - 77, near[1])
            if not chip and (near := pc.words("Storage", box=sections, lines=lines)):
                chip = (near[0] + 82, near[1])
            if not chip and (near := pc.words("Appearance", box=sections, lines=lines)):
                chip = (near[0] + 331, near[1])
            if not chip:
                raise NotRun("could not place Settings' Account section")
            pc.click(chip, "Settings: Account")
            button = until(found, 6, 0.5)
        button = button or scrolled_to(found)
        if not button:
            raise NotRun(f"no {what} in Settings, Account")
        return button

    def scrolled_to(found):
        """`found()` once the page is scrolled to it: down first (a row below the fold at a small
        size), then up (a row above the place the page was left at)."""
        for wheel in ("5", "4"):
            for _ in range(5):
                pc.cmd("xdotool", "mousemove", "550", "400", "click", "--repeat", "4", wheel, check=False)
                if (button := until(found, 2, 0.5)):
                    return button
        return None

    def open_delete():
        """Settings (Ctrl+,), its Account section, Delete history…, then the password typed."""
        # The label ends in "…", which the reading keeps on the word (or reads as "..."). Dark on red, as
        # it was on 23 Dec 2026, it is not read at all: then it is at the end of its row, 390 px from the
        # row's heading (with the queue beside the page). The question that opens says that it was pressed.
        button = on_account(("Delete history…", "Delete history...", "Delete history", "Listening history"), "Delete history")
        if button[0] < 500:
            button = (button[0] + 390, button[1])
        pc.click(button, "Delete history…")
        # First "Delete your listening history?" with its own Delete history, then the password.
        # ("history?": the "?" stays on the word.) Read whole, or in the middle at twice the size
        # when the whole screen's reading misses the dialog's words (seen over a playing page).
        title = until(lambda: pc.words("Delete your listening") or "Delete your listening" in screen_text(), 15, 0.5)
        if not title:
            raise NotRun("no \"Delete your listening history?\" after Delete history…")
        time.sleep(0.5)
        # The buttons' words are not read on this dialog: it is answered as a person does
        # with the keyboard (a danger prompt: Tab selects Delete history, Return presses it).
        pc.key("Tab", "the confirmation: select Delete history")
        pc.key("Return", "the confirmation: Delete history")
        if not until(lambda: password_open(), 15, 0.5):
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

    def rows_after_a_proxy_page(id, away_s, kind="rows-away"):
        """C63: the rows' batch answered with a proxy's page (`rows-away-json`, F2: its complete
        JSON 404), then `away_s` of every call so answered; from the page on nothing is touched."""
        def check():
            folder = w.out / "evidence" / id
            folder.mkdir(parents=True, exist_ok=True)
            history()
            route(True)
            try:
                clear_controls()
                control(kind, str(away_s))
                since = time.time()
                # A song started makes rows, sent soon after: the one press, before the page.
                pc.key("ctrl+Right", "next (a song started, so its rows are sent)")
                paged = until(lambda: logged(since, "rows batch answered with a"), 90, 0.5)
                if not paged:
                    raise NotRun("no batch of rows came within 90 s of a song started")
                paged_at = float(paged.split(" ", 1)[0])
                had = rows()
                back = paged_at + away_s
                pc.note(f"the rows' batch answered with a proxy page ({away_s} s away); nothing is touched from here")
                arrived = until(lambda: rows() > had, away_s + 90, 1)
                arrived_at = time.time()
                pc.shot(folder / "1-after.png")
                lines = log.read_text().splitlines() if log.exists() else []
                checks = [float(line.split(" ", 1)[0]) - paged_at for line in lines
                          if float(line.split(" ", 1)[0]) >= paged_at and "/nexus/api/hello" in line]
                gaps = [round(b - a, 1) for a, b in zip(checks, checks[1:])]
                seen = (f"rows {had} → {rows()}; checks at +{', +'.join(f'{c:.1f}' for c in checks) or 'none'} s "
                        f"after the page; ")
                if not arrived:
                    raise Fail(seen + f"no rows reached the server within {away_s + 90} s of the page, nothing touched")
                seen += f"rows on the server {arrived_at - back:.1f} s after it was reachable again"
                if arrived_at - back > 35:
                    raise Fail(seen + " (more than about half a minute)")
                # F2: while they wait the rows ask the check themselves, at most every 15 s; a
                # stretch with none (left to other work's checks) is a fault, whatever the arrival.
                waited = arrived_at - paged_at
                points = [0.0] + [c for c in checks if c <= waited] + [waited]
                slow = [round(b - a, 1) for a, b in zip(points, points[1:]) if b - a > 20]
                if slow:
                    raise Fail(seen + f"; {slow} s with no check while the rows waited (they ask at most every 15 s)")
                return seen + (f"; gaps between checks {gaps} s" if gaps else "")
            finally:
                clear_controls()
                route(False)
        return check

    # -- F1: a delete clears everything of the history in hand ---------------------------
    PANEL = (830, 60, 1280, 700)   # the queue panel, right of the page

    def delete_clears_in_hand():
        """F1: the profile as it is (one carried over from before the backend with `--seed`, or a
        fresh one): three songs, a delete with the right password on a healthy server, then
        "deleted" said, Recently played empty at once and its file too; one more song; quit and
        start again: only that song, on screen and in the files."""
        import json
        folder = w.out / "evidence" / "F1"
        folder.mkdir(parents=True, exist_ok=True)
        config = pc.home / "profile" / "config"
        decision = config / "nexus-legacy.json"
        carried = decision.exists() and bool(json.loads(decision.read_text()).get("carried_to"))
        kept = config / "history.json" if carried else next(iter(sorted(config.glob("history-nexus-*.json"))), None)

        def history_file():
            path = kept if kept is not None else next(iter(sorted(config.glob("history-nexus-*.json"))), None)
            if path is None or not path.exists():
                return path, []
            try:
                return path, json.loads(path.read_text())
            except ValueError:
                return path, None

        def logs():
            return {p.name: p.read_text(errors="replace") for p in sorted(config.glob("plays*")) if p.is_file()}

        def logged_ids():
            """The songs in the play log, whichever of its files they are in."""
            found = []
            for text in logs().values():
                for line in text.splitlines():
                    try:
                        found.append(json.loads(line)[0])
                    except (ValueError, IndexError, TypeError):
                        pass
            return found

        presses = []

        def opened():
            return f"; Recently played open after {', '.join(map(str, presses))} presses of its tab"

        def recently_played(titles):
            """Recently played opened, and which of `titles` it shows. None of them is an answer only where
            the app itself says that it is empty (`ui/chrome.slint`), and the Queue is not taken for it: a
            press can be lost, and the two tabs' names are there whichever is open. (Its words are faint: the
            panel's reader sees them, `words` never does.) How many presses it took is told: a person would
            notice one that does nothing."""
            empty, queue = "Songs you play show up here", ("Now playing", "Next from", "Nothing is playing")
            place = (839, 66 + pc.dy, 308, 614)
            end, read, pressed = time.monotonic() + 12, [], 0
            while time.monotonic() < end:
                tab = until(lambda: pc.words("Recently played", box=PANEL), 8, 0.5)
                if not tab:
                    raise NotRun("Recently played's tab was not read, so nothing can be said of what it shows")
                pc.click(tab, "Recently played")
                pressed += 1
                time.sleep(1)
                read = pc.seen_in(place, *titles, empty, *queue)
                shown = [title for title in titles if title in read]
                if not any(words in read for words in queue) and (shown or empty in read):
                    presses.append(pressed)
                    return shown
            raise NotRun(f"Recently played would not open, or was not read, after {pressed} presses of its tab: of its words and the Queue's, {read or 'none'}")

        # A notice that came after the sign-in's (a carried-over profile's start is longer) is
        # answered first: while it is open the window takes no shortcuts.
        settle = time.monotonic() + 15
        while time.monotonic() < settle:
            if not pc.accept_notice():
                time.sleep(1)
        # Over a carried-over profile's page the notice's words are not read at all (grey on the
        # dimmed page): its OK, where `accept_notice` would press it, is pressed once regardless.
        # With no notice open it lands on a Home card, which the search below leaves.
        pc.click((775, 573), "the first notice's OK, if it is open (its words not read)")
        time.sleep(2)
        # Then the recap notice, accepted as the kit's sign-in accepts it (its Accept at the right
        # of the 680 px box, its place on this window).
        if not pc.accept_notice():
            pc.click((848, 536), "the recap notice's Accept, if it is open (its words not read)")
        time.sleep(2)
        pc.key("Escape")
        pc.open_album("Long Hours")
        pc.play_row("Hour One")
        if not until(lambda: pc.sounding(1), 15):
            raise NotRun("no sound 15 s after a double-click on Hour One")
        for _ in range(2):
            time.sleep(4)
            pc.key("ctrl+Right", "next song")
        played = until(lambda: (h := history_file()[1]) and sum(e["song"]["title"].startswith("Hour") for e in h) >= 3 and h, 20, 1)
        if not played:
            raise NotRun(f"three songs were not in Recently played's file 20 s on: {history_file()}")
        if not until(lambda: rows() > 0, 60, 2):
            raise NotRun("no listening rows on the server 60 s after the songs")
        # The play log takes a song at half its length or four minutes (`src/plays.rs`): the third one
        # plays on till it does (some 160 s on the rig), or the log is empty before the delete and
        # nothing is shown by its being so after. (A carried-over profile brings songs in it.)
        if not until(logged_ids, 300, 2):
            raise NotRun("no song in the play log 300 s on, so a delete of it could not be seen")
        path, before = history_file()
        old = {e["song"]["id"]: e["song"]["title"] for e in before}
        in_log_before = logged_ids()
        for song in in_log_before:
            old.setdefault(song, "")
        titles = {title for title in old.values() if title}
        shown_before = recently_played(titles)
        pc.shot(folder / "1-before.png")
        if not shown_before:
            raise NotRun(f"none of {sorted(titles)} was read in Recently played before the delete, so their going could not be seen")
        seen = (f"{'carried over (' + path.name + ')' if carried else 'fresh (' + (path.name if path else '?') + ')'}; "
                f"{len(before)} in Recently played's file before, in the play log before: {len(set(in_log_before))}, {len(old)} song ids in hand in all, "
                f"panel showing {len(shown_before)} of their titles; ")

        life_before = life()
        open_delete()
        pc.key("Return", "Delete history")
        what, words, took = said(45)
        pc.shot(folder / "2-said.png")
        close_dialog()
        _, right_after = history_file()
        still = recently_played(titles)
        pc.shot(folder / "3-recently-played.png")
        seen += (f"life {life_before} → {life()}; the app: {what} {took:.1f} s after the press; "
                 f"at once: file {len(right_after or [])}, panel shows {still or 'none of them'}; ")
        if what != "done":
            raise Fail("the delete was not said done: " + seen + repr(words[:100]))
        if right_after or still:
            raise Fail("the history in hand was not cleared at once: " + seen + opened())

        pc.key("ctrl+Right", "one more song")
        new = until(lambda: (h := history_file()[1]) and h[0]["song"]["id"] not in old and h, 20, 1)
        if not new:
            raise Fail(seen + f"no new song in Recently played's file 20 s after one more: {history_file()[1]}")
        new_id, new_title = new[0]["song"]["id"], new[0]["song"]["title"]
        time.sleep(3)
        pc.shot(folder / "4-one-more.png")
        pc.close()
        pc.start(keep_home=True)
        if not until(lambda: pc.words("Albums"), 60, 1):
            raise NotRun(seen + "after starting again the app did not reach the library (sign-in not kept?)")
        time.sleep(3)
        shown_old = recently_played(titles - {new_title})
        pc.shot(folder / "5-started-again.png")
        _, after = history_file()
        ids = [e["song"]["id"] for e in (after or [])]
        in_logs = {name: [i for i in old if i in text] for name, text in logs().items()}
        old_logged = {name: found for name, found in in_logs.items() if found}
        new_logged = [name for name, text in logs().items() if new_id in text]
        bar = pc.words(new_title)
        # (The play log takes a song once it counts as played, not as it starts: a few seconds of
        # it may not be there. The song now in the player bar is not listed under Recently played.)
        seen += (f"one more: {new_title}; started again: file {ids}, play log has it in {new_logged or 'none'} "
                 f"(not yet counted as played), old ids in logs {old_logged or 'none'}; panel shows old "
                 f"{shown_old or 'none'}; {new_title} on screen at {bar}" + opened())
        if ids != [new_id] or old_logged or shown_old or not bar:
            raise Fail(seen)
        return seen

    # -- the deeds with the server healthy (H0 to H4) -------------------------------------
    def query(sql, *params):
        return backend_data(w, sql, *params)

    def sessions_named(name):
        return query("SELECT count(*) FROM sessions s JOIN devices d ON d.id = s.device JOIN accounts a "
                     "ON a.number = d.account WHERE a.email = ? AND d.name = ?", email, name)[0][0]

    def this_session():
        found = query("SELECT s.id FROM sessions s JOIN devices d ON d.id = s.device JOIN accounts a "
                      "ON a.number = d.account WHERE a.email = ? AND d.name = ?", email, PC_NAME)
        return found[0][0] if found else None

    def say_within(seconds, *wanted):
        """The first of `wanted` read on the page within `seconds` (the page, then the middle)."""
        def read():
            text = pc.text() + " " + screen_text()
            return next((words for words in wanted if words.lower() in text.lower()), None)
        return until(read, seconds, 0.5)

    def danger_prompt(what, title):
        """A danger prompt (its `title` read first) answered as a person does with the keyboard:
        Tab selects its button, Return presses it."""
        if not until(lambda: pc.words(title), 6, 0.5):
            raise NotRun(f"no prompt \"{title}\" for {what}")
        time.sleep(0.5)
        pc.key("Tab", f"{what}: select its button")
        pc.key("Return", what)

    def accepted_at_sign_in():
        # A2: the kit's sign-in presses the yearly recap notice's OK, which the server keeps as
        # the time the account was told (and recording on), never an Accept.
        told, off = query("SELECT recap_told_ms, recap_off_ms FROM accounts WHERE email = ?", email)[0]
        if told is None or off is not None:
            raise Fail(f"the yearly recap notice's OK at sign-in, server healthy: the server's record says told {told!r}, "
                       f"off {off!r}")
        return f"the server's record says told at {told} and not off (OK pressed at sign-in, server healthy)"

    def delete_that_works():
        folder = w.out / "evidence" / "H1"
        folder.mkdir(parents=True, exist_ok=True)
        history()
        before, had = life(), rows()
        open_delete()
        pc.key("Return", "Delete history")
        what, words, took = said(45)
        pc.shot(folder / "1-said.png")
        after, left = life(), rows()
        seen = f"life {before} → {after}, rows {had} → {left}; the app: {what} {words[:120]!r} {took:.1f} s after the press"
        close_dialog()
        if not (after > before and left == 0):
            raise Fail("the backend did not delete: " + seen)
        if what != "done":
            raise Fail("deleted, and the app did not say so: " + seen)
        return seen

    def other_device_signed_out():
        folder = w.out / "evidence" / "H2"
        folder.mkdir(parents=True, exist_ok=True)
        # Another device, signed in as an app signs in (the kit's own "Walk kit" sign-ins are
        # the admin page's, which the app's list does not show): a made-up phone.
        import secrets
        other = "Walk phone"
        try:
            rig.post(f"http://127.0.0.1:{w.run.backend}/nexus/api/signin",
                     {"credential": {"password": {"email": email, "password": PEOPLE["wren"]["password"]}},
                      "device_secret": secrets.token_hex(32), "device_name": other, "device_kind": "phone",
                      "app_version": "0.9.10", "speaks": [1, 1], "restore": None}, rig.HEADERS)
        except rig.RigError as error:
            raise NotRun(f"could not sign in another device: {error}")
        before = sessions_named(other)
        if before < 1:
            raise NotRun("the other device holds no session on the server")
        show = on_account(("Your devices",), "Your devices")
        lines = pc.ocr()
        beside = (show[0], show[1] - 20, 1280, show[1] + 20)
        button = next(filter(None, (pc.words(label, box=beside, lines=lines) for label in ("Refresh", "Show"))), None)
        if button:
            pc.click(button, "Your devices: Show")
        rows_found = until(lambda: pc.words(other, box=pc.PAGE), 10, 0.5) \
            or scrolled_to(lambda: pc.words(other, box=pc.PAGE))
        if not rows_found:
            raise NotRun(f"the device list shows no \"{other}\" row")
        pc.shot(folder / "1-list.png")
        lines = pc.ocr()
        outs = [(row[i][0] + row[i][2] // 2, row[i][1] + row[i][3] // 2) for row in lines for i in range(len(row) - 1)
                if row[i][4] == "Sign" and row[i + 1][4].startswith("out")]
        near = [point for point in outs if abs(point[1] - rows_found[1]) <= 30]
        if not near:
            raise NotRun(f"no Sign out beside the \"{other}\" row at {rows_found} (Sign outs read at {outs})")
        pc.click(near[0], f"Sign out ({other})")
        danger_prompt("the other device's Sign out", "Sign out")
        gone = until(lambda: sessions_named(other) < before, 30, 1)
        pc.shot(folder / "2-after.png")
        seen = f"{other} sessions {before} → {sessions_named(other)}"
        if not gone:
            raise Fail("the other device is still signed in on the server 30 s after Sign out: " + seen)
        return seen + "; this PC still signed in: " + str(this_session() is not None)

    def sign_out_and_in():
        folder = w.out / "evidence" / "H3"
        folder.mkdir(parents=True, exist_ok=True)
        first = this_session()
        if first is None:
            raise NotRun("this PC holds no session on the server")
        button = on_account(("Sign out",), "Sign out")
        pc.click(button, "Settings: Sign out")
        danger_prompt("Sign out", "Sign out of this PC?")
        form = until(lambda: pc.words("Sign in to Nexus Music"), 30, 0.5)
        pc.shot(folder / "1-signed-out.png")
        gone = until(lambda: this_session() is None, 20, 1)
        if not form:
            raise Fail("no sign-in form within 30 s of Sign out: " + pc.text()[:160])
        if not gone:
            raise Fail("signed out on the screen, and the server still holds this PC's session")
        pc.sign_in()
        second = this_session()
        pc.shot(folder / "2-signed-in.png")
        if second is None or second == first:
            raise Fail(f"signed in again, and the server's session is {second!r} (before {first!r})")
        pc.key("Escape")
        pc.open_album("Long Hours")
        pc.play_row("Hour One")
        if not until(lambda: pc.sounding(1), 15):
            raise Fail("signed in again, and no sound 15 s after a double-click on Hour One")
        return f"session {first} → none → {second}; the library and a song play after"

    def password_changed():
        folder = w.out / "evidence" / "H4"
        folder.mkdir(parents=True, exist_ok=True)
        changes = query("SELECT password_changes FROM accounts WHERE email = ?", email)[0][0]
        row = on_account(("Change password",), "Change password")
        lines = pc.ocr()
        change = pc.words("Change", box=(row[0] + 120, row[1] - 20, 1280, row[1] + 20), lines=lines)
        pc.click(change or (row[0] + 560, row[1]), "Change password: Change")
        current = until(lambda: pc.words("Current password", box=pc.PAGE), 6, 0.5)
        if not current:
            raise NotRun("the password form did not open")
        pc.click((current[0], current[1] + 30), "the current password field")
        pc.type(PEOPLE["wren"]["password"], secret=True)
        new = "another walk password 2"
        for _ in range(2):
            pc.key("Tab", "the next field")
            pc.type(new, secret=True)
        pc.shot(folder / "1-form.png")
        pc.key("Return", "Change password")
        words = say_within(30, "password is changed", "couldn't", "isn't known", "wasn't changed", "not changed")
        pc.shot(folder / "2-said.png")
        after = query("SELECT password_changes FROM accounts WHERE email = ?", email)[0][0]
        seen = f"password changes {changes} → {after}; the app: {words!r}"
        if after <= changes:
            raise Fail("the server's password did not change: " + seen)
        if words != "password is changed":
            raise Fail("changed, and the app did not say so: " + seen)
        return seen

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
             network_cut_while_held("D6")),
            ("D7", "Windows: rows answered with a proxy page, the server away 45 s, nothing touched, arrive", ["pc"],
             rows_after_a_proxy_page("D7", 45)),
            ("D8", "Windows: rows answered with a proxy page once, nothing touched, arrive", ["pc"],
             rows_after_a_proxy_page("D8", 0)),
            ("D9", "Windows: rows answered with a proxy's JSON 404, the server away 20 s, nothing touched, arrive",
             ["pc"], rows_after_a_proxy_page("D9", 20, "rows-away-json")),
            ("F1", "Windows: a delete clears the history in hand at once; one more song, start again: only it", ["pc"],
             delete_clears_in_hand),
            ("H0", "Windows: the yearly recap notice's OK at sign-in, server healthy", ["pc"], accepted_at_sign_in),
            ("H1", "Windows: a delete that works, server healthy", ["pc"], delete_that_works),
            ("H2", "Windows: another device signed out, server healthy", ["pc"], other_device_signed_out),
            ("H3", "Windows: sign out and sign in again, server healthy", ["pc"], sign_out_and_in),
            ("H4", "Windows: change password, server healthy (last)", ["pc"], password_changed)]
