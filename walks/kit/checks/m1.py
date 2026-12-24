"""Milestone M1 of the 1.x series, "it plays": each app against Aurral, through a 1.x Nexus server.

Sign in, the library with its covers, a song as it is and a song converted, search, a like, a playlist
edited, the queue; then the two devices linked. Both apps stream at 96 kbps (their own "Low") from their first start: the
MP3 albums (32 kbps) are within that and must come as they are, Glasswork (FLAC) must come converted.

What decides each verdict is not the app's word for it: the sound (each walk song is one tone), what the
gate saw asked and answered (`music.jsonl`), and what Aurral itself holds afterwards for that person.
The screen is read to find what to press, and for the covers, which only the screen shows."""
import json
import struct

import aurral
import library
import rig
from checks import linking, local
from config import PC_NAME, PEOPLE, SPEAKS
from walk import Fail, NotRun, until

KBPS = 96         # a choice both apps offer; under every Glasswork file's own rate (128 to 135 kbps), or the file rightly comes as it is
PLAYLIST, HELD = "Night Drive", ["Copper Three", "Hour Two", "Glass Meadow"]
PLAIN, CONVERTED = ("Long Hours", "Hour One"), ("Glasswork", "Glass Harbour")
PHONE_DATA = "/data/user/0/org.medianexus.music"


# ---- before the apps start ----------------------------------------------------------------
def prepare(w):
    """The playlist the walk edits, on the server before either app signs in."""
    ids = w.song_ids
    rig.subsonic(w.run, "createPlaylist", name=PLAYLIST, songId=[ids[title] for title in HELD])
    if on_server(w) != HELD:
        return f"Aurral keeps {on_server(w)} in {PLAYLIST}, not {HELD}"
    return None


def phone_settings(ph):
    """The phone's streaming quality before its first start (as the PC's, in windows.py's `extra`)."""
    text = json.dumps(dict(bitrate=KBPS, mobileBitrate=KBPS))
    ph.sh("am force-stop org.medianexus.music")
    # (Made as root: owner and security label are then taken from the app's own folder, or it could not write there.)
    ph.sh(f"cd {PHONE_DATA} && mkdir -p files/v1 && echo '{text}' > files/v1/settings.json && chown -R $(stat -c %u:%g .) files && "
          "chcon -R $(ls -Zd . | cut -d' ' -f1) files", check=True)


# ---- what Aurral and the gate say ---------------------------------------------------------
def asked(w, since, lane, method, **what):
    """The requests the gate saw since `since` from one app ("pc", "phone")."""
    try:
        rows = [json.loads(line) for line in (w.run.evidence / "music.jsonl").read_text().splitlines()]
    except OSError:
        return []
    return [row for row in rows if row["at"] >= since and row["lane"] == lane and row["method"] == method
            and all(row.get(key) == value for key, value in what.items())]


def liked(w):
    return {song["title"] for song in rig.subsonic(w.run, "getStarred2")["starred2"].get("song", [])}


def on_server(w):
    """The playlist's songs as Aurral has them."""
    found = rig.subsonic(w.run, "getPlaylists")["playlists"].get("playlist", [])
    ident = next((one["id"] for one in found if one["name"] == PLAYLIST), None)
    if ident is None:
        return None
    return [song["title"] for song in rig.subsonic(w.run, "getPlaylist", id=ident)["playlist"].get("entry", [])]


def streamed(w, lane, title, converted):
    """How `title` was asked for, judged: the words for it, or a Fail. (The gate writes a stream down when its
    connection ends, so a song still on its way is waited for: a small file, quickly there. Every request of
    this walk counts: the PC has played Hour One once already, as it was made ready, and may have kept it.)"""
    rows = until(lambda: asked(w, w.began, lane, "stream", id=w.song_ids[title]), 30, 1)
    if not rows:
        raise Fail(f"{title} sounds, but the music server saw no request for it within 30 s")
    bad = [row for row in rows if row["status"] not in ("200", "206")]
    if bad:
        raise Fail(f"{title} was answered {bad[0]['status'] or 'nothing'} ({bad[0]['outcome']})")
    ways = {(row.get("format"), row.get("maxBitRate")) for row in rows}
    wanted = {("mp3", str(KBPS))} if converted else {("raw", None)}
    if ways != wanted:
        raise Fail(f"{title} was asked for as {sorted(ways, key=str)}, not {sorted(wanted, key=str)}")
    return f"asked for as {'mp3 at ' + str(KBPS) + ' kbps' if converted else 'it is (raw)'}, answered {rows[0]['status']}"


def share(pixels, album):
    """The part of `pixels` that is the album's cover: its one colour, as WebP and scaling leave it."""
    return part_of(pixels, library.COVERS[album])


def part_of(pixels, colour):
    return sum(all(abs(a - b) <= 14 for a, b in zip(pixel, colour)) for pixel in pixels) / max(len(pixels), 1)


# ---- the servers --------------------------------------------------------------------------
def server_checks(w):
    run = w.run

    def makes_a_user():
        """The admin adds a person: the Nexus server makes their Aurral user and hands them a login that works."""
        person, name = PEOPLE["gannet"], "gannet-walk"
        _, *session = rig.on_backend(run)
        made = rig.music_change(run, session, {"add": {"email": person["email"], "name": person["name"], "username": name}})
        there = aurral.users(run).get(name)
        if not there or there["role"] != "user":
            raise Fail(f"Aurral has no ordinary user {name} after the add ({rig.without_code(made)})")
        signed = rig.first_sign_in(run, made, person)
        said = rig.post(f"http://127.0.0.1:{run.backend}/nexus/api/music-login", {"head": {"speaks": SPEAKS, "restore": signed["restore"]}},
                        {**rig.HEADERS, "Authorization": "Bearer " + signed["session"]})
        login = found(said, "salt")
        if login is None:
            raise Fail("the Nexus server gave the new person no music login")
        songs = rig.subsonic_as(run, dict(u=login["name"], t=login["token"], s=login["salt"]), "search3", query="", songCount=50,
                                albumCount=0, artistCount=0)["searchResult3"].get("song", [])
        if len(songs) != local.N:
            raise Fail(f"that login finds {len(songs)} songs, not {local.N}")
        return f"Aurral has the ordinary user {name}; the login Nexus gave finds all {len(songs)} songs"

    return [("A1", "Server: adding a person makes their Aurral user", ["servers"], makes_a_user)]


def found(said, key):
    """The first object with `key` in an answer, however deep."""
    if isinstance(said, dict):
        return said if key in said else next((hit for value in said.values() if (hit := found(value, key)) is not None), None)
    return None


# ---- what both apps are asked, each through its own hands -----------------------------------
class Pc:
    lane, name, gate = "pc", "Windows", "pc"

    def __init__(self, w):
        self.pc = w.pc

    def play(self, album, title):
        self.pc.open_album(album)
        self.pc.play_row(title)
        if not until(lambda: self.pc.song() == title, 20):
            raise Fail(f"no sound of {title} within 20 s of the press (heard: {self.pc.song() or 'nothing'})")
        return f"{title} sounds"

    def cover(self, album):
        self.pc.open_album(album)
        return until(lambda: (seen := share(self.pc.colours((285, 120, 440, 275)), album)) > 0.25 and seen, 15, 1)

    def search(self, words):
        self.pc.search(words)

    def finds(self, words):
        return self.pc.find_on_page(words, 8)

    def menu(self, title, item):
        self.pc.search(title)
        self.pc.row_menu(title, item)

    def adds(self, title):
        self.pc.search(title)
        self.pc.add_to_playlist(title, PLAYLIST)

    def takes_out(self, title):
        self.pc.open_playlist(PLAYLIST)
        self.pc.row_menu(title, "Remove from this playlist")

    def queued(self, title):
        return until(lambda: (queue := self.pc.queue()) and title in queue[0], 8)


class Phone:
    lane, name, gate = "phone", "Phone", "phone"

    def __init__(self, w):
        self.ph = w.phone

    def play(self, album, title):
        self.ph.open_album(album)
        self.ph.tap("Play " + album)
        if not until(self.ph.sounding, 20, .5):
            raise Fail(f"the phone's player did not start within 20 s of Play on {album}")
        shown, _, line = self.ph.mini()
        if line or shown != title:
            raise Fail(f"it shows {shown!r}{', ' + line if line else ''}, not {title} on this phone")
        # (The emulator's sound cannot be heard: a song that moves on is one that is being decoded.)
        first = self.ph.session()["position"]
        if first is None or not until(lambda: (self.ph.session()["position"] or 0) > first + 1, 15, 1):
            raise Fail(f"{title} is started but does not move on from {first} s")
        return f"{title} plays and moves on"

    def cover(self, album):
        self.ph.open_album(album)
        return until(lambda: (seen := share(self.picture(), album)) > 0.03 and seen, 15, 1)

    def picture(self):
        """The screen's pixels, one in four each way (`screencap`'s raw form: width, height, two more numbers, RGBA)."""
        raw = self.ph.adb("exec-out", "screencap")
        width, height = struct.unpack("<II", raw[:8])
        body = raw[len(raw) - width * height * 4:]
        return [tuple(body[(at := (y * width + x) * 4):at + 3]) for y in range(0, height, 4) for x in range(0, width, 4)]

    def search(self, words):
        self.ph.search(words)

    def finds(self, words):
        return self.ph.find(words, 8) is not None      # (a found node with no children counts as false)

    def menu(self, title, item):
        self.ph.search(title)
        self.ph.song_menu(title, item)

    def adds(self, title):
        self.menu(title, "Add to playlist")
        self.ph.tap(PLAYLIST, 6)

    def takes_out(self, title):
        self.ph.library_tab("Playlists")
        self.ph.tap_row(PLAYLIST)
        self.ph.find("More options for " + title, 10)
        self.ph.song_menu(title, "Remove from this playlist")

    def queued(self, title):
        self.ph.open_now_playing()
        self.ph.tap("Queue")
        there = self.ph.find(title, 6) is not None
        self.ph.back()
        return there


def app_checks(w, app, letter, song):
    """The same seven for either app. `song` is the one it likes, adds and queues: another for each app."""
    def covers():
        seen = []
        for album in library.COVERS:
            part = app.cover(album)
            if not part:
                raise Fail(f"{album}'s cover (one plain colour) is not on its page within 15 s; seen before it: {seen or 'none'}")
            seen.append(f"{album} {part:.0%}")
        answers = {row["status"] for row in asked(w, w.began, app.lane, "getCoverArt")}
        if "200" not in answers:
            raise Fail(f"the covers are drawn, but the music server answered no cover to this app ({answers or 'none asked'})")
        return "each album's own cover is on its page (part of the picture's place: " + ", ".join(seen) + ")"

    def plays(which, converted):
        def check():
            album, title = which
            return app.play(album, title) + "; " + streamed(w, app.lane, title, converted)
        return check

    def search():
        app.search("glaswork")
        if not app.finds("Glasswork"):
            raise Fail("searching 'glaswork' found no Glasswork")
        return "'glaswork' (a typing mistake) found the album Glasswork"

    def like():
        if song in liked(w):
            raise NotRun(f"{song} was liked before the press")
        app.menu(song, "Add to Liked songs")
        if not until(lambda: song in liked(w), 15, 1):
            raise Fail(f"Aurral does not have {song} among Wren's liked songs 15 s after the press")
        app.menu(song, "Remove from Liked songs")
        if not until(lambda: song not in liked(w), 15, 1):
            raise Fail(f"liked, but Aurral still has {song} liked 15 s after taking it back")
        return f"{song} liked and taken back, both seen in Aurral"

    def playlist():
        before = on_server(w)
        if before is None or song in before:
            raise NotRun(f"{PLAYLIST} was {before} before the press")
        app.adds(song)
        if not until(lambda: on_server(w) == [*before, song], 15, 1):
            raise Fail(f"{PLAYLIST} is {on_server(w)} in Aurral 15 s after adding {song}, not {[*before, song]}")
        gone = before[1]
        app.takes_out(gone)
        wanted = [title for title in [*before, song] if title != gone]
        if not until(lambda: on_server(w) == wanted, 15, 1):
            raise Fail(f"{PLAYLIST} is {on_server(w)} in Aurral 15 s after taking out {gone}, not {wanted}")
        return f"{song} added and {gone} taken out: Aurral has {wanted}"

    def queue():
        app.menu(song, "Add to queue")
        if not app.queued(song):
            raise Fail(f"{song} is not in the queue after Add to queue")
        return f"{song} is in the queue"

    who, needs = app.name, [app.gate]
    return [
        (f"{letter}1", f"{who}: signs in, holds its library", [], signs_in(w, app)),
        (f"{letter}2", f"{who}: the albums' covers", needs, covers),
        (f"{letter}3", f"{who}: plays a song as it is", needs, plays(PLAIN, False)),
        (f"{letter}4", f"{who}: plays a song converted", needs, plays(CONVERTED, True)),
        (f"{letter}5", f"{who}: search (with a typing mistake)", needs, search),
        (f"{letter}6", f"{who}: likes a song and takes it back", needs, like),
        (f"{letter}7", f"{who}: adds to a playlist and takes out", needs + ["m1-playlist"], playlist),
        (f"{letter}8", f"{who}: adds to the queue", needs, queue),
    ]


def signs_in(w, app):
    def check():
        why = w.gates.get(app.gate, "not reached: " + str(w.gates.get("pc-start" if app.gate == "pc" else "emulator") or w.gates.get("servers")))
        if why:
            # (What the app itself did wrong is its FAIL: a window or a form that came, and then no library.)
            raise (Fail if "library is not whole" in why or "did not reach" in why else NotRun)(why)
        have = (w.pc if app.gate == "pc" else w.phone).library_copy()
        return f"signed in through the Nexus server; its copy of the library holds {have[0]} of {local.N} songs"
    return check


def windows_checks(w):
    def fresh():
        changed = w.pc.old_series_changed()
        if changed:
            raise Fail("0.x's own files: " + "; ".join(changed[:4]))
        return f"{len(w.pc.OLD)} made-up files of 0.x are as they were, the same bytes and times, and all of 1.x is in its own folder"

    def side_bar():
        # (Asked for as the sign-in ends; without an answer taken then, the next look is a minute later.)
        took = until(lambda: w.pc.words(PLAYLIST, box=(0, 480, 270, 700)), 20, 1)
        w.pc.shot(w.out / "evidence" / "W10" / "side-bar.png")
        if not took:
            raise Fail(f"{PLAYLIST}, on the server before the sign-in, is not in the side bar 20 s after the library is there; "
                       + ("it says there are none" if w.pc.words("show up here", box=(0, 480, 270, 700)) else "and nothing is said of it"))
        return f"{PLAYLIST}, made before the sign-in, is in the side bar"

    checks = app_checks(w, Pc(w), "W", "Copper Two")
    return checks[:1] + [("W10", "Windows: the playlists right after signing in", ["pc", "m1-playlist"], side_bar)] + checks[1:] + \
        [("W9", "Windows: leaves 0.x's files alone", ["pc"], fresh)]


def phone_checks(w):
    return app_checks(w, Phone(w), "P", "Copper Four")


def linked_checks(w):
    """The two devices linked: that they see one another, then the first of the kit's own linking checks."""
    def see():
        why = w.gates.get("linked", "not reached")
        if why:
            raise (Fail if "never" in why else NotRun)(why)
        return f"the phone's live line lists {PC_NAME}, and the phone shows what {PC_NAME} plays"

    kept = {"L1", "L2", "L3", "L4"}
    return [("L0", "Linked: the two devices see one another", ["pc", "phone"], see)] + \
        [check for check in linking.linking_checks(w) if check[0] in kept]
