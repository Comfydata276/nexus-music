"""Windows' fresh start: 1.x started in the profile of a signed-in 0.41.x that has downloads, a queue and an unsent play;
then 0.41.x again, and 1.x again. One Windows account has both, each with its own files (`v1` is 1.x's) and credentials.

What decides: every file of the profile with its size, time and hash, and every credential Wine's Credential Manager
holds (read from its saved registry, so only once an app has ended); what each of the two sets of servers was asked
(the 0.x ones are the kit's as it was then, `old_servers.py`); the sound."""
import hashlib
import json
import re
import time

import library
from checks import fresh
from checks.backend import CHIPS
from config import PEOPLE
from walk import Fail, NotRun, until

SONGS = fresh.SONGS                              # Glasswork's three: 0.41.x's downloads and queue
OWN = "Copper One"                               # what 1.x downloads and plays for itself
SIGN_IN, NOWHERE, PACER = "Sign in to Nexus Music", "127.0.0.9", "127.0.0.6"
N = sum(1 for _ in library.songs())
OLD, NEW = "", "v1"


# ---- what is on the PC ---------------------------------------------------------------------
def files(profile):
    """Every file and folder of the profile: {path: (size, time, hash)}, a folder's name ending in "/"."""
    said = {}
    for path in sorted(profile.rglob("*")):
        name = path.relative_to(profile).as_posix()
        if path.is_dir():
            said[name + "/"] = "folder"
        else:
            stat = path.stat()
            said[name] = (stat.st_size, stat.st_mtime_ns, hashlib.sha256(path.read_bytes()).hexdigest())
    return said


def secrets(registry):
    """The credentials in a saved Wine registry (`user.reg`): {name: a hash of what is kept under it}."""
    said, name, body = {}, None, []
    for line in [*registry.splitlines(), "["]:
        if line.startswith("["):
            if name is not None:
                said[name] = hashlib.sha256("\n".join(body).encode()).hexdigest()[:16]
            found = re.match(r"\[(.*Credential Manager\\\\.+?)\]", line)
            name, body = found[1].rsplit("\\\\", 1)[-1] if found else None, []
        elif name is not None and line.strip() and not line.startswith("#"):
            body.append(line)
    return said


def new_file(path):
    return any(path.startswith(f"{part}/{NEW}/") for part in ("config", "cache", "data"))


def new_secret(name):
    return f"secret:{NEW}:" in name


def differences(before, after, others):
    """What of `before` is not so in `after`, and what is new there, as words; `others` says whose does not count."""
    said = []
    for name in sorted({*before, *after}):
        if others(name) or before.get(name) == after.get(name):
            continue
        said.append(f"{name} is gone" if name not in after else f"{name} is new" if name not in before else f"{name} was changed")
    return said


class Seen:
    """The profile and its credentials at one time (no app running)."""
    def __init__(self, pc):
        self.files = files(pc.profile())
        self.secrets = secrets((pc.home / "wine" / "user.reg").read_text(errors="replace"))

    def of(self, new):
        return ({name for name, what in self.files.items() if what != "folder" and new_file(name) == new},
                {name for name in self.secrets if new_secret(name) == new})


def compared(w, before, when, new=False):
    """0.41.x's files and credentials (or, `new`, 1.x's) are as they were in `before`, or a Fail that names what is not."""
    after = Seen(w.pc)
    (w.out / "evidence" / f"files-{when}.json").write_text(json.dumps(
        {"files": after.files, "credentials": sorted(after.secrets)}, indent=0, sort_keys=True))
    whose = "1.x" if new else "0.41.x"
    wrong = differences(before.files, after.files, lambda name: new_file(name) != new) + \
        ["the credential " + line for line in differences(before.secrets, after.secrets, lambda name: new_secret(name) != new)]
    if wrong:
        raise Fail(f"{len(wrong)} of {whose}'s files, folders or credentials are not as they were: " + "; ".join(wrong[:6]))
    count = before.of(new)
    return f"all {len(count[0])} files (size, time, hash) and {len(count[1])} credentials of {whose} are as they were"


# ---- the rows ------------------------------------------------------------------------------
def fresh_checks(w):
    pc, run, old, wren = w.pc, w.run, w.old, PEOPLE["wren"]

    def start(series, reachable=True):
        """0.41.x (OLD) or 1.x (NEW) started in the one profile; not `reachable`: neither of the two server names leads anywhere."""
        pc.close()
        pc.become(*((w.args.old_windows, OLD, old.origin) if series == OLD else (w.args.windows, NEW, run.nexus_origin)))
        pc.nexus_at = pc.music_at = PACER if reachable else NOWHERE
        first = not pc.home.exists()
        pc.start(say=print, keep_home=not first)

    def signed_in(what):
        pc.sign_in()
        if not until(lambda: (copy := pc.library_copy()) and copy[0] == N, 90, 1):
            raise NotRun(f"{what} has no whole copy of its library after 90 s: {pc.library_copy()}")

    def settings(section):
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

    def press(section, button, title=None):
        """A button of Settings, and its question answered with the keyboard, if it asks one."""
        settings(section)

        def place():
            return pc.words(button, box=pc.PAGE)
        at = until(place, 4, 0.5)
        for _ in range(8):
            if at:
                break
            pc.cmd("xdotool", "mousemove", "550", "400", "click", "--repeat", "4", "5", check=False)
            at = until(place, 2, 0.5)
        if not at:
            raise NotRun(f"no {button} in Settings, {section}")
        pc.click(at, button)
        if title:
            if not until(lambda: pc.words(title), 6, 0.5):
                raise NotRun(f"no question \"{title}\" after {button}")
            time.sleep(.5)
            pc.key("Tab", f"{button}: select its button")
            pc.key("Return", button)

    def downloaded(series):
        folder = pc.profile() / "data" / series / "downloads"
        return [path for path in folder.rglob("*") if path.is_file() and path.stat().st_size > 500_000 and ".part" not in path.name]

    def download(titles, series):
        for title in titles:
            pc.row_menu(title, "Download")
            time.sleep(1)
        if not until(lambda: len(downloaded(series)) >= len(titles), 90, 2):
            raise NotRun(f"{len(downloaded(series))} of {len(titles)} songs downloaded after 90 s")

    def sounds(album, title):
        pc.open_album(album)
        pc.play_row(title)
        return until(lambda: pc.song() == title, 20)

    def before():
        start(OLD)
        signed_in("0.41.x")
        pc.open_album(SONGS[0])
        download(SONGS[1], OLD)
        # Then with no server to be reached: a downloaded song played long enough to count, which no server hears of.
        start(OLD, reachable=False)
        begun, mark = time.time(), time.monotonic()
        if not sounds(SONGS[0], SONGS[1][0]):
            raise NotRun("0.41.x does not play its downloaded album with no server")
        if not until(lambda: pc.sound.played(mark) > 60, 90, 1):        # (a play counts from 30 s)
            raise NotRun(f"only {pc.sound.played(mark)} s of the song were heard")
        w.held = (begun - 30, time.time() + 30)
        pc.shot(w.out / "evidence" / "G1" / "1-before.png")
        w.old_queue = pc.queue()
        pc.close()
        if fresh.held_play(w):
            raise NotRun("the play was not held: the 0.x server has it")
        if not w.old_queue or w.old_queue[0] != SONGS[1]:
            raise NotRun(f"0.41.x kept another queue than Glasswork's three: {w.old_queue}")
        w.before = Seen(pc)
        count = w.before.of(False)
        if not count[1] or any(w.before.of(True)):
            raise NotRun(f"0.41.x's credentials are not in Wine's registry, or it has something of 1.x's: {count[1]}, {w.before.of(True)}")
        compared(w, w.before, "before")
        w.gates["before"] = None
        return (f"0.41.x signed in at its own servers: {len(SONGS[1])} songs downloaded, a queue of them, a play held; {len(count[0])} files and "
                f"{len(count[1])} credentials listed")

    def first_start():
        start(NEW)
        if not until(lambda: pc.words(SIGN_IN), 20):
            raise Fail("the first start does not show the sign-in screen: " + pc.text()[:200])
        text = pc.text()
        pc.shot(w.out / "evidence" / "G2" / "1-first-start.png")
        filled = [what for what in (wren["email"], str(old.nexus_front), str(old.music_front)) if what in text]
        pc.close()
        if filled:
            raise Fail(f"the sign-in screen is filled from 0.41.x: {filled}")
        said = compared(w, w.before, "first-start")
        w.gates["over"] = None
        return "an empty sign-in screen; " + said + (
            "; it says that this version starts fresh" if "starts fresh" in text else "; it does not say that this version starts fresh")

    def old_address():
        start(NEW)
        since = time.time()
        pc.fill_sign_in(old.origin, wren["email"], wren["password"])
        said = until(lambda: "too old" in (text := pc.text()) and text, 30, 1)
        pc.shot(w.out / "evidence" / "G3" / "1-too-old.png")
        text, asked = pc.text(), old.nexus(since)
        if any(path.endswith("/signin") for path in asked):
            raise Fail("the password was sent to the 0.x server")
        if not said:
            raise Fail("at the 0.x server's address it does not say that the server is too old: " + text[:240])
        return f"it says that the server is too old; that server was asked only for {sorted(set(asked)) or 'nothing'}"

    def used():
        since = time.time()
        start(NEW)
        signed_in("1.x")
        w.gates["signed-in"] = None
        if not sounds("Copper Rooms", OWN):
            raise Fail(f"no sound of {OWN} in 1.x within 20 s")
        download([OWN], NEW)
        press("Storage", "Clear cache")
        time.sleep(3)
        pc.shot(w.out / "evidence" / "G4" / "1-cache-cleared.png")
        press("Account", "Sign out", "Sign out of this PC?")
        if not until(lambda: pc.words(SIGN_IN), 30, 0.5):
            raise Fail("no sign-in form within 30 s of Sign out: " + pc.text()[:160])
        start(NEW)
        if not until(lambda: pc.words(SIGN_IN), 20):
            raise Fail("started again after signing out, it does not show the sign-in screen: " + pc.text()[:160])
        signed_in("1.x, signed in again,")
        if not sounds("Copper Rooms", OWN):
            raise Fail(f"signed in again, no sound of {OWN} within 20 s")
        pc.close()
        said = compared(w, w.before, "used")
        asked = sorted({what[1] for what in old.music(since)} | set(old.nexus(since)))
        if asked:
            raise Fail(f"0.41.x's servers were asked for something while only 1.x ran: {asked[:5]}")
        w.new_queue, w.new_before = pc.queue(), Seen(pc)
        w.gates["used"] = None
        return "signed in, played, downloaded, cache cleared, signed out, started, signed in again: " + said + "; 0.x's servers heard nothing"

    def back():
        if fresh.held_play(w):
            raise Fail("1.x sent the play 0.41.x had held")
        start(OLD, reachable=False)
        if pc.words(SIGN_IN):
            raise Fail("0.41.x is not signed in after 1.x was used")
        queue = pc.queue()
        if queue is None or queue[0] != SONGS[1]:
            raise Fail(f"0.41.x's queue is not there: {queue}, not {w.old_queue}")
        if not sounds(SONGS[0], SONGS[1][1]):
            raise Fail("0.41.x's downloaded songs do not play with no server")
        pc.shot(w.out / "evidence" / "G5" / "1-back.png")
        start(OLD)
        if not until(lambda: fresh.held_play(w), 90, 5):
            raise Fail("0.41.x is back, but its held play has not reached its server after 90 s")
        if pc.words(SIGN_IN):
            raise Fail("0.41.x, its servers there again, asks to sign in")
        pc.close()
        said = "0.41.x is signed in, its queue is there, a downloaded song plays with no server, and its held play was sent"
        if w.gates.get("used", "not reached") is None:
            said += "; " + compared(w, w.new_before, "back", new=True)
        return said

    def again():
        start(NEW)
        if pc.words(SIGN_IN):
            raise Fail("1.x is not signed in after 0.41.x was used")
        if (queue := pc.queue()) != w.new_queue:
            raise Fail(f"1.x's queue is {queue}, not {w.new_queue}")
        if not sounds("Copper Rooms", OWN):
            raise Fail(f"no sound of {OWN} within 20 s")
        return "1.x is signed in as it was left, with its own queue, and plays"

    rows = [
        ("G1", "0.41.x as a person has it, every file and credential listed", ["servers", "old-servers"], before),
        ("G2", "The first start of 1.x", ["before"], first_start),
        ("G3", "The 0.x server's address typed in 1.x", ["over"], old_address),
        ("G4", "1.x used: 0.41.x's files and credentials stay as they were", ["over"], used),
        ("G5", "Going back to 0.41.x", ["over"], back),
        ("G6", "1.x once more", ["used"], again),
    ]
    return [(id, "Windows: " + name, needs, body) for id, name, needs, body in rows]
