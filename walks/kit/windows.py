"""The Windows driver: the delivered portable exe under Wine, in a named container, on its own
X display. A released build has no inspection port, so the copy is pressed with the keyboard
shortcuts the window itself defines (`ui/app.slint`: Space, Ctrl+Right, Ctrl+F, Ctrl+Shift+D,
Tab into the queue) and with xdotool clicks, and read four ways, best first:

1. its own files in the profile (`library.json`, the queue and its place, settings);
2. its sound: Wine's ALSA output goes to a file (`audio.raw`, float32 stereo 48 kHz). Each walk
   song is one steady tone, so the frequency names the song and the level is the volume;
3. what it says on the live line (the relay tap's `live.jsonl`);
4. the screen, read with tesseract, only where nothing else tells.

Made from X15's `native_release.py` and `x6.py`'s `DumpPcm` (experiments/x15), with a template
Wine home (below) and readiness checked from the profile, never assumed from a sleep.

The template Wine home: a new Wine home keeps its whole registry in memory until a save about
30 s after Wine starts or a clean shutdown; a first run ended before that leaves every later
start on a near-empty registry (no time zones: the app exits with `other:193`). So the kit makes
one home once, shuts Wine down cleanly, checks `system.reg` is whole, and copies it per run. One
for the whole machine (`~/.cache/nexus-walk-shared/`): it is copied, never started or written to."""
import array
import contextlib
import csv
import io
import fcntl
import json
import math
import os
import re
import shutil
import subprocess
import threading
import time
from pathlib import Path

import home
import homes
import library
from config import MUSIC_HOST, NEXUS_HOST, PC_NAME, PEOPLE, Run

SIZE = (1143, 746)
SERIES = "v1"       # the 1.x series' own folder in each of the profile's three


class WindowsError(RuntimeError):
    pass


def sh(*args, check=True, **kw):
    return subprocess.run([str(a) for a in args], check=check, capture_output=True, **kw)


KEEP_TEMPLATES = 2      # the Wine image in use and the one before it


@contextlib.contextmanager
def template_home(run: Run, say=print, places=None):
    """A Wine home that Wine has started and shut down cleanly once (registry saved), to copy from while
    in here: the lock is shared by those who copy, and had alone by who makes one or removes an old one."""
    places = places or homes.Places()
    image_id = sh("docker", "image", "inspect", "--format", "{{.Id}}", run.wine_image).stdout.decode().strip()
    template = places.shared / f"wine-template-{image_id.split(':')[-1][:12]}"
    places.shared.mkdir(parents=True, exist_ok=True)
    with open(places.shared / ".wine-template.lock", "a+") as lock:
        while True:
            fcntl.flock(lock, fcntl.LOCK_SH)
            if whole(template):
                break
            # Alone, to make it: another slice starting meanwhile looks again until it finds it made. (It
            # doesn't queue for the lock: it would then wait for the first one's copying too.)
            fcntl.flock(lock, fcntl.LOCK_UN)
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                time.sleep(0.2)
                continue
            make_template(run, template, say)
            old_templates(places, template)
            fcntl.flock(lock, fcntl.LOCK_UN)
        yield template


def whole(template):
    registry = template / "wine" / "system.reg"
    return registry.exists() and registry.stat().st_size > 1_000_000


def old_templates(places, now_made):
    """All but the newest two go, when a new one is made (the lock had alone: nobody copies from one)."""
    if homes.gate_running(places):
        return
    others = [path for path in places.shared.glob("wine-template-*") if re.fullmatch(r"wine-template-[0-9a-f]{12}", path.name)
              and path != now_made and path.is_dir() and not path.is_symlink()]
    for old in sorted(others, key=lambda path: path.stat().st_mtime, reverse=True)[KEEP_TEMPLATES - 1:]:
        shutil.rmtree(old, ignore_errors=True)


def make_template(run, template, say):
    if whole(template):
        return template
    # Under another name until Wine has ended: its registry is there long before it is done. One name for
    # every slice's maker, so that one left behind by a killed walk is ended before the next begins.
    making = template.with_name(template.name + ".making")
    name = "nexus-walk-shared-template"
    sh("docker", "rm", "-f", name, check=False, timeout=60)
    for half in template.parent.glob("wine-template-*.making"):
        shutil.rmtree(half, ignore_errors=True)
    shutil.rmtree(template, ignore_errors=True)
    making.mkdir(parents=True)
    say("windows: making the template Wine home (once, about a minute)")
    sh("docker", "run", "--rm", "--init", "--name", name, "--network", "none", "--user", f"{os.getuid()}:{os.getgid()}",
       "-v", f"{making}:/walk", "-e", "HOME=/walk", "-e", "WINEPREFIX=/walk/wine", "-e", "WINEARCH=win64",
       "-e", "WINEDLLOVERRIDES=mscoree,mshtml=;winemenubuilder.exe=d", "-e", "WINEDEBUG=-all",
       run.wine_image, "bash", "-c", "/usr/lib/wine/wine64 wineboot -i && /usr/lib/wine/wineserver -w", timeout=300)
    size = (making / "wine" / "system.reg").stat().st_size
    if size < 1_000_000:
        raise WindowsError(f"the template Wine home's registry is {size} bytes: Wine did not save it")
    making.rename(template)
    return template


class Sound(threading.Thread):
    """Reads `audio.raw` as Wine's ALSA writes it: (time, frames added, level, hertz) samples."""

    RATE = 48000

    def __init__(self, path: Path):
        super().__init__(daemon=True)
        self.path = path
        self.samples = []
        self.stop = False
        self.offset = path.stat().st_size if path.exists() else 0

    def run(self):
        while not self.stop:
            time.sleep(.1)
            try:
                size = self.path.stat().st_size
            except FileNotFoundError:
                self.samples.append((time.monotonic(), 0, 0.0, None))
                continue
            if size < self.offset:
                self.offset = 0
            added = size - self.offset
            level, hertz = 0.0, None
            if added >= 8:
                start = max(self.offset, size - 8 * self.RATE // 4)   # at most the last 0.25 s
                start -= (start - self.offset) % 8
                with open(self.path, "rb") as f:
                    f.seek(start)
                    data = f.read(size - start)
                data = data[: len(data) - len(data) % 8]
                values = array.array("f")
                values.frombytes(data)
                left = values[0::2]
                if left:
                    level = math.sqrt(sum(v * v for v in left) / len(left))
                    if level > 1e-3 and len(left) > 2000:
                        hertz = self.tone(left)
            self.offset = size
            self.samples.append((time.monotonic(), added // 8, level, hertz))

    def tone(self, left):
        """The tone of a reading: whole waves, over the time from the first one's start to the last
        one's. (Counted over the whole reading instead, a wave whose start fell on its edge was lost: Hour One's 33
        waves in 7,200 frames were 32, 213 Hz, more than 3 % off and so no song at all.)"""
        starts = [n for n, (a, b) in enumerate(zip(left, left[1:])) if a < 0 <= b]
        return (len(starts) - 1) * self.RATE / (starts[-1] - starts[0]) if len(starts) > 1 else 0.0

    def recent(self, seconds):
        now = time.monotonic()
        return [s for s in self.samples if s[0] >= now - seconds]

    def sounding(self, seconds=0.6):
        recent = self.recent(seconds)
        return sum(s[1] for s in recent if s[2] > 1e-3) > self.RATE * seconds * 0.5

    def level(self, seconds=1.0):
        loud = [s[2] for s in self.recent(seconds) if s[2] > 1e-3]
        return sum(loud) / len(loud) if loud else 0.0

    def song(self, seconds=0.8):
        """The walk song whose tone is sounding, or None. Only a steady tone names a song: at
        a change of song a reading spans both tones and its count falls between them (Copper
        Two's 494 Hz and Hour Three's 311 Hz read once as 360 Hz, which is Hour Four), so
        every reading in the window must name the same song."""
        recent = [s for s in self.recent(seconds) if s[2] > 1e-3]
        titles = {library.title_of_tone(s[3]) if s[3] else None for s in recent}
        if len(recent) < 4 or len(titles) != 1:
            return None
        return titles.pop()

    def played(self, since):
        """Seconds of music the copy has written while sounding since `since` (the walk's monotonic clock):
        what a song's place in the queue depends on, where the walk's own clock does not (see `pace`)."""
        return round(sum(s[1] for s in self.samples if s[0] > since and s[2] > 1e-3) / self.RATE)

    def pace(self, seconds=30):
        """How fast the copy plays against the walk's clock: the frames written while it sounded over the
        last `seconds`, against 48,000 a second (1.0 is real time), or None with too little to go on. The
        file is written through ALSA's null device, which keeps no clock of its own: in J5b's pictures
        (16 Dec) the app's own song positions ran about 1.5 times as fast as the walk's clock, in the
        pocket scene's passing run at 1ef14584 and its failing run at 9cf660d5 alike. A walk that counts
        on a song lasting so long in the walk's time says so with this figure, or leaves room for it."""
        recent = [s for s in self.recent(seconds) if s[2] > 1e-3]
        if len(recent) < 10:
            return None
        span = recent[-1][0] - recent[0][0]
        return round(sum(s[1] for s in recent[1:]) / (self.RATE * span), 2) if span > 0 else None


def until_true(test, seconds, step=0.3):
    end = time.monotonic() + seconds
    while True:
        if test():
            return True
        if time.monotonic() > end:
            return False
        time.sleep(step)


class Windows:
    """One copy of the Windows app."""

    # Where the copy finds the Nexus backend's name: the pacer. A walk that cuts the copy's line
    # puts a relay of its own there (walks/jam/joining.py).
    nexus_at = "127.0.0.6"
    music_at = "127.0.0.6"
    # Which series the copy is, by its folder in each of the profile's three ("" is 0.x, which has none), and the Nexus
    # server it signs in at when that is not the run's own (`become`: the Windows fresh set).
    series, origin = SERIES, None

    def __init__(self, run: Run, exe: Path, label="pc", device_name=PC_NAME, seed=None, unmanaged=False):
        self.run, self.exe, self.label, self.device_name = run, Path(exe).resolve(), label, device_name
        # Quit-timing walks only (O6, 21 Dec 2026): Wine's X11 driver hands this copy's windows to
        # no window manager, so that hiding the window at a quit does not wait 2 s for one (the
        # rig's Xvfb has none). Off by default: the kit's fixed-point presses (the sign-in button,
        # the yearly notice's buttons) miss under it. See README, "Wine quirks".
        self.unmanaged = unmanaged
        # A kept profile from before the backend (C61 F1: `--seed`), copied in at the start.
        self.seed = Path(seed) if seed else None
        self.name = run.name(label)
        self.home = run.homes / label
        self.display = f":{run.base // 10}"
        self.sound = None
        self.extra = {}   # settings a set wants from the first start (the m1 set: a streaming quality)
        self.steps = []   # (time, what) of every press, for the evidence

    # -- start and stop -----------------------------------------------------------------
    def start(self, say=print, keep_home=False):
        """Starts the copy in a new home (`keep_home`: again in the home it had, as a person
        starts the app again after quitting it)."""
        if not self.exe.is_file():
            raise WindowsError(f"no Windows exe at {self.exe}")
        sh("docker", "rm", "-f", self.name, check=False)
        if not keep_home:
            self.make_home(say)
        self.label_home()                       # (again at every start: its three days are counted from the last)
        ca = self.home / "ca-certificates.crt"
        ca.write_text(Path("/etc/ssl/certs/ca-certificates.crt").read_text() + (self.run.tls / "front.pem").read_text())
        w, h = SIZE
        sh("docker", "run", "-d", "--init", "--memory", "2g", "--network", "host", "--name", self.name,
           "--user", f"{os.getuid()}:{os.getgid()}", "--dns", "127.0.0.1",
           # Both names lead to the pacer (standins/pacer.py), never straight to the front.
           "--add-host", f"{NEXUS_HOST}:{self.nexus_at}", "--add-host", f"{MUSIC_HOST}:{self.music_at}",
           "--add-host", "api.github.com:127.0.0.1",
           "-v", f"{self.home}:/walk", "-v", f"{self.exe}:/app.exe:ro", "-v", f"{ca}:/etc/ssl/certs/ca-certificates.crt:ro",
           "-e", "HOME=/walk", "-e", "WINEPREFIX=/walk/wine", "-e", "WINEARCH=win64", "-e", "WINEDEBUG=-all",
           "-e", "WINEDLLOVERRIDES=mscoree,mshtml=;winemenubuilder.exe=d",
           "-e", r"NEXUS_MUSIC_HOME=Z:\walk\profile", "-e", f"NEXUS_WINDOW_SIZE={w}x{h}",
           "-e", "SLINT_BACKEND=winit-software", "-e", f"DISPLAY={self.display}", self.run.wine_image,
           "bash", "-c", f"Xvfb {self.display} -screen 0 1280x850x24 -nolisten tcp & sleep 1; "
           "/usr/lib/wine/wine64 /app.exe >> /walk/wine.log 2>&1; /usr/lib/wine/wineserver -w")
        self.sound = Sound(self.home / "audio.raw")
        self.sound.start()
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            if not self.running():
                raise WindowsError("the Windows copy exited at start: " + self.crash())
            if self.words("Sign in") or self.words("Albums"):
                return
            # A2: started again in a kept home whose account was never told (the notice closed
            # or left open in an earlier run): the yearly recap notice is over the library and
            # dims it. The window has drawn; the caller answers the notice. (A new home has no
            # session, so a fresh start is not read for it.)
            if keep_home and self.choice_open():
                return
            time.sleep(1)
        raise WindowsError("the Windows copy's window did not draw in 90 s")

    def label_home(self):
        homes.write_label(self.run.homes, "pc", self.run.slice, self.run.homes.name, [self.name], home.slice_lock(self.run), homes.Places())

    def make_home(self, say=print):
        with template_home(self.run, say) as template:
            shutil.rmtree(self.home, ignore_errors=True)
            self.home.mkdir(parents=True)
            self.label_home()                   # (before the copying: a walk killed in it leaves a home too)
            shutil.copytree(template / "wine", self.home / "wine", symlinks=True)
        if self.series and self.origin is None:
            self.old_series()
        settings = {}
        if self.seed:
            # A copy of the kept profile (never the kept one itself), its music server named as
            # this rig's: the music login the rig's backend hands is then the one it had. Its
            # caches (the old server's library copy and pages, covers, songs) are left out: they
            # are that server's, not the person's things.
            for part in ("config", "data"):
                if (self.seed / part).is_dir():
                    shutil.copytree(self.seed / part, self.folder(part), symlinks=True)
            settings = json.loads((self.folder("config") / "settings.json").read_text())
            settings["server"] = self.run.music_origin
            # Its own theme is left out: under another the kit's reading misses the words
            # inside dialogs, and how the app looks is not what a seeded walk is about.
            settings.pop("theme", None)
            settings.pop("theme_at", None)
        config = self.folder("config")
        config.mkdir(parents=True, exist_ok=True)
        settings.update(device_name=self.device_name, sync=True, **self.QUIET, **self.extra)
        (config / "settings.json").write_text(json.dumps(settings))
        (self.home / ".asoundrc").write_text(ALSA)
        if getattr(self, "unmanaged", False):
            with (self.home / "wine" / "user.reg").open("a") as reg:
                reg.write('\n[Software\\\\Wine\\\\X11 Driver] 1797770000\n"Managed"="N"\n')

    # What the rig needs of either series: no update looked for, and closing ends the app.
    QUIET = dict(check_updates=False, close_to_tray=False, autoplay=False, scrobble=False)

    def become(self, exe, series, origin):
        """The other series in the same home from the next start on, as on a PC that has both. At its own first
        start it finds no file of its own but the rig's four settings."""
        self.exe, self.series, self.origin = Path(exe).resolve(), series, origin
        own = self.folder("config") / "settings.json"
        if self.home.exists() and not own.exists():
            own.parent.mkdir(parents=True, exist_ok=True)
            own.write_text(json.dumps(self.QUIET))

    def running(self):
        out = sh("docker", "inspect", "--format", "{{.State.Running}}", self.name, check=False).stdout.decode().strip()
        return out == "true"

    def crash(self):
        log = self.folder("data") / "crash.log"
        for path in (log, self.folder("config") / "crash.log"):
            if path.exists():
                return path.read_text(errors="replace")[-300:]
        return "no crash.log"

    def close(self):
        """Ends the app as a person would (Alt+F4), so Wine saves its registry, then the
        container. A copy that will not close is removed."""
        if self.sound:
            self.sound.stop = True
        if self.running():
            self.key("alt+F4")
            try:
                sh("docker", "wait", self.name, timeout=40)
            except subprocess.TimeoutExpired:
                pass
        sh("docker", "rm", "-f", self.name, check=False)

    # -- the screen -----------------------------------------------------------------------
    def cmd(self, *args, check=True):
        return sh("docker", "exec", self.name, *args, check=check)

    def screenshot(self):
        return self.cmd("import", "-window", "root", "png:-", check=False).stdout

    def shot(self, path: Path):
        data = self.screenshot()
        if data:
            path.write_bytes(data)
        return path

    def ocr(self):
        """The words on screen, grouped into rows by where they sit (tesseract's own lines
        split on this theme): a list of rows, each a list of (x, y, w, h, word), left to right."""
        self.pin()
        # Light words on the dark theme: tesseract reads them far better grey and negated.
        img = self.cmd("import", "-window", "root", "-colorspace", "Gray", "-negate", "png:-", check=False).stdout
        if not img:
            return []
        out = subprocess.run(["tesseract", "stdin", "stdout", "--psm", "11", "tsv"], input=img, capture_output=True)
        if out.returncode:
            return []
        found = []
        for item in csv.DictReader(io.StringIO(out.stdout.decode()), delimiter="\t"):
            word = (item.get("text") or "").strip()
            if word:
                found.append((int(item["left"]), int(item["top"]), int(item["width"]), int(item["height"]), word))
        self.measure(found)
        found = [(x, y - self.dy, w, h, word) for x, y, w, h, word in found]
        return self.rows(found)

    @staticmethod
    def rows(found):
        """Words grouped into rows by where they sit, each row left to right."""
        rows = []
        for word in sorted(found, key=lambda w: w[1] + w[3] / 2):
            middle = word[1] + word[3] / 2
            if rows and abs(rows[-1][0] - middle) <= 8:
                rows[-1][1].append(word)
            else:
                rows.append([middle, [word]])
        return [sorted(row, key=lambda w: w[0]) for _, row in rows]

    # Where A2's yearly recap notice is drawn, in the kit's layout. Read by itself, tesseract
    # finds the box also where a whole-screen read skips all of it: its "Saving…" state, twice
    # in R2 on 21 Dec (the picture plain to the eye, not one of its words read).
    NOTICE_AREA = (200, 100, 960, 760)

    def ocr_notice(self):
        """The words in NOTICE_AREA alone, as `ocr` gives them (rows, in the kit's layout; the
        content offset is the last one `ocr` measured)."""
        self.pin()
        x0, y0, x1, y1 = self.NOTICE_AREA
        img = self.cmd("import", "-window", "root", "-crop", f"{x1 - x0}x{y1 - y0}+{x0}+{y0 + self.dy}", "+repage",
                       "-colorspace", "Gray", "-negate", "png:-", check=False).stdout
        if not img:
            return []
        out = subprocess.run(["tesseract", "stdin", "stdout", "--psm", "11", "tsv"], input=img, capture_output=True)
        if out.returncode:
            return []
        found = []
        for item in csv.DictReader(io.StringIO(out.stdout.decode()), delimiter="\t"):
            word = (item.get("text") or "").strip()
            if word:
                found.append((int(item["left"]) + x0, int(item["top"]) + y0, int(item["width"]), int(item["height"]), word))
        return self.rows(found)

    def read_twice(self, place, must=False):
        """The words in `place` (left, top, width, height on the screen), row by row: [(text, x, y, words)], read at
        twice the size and in two ways: its scattered words, and as one page, which alone sees a main button's. A
        check that something is *not* there asks with `must`: a window that gave no picture is then an error, not an absence."""
        left, top, width, height = place
        rows = {}
        image = self.cmd("import", "-window", "root", "-crop", f"{width}x{height}+{left}+{top}", "+repage", "-colorspace", "Gray",
                         "-negate", "-resize", "200%", "png:-", check=False).stdout
        assert image or not must, "the window could not be read at all"
        for way in ("11", "6"):
            said = subprocess.run(["tesseract", "stdin", "stdout", "--psm", way, "tsv"], input=image, capture_output=True).stdout.decode()
            for word in csv.DictReader(io.StringIO(said), delimiter="\t"):
                if (word.get("text") or "").strip() and float(word["conf"]) > 30:
                    key = (way, word["block_num"], word["par_num"], word["line_num"])
                    x, y, w, h = (int(word[k]) // 2 for k in ("left", "top", "width", "height"))
                    rows.setdefault(key, []).append((x, y, w, h, word["text"].strip()))
        found = []
        for words in rows.values():
            found.append((" ".join(w[4] for w in words), left + (words[0][0] + words[-1][0] + words[-1][2]) // 2,
                          top + sum(w[1] + w[3] // 2 for w in words) // len(words), words))
        found.sort(key=lambda row: row[2])
        return found

    def seen_in(self, place, *texts):
        """Which of these words are in `place` just now (the reader loses a space now and then). A window that gives no
        picture is an error, not an absence."""
        rows = [row[0].casefold().replace(" ", "") for row in self.read_twice(place, must=True)]
        return [text for text in texts if any(text.casefold().replace(" ", "") in row for row in rows)]

    PLACE = (4, 30)      # where Wine puts the window at start; every position the kit uses assumes it

    def window(self):
        """The app's main window: (id, x, y, width, height), or None. Found by its class (Wine
        names it after the exe, `app.exe` here), the largest such window: never by its title,
        which is the song's while one plays ("Hour One - Slow Signal")."""
        said = self.cmd("bash", "-c", "for w in $(xdotool search --onlyvisible --class '^app\\.exe$'); do "
                        "xdotool getwindowgeometry --shell $w; echo; done", check=False).stdout.decode()
        found = []
        for block in said.split("\n\n"):
            place = dict(line.split("=", 1) for line in block.split() if "=" in line)
            if place.get("WINDOW") and place.get("WIDTH"):
                found.append((place["WINDOW"], int(place["X"]), int(place["Y"]), int(place["WIDTH"]), int(place["HEIGHT"])))
        return max(found, key=lambda f: f[3] * f[4]) if found else None

    def pin(self):
        """Puts the window back where it starts if it has moved (once seen 30 px lower, which
        made every click miss), and says so in the steps."""
        found = self.window()
        if not found:
            return
        place = dict(WINDOW=found[0], X=found[1], Y=found[2])
        at = (int(place["X"]), int(place["Y"]))
        if at != self.PLACE:
            self.note(f"(the window had moved to {at[0]},{at[1]}: put back at {self.PLACE[0]},{self.PLACE[1]})")
            self.cmd("xdotool", "windowmove", place["WINDOW"], *self.PLACE, check=False)
            time.sleep(.3)

    # Where the side bar's "Nexus Music" sits (its middle) in the layout every position in the
    # kit was taken from. Now and then (the line's build in two of four starts; not yet seen
    # with 0.41.21 as released) the same window draws its content 30 px lower, all of its top
    # bar showing.
    # Words read are moved by the difference, and clicks moved back, so the kit's positions
    # hold for both.
    LANDMARK_Y = 93
    dy = 0

    def measure(self, found):
        for (x, y, w, h, word), nxt in zip(found, found[1:]):
            if word == "Nexus" and nxt[4] == "Music" and 40 <= x <= 120 and 40 <= y <= 220:
                dy = round(y + h / 2 - 0.5) - self.LANDMARK_Y
                if abs(dy - self.dy) >= 3:          # (a pixel or two is the reading's own jitter)
                    self.note(f"(this build draws its content {dy} px from where the kit's positions were taken: "
                              f"positions moved by {dy})")
                    self.dy = dy
                return

    def at(self, point):
        """A position in the kit's layout, on this screen."""
        return point[0], point[1] + self.dy

    def words(self, text, *, box=(0, 0, 1280, 850), lines=None):
        """Where the words `text` are on screen (their middle), or None. Words must follow
        one another on one row, less than 40 px apart."""
        match = text.casefold().split()
        rows = lines if lines is not None else self.ocr()
        # A large heading can be split between two rows (its words' middles lie more than
        # 8 px apart, and a smaller word beside it pulls one of them into its row): neighbouring
        # rows are tried together too, with words that overlap top to bottom.
        tries = list(rows)
        if len(match) > 1:
            tries += [sorted(a + b, key=lambda w: w[0]) for a, b in zip(rows, rows[1:])]
        for row in tries:
            words = [w[4].casefold().strip(":,.;‘’'\"“”|") for w in row]
            for n in range(len(words) - len(match) + 1):
                if words[n:n + len(match)] != match:
                    continue
                run = row[n:n + len(match)]
                if any(b[0] - (a[0] + a[2]) > 40 for a, b in zip(run, run[1:])):
                    continue
                if any(b[1] >= a[1] + a[3] or a[1] >= b[1] + b[3] for a, b in zip(run, run[1:])):
                    continue
                x = (run[0][0] + run[-1][0] + run[-1][2]) // 2
                y = run[0][1] + run[0][3] // 2
                if box[0] <= x <= box[2] and box[1] <= y <= box[3]:
                    return x, y
        return None

    def text(self):
        return " ".join(w[4] for row in self.ocr() for w in row)

    # -- pressing -------------------------------------------------------------------------
    def note(self, what):
        self.steps.append((time.time(), what))

    # The kit's faults (walks/run --break): asked before every press, hook(kind, what) returns
    # None (press it), "drop" (a press that never arrives) or, for typing, other text.
    hook = None

    def hooked(self, kind, what):
        said = self.hook(kind, what) if self.hook else None
        if said is not None:
            self.note(f"(fault) {kind} {what!r}: " + ("dropped" if said == "drop" else f"typed as {said!r}"))
        return said

    def click(self, point, what=""):
        if self.hooked("click", what) == "drop":
            return
        self.note(f"click {point} {what}")
        self.cmd("xdotool", "mousemove", *self.at(point), "click", "1")

    def key(self, keys, what=""):
        if self.hooked("key", keys) == "drop":
            return
        self.note(f"key {keys} {what}")
        self.cmd("xdotool", "key", "--clearmodifiers", keys, check=False)

    def type(self, value, secret=False):
        said = self.hooked("type", "(a fixture password)" if secret else value)
        if said == "drop":
            return
        value = value if said is None else said
        self.note("type " + ("(a fixture password)" if secret else repr(value)))
        self.cmd("xdotool", "type", "--clearmodifiers", "--delay", "20", value)

    # -- signing in -----------------------------------------------------------------------
    def sign_in(self, who="wren", recap="accept"):
        """Fills the sign-in form (its fields sit at fixed places in the fixed window) and
        returns when the library's page is drawn. `recap`, how the yearly recap notice is
        answered as it comes (see `accept_notice`): "accept" (the default) as a person who just
        wants to listen does: Accept on C53's notice, OK on A2's; "off" Switch off on A2's;
        "later" puts it off (Escape: nothing sent); "leave" leaves it open (the recap set), and
        the notice itself is then taken as signed in."""
        person = PEOPLE[who]
        self.accept_notice(recap)
        if self.words("Albums") or (recap == "leave" and (self.recap_open() or self.choice_open())):
            return
        if not wait_for(lambda: self.words("Sign in to Nexus Music"), 20):
            raise WindowsError("no sign-in form: " + self.text()[:200])
        self.fill_sign_in(self.origin or self.run.nexus_origin, person["email"], person["password"])

        def signed():
            self.accept_notice(recap)
            return self.words("Albums") or (recap == "leave" and (self.recap_open() or self.choice_open()))
        if not wait_for(signed, 60, 1):
            raise WindowsError("sign-in did not reach the library: " + self.stalled(recap))
        for _ in range(2):
            time.sleep(.5)
            self.accept_notice(recap)

    def fill_sign_in(self, origin, email, password):
        for y, value, secret in ((335, origin, False), (420, email, False), (505, password, True)):
            self.click((575, y), "sign-in field")
            self.key("ctrl+a")
            self.type(value, secret)
        self.click((575, 590), "Sign in")

    def accept_notice(self, recap="accept"):
        """The notice of what the Nexus server records, after a first sign-in: its OK. Then the
        yearly recap notice, as `recap` says: "accept" presses C53's Accept or A2's OK; "off"
        presses A2's Switch off; "later" puts either off (Escape: C53's Later, A2's close, both
        sending nothing); "leave" leaves either open. True if a notice was answered."""
        # Up to two notices come after a first sign-in, one at a time in the same box (ui/app.slint,
        # `notice-on`): first "What your Nexus server records" (OK), then the yearly recap notice:
        # C53's "What this server records" (Later / Accept) at a server that does not take recap
        # choices, A2's "Your yearly recap" (Read what is recorded / Switch off / OK) at one that
        # does. While either is open the window takes no shortcuts.
        lines = self.ocr()
        title = self.words("server records", lines=lines)
        if not title:
            return self.answer_choice(recap, lines)
        if recap == "leave" and not self.words("Your Nexus server records", lines=lines):
            return False
        if recap in ("later", "off") and not self.words("Your Nexus server records", lines=lines):
            # C53's notice has no Switch off: put off, so nothing is accepted.
            self.key("Escape", "the recap notice (C53): put off (Escape, its Later)")
            time.sleep(.8)
            return True
        # The box is centred in the window (its middle at x 575), 520 px wide, or 680 when it
        # offers Later; its main button sits at its right, 46 px below its last line of words
        # (tesseract seldom reads the word on the coloured button itself).
        width = 520 if self.words("Your Nexus server records", lines=lines) else 680
        right = 575 + width // 2
        # (Rows of four words or more: a button's outline reads as a stray "~ 2".)
        last = max((row[0][1] + row[0][3] // 2 for row in lines if len(row) >= 4
                    and 575 - width // 2 <= row[0][0] <= right and title[1] < row[0][1] < 700), default=None)
        if last is None:
            return False
        self.click((right - 60, last + 46), "the notice's main button")
        time.sleep(.8)
        return True

    # -- A2's yearly recap notice -------------------------------------------------------------
    # Its box is 680 px wide, centred at x 575, its words from x 266. Its buttons sit in one row
    # at the box's right, 46 px below its last line of words, as C53's do: Read what is recorded,
    # Switch off, OK. tesseract reads none of their words (their outlines read as "ee", "«)"), so
    # they are placed from the box's right edge, as drawn by 30dde662: box 236-916, row at y 472,
    # OK's middle 54 px in, Switch off's 144, Read what is recorded's 294.
    CHOICE_OK_IN, CHOICE_OFF_IN, CHOICE_READ_IN = 54, 144, 294

    def choice_row(self, lines):
        """The y of A2's button row (46 px below the box's last line of words), or None if the
        notice is not open: its title and its first words both read."""
        title = self.words("Your yearly recap", lines=lines)
        if not title or not self.words("keeps a detailed record", lines=lines):
            return None
        last = max((row[0][1] + row[0][3] // 2 for row in lines
                    if abs(row[0][0] - (575 - 340 + 31)) <= 8 and title[1] < row[0][1] < 700), default=None)
        return None if last is None else last + 46

    def choice_open(self, lines=None):
        """A2's yearly recap notice ("Your yearly recap": Read what is recorded, Switch off,
        OK) is open."""
        return self.choice_row(lines if lines is not None else self.ocr_notice()) is not None

    def choice_gone(self):
        """A2's notice is not open on two reads 0.7 s apart: now and then tesseract reads none of
        the box at all (seen once in R2 at 0.3 s after OK, the notice open with "Saving…"), so
        one read without it is not taken as its going."""
        if self.choice_open():
            return False
        time.sleep(0.7)
        return not self.choice_open()

    def choice_press(self, button, lines=None, why=""):
        """Presses one of A2's buttons ("OK", "Switch off", "Read what is recorded") where it sits
        now; False if the notice is not open."""
        y = self.choice_row(lines if lines is not None else self.ocr_notice())
        if y is None:
            return False
        inset = {"OK": self.CHOICE_OK_IN, "Switch off": self.CHOICE_OFF_IN, "Read what is recorded": self.CHOICE_READ_IN}[button]
        self.click((575 + 340 - inset, y), f"the yearly recap notice (A2): {button} {why}".rstrip())
        return True

    def choice_said(self, lines=None):
        """The words read inside A2's notice, below its title and above its buttons: its body, and
        after it "Saving…" while a press is out or the line after one not saved. The checks look
        for those, which the body never says ("" if the notice is not open)."""
        lines = lines if lines is not None else self.ocr_notice()
        title, y = self.words("Your yearly recap", lines=lines), self.choice_row(lines)
        if not title or y is None:
            return ""
        # (Rows whose middle lies within 24 px of the buttons' are their outlines, read as "ee".)
        return " ".join(w[4] for row in lines if title[1] < row[0][1] and row[0][1] + row[0][3] // 2 < y - 24 for w in row
                        if 575 - 340 <= w[0] <= 575 + 340)

    def answer_choice(self, recap, lines):
        """A2's notice, if open in `lines`, answered as `recap` says (see `accept_notice`), and
        waited out; True if it was. A notice still open 20 s after is the kit's failure, said."""
        y = self.choice_row(lines)
        if recap not in ("accept", "off", "later") or y is None:
            return False
        if recap == "accept":
            what = "OK"
            self.choice_press("OK", lines)
        elif recap == "off":
            what = "Switch off"
            self.choice_press("Switch off", lines, "(the walk asked for it)")
        else:
            what = "Escape"
            self.key("Escape", "the yearly recap notice (A2): put off, nothing sent (the walk asked for it)")
        if not until_true(self.choice_gone, 20, 0.5):
            raise WindowsError(f"the yearly recap notice (A2) was still open 20 s after {what}: " + self.text()[:200])
        return True

    def stalled(self, recap):
        """Why a sign-in has not reached the library, from what is on screen now: a notice
        still open over it (which), the sign-in form still showing, or neither."""
        lines = self.ocr()
        seen = " ".join(w[4] for row in lines for w in row)[:200]
        if self.choice_open(lines) or self.choice_open():
            why = f"the yearly recap notice (A2) is still open over it (the kit's answer: {recap})"
        elif self.words("Your Nexus server records", lines=lines):
            why = "the notice of what the Nexus server records is still open over it"
        elif self.recap_open(lines):
            why = f"the recap notice (C53) is still open over it (the kit's answer: {recap})"
        elif self.words("Sign in to Nexus Music", lines=lines):
            why = ("the sign-in form is still on screen, so the presses on it may have missed (the kit's content "
                   f"offset is {self.dy} px, measured only from the library's side bar; see README, Wine quirks)")
        else:
            why = "no notice and no sign-in form, and the library was never drawn"
        return f"{why}: {seen}"

    # -- the recap notice (C53) -------------------------------------------------------------
    def recap_open(self, lines=None):
        """The recap notice ("What this server records", with Later and Accept) is open."""
        lines = lines if lines is not None else self.ocr()
        return bool(self.words("What this server records", lines=lines)) and not self.words("Your Nexus server records", lines=lines)

    def recap_button(self, lines=None):
        """Where the recap notice's Accept is: at the box's right (680 px wide, centred at x
        575), 46 px below its last line of words, as accept_notice finds it. Read while the row
        beside the buttons is empty; the buttons never move (C53), so the place is kept."""
        lines = lines if lines is not None else self.ocr()
        title = self.words("What this server records", lines=lines)
        if not title:
            return None
        right = 575 + 340
        last = max((row[0][1] + row[0][3] // 2 for row in lines if len(row) >= 4
                    and 575 - 340 <= row[0][0] <= right and title[1] < row[0][1] < 700
                    and not self.words("reach your Nexus server", lines=[row])), default=None)
        return None if last is None else (right - 60, last + 46)

    def recap_words(self, button):
        """What the notice says beside its buttons (core's words), read in the row of `button`,
        left of Later: "" for nothing."""
        row_y = button[1]
        words = [w for row in self.ocr() for w in row
                 if abs(w[1] + w[3] / 2 - row_y) <= 14 and 575 - 340 <= w[0] <= button[0] - 160]
        return " ".join(w[4] for w in sorted(words, key=lambda w: w[0])).strip()

    def resize(self, width, height):
        """The window's size, as a person drags it (its place kept). Checked afterwards: a size
        that did not take is the kit's failure, said, never a picture at the wrong size."""
        found = self.window()
        if not found:
            raise WindowsError("no Windows window to resize")
        self.note(f"window size {width}x{height}")
        self.cmd("xdotool", "windowsize", found[0], str(width), str(height), check=False)
        size = until_true(lambda: (now := self.window()) and (now[3], now[4]) == (width, height), 5)
        if not size:
            now = self.window()
            raise WindowsError(f"the window did not take the size {width}x{height} (it is {now[3]}x{now[4]})" if now
                               else "the window went while being resized")
        time.sleep(1.5)

    def attach(self):
        """Takes over a copy already running (for trying the driver by hand)."""
        self.sound = Sound(self.home / "audio.raw")
        self.sound.start()
        return self

    # -- reading the profile -----------------------------------------------------------------
    def profile(self):
        return self.home / "profile"

    def folder(self, part):
        """The copy's own folder in `part` (config, cache or data) of the profile: 1.x's is in a folder of its series."""
        return self.profile() / part / self.series

    # Made-up files where 0.x keeps its own: 1.x never reads, changes or removes them.
    OLD = {"config/settings.json": '{"device_name":"Old Porch","volume":0.11}', "config/queue-nexus-1-aa.json": '{"songs":[]}',
           "config/history-nexus-1-aa.json": "[]", "config/plays-1-aa.log": '["old id", 1]\n', "cache/pages/old/library.json": '{"songs":[],"count":0}',
           "cache/songs/old.mp3": "not music", "data/downloads/old/old.mp3": "not music", "data/crash.log": "an old one"}
    OLD_TIME = 1_760_000_000

    def old_series(self):
        for name, text in self.OLD.items():
            path = self.profile() / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
            os.utime(path, (self.OLD_TIME, self.OLD_TIME))

    def old_series_changed(self):
        """What has become of those: a line for each that is not as it was, and for each file that is new there."""
        said = []
        for name, text in self.OLD.items():
            path = self.profile() / name
            if not path.is_file():
                said.append(f"{name} is gone")
            elif path.read_text(errors="replace") != text or int(path.stat().st_mtime) != self.OLD_TIME:
                said.append(f"{name} was changed")
        for path in sorted(self.profile().rglob("*")):
            name = path.relative_to(self.profile()).as_posix()
            if path.is_file() and name not in self.OLD and SERIES not in name.split("/")[:2]:
                said.append(f"{name} is new, outside the series' own folder")
        return said

    def settings(self):
        try:
            return json.loads((self.folder("config") / "settings.json").read_text())
        except (OSError, ValueError):
            return {}

    def library_copy(self):
        """(songs, count stamped) of the app's own copy of the library, or None."""
        for path in sorted((self.folder("cache") / "pages").glob("*/library.json")):
            try:
                copy = json.loads(path.read_text())
            except (OSError, ValueError):
                continue
            # (1.x stamps it with what the server said of itself, 0.x with the count alone.)
            return len(copy.get("songs", [])), copy.get("stamp", copy).get("count")
        return None

    def queue(self):
        """(titles in play order, place in it) from the saved queue, or None."""
        config = self.folder("config")
        try:
            queue = json.loads(next(config.glob("queue-nexus-*.json")).read_text())
            place = json.loads(next(config.glob("queue-place-nexus-*.json")).read_text())
        except (StopIteration, OSError, ValueError):
            return None
        songs = queue.get("songs", [])
        order = queue.get("order") or list(range(len(songs)))
        titles = [songs[i]["title"] for i in order if i < len(songs)]
        return titles, place.get("cursor", 0)

    # -- sound ----------------------------------------------------------------------------
    def sounding(self, seconds=0.6):
        return bool(self.sound and self.sound.sounding(seconds))

    def song(self):
        return self.sound.song() if self.sound else None

    def level(self, seconds=1.0):
        return self.sound.level(seconds) if self.sound else 0.0

    # -- what a person does ---------------------------------------------------------------
    PAGE = (280, 60, 830, 690)   # the middle panel, between the side bar and the queue

    def search(self, words):
        """Ctrl+F, the words, Enter: the search page."""
        self.key("Escape")
        self.key("ctrl+f")
        self.key("ctrl+a")
        self.type(words)
        self.key("Return")
        time.sleep(1.5)

    def find_on_page(self, words, seconds=8, box=None):
        return wait_for(lambda: self.words(words, box=box or self.PAGE), seconds, 0.5)

    def open_album(self, album):
        """Finds the album by search and opens its page. If it cannot, it leaves the search
        field (Escape) before saying so: a Space pressed by a later check must reach the
        player, not be typed into the search."""
        try:
            try:
                self._open_album(album)
            except WindowsError as error:
                # Typed just after a start, while the copy signs in, its first letters can be lost: on 16 Dec
                # "Long Hours" reached the field as "ours" (the results said "No albums found for “ours”").
                # A person sees that and types it again; so does the walk, once, and says so.
                if "among the search results" not in str(error):
                    raise
                self.note(f"(search for {album!r} found nothing: typed again)")
                time.sleep(2)
                self._open_album(album)
        except WindowsError:
            self.key("Escape", "leave the search")
            raise

    def _open_album(self, album):
        self.search(album)
        chip = self.find_on_page("Albums", box=(480, 80, 590, 125))   # the results' Albums filter
        if chip:
            self.click(chip, "Albums filter")
            time.sleep(1)
        card = self.find_on_page(album, box=(280, 130, 830, 690))
        if not card and not chip:
            # No Albums filter (after Your stats the search page has shown the stats page's
            # Today / This week chips instead) and the album card's name below the panel's
            # edge: scroll the results down, as a person would.
            self.note("(no Albums filter on the search page: scrolling the results)")
            self.cmd("xdotool", "mousemove", *self.at((550, 400)), "click", "--repeat", "5", "--delay", "60", "5",
                     check=False)
            time.sleep(1)
            card = self.find_on_page(album, 4, box=(280, 130, 830, 690))
        if not card:
            raise WindowsError(f"no album {album!r} among the search results")
        self.click(card, f"album {album}")
        # (Up to 15 s: the page waits for the server's answer, slow through Wine.)
        # (The heading is read by itself too: on Copper Rooms' green a reading of the whole screen passes it over.)
        if not wait_for(lambda: self.words(album, box=(440, 140, 830, 220)) or self.seen_in(self.heading(), album), 15, 0.5):
            raise WindowsError(f"the album page of {album} did not open")

    def heading(self):
        """Where a page's heading is, for `seen_in`: left, top, width, height on the screen."""
        return 440, 140 + self.dy, 390, 80

    def side_lists(self):
        """Where the side bar's playlists are, for `seen_in`."""
        return 12, 480 + self.dy, 250, 210

    def play_row(self, title):
        """Double-clicks a song's row on the page shown: plays from it."""
        row = self.find_on_page(title, box=(280, 330, 830, 690))
        if not row:
            raise WindowsError(f"no row {title!r} on the page")
        self.note(f"double-click {row} row {title}")
        self.cmd("xdotool", "mousemove", *self.at(row), "click", "--repeat", "2", "--delay", "90", "1")

    def row_menu(self, title, item):
        """Right-clicks a song's row on the page shown, then picks a menu item."""
        row = self.find_on_page(title, box=(280, 130, 830, 690))
        if not row:
            raise WindowsError(f"no row {title!r} on the page")
        entry = None
        for attempt in range(2):
            # Under Wine the menu now and then draws late (or the first click is lost): a
            # second right-click after 6 s, never a pick from where it ought to be.
            self.note(f"right-click {row} row {title}" + (" (again)" if attempt else ""))
            self.cmd("xdotool", "mousemove", *self.at(row), "click", "3")
            entry = wait_for(lambda: self.words(item), 6, 0.5)
            if entry:
                break
            self.key("Escape")
        if not entry:
            raise WindowsError(f"no {item!r} in the row's menu")
        self.click(entry, item)

    def add_to_playlist(self, title, playlist):
        """A song's row on the page shown: its menu, Add to playlist, then the playlist in the picker that takes its place."""
        self.row_menu(title, "Add to playlist")
        entry = wait_for(lambda: self.words(playlist, box=(280, 60, 1140, 740)), 6, 0.5)
        if not entry:
            self.key("Escape")
            raise WindowsError(f"no {playlist!r} in the playlist picker")
        self.click(entry, f"the picker's {playlist}")

    def open_playlist(self, name):
        """The side bar's playlist."""
        self.key("Escape")
        row = wait_for(lambda: self.words(name, box=(0, 250, 270, 740)), 10, 0.5)
        if not row:
            raise WindowsError(f"no playlist {name!r} in the side bar")
        self.click(row, f"playlist {name}")
        if not wait_for(lambda: self.words(name, box=(440, 120, 830, 260)) or self.seen_in(self.heading(), name), 15, 0.5):
            raise WindowsError(f"the page of the playlist {name} did not open")

    def colours(self, box):
        """The pixels in `box` (left, top, right, bottom in the kit's layout), as (red, green, blue)."""
        left, top, right, bottom = box
        raw = self.cmd("import", "-window", "root", "-crop", f"{right - left}x{bottom - top}+{left}+{top + self.dy}", "+repage",
                       "-depth", "8", "rgb:-", check=False).stdout
        return list(zip(raw[0::3], raw[1::3], raw[2::3]))

    def play_album(self, album):
        """The album page's own Play button (left of shuffle, under the heading)."""
        self.open_album(album)
        self.click((322, 296), f"Play {album}")

    CONNECT = (842, 60, 1140, 690)      # the Connect panel, at the right when open

    def connect(self, name):
        """Opens Connect (Ctrl+Shift+D) and clicks a device row: "This computer" or a device."""
        if not self.words("Connect", box=self.CONNECT):
            self.key("ctrl+shift+d", "Connect")
        row = wait_for(lambda: self.words(name, box=self.CONNECT), 8, 0.5)
        if not row:
            raise WindowsError(f"no {name!r} in Connect")
        # Click only once the panel has settled (the row read in the same place twice, as a
        # person sees it before clicking): a click 0.4 s after it opened was twice lost.
        for _ in range(6):
            time.sleep(0.5)
            again = self.words(name, box=self.CONNECT)
            if again and abs(again[0] - row[0]) <= 4 and abs(again[1] - row[1]) <= 4:
                break
            self.note(f"(Connect's {name!r} row moved: {row} then {again})")
            row = again or row
        self.click(row, f"Connect: {name}")

    def connect_text(self):
        """The words in the open Connect panel, row by row, as one line ("" if it is closed)."""
        x0, y0, x1, y1 = self.CONNECT
        rows = [[w for w in row if x0 <= w[0] <= x1 and y0 <= w[1] <= y1] for row in self.ocr()]
        return " / ".join(" ".join(w[4] for w in row) for row in rows if row)

    def close_connect(self):
        if self.words("Connect", box=self.CONNECT):
            self.key("ctrl+shift+d", "close Connect")
            wait_for(lambda: not self.words("Connect", box=self.CONNECT), 3, 0.3)

    def open_stats(self):
        entry = self.words("Your stats", box=(0, 380, 260, 500))
        if not entry:
            raise WindowsError("no Your stats in the side bar")
        self.click(entry, "Your stats")


def wait_for(test, seconds, step=0.3):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        value = test()
        if value:
            return value
        time.sleep(step)
    return None


# Wine's ALSA output into a file the driver reads (from X15's wine-controls/alsa.conf). The null slave
# keeps no clock (ten seconds of sound go into it in 3 ms: aplay in this image, 16 Dec), so only Wine's own
# timer paces the copy, and songs run about 1.5 times as fast as the walk's clock (`Sound.pace` says how
# fast). A walk that counts on what is still to play measures music played (`Sound.played`), not its clock.
ALSA = """pcm.walk_file {
    type file
    slave.pcm "null"
    file "|cat >> /walk/audio.raw"
    format "raw"
}
pcm.!default {
    type plug
    slave { pcm "walk_file" format FLOAT_LE rate 48000 channels 2 }
}
"""
