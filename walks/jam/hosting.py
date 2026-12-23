#!/usr/bin/env python3
"""The app itself hosting a Jam: one or two copies of the Windows app under Wine, on one account,
against the walk kit's servers with `NEXUS_JAMS=on` and the very proxy block `server/README.md`
gives, with scripted guests and (with `--chromium`) the guests' page in a real browser.

    walks/jam/hosting.py --windows <portable exe, one-host> [--image <backend image>]
        [--only <scene>,…] [--shots <folder>] [--chromium <binary>] [--keep] | --down

Every person, song and address is made up. Each scene starts with the Jam ended and says PASS or
FAIL; what the host's line carried is in `<walk folder>/state/evidence/live.jsonl`."""
import argparse
import asyncio
import contextlib
import datetime
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import traceback
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / "kit")]
import front  # noqa: E402
import homes  # noqa: E402
import library  # noqa: E402
import rig  # noqa: E402
from config import NEXUS_HOST, Run  # noqa: E402
from page import Phone  # noqa: E402
from people import Guest, until  # noqa: E402
from windows import Windows, until_true, wait_for  # noqa: E402
from wire import Front  # noqa: E402

LONG_SONG = "The Long Road Home Through the Valley of Small Hours and Other Unfinished Business (Live at the Old Boathouse)"
LONG_ARTIST = "The Extraordinarily Long Winded Ensemble of Upper Marrow Lane and Friends"
LONG_NAME = "Wilhelmina Featherstoneh"   # (the most a guest may type: 24)
library.ALBUMS.append((LONG_ARTIST, "Long Names", 2021, [(LONG_SONG, 120, 1175), ("Short One", 120, 1318)]))
# What no guest is ever to be sent (the names of the albums; the PC's and the account's).
PRIVATE = ["Long Hours", "Copper Rooms", "Glasswork", "Long Names", "Porch", "Kitchen", "Wren", "wren@example.org", "tester"]


class Copy(Windows):
    """A copy of the app, with a hand for its Jam panel."""

    def __init__(self, run, exe, label, name, number):
        super().__init__(run, exe, label, name)
        self.display = f":{run.base // 10 + number}"
        self.size = (1143, 746)

    def resize(self, width, height):
        super().resize(width, height)
        self.size = (width, height)

    def panel_at(self):
        """The panel's place on the screen: left, top, width, height."""
        left, (width, height) = self.PLACE[0], self.size
        return left + width - 308, self.PLACE[1] + 36, 308, height - 36 - 96

    def asks(self, question):
        """The question in the middle of the window is this one."""
        left, top, (width, height) = *self.PLACE, self.size
        wanted = question.casefold().replace(" ", "")
        return any(wanted in row[0].casefold().replace(" ", "") for row in self.panel((left + width // 2 - 220, top, 440, height)))

    def panel(self, place=None):
        """The panel's words, row by row, as `read_twice` gives them."""
        left, top, width, height = place or self.panel_at()
        found = self.read_twice((left, top, width, height))
        if place is None and not any("code" in row[0].casefold() for row in found) and any("http" in row[0].casefold() for row in found):
            # (The squares of the code can spoil the reading of all about them: read without them.)
            found = self.panel((left, top, width, min(height, 275)))
        return found

    def says(self, text):
        wanted = text.casefold().replace(" ", "")   # (the reader loses a space now and then)
        return any(wanted in row[0].casefold().replace(" ", "") for row in self.panel())

    def find(self, text, nth=0, box=None, rows=None):
        """Where these words stand in the panel (or in `box`, a part of it from its left edge)."""
        left = self.panel_at()[0]
        places = []
        for _, _, y, words in rows if rows is not None else self.panel(box):
            said = [w[4].casefold().strip(".,:()[]|") for w in words]
            wanted = text.casefold().replace(" ", "")   # (the reader loses a space now and then, and a tab's count is close to its word)
            for at in range(len(said)):
                end = next((end for end in range(at, len(said)) if re.fullmatch(re.escape(wanted) + r"[\d!il|]*", "".join(said[at:end + 1]))), None)
                if end is not None:
                    places.append((left + (words[at][0] + words[end][0] + words[end][2]) // 2, y))
        places.sort(key=lambda place: (place[1], place[0]))
        # (The two readings' places of one word are a pixel or two apart.)
        places = [place for at, place in enumerate(places) if not any(abs(place[0] - old[0]) < 12 and abs(place[1] - old[1]) < 8 for old in places[:at])]
        return places[nth] if nth < len(places) else None

    def press(self, text, seconds=8, nth=0, box=None):
        place = wait_for(lambda: self.find(text, nth, box), seconds, 0.5)
        assert place, f"no {text!r} in the panel: {[row[0] for row in self.panel()]}"
        self.note(f"click {place} {text}")
        self.cmd("xdotool", "mousemove", *place, "click", "1")
        time.sleep(0.6)

    def side(self, text):
        place = wait_for(lambda: self.words(text, box=(0, 30, 260, 780)), 4, 0.5)
        for _ in range(3 if not place else 0):
            # (At 820x560 the side bar's last entries are below its fold, Jam among them: scrolled to, as a person does.)
            self.cmd("xdotool", "mousemove", "130", "400", "click", "5", "click", "5", "click", "5")
            time.sleep(0.5)
            place = self.words(text, box=(0, 30, 260, 780))
            if place:
                break
        assert place, f"no {text!r} in the side bar"
        self.click(place, text)
        time.sleep(0.6)

    def message(self, *words):
        """These words are in the message that stands over the page: dark words on a light pill, in a band above the bar,
        read by themselves. (The kit's own reading is for light words on dark, and misses it.)"""
        left, top = self.PLACE
        width, height = self.size
        # (Two steps: "import" by itself knows neither -threshold nor -draw, and then gives nothing at all.)
        image = self.cmd("sh", "-c", f"import -window root -crop {width - 240}x90+{left + 240}+{top + height - 190} +repage png:- | convert png:- -colorspace Gray "
                         "-resize 200% -threshold 62% -bordercolor black -border 4 -fill white -draw 'color 0,0 floodfill' png:-", check=False).stdout
        assert image, "the window's message could not be read at all"
        said = subprocess.run(["tesseract", "stdin", "stdout", "--psm", "6"], input=image, capture_output=True).stdout.decode()
        said = "".join(said.split()).casefold().replace("‘", "'").replace("’", "'")
        return any("".join(one.split()).casefold() in said for one in words)

    def look(self, path):
        self.shot(path)


def same(got, wanted, what):
    assert got == wanted, f"{what}: {got!r}, not {wanted!r}"


class House:
    def __init__(self, run, exe, shots):
        self.run, self.shots, self.figures = run, shots, {}
        self.pc, self.pc2 = Copy(run, exe, "pc", "Porch", 0), Copy(run, exe, "pc2", "Kitchen", 1)
        self.front = Front(NEXUS_HOST, run.nexus_front, run.tls / "front.pem")
        self.guests = []
        # The size a scene goes back to after its pictures at both sizes (820x560 for a walk at the owner's size).
        self.size = (1143, 746)

    def home(self, copy):
        copy.resize(*self.size)

    # ---- what the line carried ----------------------------------------------------------------
    def jam_words(self, side, since=0.0):
        """(when, word, what) of each Jam message on the hosts' lines, "up" from the app."""
        path, found = self.run.evidence / "live.jsonl", []
        for line in path.read_text().splitlines() if path.exists() else ():
            row = json.loads(line)
            if row["event"] == "jam" and row["side"] == side and row["time"] >= since:
                (word, what), = [pair for pair in row["said"].items() if pair[0] != "v"]
                found.append((row["time"], word, what))
        return found

    async def link(self, since):
        def told():
            return next((what["link"] for _, word, what in reversed(self.jam_words("down", since)) if word in ("started", "replaced")), None)
        return await until("a link", told, 15)

    # ---- who is there --------------------------------------------------------------------------
    async def guest(self, link, name):
        guest = await Guest(self.front, link).join(name)
        send, turn = guest.line.send, asyncio.Lock()

        async def unhurried(said):
            """(A fifth message in a second would close it: no person is so quick. Its heartbeat takes its turn too:
            on 23 Dec one fell among a scene's four, and Jo was gone.)"""
            async with turn:
                await asyncio.sleep(0.3)
                await send(said)
        guest.line.send = unhurried
        self.guests.append(guest)
        return guest

    def let_go(self):
        for guest in self.guests:
            guest.close()
        self.guests.clear()

    async def wants(self, guest, title, others=()):
        """`guest` asks for a song by its title; what it was told. Times the others' seeing it."""
        found = await guest.search(title[:50])
        handle = next(song["handle"] for song in found if song["title"] == title)
        began = time.monotonic()
        said = await guest.add(handle)
        if said == "added":
            for other in (guest, *others):
                await until("the pick shown", lambda: any(p["title"] == title and p["by"] == guest.me for p in other.view["picks"]), 4)
            self.figures.setdefault("ask to shown, s", []).append(round(time.monotonic() - began, 2))
        return said

    def picture(self, copy, name):
        if self.shots:
            copy.shot(self.shots / f"{name}-{copy.size[0]}x{copy.size[1]}.png")

    def both_sizes(self, copy, name):
        for size in ((820, 560), (1143, 746)):
            copy.resize(*size)
            self.picture(copy, name)

    # ---- at the app -----------------------------------------------------------------------------
    def opens(self, copy):
        """The panel, if it is not open already (its entry in the side bar closes it again)."""
        for words in ("Before you start", "Requests"):
            if copy.says(words):
                return
        copy.side("Jam")

    async def starts(self, copy, hide=True):
        """Opens the panel and starts a Jam: its link."""
        began = time.time()
        self.opens(copy)
        copy.press("Start a Jam")
        link = await self.link(began)
        left, top, width, _ = copy.panel_at()
        above = lambda: [row[0].casefold().replace(" ", "") for row in copy.panel((left, top, width, 275))]   # (above the code's squares)
        shown = lambda: copy.says("Hide code") or copy.says("Show code") or any("code" in row for row in above())
        assert until_true(shown, 8), "no Share panel: " + str([row[0] for row in copy.panel()])
        if hide:
            # (The code's squares spoil the reading of the words about it: "Hide code" is looked for above them.)
            copy.press("Hide code", box=(left, top, width, 275))
        return link

    def emptied(self, copy):
        """With nothing on and nothing queued: quit and started again without its queue, if it has one
        (nor the songs it keeps, which it would play with no server)."""
        if not copy.sounding(1.5) and not self.queue(copy):
            return
        copy.close()
        for path in (copy.profile() / "config").glob("queue-*.json"):
            path.unlink()
        shutil.rmtree(copy.profile() / "cache" / "songs", ignore_errors=True)
        copy.start(keep_home=True)
        assert until_true(lambda: copy.words("Albums"), 60), "not in after the start"
        assert not copy.sounding(1.5)

    def ends(self, copy):
        copy.press("End")
        self.agree(copy, "End Jam", "End this")
        assert until_true(lambda: copy.says("Before you start"), 8), "the panel still shows a Jam"

    def agree(self, copy, button, question):
        assert wait_for(lambda: copy.asks(question), 8, 0.5), f"no question before {button!r}"
        self.picture(copy, "question-" + button.lower().replace(" ", "-"))
        # (The question opens with the keyboard on Cancel.)
        copy.key("Tab")
        copy.key("Return", button)
        time.sleep(1)

    def board(self, guest):
        return (guest.view["state"], (guest.view["now"] or {}).get("title"), [pick["title"] for pick in guest.view["picks"]])

    async def shows(self, guest, wanted, what, seconds=12):
        try:
            await until(what, lambda: self.board(guest) == wanted, seconds)
        except AssertionError:
            same(self.board(guest), wanted, what)

    async def sounds(self, copy, title, seconds=20):
        assert await asyncio.to_thread(until_true, lambda: copy.song() == title, seconds), f"{copy.device_name} plays {copy.song()!r}, not {title!r}"

    def queue(self, copy):
        titles, at = copy.queue() or ([], 0)
        return titles[at:]

    async def queued(self, copy, wanted, what, seconds=10):
        assert await asyncio.to_thread(until_true, lambda: self.queue(copy) == wanted, seconds), f"{what}: {self.queue(copy)}, not {wanted}"


SCENES = []


def scene(work):
    SCENES.append(work)
    return work


@scene
async def begun_in_silence(h):
    """Nothing plays anywhere: what is asked for waits, and the first is played by a press."""
    pc = h.pc
    h.opens(pc)
    h.both_sizes(pc, "1-start")
    link = await h.starts(pc, hide=False)
    pc.resize(820, 560)
    h.picture(pc, "2-share")
    pc.press("Show code")
    h.picture(pc, "2-share-code")
    pc.press("Hide code")
    pc.resize(1143, 746)
    h.picture(pc, "2-share")
    pc.press("Hide code")
    jo, long = await h.guest(link, "Jo"), await h.guest(link, LONG_NAME)
    same(h.board(jo), ("waiting", None, []), "at first")
    same([await h.wants(jo, title, [long]) for title in ("Glass Lantern", "Hour Two")], ["added"] * 2, "two songs")
    same(await h.wants(long, LONG_SONG, [jo]), "added", "a long title")
    assert not pc.sounding(1.5), "it began by itself"
    pc.press("Requests")
    assert pc.says("Play first request") and pc.says("Glass Lantern")
    h.both_sizes(pc, "3-requests-waiting")
    pick = next(p["pick"] for p in jo.view["picks"] if p["title"] == "Hour Two")
    same((await long.withdraw(pick), await jo.withdraw(pick)), ("not_yours", "withdrawn"), "taken back by another, and by who asked")
    assert until_true(lambda: not pc.says("Hour Two"), 4), "it is still in the panel"
    pc.press("People")
    h.both_sizes(pc, "4-people")
    pc.press("Requests")
    began = time.monotonic()
    pc.press("Play first request")
    await h.sounds(pc, "Glass Lantern")
    took = time.monotonic() - began
    await h.shows(jo, ("playing", "Glass Lantern", [LONG_SONG]), "the first played")
    same(jo.view["now"]["by"], jo.me, "whose it is")
    await h.queued(pc, ["Glass Lantern", LONG_SONG], "the queue")
    h.both_sizes(pc, "5-requests-playing")
    pc.key("Escape")
    pc.key("ctrl+Right", "next")
    await h.shows(jo, ("playing", LONG_SONG, []), "the second")
    same(jo.view["now"]["by"], long.me, "whose it is")
    h.picture(pc, "6-closed-hosting")
    h.opens(pc)
    h.ends(pc)
    await until("told", lambda: jo.closed and long.closed)
    same([guest.over["why"] for guest in (jo, long)], ["ended"] * 2, "why")
    assert pc.sounding(1), "the music stopped with the Jam"
    return f"silent till pressed ({took:.1f} s to the sound, the press and the reading in it); a withdrawn one not played; the music goes on after the end"


@scene
async def a_change_of_music(h):
    """The host puts on other albums, here and from the other PC, while songs are asked for."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    link = await h.starts(pc)
    jo, lee = await h.guest(link, "Jo"), await h.guest(link, "Lee")
    await h.shows(jo, ("playing", "Hour One", []), "what plays, and nothing of what comes")
    same([await h.wants(jo, "Copper Two", [lee]), await h.wants(lee, "Glass Harbour", [jo]), await h.wants(jo, "Copper Two")],
         ["added", "added", "already_waiting"], "asked for")
    await h.queued(pc, ["Hour One", "Copper Two", "Glass Harbour", "Hour Two", "Hour Three", "Hour Four"], "before the rest of the album")
    # Another album, in which one of them comes again by itself.
    await asyncio.to_thread(pc.play_album, "Copper Rooms")
    await h.sounds(pc, "Copper One")
    await h.queued(pc, ["Copper One", "Copper Two", "Glass Harbour", "Copper Two", "Copper Three", "Copper Four", "Copper Five"], "carried")
    await h.shows(lee, ("playing", "Copper One", ["Copper Two", "Glass Harbour"]), "carried")
    # From the other PC, which plays on this one.
    await asyncio.to_thread(h.pc2.play_album, "Glasswork")
    await h.sounds(pc, "Glass Harbour")
    await h.shows(lee, ("playing", "Glass Harbour", ["Copper Two"]), "a queue that begins with a request is that request")
    same(lee.view["now"]["by"], lee.me, "whose it is")
    await h.queued(pc, ["Glass Harbour", "Copper Two", "Glass Lantern", "Glass Meadow"], "from the other PC")
    assert not h.pc2.sounding()
    pick = lee.view["picks"][0]["pick"]
    same((await lee.withdraw(pick), await jo.withdraw(pick)), ("not_yours", "withdrawn"), "taken back after it was carried")
    await h.queued(pc, ["Glass Harbour", "Glass Lantern", "Glass Meadow"], "taken back")
    # Shuffled, with two waiting.
    same([await h.wants(jo, "Hour Three", [lee]), await h.wants(lee, "Copper Five", [jo])], ["added"] * 2, "two more")
    pc.key("Escape")
    pc.click((487, 703), "shuffle")   # (in the player bar, above the strip)
    await asyncio.sleep(3)
    same(h.queue(pc)[:3], ["Glass Harbour", "Hour Three", "Copper Five"], "shuffled")
    pc.key("ctrl+Right", "next")
    await h.sounds(pc, "Hour Three")
    await h.shows(jo, ("playing", "Hour Three", ["Copper Five"]), "its turn")
    # Nothing a guest was sent tells of more than that. (Since J6 the guests see the whole queue,
    # the host's own songs by title and artist: never an album, a library's id or the account.)
    told = json.dumps([guest.said for guest in (jo, lee)])
    ids = set(rig.song_ids(h.run).values())
    leaks = [word for word in (*PRIVATE, *ids) if word in told]
    same(leaks, [], "told to a guest")
    h.opens(pc)
    h.ends(pc)
    return "two in order through an album put on here, one from the other PC and a shuffle; one taken back after; nothing private told"


async def told_of_what_waits(guest):
    """What a guest is told of the host's paused album once a request plays before it: its songs, in order, never the
    album's name, and nothing before that request sounds. The app says so itself: who has the link "sees what plays
    and everything queued until this Jam ends" (ui/jam.slint); docs/JAMS.md has it that "nobody is told of any of that
    until it sounds", so not before."""
    album = ["Hour One", "Hour Two", "Hour Three", "Hour Four"]
    with contextlib.suppress(AssertionError):
        await until("the queue shown", lambda: coming(guest) == album, 10)
    same(coming(guest), album, "shown of what waits, once something plays")
    same([word for word in PRIVATE if word in json.dumps([guest.said, guest.view])], [], "told of what waits")
    early = [view for _, word, view in guest.said if word == "view" and view.get("state", "playing") != "playing"]
    same([title for title in album if title in json.dumps(early)], [], "told of what waits, before it sounds")


@scene
async def begun_from_connect_beside_paused_music(h):
    """The host pauses an album, finds the way in at Connect's foot in a low window, and starts a Jam: guests are told of
    no song. The first request plays before the paused album, which is all still there behind it, and shown to guests
    from then on. Then, again and again, an album is put on in the very moment a song is asked for: the song is in the
    queue once, whichever came first."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    pc.key("space", "pause")
    assert until_true(lambda: not pc.sounding(1), 8), "not paused"
    began = time.time()
    for size in ((1143, 746), (820, 560)):
        pc.resize(*size)
        h.picture(pc, "20-before-connect")
        pc.key("ctrl+shift+d", "Connect")
        assert until_true(lambda: pc.says("Start a Jam") and pc.says("This computer"), 8), str([row[0] for row in pc.panel()])
        h.picture(pc, "20-connect")
        if size[0] != 820:
            pc.key("ctrl+shift+d", "close Connect")
    pc.press("Start a Jam")
    assert until_true(lambda: pc.says("Before you start"), 8), "the panel did not open"
    h.picture(pc, "21-start")
    pc.press("Start a Jam")
    link = await h.link(began)
    jo = await h.guest(link, "Jo")
    same(h.board(jo), ("waiting", None, []), "at first")
    assert until_true(lambda: pc.says("Waiting for the first song"), 8), "the host is not told what guests see"
    h.picture(pc, "22-paused")
    pc.key("ctrl+shift+d", "Connect")
    assert until_true(lambda: pc.says("1 person here"), 8), str([row[0] for row in pc.panel()])
    h.picture(pc, "20-connect-hosting")
    pc.press("1 person here")
    pc.resize(1143, 746)
    same(await h.wants(jo, "Copper Two"), "added", "asked for")
    same([word for word in ("Hour One", "Hour Two", "Long Hours") if word in json.dumps([jo.said, jo.view])], [], "told of the paused album")
    pc.press("Requests")
    pc.press("Play first request")
    await h.sounds(pc, "Copper Two")
    await h.shows(jo, ("playing", "Copper Two", []), "the first played")
    await h.queued(pc, ["Copper Two", "Hour One", "Hour Two", "Hour Three", "Hour Four"], "the paused album waits behind it")
    await told_of_what_waits(jo)
    h.picture(pc, "22-played-first")
    pc.key("ctrl+Right", "next")
    await h.shows(jo, ("playing", "Hour One", []), "the host's own again, and told once it sounds")
    # In the same moment, at many small distances of one from the other.
    albums = {"Glasswork": ["Glass Harbour", "Glass Lantern", "Glass Meadow"], "Long Hours": ["Hour One", "Hour Two", "Hour Three", "Hour Four"]}
    told = []
    for go in range(10):
        began = time.monotonic()
        album = list(albums)[go % 2]
        await asyncio.to_thread(pc.open_album, album)
        handle = next(song["handle"] for song in await jo.search("Copper Three") if song["title"] == "Copper Three")
        x, y = pc.at((322, 296))
        pc.cmd("xdotool", "mousemove", str(x), str(y))
        ask = asyncio.create_task(jo.add(handle))
        await asyncio.sleep(0.28 + go * 0.03)     # (a guest's message here is sent after 0.3 s)
        await asyncio.to_thread(pc.cmd, "xdotool", "click", "1")
        said = await ask
        await h.sounds(pc, albums[album][0])
        await asyncio.sleep(1)
        told.append(said)
        same(h.queue(pc).count("Copper Three"), 1 if said == "added" else 0, f"in the queue, told {said!r}, at the {go + 1}th")
        if said == "added":
            await h.shows(jo, ("playing", albums[album][0], ["Copper Three"]), "shown once")
            same(await jo.withdraw(jo.view["picks"][0]["pick"]), "withdrawn", "taken back")
            await h.queued(pc, albums[album], "and gone, with nothing left of it")
        await asyncio.sleep(max(0, 13 - time.monotonic() + began))   # (two changes of the ten a minute)
    h.opens(pc)
    h.ends(pc)
    return f"nothing told of the paused album till the first request played, then all of it, in order behind it; ten asked for in the moment another album was put on: {', '.join(sorted(set(f'{told.count(word)} {word}' for word in told)))}, none twice in the queue"


@scene
async def begun_beside_a_paused_queue(h):
    """The host has an album paused since the app's last run: guests are told nothing of it, and what they ask for goes
    behind its song when it goes on. Then, paused again, another PC begins to play by itself."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    pc.key("space", "pause")
    assert until_true(lambda: not pc.sounding(1), 8), "not paused"
    await asyncio.sleep(2)
    await asyncio.to_thread(pc.close)
    await asyncio.to_thread(pc.start, keep_home=True)
    assert until_true(lambda: pc.words("Albums"), 60), "not in after the start"
    same(h.queue(pc), ["Hour One", "Hour Two", "Hour Three", "Hour Four"], "the album it had")
    link, began = await h.starts(pc), time.time()
    jo = await h.guest(link, "Jo")
    same(h.board(jo), ("waiting", None, []), "at first")
    same([await h.wants(jo, "Hour One"), await h.wants(jo, "Copper Two")], ["added"] * 2, "asked for, one of them the song that is paused")
    assert not pc.sounding(1.5), "it began by itself"
    same([word for word in ("Hour Two", "Hour Three", "Long Hours") if word in json.dumps(jo.said)], [], "told of the paused album")
    pc.key("Escape")
    pc.key("space", "on")
    await h.sounds(pc, "Hour One")
    await h.queued(pc, ["Hour One", "Hour One", "Copper Two", "Hour Two", "Hour Three", "Hour Four"], "behind the song it goes on with")
    await h.shows(jo, ("playing", "Hour One", ["Hour One", "Copper Two"]), "playing now")
    pc.key("space", "pause")
    await until("shown paused", lambda: jo.view["now"] and not jo.view["now"]["sounding"], 8)
    # A PC that plays by itself while this one is paused takes the account's music with it.
    h.pc2.close_connect()
    await asyncio.to_thread(h.pc2.connect, "This computer")
    if not await asyncio.to_thread(until_true, lambda: h.pc2.sounding(1), 6):
        h.pc2.close_connect()
        await asyncio.to_thread(h.pc2.play_album, "Glasswork")
    await until("told", lambda: jo.closed, 20)
    same((jo.over["why"], [what["why"] for _, word, what in h.jam_words("down", began) if word == "over"]), ("ended", ["other_device"]), "why, to a guest and to the host")
    h.pc2.close_connect()
    return "nothing told of the paused album; both behind the song it went on with; ended when the other PC took over"


@scene
async def a_request_that_will_not_begin(h):
    """The music server refuses the songs: each is skipped as any song is, with the reason, and the
    last, on which the player stands, goes on waiting and can be taken back."""
    pc = h.pc
    link = await h.starts(pc)
    jo, lee = await h.guest(link, "Jo"), await h.guest(link, "Lee")
    same([await h.wants(jo, "Glass Lantern", [lee]), await h.wants(lee, "Copper Two", [jo])], ["added"] * 2, "asked for")
    refuse = h.run.controls / "refuse-stream"
    refuse.touch()
    try:
        pc.press("Requests")
        pc.press("Play first request")
        await until("a go at it", lambda: any(word == "view" and view["state"] == "changing" for _, word, view in jo.said), 10)
        await h.shows(jo, ("waiting", None, ["Copper Two"]), "the first is skipped, the last waits", 60)
        h.picture(pc, "5-would-not-begin")   # (the reason is on it, in dark words the reader does not see)
        assert pc.says("Play first request") and not pc.says("Glass Lantern"), str([row[0] for row in pc.panel()])
        same(await lee.withdraw(lee.view["picks"][0]["pick"]), "withdrawn", "the one the player stands on, by who asked for it")
        await h.shows(jo, ("waiting", None, []), "none waits")
    finally:
        refuse.unlink()
    same(await h.wants(jo, "Copper Two", [lee]), "added", "asked for again")
    pc.press("Play first request")
    await h.sounds(pc, "Copper Two")
    await h.shows(jo, ("playing", "Copper Two", []), "and it plays")
    h.ends(pc)
    return "refused by the music server the first is skipped and the last goes on waiting, can be taken back, and asked for again it plays"


@scene
async def keys_held_beside_guests(h):
    """The volume of this PC held from the other one, while guests search and ask."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    link = await h.starts(pc)
    guests = [await h.guest(link, f"Guest {number}") for number in range(5)]
    began, said = time.time(), []
    pc2.click((560, 300), "the window")
    pc2.key("Escape")
    stop = asyncio.Event()

    async def hold():
        while not stop.is_set():
            for key in ("Down", "Up"):
                pc2.cmd("xdotool", "keydown", f"ctrl+{key}", check=False)
                await asyncio.sleep(2.5)
                pc2.cmd("xdotool", "keyup", f"ctrl+{key}", check=False)
                await asyncio.sleep(0.2)
    holding = asyncio.create_task(hold())
    try:
        songs = ("Copper Two", "Copper Three", "Glass Harbour", "Glass Lantern", "Glass Meadow")
        for _ in range(3):
            said += await asyncio.gather(*(h.wants(guest, title) for guest, title in zip(guests, songs)))
            await asyncio.sleep(4)
    finally:
        stop.set()
        await holding
    same(said[:5], ["added"] * 5, "asked for at once")
    assert set(said) <= {"added", "already_waiting"}, said
    most, own, jams = busiest(h.run, began)
    assert most <= 20 and own >= 5, f"{most} in a second, {own} of them the line's own"
    assert not any(word == "over" for _, word, _ in h.jam_words("down", began)), "the Jam ended"
    h.figures["held keys: the busiest second"] = {"all": most, "the line's own": own, "the Jam's": jams, "searches tried again": sum(guest.turned_away for guest in guests)}
    h.ends(pc)
    return f"{most} messages in the busiest second of either line ({own} the most of the line's own, {jams} of the Jam's); nobody lost, five songs asked for at once all added"


@scene
async def the_music_moved_away(h):
    """The device chooser asks first, and the Jam ends with the move."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    link = await h.starts(pc)
    jo = await h.guest(link, "Jo")
    same(await h.wants(jo, "Copper Two"), "added", "asked for")
    pc.key("Escape")
    await asyncio.to_thread(pc.connect, "Kitchen")
    place = wait_for(lambda: pc.words("Move the"), 8, 0.5)
    assert place, "it did not ask"
    h.picture(pc, "7-move-question")
    pc.key("Return", "Cancel (the first)")
    await asyncio.sleep(3)
    assert pc.sounding(1) and not jo.closed, "Cancel moved it"
    await asyncio.to_thread(pc.connect, "Kitchen")
    h.agree(pc, "Move and end Jam", "Move the")
    await until("told", lambda: jo.closed, 15)
    same(jo.over["why"], "ended", "why (the host said so)")
    await h.sounds(h.pc2, "Hour One")
    assert until_true(lambda: not pc.sounding(1), 8), "both play"
    await h.queued(h.pc2, ["Hour One", "Copper Two", "Hour Two", "Hour Three", "Hour Four"], "the queue went along")
    h.picture(pc, "8-moved")
    pc.close_connect()
    # And here the music is elsewhere now.
    h.opens(pc)
    assert until_true(lambda: pc.says("Choose a device"), 8), str([row[0] for row in pc.panel()])
    h.both_sizes(pc, "9-elsewhere")
    pc.key("Escape")
    await asyncio.to_thread(pc.connect, "This computer")
    await h.sounds(pc, "Hour One")
    pc.close_connect()
    # Taken from the other PC, which knows nothing of a Jam and asks nothing.
    link, began = await h.starts(pc), time.time()
    jo = await h.guest(link, "Jo")
    h.pc2.close_connect()
    await asyncio.to_thread(h.pc2.connect, "This computer")
    await until("told", lambda: jo.closed, 15)
    same((jo.over["why"], [what["why"] for _, word, what in h.jam_words("down", began) if word == "over"]), ("ended", ["other_device"]), "why, to a guest and to the host")
    await h.sounds(h.pc2, "Hour One")
    h.pc2.close_connect()
    h.picture(pc, "9-taken")
    h.pc2.key("space", "pause")
    return ("asked first, Cancel leaves all as it is, moved it ends for the guests; then the panel offers the device chooser; "
            "taken from the other PC it ends too, and says why")


@scene
async def people_and_links(h):
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    link = await h.starts(pc)
    jo, twin, long = [await h.guest(link, name) for name in ("Jo", "Jo", LONG_NAME)]
    same(await h.wants(jo, "Copper Two", [long]), "added", "asked for")
    pc.press("People")
    h.both_sizes(pc, "10-people-three")
    pc.press("Remove")
    await until("removed", lambda: jo.closed)
    same((jo.over["why"], twin.closed, long.closed), ("removed", False, False), "who went")
    same(h.board(twin)[2], ["Copper Two"], "what they asked for stays")
    began = time.time()
    pc.press("Replace link")
    h.agree(pc, "Replace link", "Replace the")
    await until("all out", lambda: twin.closed and long.closed)
    same({guest.over["why"] for guest in (twin, long)}, {"link_replaced"}, "why")
    new = await h.link(began)
    same((await h.front.ask("GET", link[len(h.front.origin):]))[0], 404, "the old link")
    again = await h.guest(new, "Jo")
    await h.shows(again, ("playing", "Hour One", ["Copper Two"]), "with the new link")
    pc.press("Requests")
    pc.press("Copper Two")      # (the pointer on the row shows its ×)
    h.picture(pc, "11-request-hover")
    h.ends(pc)
    return "one removed by the button, the rest by a new link; the old is 404, the request stays, a new guest comes in by the new link"


@scene
async def the_line_away(h):
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    link = await h.starts(pc)
    jo = await h.guest(link, "Jo")
    same(await h.wants(jo, "Copper Two"), "added", "asked for")
    began = time.time()
    subprocess.run(["systemctl", "--user", "restart", h.run.name("tap") + ".service"], check=True)
    await until("back with the same Jam", lambda: any(word == "attached" for _, word, _ in h.jam_words("down", began)), 10)
    await h.shows(jo, ("playing", "Hour One", ["Copper Two"]), "as it was")
    same(await h.wants(jo, "Copper Three"), "added", "and asked again")
    # Gone for longer than ten seconds it is over, and says so.
    (h.run.controls / "refuse-pc").touch()
    subprocess.run(["systemctl", "--user", "restart", h.run.name("tap") + ".service"], check=True)
    gone = time.monotonic()
    try:
        await asyncio.sleep(3)
        h.picture(pc, "12-away")
        await until("over", lambda: jo.closed, 20)
        took = time.monotonic() - gone
        assert until_true(lambda: pc.says("Before you start"), 15), str([row[0] for row in pc.panel()])
        h.picture(pc, "13-host-lost")
    finally:
        (h.run.controls / "refuse-pc").unlink()
    assert pc.sounding(1), "the music stopped"
    return f"a second away and it is as it was; away for good the guests hear after {took:.0f} s, and the music goes on"


@scene
async def offline_and_quit(h):
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    link = await h.starts(pc)
    jo = await h.guest(link, "Jo")
    began = time.monotonic()
    pc.key("Escape")
    pc.key("alt+F4", "quit")
    await until("told", lambda: jo.closed, 20)
    took = time.monotonic() - began
    same(jo.over["why"], "ended", "why")
    same((await h.front.ask("GET", link[len(h.front.origin):]))[0], 404, "its link")
    assert until_true(lambda: not pc.running(), 30), "it is still running"
    pc.start(keep_home=True)
    assert until_true(lambda: pc.words("Albums"), 60), "not in after the start"
    h.opens(pc)
    assert until_true(lambda: pc.says("Before you start"), 10), "a Jam after a start"
    return f"the guests are told {took:.1f} s after Alt+F4, the link is gone, and the app started again has no Jam"


@scene
async def the_window_held(h):
    """Guests are answered while the window asks a question, is dragged and is put away."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    link, began = await h.starts(pc), time.time()
    jo = await h.guest(link, "Jo")
    pc.press("End")
    assert wait_for(lambda: pc.asks("End this"), 8, 0.5)
    same(await h.wants(jo, "Copper Two"), "added", "with a question open")
    pc.key("Escape")
    await asyncio.sleep(1)
    pc.cmd("xdotool", "mousemove", "250", "36", "mousedown", "1")
    try:
        for step in range(8):
            pc.cmd("xdotool", "mousemove", str(252 + step * 6), str(37 + step * 4))
        moved = (pc.window() or (0, 0, 0))[1:3] != pc.PLACE
        same(await h.wants(jo, "Copper Three"), "added", "while it is dragged")
        await asyncio.sleep(12)   # (a pulse goes every ten seconds, and the server waits no longer)
        same(await h.wants(jo, "Copper Four"), "added", "and dragged on")
    finally:
        pc.cmd("xdotool", "mouseup", "1")
    pc.pin()
    window = pc.window()[0]
    pc.cmd("xdotool", "windowunmap", window)
    try:
        await asyncio.sleep(12)
        same(await h.wants(jo, "Glass Harbour"), "added", "with no window to be seen")
    finally:
        pc.cmd("xdotool", "windowmap", window)
    await h.shows(jo, ("playing", "Hour One", ["Copper Two", "Copper Three", "Copper Four", "Glass Harbour"]), "all of them")
    assert not any(word == "over" for _, word, _ in h.jam_words("down", began)), "the Jam ended"
    await asyncio.sleep(1)
    h.opens(pc)
    h.ends(pc)
    return f"four asked for and added: with a question open, {'while dragged' if moved else 'with its title bar held (it did not move: no window manager here)'}, after 12 s of that, and after 12 s unseen"


async def none_begun_offline(h, pc):
    """"Start a Jam", pressed on the panel's start page while offline, begins none: the page stays for three seconds.
    Where it was pressed, for `offline_mode` to compare once the button can be read."""
    place = pc.find("Past Jams")
    assert place, f"no start page to press on: {[row[0] for row in pc.panel()]}"
    pressed = (place[0] - 118, place[1])
    pc.click(pressed, "Start a Jam")   # (which is too dim to be read)
    end = time.monotonic() + 3
    while time.monotonic() < end:
        await asyncio.sleep(0.5)
        # (Read again if it is not so: a word can be missed, and a Jam that began stays.)
        still = await asyncio.to_thread(until_true, lambda: pc.seen_in(pc.panel_at(), "Before you start", "Copy link", "Hide code") == ["Before you start"], 1.5)
        assert still, f"a Jam begun offline, or the start page gone: {[row[0] for row in pc.panel()]}"
    h.picture(pc, "15-offline-start")
    return pressed


@scene
async def offline_mode(h):
    """Offline mode, pressed while a Jam is on: it is over here at once, and no way into one is offered."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    link = await h.starts(pc)
    jo = await h.guest(link, "Jo")

    def switch(on):
        def shown():
            return pc.words("Settings", box=(260, 40, 600, 130))
        if not shown():
            pc.click((974, 32), "Settings")
        assert wait_for(shown, 8, 0.5), "no Settings"
        pc.click((594, 154), "Storage")   # (the chips are not always read)
        time.sleep(1)
        pc.click((789, 231), "Offline mode")   # (the first row's switch)
        assert until_true(lambda: pc.settings().get("offline") is on, 10), "it did not switch"
    await asyncio.to_thread(switch, True)
    pressed = time.monotonic()
    await until("told", lambda: jo.closed, 25)
    told = time.monotonic() - pressed
    await asyncio.sleep(2)
    h.opens(pc)
    h.picture(pc, "15-offline")
    pc.press("Past Jams")
    assert pc.says("Offline mode is on"), str([row[0] for row in pc.panel()])
    h.picture(pc, "15-offline-past")
    pc.click((pc.panel_at()[0] + 28, pc.panel_at()[1] + 30), "Back")
    pressed = await none_begun_offline(h, pc)
    pc.key("Escape")
    await asyncio.to_thread(switch, False)
    h.opens(pc)
    assert until_true(lambda: pc.says("Start a Jam"), 30), str([row[0] for row in pc.panel()])
    button = pc.find("Start a Jam")   # (as wide as 114 px and 40 high: a press within these is on it)
    assert button and abs(button[0] - pressed[0]) < 40 and abs(button[1] - pressed[1]) < 12, f"the press while offline was at {pressed}, not where "\
        f"\"Start a Jam\" is: {button}"
    return f"the guests hear {max(told, 0):.0f} s after the press; none can be begun while offline; off again, one can"


def kept(run):
    """How many rows the server's data has in each of a history's three tables."""
    with tempfile.TemporaryDirectory() as folder:
        tar = subprocess.run(["docker", "run", "--rm", "-v", f"{run.name('data')}:/data:ro", "alpine:3.20", "tar", "-C", "/data", "-cf", "-", "."],
                             capture_output=True, check=True).stdout
        subprocess.run(["tar", "-C", folder, "-xf", "-"], input=tar, check=True)
        with contextlib.closing(sqlite3.connect(next(Path(folder).rglob("nexus.db")))) as data:
            return tuple(data.execute(f"SELECT count(*) FROM {table}").fetchone()[0] for table in ("jams", "jam_people", "jam_events"))


def account_row(h, pc, words, box, seconds=60):
    """Settings > Account, scrolled down until the row with these words is read, and how to find it again. Its rows
    about Jams come only once the server has answered, and the page grows with them: on 21 Dec, just after a start,
    twelve turns of the wheel went by and the page stood (by its picture) at the foot it has without them. So it is
    looked for by the clock, and how long it took is in the figures: a person would see a slow one. And it can move once
    it is there: on 23 Dec the account's devices came above it, 140 px of them. So it is
    found afresh before it is pressed."""
    def row():
        return pc.words(words, box=box)

    def found():
        """Where the row is now, scrolled to again if it went."""
        began = time.monotonic()
        while not (place := row()):
            assert time.monotonic() < began + seconds, f"no such setting in {seconds} s of scrolling: {pc.text()[:600]}"
            pc.cmd("xdotool", "mousemove", "700", "420", "click", "5")
            time.sleep(0.4)
        return place

    def there():
        return pc.words("Settings", box=(260, 40, 600, 130))
    if not there():
        pc.click((974, 32), "Settings")
    assert wait_for(there, 8, 0.5), "no Settings"
    if not row():   # (else Settings is as it was left)
        place = wait_for(lambda: pc.words("Account", box=(260, 130, 1100, 180)), 8, 0.5)
        # (Not read when it is the tab chosen already, light on dark: Settings opens on the tab it was left on.)
        if place:
            pc.click(place, "Account")
            time.sleep(1)
    began = time.monotonic()
    found()
    h.figures.setdefault("a setting found after, s", []).append((words, round(time.monotonic() - began, 1)))
    return found


def keeps(h, pc, on):
    """The setting, found and pressed if it is not so already."""
    found = account_row(h, pc, "Keep a history of my Jams", (260, 180, 1143, 640))
    pc.cmd("xdotool", "mousemove", "700", "420", "click", "5")   # (its sentence too)
    time.sleep(0.6)
    def is_on():
        """Switched off, the file names the account that did."""
        return not pc.settings().get("jam_history_off")
    h.picture(pc, f"1-setting-{'on' if is_on() else 'off'}")
    if is_on() is not on:
        # (Its switch is at the end of the row, which the queue beside it makes shorter.)
        beside = pc.words("Queue", box=(842, 70, 930, 115))
        pc.click((790 if beside else 1095, found()[1] + 36), "Keep a history of my Jams")
        assert until_true(lambda: is_on() is on, 10), "it did not switch"
        time.sleep(0.5)
        pc.resize(820, 560)
        for _ in range(8):
            place = pc.words("Keep a history of my Jams", box=(240, 60, 820, 400))
            if place:
                break
            pc.cmd("xdotool", "mousemove", "400", "300", "click", "5")
            time.sleep(0.4)
        h.picture(pc, f"1-setting-{'on' if on else 'off'}")
        pc.resize(1143, 746)
        h.picture(pc, f"1-setting-{'on' if on else 'off'}")


@scene
async def the_history_of_one(h):
    """What the server keeps of a Jam: seen by its host on either PC, deleted, and not kept at all once
    that is switched off."""
    pc = h.pc
    before = kept(h.run)
    await asyncio.to_thread(pc.play_album, "Long Hours")
    h.opens(pc)
    assert pc.says("keeps a history"), str([row[0] for row in pc.panel()])
    h.both_sizes(pc, "2-start-kept")
    link = await h.starts(pc)
    page = (await h.front.ask("GET", link[len(h.front.origin):]))[2]
    assert b'<p id="kept" class="soft">' in page, "the page does not say that a history is kept"
    if h.chromium:
        async with phones(h, link, ["Mia"], sizes=("light",), before="8-the-line"):
            pass
    jo, long = await h.guest(link, "Jo"), await h.guest(link, LONG_NAME)
    for guest, title in ((jo, "Copper Two"), (long, LONG_SONG), (jo, "Copper Three")):
        same(await h.wants(guest, title), "added", title)
    pick = next(p["pick"] for p in jo.view["picks"] if p["title"] == "Copper Three")
    await asyncio.sleep(7)  # (two changes at once, and then one every six seconds)
    same(await jo.withdraw(pick), "withdrawn", "taken back")
    pc.key("Escape")
    pc.key("ctrl+Right", "next")
    await h.shows(jo, ("playing", "Copper Two", [LONG_SONG]), "the first played")
    await asyncio.sleep(3)
    h.opens(pc)
    pc.resize(1143, 746)
    h.picture(pc, "3-while-on")

    def newest(copy):
        """The first of the list, opened."""
        place = copy.panel_at()
        copy.click((place[0] + 120, place[1] + 78), "the newest")
        if not until_true(lambda: copy.says("What was done"), 5):
            # (16 Dec: once in a full pass, under two gates' load, it still said "Reading…" after 10 s with
            # the server's answer given in 1 ms. Its picture and crash log are kept at 5 s; then slow, or stuck?
            # Looked at for half a minute more: "Try again" at about 15 s is the call given up, the rig's Wine TLS.)
            h.picture(copy, f"reading-after-5s-{copy.label}")
            h.figures.setdefault("past Jam still reading after 5 s", []).append({"copy": copy.label, "at": time.strftime("%H:%M:%S"), "crash log": copy.crash()[-2000:]})
        if not until_true(lambda: copy.says("What was done"), 5):
            rows = [row[0] for row in copy.panel()]
            late = until_true(lambda: copy.says("What was done"), 30)
            raise AssertionError(f"not read in 10 s: {rows}; " + ("came within 30 s more" if late else f"still not in 30 s more: {[row[0] for row in copy.panel()]}"))
    # The other PC looks at it while it is on: it is not offered to be deleted, and once it has ended
    # the list there says so.
    h.opens(h.pc2)
    h.pc2.press("Past Jams")
    assert until_true(lambda: h.pc2.says("On now"), 10), str([row[0] for row in h.pc2.panel()])
    newest(h.pc2)
    assert h.pc2.says("This Jam is on") and not h.pc2.find("Delete this Jam"), str([row[0] for row in h.pc2.panel()])
    h.ends(pc)
    await until("told", lambda: jo.closed)
    await asyncio.sleep(1)
    h.pc2.key("Escape", "back to the list")
    assert until_true(lambda: h.pc2.says("requests") and not h.pc2.says("On now"), 10), str([row[0] for row in h.pc2.panel()])
    h.pc2.key("Escape", "back to the panel")
    assert until_true(lambda: h.pc2.says("Before you start"), 5), str([row[0] for row in h.pc2.panel()])
    await asyncio.sleep(1)
    after = kept(h.run)
    same(after[0] - before[0], 1, "one Jam more")
    assert after[2] - before[2] >= 6, f"{before} and then {after}"

    for copy, name in ((h.pc2, "kitchen"), (pc, "porch")):
        h.opens(copy)
        copy.press("Past Jams")
        assert until_true(lambda: copy.says("requests"), 10), str([row[0] for row in copy.panel()])
        h.both_sizes(copy, f"4-past-jams-{name}")
    newest(pc)
    assert pc.says("Copper Two"), str([row[0] for row in pc.panel()])
    h.both_sizes(pc, "5-one-jam")
    pc.press("Delete this Jam")
    assert wait_for(lambda: pc.asks("Delete this Jam?"), 8, 0.5), "not asked first"
    h.both_sizes(pc, "6-question")
    h.agree(pc, "Delete this Jam", "Delete this Jam?")
    assert until_true(lambda: kept(h.run)[0] == before[0], 10), f"{kept(h.run)}, not {before}"
    assert until_true(lambda: pc.says("Past Jams"), 8)
    h.picture(pc, "7-deleted")
    same(kept(h.run), before, "nothing of it is left")
    # The other PC has it in its list still.
    place = h.pc2.panel_at()
    h.pc2.click((place[0] + 120, place[1] + 78), "the one that is gone")
    assert until_true(lambda: h.pc2.says("no longer on your server"), 10), str([row[0] for row in h.pc2.panel()])
    assert not h.pc2.find("Try again") and not h.pc2.find("Delete this Jam"), str([row[0] for row in h.pc2.panel()])
    h.both_sizes(h.pc2, "7-deleted-elsewhere")
    h.pc2.key("Escape", "back to the list")
    h.pc2.key("Escape", "back to the panel")
    h.pc2.key("Escape", "closed")
    said = subprocess.run(["docker", "logs", h.run.name("backend")], capture_output=True, check=True)
    said = (said.stdout + said.stderr).decode().casefold()
    assert said and not [word for word in (LONG_NAME[:12], "Copper Two", LONG_SONG[:20], link.rsplit("/", 1)[1]) if word.casefold() in said], "a guest is in the server's output"

    # Switched off: nothing is kept, and the page has no such line.
    pc.key("Escape", "back to the panel")
    pc.key("Escape", "closed")
    await asyncio.to_thread(keeps, h, pc, False)
    h.opens(pc)
    assert pc.says("No history of this Jam"), str([row[0] for row in pc.panel()])
    h.both_sizes(pc, "2-start-not-kept")
    link = await h.starts(pc)
    page = (await h.front.ask("GET", link[len(h.front.origin):]))[2]
    assert b'<p id="kept" class="soft" hidden>' in page, "the page says that a history is kept"
    jo = await h.guest(link, "Jo")
    same(await h.wants(jo, "Copper One"), "added", "asked for")
    h.ends(pc)
    await asyncio.sleep(1)
    same(kept(h.run), before, "nothing was kept")
    pc.key("Escape")
    await asyncio.to_thread(keeps, h, pc, True)
    return f"{after[2] - before[2]} things done and {after[1] - before[1]} people kept; seen on both PCs, deleted on one; switched off nothing is kept and the page does not say so"


@contextlib.asynccontextmanager
async def phones(h, link, names, sizes=("light", "dark"), before=None, allowed=()):
    """The guests' own page in real browsers, one for each name, joined. Nothing may be asked of
    anybody else, and the browser may complain of nothing (but of what a scene names in `allowed`)."""
    from playwright.async_api import async_playwright
    said, calls = [], []
    async with async_playwright() as play:
        browser = await play.chromium.launch(executable_path=h.chromium, args=[
            f"--host-resolver-rules=MAP {NEXUS_HOST} 127.0.0.1, EXCLUDE localhost", "--no-sandbox"])
        there = []
        for number, name in enumerate(names):
            phone = await Phone(browser, sizes[number % len(sizes)], h.shots, said, calls).open(link)
            # The history line, as the door shows it: word for word, and whether it is seen.
            assert await phone.page.locator("#kept").text_content() == "Names and picks are kept in a history."
            phone.notice = await phone.page.locator("#kept").is_visible()
            if before:
                await phone.look(before)
            await phone.join(name)
            await phone.says("You're in as")
            there.append(phone)
        yield there
        await browser.close()
    assert {url.split("/jam/")[0] for url in calls} == {h.front.origin, h.front.origin.replace("https", "wss")}, sorted(set(calls))
    strange = [line for line in said if "WebSocket connection" not in line and "ERR_" not in line and "404" not in line
               and not any(words in line for words in allowed)]
    assert not strange, strange


@scene
async def phones_at_the_party(h):
    """Two guests with the page itself, at both sizes of phone, and the app as host: all they do, all the host does to
    them, an album put on while a song is on its way, asleep and awake, and the end."""
    if not h.chromium:
        return "NOT RUN: no --chromium"
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Names")
    began = time.time() * 1000
    link = await h.starts(pc)
    # Whether this Jam keeps a history, from the history itself: the door says so exactly when it does.
    recorded = any(started >= began - 5_000 for started, _, _ in jams_kept(h.run))
    async with phones(h, link, ("Ottoline", "Bram")) as (one, two):
        assert [one.notice, two.notice] == [recorded, recorded], f"the history line seen: {[one.notice, two.notice]}; kept: {recorded}"
        h.figures["the door's history line"] = {"kept": recorded, "seen": one.notice}
        for phone in (one, two):
            await phone.shown(LONG_SONG[:40])
            await phone.look("20-app-playing")
        await one.find("copper")
        await one.press("Add Copper Two")
        await one.says("Added: Copper Two")
        await two.shown("Copper Two", 4)
        await two.find("glass")
        await two.press("Add Glass Harbour")
        await two.says("Added: Glass Harbour")
        assert await two.page.get_by_role("button", name="Take back").count() == 1, "a song of somebody else's to take back"
        for phone in (one, two):
            await phone.look("21-app-asked", whole=True)
        await h.queued(pc, [LONG_SONG, "Copper Two", "Glass Harbour", "Short One"], "the host's queue")
        pc.press("People")
        assert pc.says("Ottoline") and pc.says("Bram"), str([row[0] for row in pc.panel()])
        await two.press("Take back Glass Harbour")
        await two.says("Taken back: Glass Harbour")
        await h.queued(pc, [LONG_SONG, "Copper Two", "Short One"], "taken back")
        # An album put on in the moment a song is asked for: the page asks again by itself if it must.
        albums = {"Glasswork": "Glass Harbour", "Long Hours": "Hour One"}
        again = 0
        for go in range(6):
            album = list(albums)[go % 2]
            await asyncio.to_thread(pc.open_album, album)
            await one.find("copper three" if go % 2 else "copper  three ")
            await one.page.get_by_role("button", name="Add Copper Three").wait_for(timeout=30000)
            x, y = pc.at((322, 296))
            pc.cmd("xdotool", "mousemove", str(x), str(y))
            began = time.time()
            await one.press("Add Copper Three")
            await asyncio.sleep(go * 0.04)
            await asyncio.to_thread(pc.cmd, "xdotool", "click", "1")
            await one.says("Added: Copper Three", 30)
            await h.sounds(pc, albums[album])
            await one.shown(albums[album], 15)
            again += max(0, sum(1 for _, word, what in h.jam_words("up", began) if word == "refused"))
            same(h.queue(pc).count("Copper Three"), 1, f"in the queue, at the {go + 1}th")
            same(await one.page.locator("#picks li").filter(has_text="Copper Three").count(), 1, "on the page")
            await one.press("Take back Copper Three")
            await one.says("Taken back: Copper Three", 30)
            await asyncio.sleep(8)     # (ten changes a minute)
        h.figures["asked for as an album was put on"] = {"landed": 6, "of": 6, "turned down by the app first and asked again by the page": again}
        # The network gone and back; asleep and awake; the page loaded again.
        await one.context.set_offline(True)
        await one.says("Reconnecting…")
        await one.shown("Was playing")
        await one.look("22-app-reconnecting")
        await one.context.set_offline(False)
        began = time.monotonic()
        await one.says("Connected again", 20)
        h.figures["back after the network came, s"] = round(time.monotonic() - began, 1)
        await one.hide(True)
        await asyncio.sleep(40)
        await two.so("seen to be away", "!document.getElementById('people').textContent.includes('Ottoline')")
        await one.hide(False)
        began = time.monotonic()
        await one.says("Connected again", 10)
        h.figures["back after sleep, s"] = round(time.monotonic() - began, 1)
        assert await one.page.get_by_role("button", name="Take back").count() == 1, "its song is no longer its own"
        await one.page.reload()
        await one.says("You're in as Ottoline.")
        # Removed by the button, in again by the same link, sent away by a new link, and the end.
        h.opens(pc)
        pc.press("People")
        pc.press("Remove")
        await one.says("The host removed you")
        await one.look("23-app-removed")
        await one.join("Ottoline")
        await one.says("You're in as Ottoline (2)")
        began = time.time()
        pc.press("Replace link")
        h.agree(pc, "Replace link", "Replace the")
        for phone in (one, two):
            await phone.says("This link no longer works.")
            await phone.look("24-app-replaced")
        new = await h.link(began)
        for phone, name in ((one, "Ottoline"), (two, "Bram")):
            await phone.page.goto(new)
            await phone.join(name)
            await phone.says("You're in as")
            await phone.shown("Hour One")
        h.ends(pc)
        for phone in (one, two):
            await phone.says("The Jam has ended.")
            await phone.look("25-app-ended")
    return "both joined, found, added, took back; six songs asked for as an album was put on, all in once; lost, slept, loaded again as the same guest; removed, replaced, ended"


@scene
async def phones_beside_a_held_key(h):
    """Five pages search at once, again and again, while the volume of the hosting PC is held from the other one: the page
    itself must see every search through."""
    if not h.chromium:
        return "NOT RUN: no --chromium"
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    link = await h.starts(pc)
    async with phones(h, link, [f"Guest {number}" for number in range(5)]) as there:
        pc2.click((560, 300), "the window")
        pc2.key("Escape")
        stop = asyncio.Event()

        async def hold():
            while not stop.is_set():
                for key in ("Down", "Up"):
                    pc2.cmd("xdotool", "keydown", f"ctrl+{key}", check=False)
                    await asyncio.sleep(2.5)
                    pc2.cmd("xdotool", "keyup", f"ctrl+{key}", check=False)
                    await asyncio.sleep(0.2)
        holding = asyncio.create_task(hold())
        began, waits, lost = time.time(), [], 0
        songs = ("Copper Two", "Copper Three", "Glass Harbour", "Glass Lantern", "Glass Meadow")
        try:
            async def search(phone, title):
                asked = time.monotonic()
                await phone.find(title)
                try:
                    await phone.page.get_by_role("button", name=f"Add {title}").wait_for(timeout=60000)
                    return round(time.monotonic() - asked, 1)
                except Exception:  # noqa: BLE001 - not in a minute, however it failed
                    return None
            for turn in range(4):
                got = await asyncio.gather(*(search(phone, songs[(number + turn) % 5]) for number, phone in enumerate(there)))
                waits += [wait for wait in got if wait is not None]
                lost += got.count(None)
                await asyncio.sleep(6)
        finally:
            stop.set()
            await holding
        asked = sum(1 for _, word, _ in h.jam_words("down", began) if word == "search")
        waits.sort()
        away = [told["no"]["why"] for phone in there for told in phone.told if "no" in told]
        most, own, _ = busiest(h.run, began)
        h.figures["five pages beside a held key"] = {"searches": 20, "landed": len(waits), "sent by the pages": sum("search" in said for phone in there for said in phone.sent),
                                                     "turned away": {why: away.count(why) for why in sorted(set(away))}, "asked of the app": asked, "median s": waits[len(waits) // 2] if waits else None,
                                                     "longest s": waits[-1] if waits else None, "busiest second on the line": most, "of it the line's own": own}
        same(lost, 0, "searches that never came: " + json.dumps(h.figures["five pages beside a held key"]))
        assert own >= 5, "no key was held"
        h.ends(pc)
    return f"{len(waits)} of 20 searches landed, {len(away)} turned away first and made again by the page; the app was asked {asked} times"


# ---- J5: the acceptance walks' own scenes -------------------------------------------------------
def player_times(copy):
    """The times the player bar shows, [elapsed, length], read from the screen: the time nearest the
    bar on each side of the window's middle (the bar is under it at both sizes; a time read
    elsewhere, or a word read twice, is not taken for either)."""
    left, top, (width, height) = *copy.PLACE, copy.size
    middle = width // 2
    for _ in range(3):   # (the reader misses the small time now and then: read again, a second apart)
        times = []
        for _, _, _, words in copy.panel((left, top + height - 110, width, 110)):
            for x, _, w, _, text in words:
                if found := re.fullmatch(r"\W*(\d{1,2}:\d{2})\W*", text):
                    times.append((x + w // 2, found[1]))
        before = [one for one in times if one[0] < middle]
        after = [one for one in times if one[0] > middle]
        if before and after:
            break
        time.sleep(1)
    return ([max(before)[1]] if before else []) + ([min(after)[1]] if after else [])


def seconds_of(text):
    minutes, seconds = text.split(":")
    return int(minutes) * 60 + int(seconds)


def place_saved(copy):
    """The place in its song the app last saved (seconds), or None."""
    try:
        return json.loads(next((copy.profile() / "config").glob("queue-place-nexus-*.json")).read_text()).get("position")
    except (StopIteration, OSError, ValueError):
        return None


async def asked(guest, text):
    """One search, as it was answered: ("found", songs) or ("no", why). No second try."""
    n, guest.searching = guest.searching, guest.searching + 1
    await guest.line.send({"search": {"n": n, "text": text}})

    def answered():
        no = next((v["why"] for _, word, v in guest.said if word == "no" and v.get("n") == n), None)
        return (n in guest.found and ("found", guest.found[n])) or (no and ("no", no))
    return await until(f"an answer to {text!r}", answered, 12)


def start_page(copy):
    """What is read of the Jam panel's start page, in its place."""
    return copy.seen_in(copy.panel_at(), "Friends open a link", "Before you start", "Start a Jam", "Past Jams")


def still_open(copy, seconds=3):
    """What is still read of the start page: nothing, once two readings one after the other have none of it."""
    end, none = time.monotonic() + seconds, 0
    while True:
        found = start_page(copy)
        none = 0 if found else none + 1
        if none == 2 or found and time.monotonic() > end:
            return found
        time.sleep(0.5)


def jam_open(h, copy):
    """The Jam panel open, whichever pane it is on (h.opens reads two words only, and a misreading
    closes the panel it meant to open: its side bar entry is a toggle)."""
    def shown():
        rows = " ".join(row[0] for row in copy.panel()).casefold().replace(" ", "")
        return any(word in rows for word in ("beforeyoustart", "copylink", "replacelink", "requestsinorder", "people", "pastjams",
                                             # ("Copy link" was once read "copy tink" beside the code)
                                             "hidecode", "showcode", "requests"))
    for _ in range(3):
        if until_true(shown, 3):
            return
        copy.side("Jam")
    assert shown(), "the Jam panel did not open: " + str([row[0] for row in copy.panel()][:12])


async def answer(guest, n, seconds=12):
    """What a change `n` was answered: its result, a `no`, or nothing in so long, all said as such."""
    def told():
        if guest.results.get(n):
            return "result: " + str(guest.results[n][-1])
        no = next((v.get("why") for _, word, v in guest.said if word == "no" and v.get("n") == n), None)
        return no and "no: " + str(no)
    try:
        return await until(f"an answer to {n}", told, seconds)
    except AssertionError:
        return f"nothing in {seconds} s" + (f" (the line closed: {(guest.over or guest.last('no') or {}).get('why')})" if guest.closed else "")


async def tried(guest, handle):
    """An add of `handle`, and what came of it, a line closed by the server included."""
    try:
        return await answer(guest, await guest.change("add", handle=handle))
    except (ConnectionError, OSError) as error:
        await asyncio.sleep(1)
        return f"the line closed ({type(error).__name__}; told: {guest.over or guest.last('no')})"

def noted(pc, text="Your Jam has ended"):
    """A note (toast) says this: they stand at the foot of the window, above the player, not in the panel."""
    left, top, (width, height) = *pc.PLACE, pc.size
    wanted = text.casefold().replace(" ", "")
    return any(wanted in row[0].casefold().replace(" ", "") for row in pc.panel((left, top + height - 230, width, 140)))



async def host_note(h, pc, label, seconds=10):
    """The words the host is given when a Jam ends by itself: a note that lasts about 5 s, so looked for twice a second.
    The note's line as read, with when (s), or None."""
    began = time.monotonic()
    while time.monotonic() - began < seconds:
        if noted(pc):
            h.picture(pc, label)
            return round(time.monotonic() - began, 1)
        await asyncio.sleep(0.5)
    return None


@scene
async def the_paused_song_again(h):
    """The host's own song is paused part way; a Jam begins and its first request is played by the press; then the
    host's song comes again. Whether from where it was paused or from its start is said as it is (an owner question)."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    await asyncio.sleep(30)
    pc.key("space", "pause")
    assert until_true(lambda: not pc.sounding(1), 8), "not paused"
    await asyncio.sleep(2)
    paused_at, saved_at = player_times(pc), place_saved(pc)
    h.picture(pc, "30-paused-part-way")
    link = await h.starts(pc)
    jo = await h.guest(link, "Jo")
    same(h.board(jo), ("waiting", None, []), "at first")
    same(await h.wants(jo, "Copper Two"), "added", "asked for")
    pc.press("Requests")
    pc.press("Play first request")
    await h.sounds(pc, "Copper Two")
    await h.queued(pc, ["Copper Two", "Hour One", "Hour Two", "Hour Three", "Hour Four"], "the paused album behind it")
    pc.key("Escape")
    pc.key("ctrl+Right", "next")
    await h.sounds(pc, "Hour One")
    await asyncio.sleep(3)
    again_at = player_times(pc)
    h.picture(pc, "31-the-paused-song-again")
    await h.shows(jo, ("playing", "Hour One", []), "the host's own, told once it sounds")
    jam_open(h, pc)
    h.ends(pc)
    # (The bar is read with the song's length, 10:00, among its times, and not always last: a time
    # that is not the length is the place in it. The reader can miss the small time; the same
    # second each run, as the walk pauses at the same moment. Then the place the app saved is
    # taken for where it was paused, and the figures say so.)
    place = lambda times: min((seconds_of(one) for one in times if one != "10:00"), default=None)
    before, after = place(paused_at), place(again_at)
    h.figures["the paused song again"] = {"paused at (bar)": paused_at, "saved place, s": saved_at, "3 s after it came again (bar)": again_at}
    if before is None and saved_at is not None:
        before = int(saved_at)
        h.figures["the paused song again"]["paused at"] = "the bar's place unread: the saved place is taken"
    where = "unread" if after is None else ("from its start" if after < 10 else f"from where it was paused ({after} s)")
    # J6 (H1): it carries on from where it was paused.
    same(before is not None and after is not None and after >= before, True, f"Hour One again from where it was paused: {paused_at} then {again_at}")
    return f"paused at {before} s by the bar ({saved_at} saved); after Play first request and Next, Hour One began again {where}"


@scene
async def search_by_the_whole_library(h):
    """Whole-library search (plan B) from guests on the wire: found by a part of a title, ten at most, told to the one who
    asked alone; short words; a stale handle, by count and by time; forged handles and raw ids; the search budget."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    link = await h.starts(pc)
    jo, lee, kit, ash = [await h.guest(link, name) for name in ("Jo", "Lee", "Kit", "Ash")]
    said = {}
    # By a part of a title, in another case, with spaces about it.
    kind, found = await asked(jo, "  copper TH ")
    same(kind, "found", "a part of a title")
    assert "Copper Three" in [s["title"] for s in found], found
    for guest, text in ((lee, "e"), (lee, "Ho"), (kit, "o"), (kit, "Glass"), (ash, "Hour"), (ash, "zzzz"), (jo, LONG_SONG[:40]), (jo, "Marrow")):
        kind, found = await asked(guest, text)
        said[text] = len(found) if kind == "found" else f"no: {found}"
        if kind == "found":
            assert len(found) <= 10, f"{text!r}: {len(found)} found"
            if found:
                said.setdefault("what a result holds", sorted({key for song in found for key in song}))
        await asyncio.sleep(1)
    # Told to the one who asked alone.
    others = json.dumps([g.said for g in (lee, kit, ash)])
    assert "copper TH" not in others and "Copper Three" not in others, "another guest was told of Jo's search"
    # A stale handle: two searches on (two result sets are kept), and a minute on.
    kind, found = await asked(jo, "Copper Four")
    old = next(s["handle"] for s in found if s["title"] == "Copper Four")
    await asked(jo, "Glass Lantern")
    await asked(jo, "Glass Meadow")
    said["a handle two searches old"] = await tried(jo, old)
    kind, found = await asked(lee, "Copper Five")
    late = next(s["handle"] for s in found if s["title"] == "Copper Five")
    await asyncio.sleep(62)
    said["a handle a minute old"] = await tried(lee, late)
    h.figures["search so far"] = said
    # Forged: of the right form and made up; a song's own id; another guest's handle.
    kind, found = await asked(kit, "Glass Harbour")
    kits = next(s["handle"] for s in found if s["title"] == "Glass Harbour")
    made_up = kits[:-4] + ("aaaa" if kits[-4:] != "aaaa" else "bbbb")   # (of its form, and nobody's)
    raw = next(iter(rig.song_ids(h.run).values()))
    for number, (what, handle) in enumerate((("a made-up handle", made_up), ("a song's own id", raw), ("another guest's handle", kits))):
        forger = await h.guest(link, f"Forger {number}")
        said[what] = await tried(forger, handle)
        h.figures["search so far"] = said
    assert not [what for what, outcome in said.items() if outcome == "result: added"], said
    # Each refused as it should be: an old or a made-up handle is asked to be searched for again, and a raw id is
    # not even read (it is not of a handle's form).
    for what in ("a handle two searches old", "a handle a minute old", "a made-up handle", "another guest's handle"):
        same(said[what], "result: search_again", what)
    assert "unreadable" in said["a song's own id"], said["a song's own id"]
    await asyncio.sleep(1)
    same(h.board(jo)[2], [], "nothing added by any of them")
    # The budget: thirteen at once from one guest; the others are not held up by it.
    began, answers = time.monotonic(), []
    for word in ("One", "Two", "Three", "Four") * 4:
        answers.append(await asked(ash, f"Hour {word}"))
        await asyncio.sleep(0.6)   # (under four messages a second: the budget, not the flood)
    whys = [v if k == "no" else "found" for k, v in answers]
    said[f"sixteen in {time.monotonic() - began:.0f} s from one"] = {why: whys.count(why) for why in sorted(set(whys))}
    # Twelve a minute: all sixteen answered, no more than twelve searched, the rest too fast.
    assert set(whys) <= {"found", "too_fast"} and whys.count("found") <= 12 and whys.count("too_fast") >= 4, whys
    kind, found = await asked(kit, "Copper Two")
    same(kind, "found", "another guest, beside the thirteen")
    said["beside them, another's, s"] = round(time.monotonic() - began, 1)
    # Nothing a guest was sent tells of more.
    told = json.dumps([g.said for g in (jo, lee, kit, ash)])
    ids = set(rig.song_ids(h.run).values())
    leaks = [word for word in (*PRIVATE, *ids, "/rest/", "stream", "getCoverArt", h.run.music_origin) if word in told]
    same(leaks, [], "told to a guest")
    h.figures["search"] = said
    typed_nowhere_kept(h, pc)
    h.ends(pc)
    return json.dumps(said)


def typed_nowhere_kept(h, pc):
    """What the guests typed in the search is neither in the server's output nor in what the app prints (`wine.log`) nor
    in its logs, of which there are some: what was looked at is in the figures."""
    logs = subprocess.run(["docker", "logs", h.run.name("backend")], capture_output=True, check=True)
    said_out = (logs.stdout + logs.stderr).decode(errors="replace").casefold()
    assert said_out.strip(), "the server's output is empty: nothing was looked at"
    in_logs = [text for text in ("copper th", "marrow", "zzzz", "glass meadow") if text in said_out]
    printed = pc.home / "wine.log"
    assert printed.is_file(), "what the app prints is not there: no wine.log"
    files = [printed, *(path for path in sorted((pc.home / "profile").rglob("*")) if path.is_file() and path.suffix in (".log", ".txt", ".jsonl"))]
    # (The log of plays holds ids and times, never words: with it alone nothing was looked at.)
    assert any(not path.name.startswith("plays") for path in files[1:]), f"no log of the app's to look in: {[path.name for path in files]}"
    in_app = [path.name for path in files if any(text in path.read_bytes().lower() for text in (b"copper th", b"zzzz", b"marrow"))]
    h.figures["searched for what was typed"] = {"the server's output, letters": len(said_out.strip()), "the app's logs": [path.name for path in files]}
    same((in_logs, in_app), ([], []), "a typed search in the server's output or the app's logs")


@scene
async def here_now_after_half_a_minute(h):
    """Three phones; one out of sight for more than 30 s: what the others' "Here now" and the host's People show, and
    its coming back. Then out of sight again and removed meanwhile (J3's left 14), said as it is."""
    if not h.chromium:
        return "NOT RUN: no --chromium"
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    link = await h.starts(pc)
    async with phones(h, link, ("Ottoline", "Bram", "Cass")) as (one, two, three):
        await one.find("copper")
        await one.press("Add Copper Two")
        await one.says("Added: Copper Two")
        here = "document.getElementById('people').textContent"
        began = time.monotonic()
        await one.hide(True)
        gone = None
        for _ in range(60):
            await asyncio.sleep(1)
            if "Ottoline" not in await two.page.evaluate(here):
                gone = round(time.monotonic() - began)
                break
        await two.look("40-here-now-one-away", whole=True)
        jam_open(h, pc)
        pc.press("People")
        on_host = pc.says("Ottoline"), pc.says("Not here just now")
        h.both_sizes(pc, "40-people-one-away")
        await asyncio.sleep(max(0, 40 - (time.monotonic() - began)))
        await one.hide(False)
        back = time.monotonic()
        await one.says("Connected again", 15)
        took = round(time.monotonic() - back, 1)
        await two.so("back in Here now", f"{here}.includes('Ottoline')", 10)
        assert await one.page.get_by_role("button", name="Take back").count() == 1, "its song is no longer its own"
        await two.look("41-here-now-back", whole=True)
        # Out of sight again, and removed by the host meanwhile.
        await one.hide(True)
        await asyncio.sleep(35)
        listed = until_true(lambda: pc.says("Ottoline") and pc.says("Not here just now"), 10)
        removed = False
        if listed:
            row = pc.find("Ottoline")
            remove = [place for place in (pc.find("Remove", n) for n in range(3)) if place and abs(place[1] - row[1]) < 14]
            if remove:
                pc.click(remove[0], "Remove Ottoline")
                removed = True
        h.picture(pc, "42-people-removing-one-away")
        await one.hide(False)
        await asyncio.sleep(6)
        told = await one.page.locator("#said").text_content()
        await one.look("43-removed-while-away")
        h.figures["here now"] = {"gone from another's Here now after, s": gone, "listed on the host while away, and said to be away": on_host,
                                 "back after, s": took, "listed on the host when away again": listed, "removed": removed, "the page said": told}
    h.ends(pc)
    return json.dumps(h.figures["here now"])


@scene
async def asleep_through_expiry(h):
    """The host PC asleep: the whole copy frozen (docker pause, its sockets left open as a closed lid leaves them),
    for 15 s and then for 3 minutes, with a guest on the wire and one on the page. What each sees, and the host on waking."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    link = await h.starts(pc)
    rows = {}
    async with phones(h, link, ("Ottoline",), sizes=("light",)) as (one,):
        jo = await h.guest(link, "Jo")
        same(await h.wants(jo, "Copper Two"), "added", "asked for")
        for seconds in (15, 180):
            began, seen = time.time(), []
            subprocess.run(["docker", "pause", pc.name], check=True)
            try:
                last = None
                while time.time() - began < seconds:
                    await asyncio.sleep(1)
                    said = (await one.page.locator("#said").text_content() or "").strip()
                    state = "closed: " + str((jo.over or jo.last("no") or {}).get("why")) if jo.closed else (jo.view or {}).get("state")
                    if (said, state) != last:
                        seen.append((round(time.time() - began), said, state))
                        last = (said, state)
                        await one.look(f"50-asleep-{seconds}s-at-{round(time.time() - began)}s")
            finally:
                subprocess.run(["docker", "unpause", pc.name], check=True)
            # What the host is told on waking: a note lasts about 5 s, so look each second for 20 s.
            woke, told = time.time(), None
            while time.time() - woke < 20 and told is None:
                await asyncio.sleep(0.5)
                h.picture(pc, f"51a-woke-{seconds}s-at-{time.time() - woke:04.1f}s")   # (to be judged by eye as well)
                if noted(pc):
                    told = round(time.time() - woke, 1)
            await asyncio.sleep(4)
            jam_open(h, pc)
            h.picture(pc, f"51-awake-after-{seconds}s")
            panel = [row[0] for row in pc.panel()]
            rows[f"{seconds} s"] = {"host told 'Your Jam has ended' (s after waking)": told, "seen (s, page, wire)": seen, "the host's panel after": panel[:8], "sounding after": pc.sounding(2),
                                   "over": [what for _, word, what in h.jam_words("down", began) if word == "over"]}
            if jo.closed:
                break
    h.figures["asleep"] = rows
    # A long sleep ends the Jam by itself (host_lost): end it here only if it is still on.
    if pc.says("Copy link"):
        h.ends(pc)
    return json.dumps(rows)


ENDS_SAID = {"quiet": "Ended after 15 minutes", "twelve_hours": "Ended after 12 hours", "host_lost": "Ended when the server lost"}
WHEN = re.compile(r"^(Mon|Tue|Wed|Thu|Fri|Sat|Sun) \d{1,2} [A-Z][a-z]{2}(, \d{4})?, \d{1,2}:\d\d [ap]m$")


def jams_kept(run):
    """Every Jam the history keeps, the newest first: when it began, the word of what ended it, and whether all of it
    was written."""
    with tempfile.TemporaryDirectory() as folder:
        tar = subprocess.run(["docker", "run", "--rm", "-v", f"{run.name('data')}:/data:ro", "alpine:3.20", "tar", "-C", "/data", "-cf", "-", "."],
                             capture_output=True, check=True).stdout
        subprocess.run(["tar", "-C", folder, "-xf", "-"], input=tar, check=True)
        with contextlib.closing(sqlite3.connect(next(Path(folder).rglob("nexus.db")))) as data:
            return [tuple(row) for row in data.execute("SELECT started_ms, ended, complete FROM jams ORDER BY started_ms DESC")]


def first_words(ended, complete):
    """How a past Jam's row must begin (core's Ending::past): its length alone for a whole one."""
    return "whole" if complete else ENDS_SAID.get(ended, "Incomplete")


def said_first(about):
    """How a row read on the screen begins, in the same words; None for a scrap that says nothing of it. (The
    reader catches the cut edge of a row half in sight as "nec", "ch" or "tps", sometimes before a whole line.)"""
    for words in (*ENDS_SAID.values(), "Incomplete", "On now"):
        if words in about:
            return words
    # A whole one's line is its length and its people: the people count is what is looked for. ("min" can be lost,
    # "2 1 person: 11 requests"; a 1 is read as l or I; and a length alone, "4 min", is the cut edge of a longer line.)
    return "whole" if re.search(r"[\dlI|]\d* (person|people)\b", about) else None


def past_rows(panel):
    """(when it began, the line under it) for each Jam row read in the panel, by where each line is."""
    lines = sorted({(text.strip(), y) for text, _, y, *_ in panel}, key=lambda line: line[1])
    pairs = set()
    for text, y in lines:
        if WHEN.match(text):
            under = [other for other, below in lines if 6 < below - y < 34 and not WHEN.match(other)]
            # (Of the lines under it, the first that says something: at 820 the panel lies over the page behind it,
            # and the cut ends of that page's lines, "connec" or "https", are read in the panel's edge.)
            under = [other for other in under if said_first(other) is not None] or under
            if under:
                pairs.add((text, under[0]))
    return pairs


def when_words(kept, pairs):
    """Each kept Jam's beginning as the rows say it, in whichever of the machine's zone and UTC the app shows."""
    def said(started, zone):
        at = datetime.datetime.fromtimestamp(started / 1000, zone)
        return f"{at:%a} {at.day} {at:%b}, {at.hour % 12 or 12}:{at:%M} {'am' if at.hour < 12 else 'pm'}"
    shown = {when for when, _ in pairs}
    zones = (datetime.timezone.utc, datetime.datetime.now().astimezone().tzinfo)
    best = max(zones, key=lambda zone: sum(said(started, zone) in shown for started, _, _ in kept))
    return [said(started, best) for started, _, _ in kept]


def people_kept(run):
    """Who the newest Jam's history keeps: each person's name and how they went."""
    with tempfile.TemporaryDirectory() as folder:
        tar = subprocess.run(["docker", "run", "--rm", "-v", f"{run.name('data')}:/data:ro", "alpine:3.20", "tar", "-C", "/data", "-cf", "-", "."],
                             capture_output=True, check=True).stdout
        subprocess.run(["tar", "-C", folder, "-xf", "-"], input=tar, check=True)
        with contextlib.closing(sqlite3.connect(next(Path(folder).rglob("nexus.db")))) as data:
            return [list(row) for row in data.execute(
                "SELECT name, gone FROM jam_people WHERE jam = (SELECT jam FROM jams ORDER BY started_ms DESC LIMIT 1) ORDER BY participant")]


def events_kept(run):
    """What the newest Jam's history keeps of each song asked for: (what, by whom, whose, title, at_ms) in order."""
    with tempfile.TemporaryDirectory() as folder:
        tar = subprocess.run(["docker", "run", "--rm", "-v", f"{run.name('data')}:/data:ro", "alpine:3.20", "tar", "-C", "/data", "-cf", "-", "."],
                             capture_output=True, check=True).stdout
        subprocess.run(["tar", "-C", folder, "-xf", "-"], input=tar, check=True)
        with contextlib.closing(sqlite3.connect(next(Path(folder).rglob("nexus.db")))) as data:
            return [list(row) for row in data.execute(
                "SELECT what, actor, participant, title, at_ms FROM jam_events WHERE jam = (SELECT jam FROM jams ORDER BY started_ms DESC LIMIT 1) ORDER BY n")]


def remove_row(h, pc, name):
    """The host's Remove on `name`'s row in People; whether it was there to press."""
    jam_open(h, pc)
    pc.press("People")
    if not until_true(lambda: pc.says(name), 10):
        return False
    row = pc.find(name)
    remove = [place for place in (pc.find("Remove", n) for n in range(4)) if place and abs(place[1] - row[1]) < 14]
    if remove:
        pc.click(remove[0], f"Remove {name}")
    return bool(remove)


@scene
async def phones_in_pockets(h):
    """J5b: two guests' phones locked in pockets while the Jam plays on, one for 3 minutes and one for 20: each comes
    back as itself, with its name, its song and the right to take it back. Removed by the host while away, and the
    link replaced while away: neither comes back by itself. A full Jam lets the one away the longest go for a newcomer,
    and refuses one when nobody is away. What People, the count and the history say of them."""
    if not h.chromium:
        return "NOT RUN: no --chromium"
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Copper Rooms")
    link = await h.starts(pc)
    seen = h.figures["phones in pockets"] = {}    # (printed with a failure too)
    jo = await h.guest(link, "Jo")    # (who is there, by name, as another guest sees it)
    # Forty minutes of Jo's ahead of the phones' songs: Bram's is still waiting when Bram comes back after
    # twenty minutes, and is Bram's to take back. (The rig plays about 1.5 times as fast as its clock, so
    # forty minutes of songs last about 27 of the walk's: README, "Windows' sound file".)
    for title in ("Hour One", "Hour Two", "Hour Three", "Hour Four"):
        same(await h.wants(jo, title), "added", f"Jo asked for {title}")
        await asyncio.sleep(6.5)   # (a guest's changes: two at once, then one each six seconds)
    async with phones(h, link, ("Ottoline", "Bram")) as (one, two):
        for phone, find, title in ((one, "meadow", "Glass Meadow"), (two, "glass", "Glass Harbour")):
            await phone.find(find)
            await phone.press(f"Add {title}")
            await phone.says(f"Added: {title}")
        def numbers(name):
            """The participant numbers another guest sees for `name`."""
            return [who["participant"] for who in jo.view["people"] if who["name"] == name]
        bram_added = time.monotonic()
        await until("both phones among the people", lambda: numbers("Ottoline") and numbers("Bram"), 10)
        member = {"Ottoline": numbers("Ottoline"), "Bram": numbers("Bram")}
        assert all(len(each) == 1 for each in member.values()), member
        began = time.monotonic()
        await one.hide(True)
        await two.hide(True)
        await asyncio.sleep(45)
        seen["the rig plays at, times the walk's clock"] = pc.sound.pace(40)
        jam_open(h, pc)
        pc.press("People")
        seen["People while both are away"] = [row[0] for row in pc.panel()][:12]
        h.both_sizes(pc, "44-pockets-both-away")
        await asyncio.sleep(max(0, 180 - (time.monotonic() - began)))
        # ----- Three minutes: back as itself, and its song is its own to take back.
        await one.hide(False)
        back = time.monotonic()
        await one.says("Connected again", 20)
        seen["back after 3 min, s"] = round(time.monotonic() - back, 1)
        await until(f"Ottoline back as {member['Ottoline']}, one membership", lambda: numbers("Ottoline") == member["Ottoline"], 10)
        await one.press("Take back Glass Meadow")
        await one.says("Taken back: Glass Meadow")
        await one.look("44-back-after-3-min")
        # ----- Away again, and the host removes it meanwhile: it must not come back by itself.
        await one.hide(True)
        await asyncio.sleep(40)
        seen["removed while away"] = remove_row(h, pc, "Ottoline")
        h.picture(pc, "45-removing-one-away")
        await asyncio.sleep(3)
        await one.hide(False)
        await one.says("Your place in this Jam was let go while you were away", 20)
        await asyncio.sleep(5)
        seen["the removed one listed again on the host"] = bool(pc.says("Ottoline"))
        assert not seen["the removed one listed again on the host"], "a removed phone came back by itself"
        assert await one.page.get_by_label("Your name").input_value() == "Ottoline"
        await one.look("45-removed-while-away")
        # ----- Twenty minutes: back as itself still.
        await asyncio.sleep(max(0, 20 * 60 - (time.monotonic() - began)))
        await two.hide(False)
        back = time.monotonic()
        await two.says("Connected again", 20)
        seen["back after 20 min, s"] = round(time.monotonic() - back, 1)
        await asyncio.sleep(2)
        names = sorted(who["name"] for who in jo.view["people"])
        seen["after 20 min, another guest sees"] = names
        seen["the rig plays at, times the walk's clock, at 20 min"] = pc.sound.pace(40)
        assert "Bram" in names and not any(name.startswith("Bram (") for name in names), names
        await until(f"Bram back as {member['Bram']}, one membership", lambda: numbers("Bram") == member["Bram"], 10)
        seen["one membership each across the returns"] = member
        kept_now = people_kept(h.run)
        assert [row[0] for row in kept_now].count("Bram") == 1, ("one Bram in the history", kept_now)
        # Its song is still waiting, and it is its own to take back. Jo's forty minutes of music are ahead of it:
        # what counts is the music played since it was asked for, not the walk's twenty minutes (the rig plays
        # faster than its clock). Past forty minutes of music it has had its turn and the walk proves nothing.
        music = seen["music played since Bram's song was asked for, s"] = pc.sound.played(bram_added)
        assert music < 40 * 60, f"KIT, not the app: {music} s of music played since Bram's song was asked for, more than Jo's 2400 s ahead of it"
        assert await two.page.locator("#picks li").filter(has_text="Glass Harbour").count() == 1, "its song is not waiting after 20 min"
        assert await two.page.get_by_role("button", name="Take back Glass Harbour").count() == 1, "its song is no longer its own"
        await two.press("Take back Glass Harbour")
        await two.says("Taken back: Glass Harbour")
        seen["its song after 20 min"] = "still waiting, its own, taken back"
        # Its results from twenty minutes ago are still on the page, and too old to add from (the page
        # says so, and shows them again). A person presses what the new search shows.
        await two.find("lantern")
        await two.so("the new results", "!document.querySelector('[aria-label=\"Add Glass Meadow\"]')", 10)
        await two.press("Add Glass Lantern")
        await two.says("Added: Glass Lantern")
        await two.look("46-back-after-20-min")
        await two.press("Take back Glass Lantern")
        await two.says("Taken back: Glass Lantern")
        h.both_sizes(pc, "46-people-after-20-min")
        # ----- In again with one press, as somebody new; away; and the link replaced meanwhile.
        await one.press("Join")
        await one.says("You're in as Ottoline")
        await one.hide(True)
        await asyncio.sleep(40)
        replaced = time.time()
        jam_open(h, pc)
        pc.press("Replace link")
        h.agree(pc, "Replace link", "Replace the")
        await two.says("This link no longer works.")
        await one.hide(False)
        await one.says("The Jam has ended, or its link was replaced", 20)
        await one.look("47-replaced-while-away")
        new = await h.link(replaced)
        # ----- A full Jam with one away: a newcomer takes the place of the one away; with none away, one is refused.
        await two.page.goto(new)
        await two.join("Bram")
        await two.says("You're in as Bram")
        await two.hide(True)
        await asyncio.sleep(40)
        for number in range(19):
            await h.guest(new, f"Guest {number + 1}")
            await asyncio.sleep(1.6)    # (forty joins a minute)
        late = await h.guest(new, "Late")
        seen["a newcomer to a full Jam with one away"] = "in" if late.welcome else "refused"
        assert late.welcome, "a newcomer to a full Jam with one away is let in"
        try:
            await h.guest(new, "Later")
            seen["a newcomer to a full Jam with nobody away"] = "in"
        except Exception as refused:   # (Closed, with the server's word)
            seen["a newcomer to a full Jam with nobody away"] = f"refused: {refused}"
        assert "full" in seen["a newcomer to a full Jam with nobody away"], seen["a newcomer to a full Jam with nobody away"]
        await two.hide(False)
        await two.says("Your place in this Jam was let go while you were away", 20)
        await two.look("48-place-given-to-a-newcomer")
        jam_open(h, pc)
        pc.press("People")
        h.both_sizes(pc, "48-people-full")
        h.let_go()
    h.ends(pc)
    await asyncio.sleep(3)
    seen["the history keeps"] = people_kept(h.run)
    # What became of each phone's song, from the history and not the page: asked for, taken back by its own
    # guest, never played, never removed by anybody else.
    events = events_kept(h.run)
    seen["the history of the phones' songs"] = [row[:4] for row in events if row[3] in ("Glass Meadow", "Glass Harbour")]
    played = [row for row in events if row[0] == "played"]
    seen["played while the phones were away"] = [row[3] for row in played]
    # Each song played, with the walk's seconds to the next one played and its own length: at the rig's pace
    # a ten-minute song takes about 400 s (README, "Windows' sound file"), and every one must have taken its
    # full length, whichever end of it the history notes.
    seen["played, s to the next, its length"] = [[a[3], round((b[4] - a[4]) / 1000), {song["title"]: song["seconds"] for song in library.songs()}.get(a[3])]
                                                  for a, b in zip(played, played[1:])]
    same(seen["the history of the phones' songs"], [["added", member["Ottoline"][0], member["Ottoline"][0], "Glass Meadow"],
                                                     ["added", member["Bram"][0], member["Bram"][0], "Glass Harbour"],
                                                     ["withdrawn", member["Ottoline"][0], member["Ottoline"][0], "Glass Meadow"],
                                                     ["withdrawn", member["Bram"][0], member["Bram"][0], "Glass Harbour"]], "the phones' songs")
    # Each person once for each time they joined, and how each went: Ottoline twice (removed, then in again by one
    # press), Bram twice (the old link, then the new one, whose place a newcomer took).
    assert seen["the history keeps"] == [["Jo", "link_replaced"], ["Ottoline", "removed"], ["Bram", "link_replaced"],
                                         ["Ottoline", "link_replaced"], ["Bram", "not_back"]] + \
        [[f"Guest {number}", "not_back"] for number in range(1, 20)] + [["Late", "not_back"]], seen["the history keeps"]
    jam_open(h, pc)
    pc.press("Past Jams")
    assert until_true(lambda: pc.says("requests"), 10), str([row[0] for row in pc.panel()])
    h.both_sizes(pc, "49-pockets-past")
    place = pc.panel_at()
    pc.click((place[0] + 120, place[1] + 78), "the newest")
    # (Twenty-five people come first: what was done is below them, out of sight.)
    assert until_true(lambda: pc.says("sent out by a new link"), 10), str([row[0] for row in pc.panel()])
    rows = [row[0] for row in pc.panel()]
    seen["the host's Past Jams says"] = rows[:24]
    said = " ".join(rows)   # (a long line is read in two)
    assert "did not come" in said and "their place was" not in said, said
    h.both_sizes(pc, "49-pockets-one-jam")
    pc.key("Escape")
    pc.key("Escape")
    return json.dumps(seen)


@scene
async def the_offer_switched_off_mid_jam(h):
    """The server restarted without NEXUS_JAMS while a Jam is on, then with it again: what the guests and the app see,
    that linking goes on, and that the history kept before is still there."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    link = await h.starts(pc)
    jo = await h.guest(link, "Jo")
    same(await h.wants(jo, "Copper Two"), "added", "asked for")
    before = kept(h.run)
    h.run.jams = False
    try:
        rig.stop_backend(h.run)
        rig.start_backend(h.run)
        await until("told", lambda: jo.closed, 30)
        why = (jo.over or jo.last("no") or {}).get("why")
        await asyncio.sleep(15)
        h.picture(pc, "60-jams-off")
        panel = [row[0] for row in pc.panel()]
        page = await h.front.ask("GET", link[len(h.front.origin):])
        h.pc2.key("ctrl+shift+d", "Connect")
        linked = until_true(lambda: h.pc2.says("Porch"), 20)
        h.picture(h.pc2, "60-jams-off-connect-on-the-other")
        h.pc2.key("Escape")
    finally:
        h.run.jams = True
        rig.stop_backend(h.run)
        rig.start_backend(h.run)
    await asyncio.sleep(15)
    after = kept(h.run)
    jam_open(h, pc)
    h.picture(pc, "61-jams-on-again")
    h.figures["switched off"] = {"guest told": why, "the old link": page[0], "the app's panel": panel[:8],
                                 "the other PC sees this one": linked, "history before, after": [before, after]}
    assert after[0] >= before[0], "history lost"
    return json.dumps(h.figures["switched off"])


@scene
async def a_quarter_hour_of_silence(h):
    """Begun in silence and nothing played: it ends by itself after fifteen minutes. What guests, the app and the
    history say."""
    pc = h.pc
    link = await h.starts(pc)
    jo = await h.guest(link, "Jo")
    same(await h.wants(jo, "Copper Two"), "added", "asked for")
    began = time.monotonic()
    pc.press("Requests")
    h.both_sizes(pc, "65-quiet-ends-in")
    await until("over", lambda: jo.closed, 17 * 60)
    took = round(time.monotonic() - began)
    note = await host_note(h, pc, "65-quiet-note")
    jam_open(h, pc)
    h.both_sizes(pc, "65-quiet-end")
    panel = [row[0] for row in pc.panel()]
    pc.press("Past Jams")
    await asyncio.sleep(2)
    h.picture(pc, "66-quiet-end-past")
    past = [row[0] for row in pc.panel()]
    pc.key("Escape")
    h.figures["a quarter hour"] = {"host told (s after the guest)": note, "ended after, s": took, "why": (jo.over or {}).get("why"), "panel": panel[:8], "past": past[:8]}
    # The guest is told it ended, at fifteen minutes of silence (and not before), and the host is told.
    same((jo.over or {}).get("why"), "ended", "why the guest was told")
    assert 15 * 60 - 30 <= took <= 15 * 60 + 60 and note is not None, (took, note)
    return json.dumps(h.figures["a quarter hour"])


@scene
async def twelve_hours_in_four_minutes(h):
    """The twelve hours, stood in for by a walk-only server built with them as four minutes (nothing else changed, never
    committed): a Jam playing, with a guest, ends by itself at its time."""
    pc, image = h.pc, "nexus-music-server:j5-lasts-4min"
    if subprocess.run(["docker", "image", "inspect", image], capture_output=True).returncode:
        return f"NOT RUN: no {image} (walks/README.md says how to build it)"
    rig.stop_backend(h.run)
    rig.start_backend(h.run, image)
    try:
        await asyncio.sleep(15)
        await asyncio.to_thread(pc.play_album, "Long Hours")
        link = await h.starts(pc)
        jo = await h.guest(link, "Jo")
        same(await h.wants(jo, "Copper Two"), "added", "asked for")
        began = time.monotonic()
        pc.press("Requests")
        h.both_sizes(pc, "67-lasts-ends-in")
        told_before = [row[0] for row in pc.panel()]
        await until("over", lambda: jo.closed, 6 * 60)
        took = round(time.monotonic() - began)
        note = await host_note(h, pc, "67-lasts-note")
        jam_open(h, pc)
        h.both_sizes(pc, "67-lasts-end")
        panel = [row[0] for row in pc.panel()]
        h.figures["twelve hours as four minutes"] = {"host told (s after the guest)": note, "ended after, s": took, "why": (jo.over or {}).get("why"), "panel": panel[:8],
                                                    "sounding after": pc.sounding(2), "the panel before": told_before[:10]}
        # The guest is told it ended at the Jam's time (four minutes here), and the host is told.
        same((jo.over or {}).get("why"), "ended", "why the guest was told")
        assert 4 * 60 - 30 <= took <= 4 * 60 + 60 and note is not None, (took, note)
    finally:
        rig.stop_backend(h.run)
        rig.start_backend(h.run)
    return json.dumps(h.figures["twelve hours as four minutes"])


@scene
async def how_long_to_be_seen(h):
    """The plan's target, about a second from a committed change to a guest seeing it: a guest's add to another guest's
    view, a withdrawal likewise, and the host's Next to a guest's view (from the press, so the app's own time is in it)."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Copper Rooms")
    await h.sounds(pc, "Copper One")
    link = await h.starts(pc)
    jo, lee = await h.guest(link, "Jo"), await h.guest(link, "Lee")
    seen = {"add": [], "withdraw": [], "next": []}
    titles = ("Glass Harbour", "Glass Lantern", "Hour Two")
    for turn in range(15):
        title = titles[turn % 3]
        kind, found = await asked(jo, title)
        handle = next(s["handle"] for s in found if s["title"] == title)
        n = await jo.change("add", handle=handle)
        sent = time.perf_counter()
        await until("seen by Lee", lambda: any(p["title"] == title for p in lee.view["picks"]), 10)
        seen["add"].append(round(next(t for t, word, v in lee.said if word == "view" and t >= sent and any(p["title"] == title for p in v["picks"])) - sent, 3))
        same(await jo.outcome(n), "added", title)
        pick = next(p["pick"] for p in jo.view["picks"] if p["title"] == title)
        n = await jo.change("withdraw", pick=pick)
        sent = time.perf_counter()
        await until("gone for Lee", lambda: not any(p["title"] == title for p in lee.view["picks"]), 10)
        seen["withdraw"].append(round(next(t for t, word, v in lee.said if word == "view" and t >= sent and not any(p["title"] == title for p in v["picks"])) - sent, 3))
        await asyncio.sleep(12)   # (ten changes a minute for one guest, and two of them each turn)
    pc.key("Escape")
    for turn in range(12):
        was = (lee.view["now"] or {}).get("title")
        pressed = time.perf_counter()
        pc.key("ctrl+Right", "next")
        await until("another song shown", lambda: (lee.view["now"] or {}).get("title") != was, 10)
        seen["next"].append(round(next(t for t, word, v in lee.said if word == "view" and t >= pressed and (v["now"] or {}).get("title") != was) - pressed, 3))
        await asyncio.sleep(3)
        if turn % 3 == 2:   # (another album before this one's end: the one that plays would be paused by its own button)
            album, first = (("Long Hours", "Hour One"), ("Copper Rooms", "Copper One"))[turn // 3 % 2]
            await asyncio.to_thread(pc.play_album, album)
            await h.sounds(pc, first)
            await asyncio.sleep(2)
        h.figures["to be seen so far"] = seen

    def spread(values):
        values = sorted(values)
        return {"n": len(values), "median": values[len(values) // 2], "worst": values[-1], "best": values[0]}
    h.figures["to be seen, s"] = {what: spread(values) for what, values in seen.items()}
    jam_open(h, pc)
    h.ends(pc)
    return json.dumps(h.figures["to be seen, s"])


@scene
async def cleared_beside_requests(h):
    """The host presses the queue's own "Clear queue" while two requests wait, and then Ctrl+Z: what the queue holds,
    what guests see and whose the requests are, said as it is."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    link = await h.starts(pc)
    jo, lee = await h.guest(link, "Jo"), await h.guest(link, "Lee")
    same([await h.wants(jo, "Copper Two", [lee]), await h.wants(lee, "Glass Harbour", [jo])], ["added"] * 2, "asked for")
    pc.key("Escape")
    place = wait_for(lambda: pc.words("Clear queue", box=(840, 60, 1143, 460)) or pc.words("Clear", box=(840, 60, 1143, 460)), 8, 0.5)
    assert place, "no Clear in the queue"
    h.picture(pc, "70-before-clear")
    pc.click(place, "Clear queue")
    await asyncio.sleep(3)
    after_clear = (h.queue(pc), h.board(jo), h.board(lee))
    h.picture(pc, "71-cleared")
    pc.key("ctrl+z", "undo")
    await asyncio.sleep(3)
    after_undo = (h.queue(pc), h.board(jo), h.board(lee))
    h.picture(pc, "72-undone")
    took_back = None
    if jo.view["picks"]:
        mine = [p for p in jo.view["picks"] if p["by"] == jo.me]
        if mine:
            took_back = await jo.withdraw(mine[0]["pick"])
    h.figures["clear"] = {"after Clear (queue, Jo, Lee)": after_clear, "after Ctrl+Z": after_undo, "Jo takes back hers after": took_back}
    # Clear takes the requests out with the rest; Ctrl+Z puts them back, each its guest's own still.
    hours = ["Hour One", "Hour Two", "Hour Three", "Hour Four"]
    same(json.loads(json.dumps(after_clear)), [hours, ["playing", "Hour One", []], ["playing", "Hour One", []]], "after Clear")
    asked_for = ["Copper Two", "Glass Harbour"]
    same(json.loads(json.dumps(after_undo)), [hours[:1] + asked_for + hours[1:], ["playing", "Hour One", asked_for], ["playing", "Hour One", asked_for]], "after Ctrl+Z")
    same(took_back, "withdrawn", "Jo takes back hers after Ctrl+Z")
    jam_open(h, pc)
    h.ends(pc)
    return json.dumps(h.figures["clear"])


@scene
async def signed_out_mid_jam(h):
    """Settings, Account, Sign out, while a Jam is on: the guests are told, and the app signed in again has no Jam."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    h.figures["signed out, the Jam began, ms"] = time.time() * 1000
    link = await h.starts(pc)
    jo = await h.guest(link, "Jo")
    same(await h.wants(jo, "Copper Two"), "added", "asked for")
    pc.key("Escape")
    if not pc.words("Settings", box=(260, 40, 600, 130)):
        pc.click((974, 32), "Settings")
    assert wait_for(lambda: pc.words("Settings", box=(260, 40, 600, 130)), 8, 0.5), "no Settings"
    # (Settings opens on the tab it was left on. The chosen tab's chip, dark on light, is not read: on the Account
    # tab already, its "Nexus server" row is there instead.)
    if not pc.words("Nexus server", box=(260, 180, 830, 300)):
        place = wait_for(lambda: pc.words("Account", box=(260, 130, 1100, 180)), 8, 0.5)
        assert place, "no Account in Settings"
        pc.click(place, "Account")
        time.sleep(1)
    out = None
    for _ in range(12):
        out = pc.words("Sign out", box=(260, 130, 1143, 700))
        if out:
            break
        pc.cmd("xdotool", "mousemove", "700", "420", "click", "5")
        time.sleep(0.4)
    assert out, "no Sign out"
    h.picture(pc, "75-before-sign-out")
    pc.click(out, "Sign out")
    await asyncio.sleep(1)
    asked_with_jam = bool(pc.asks("ends too"))
    h.both_sizes(pc, "75-sign-out-pressed")
    assert pc.words("Sign out", box=(300, 200, 900, 600)) and not pc.words("Sign in to Nexus Music"), "no question to answer"
    assert not jo.said or all(word != "over" for _, word, _ in jo.said), "the guest was told before the answer"
    pc.key("Tab")
    # From the confirming press (the moment before the key goes) to the guest's end frame, by the guest's own clock.
    pressed = time.perf_counter()
    pc.key("Return", "Sign out (the question)")
    await until("the guest's end frame", lambda: jo.over or jo.closed, 20)
    ended = next((at for at, word, _ in jo.said if word == "over"), None)
    assert ended is not None, f"the guest's line closed with no end frame (no: {jo.last('no')})"
    took = round(ended - pressed, 2)
    why = jo.over.get("why")
    same(why, "ended", "why the guest was told")
    same((await h.front.ask("GET", link[len(h.front.origin):]))[0], 404, "its link")
    h.picture(pc, "76-signed-out")
    await asyncio.to_thread(pc.sign_in)
    assert until_true(lambda: (pc.library_copy() or (0,))[0] > 0, 90), "no library after signing in again"
    jam_open(h, pc)
    assert until_true(lambda: pc.says("Before you start"), 10), "a Jam after signing in again"
    # The question again with no Jam on (J5b): it does not speak of one. Asked, and not answered.
    pc.key("Escape")
    if not pc.words("Settings", box=(260, 40, 600, 130)):
        pc.click((974, 32), "Settings")
    # (Settings opens again on Account, whose chip is then drawn the other way round and not read.)
    place = wait_for(lambda: pc.words("Account", box=(260, 130, 1100, 180)), 4, 0.5)
    if place:
        pc.click(place, "Account")
    time.sleep(1)
    for _ in range(12):
        out = pc.words("Sign out", box=(260, 130, 1143, 700))
        if out:
            break
        pc.cmd("xdotool", "mousemove", "700", "420", "click", "5")
        time.sleep(0.4)
    pc.click(out, "Sign out")
    await asyncio.sleep(1)
    asked_without = bool(pc.asks("ends too"))
    h.both_sizes(pc, "77-sign-out-asked-with-no-jam")
    asked_at_all = bool(pc.asks("Sign out of this PC?"))
    pc.key("Escape", "not signed out")
    await asyncio.sleep(1)
    assert asked_at_all, "the question was not seen"
    assert asked_with_jam and not asked_without, f"the Jam named with one on: {asked_with_jam}; with none: {asked_without}"
    h.figures["signed out"] = {"confirming press to the guest's end frame, s": took, "why": why, "the question names the Jam while one is on": asked_with_jam,
                               "and with none on": asked_without}
    return f"the guest's end frame {took} s after the confirming press ({why}); the link 404; signed in again, no Jam"


@scene
async def the_panel_by_keys(h):
    """The panel by the keyboard alone: Tab after Tab from its opening, before a Jam and with one on, at both sizes;
    Enter on what has the keys, and Escape. Pictures at each step, to be judged by eye (where the keys are is not read)."""
    pc = h.pc
    said, left_open = {}, {}
    for size in ((1143, 746), (820, 560)):
        # (At 820x560 the side bar scrolls and "Jam" is below its fold: open the panel first, then shrink.)
        pc.resize(1143, 746)
        jam_open(h, pc)
        pc.resize(*size)
        time.sleep(0.8)
        for step in range(1, 7):
            pc.key("Tab")
            time.sleep(0.4)
            h.picture(pc, f"80-before-tab-{step}")
        assert start_page(pc), f"the panel is not read at {size[0]}, so its closing could not be either"
        pc.key("Escape")
        time.sleep(0.6)
        left_open[size[0]] = still_open(pc)
        said[f"{size[0]}: Escape closes it"] = not left_open[size[0]]
    h.figures["by keys"] = said
    assert all(said.values()), f"Escape left the Jam panel open, still read by width: {left_open}"
    pc.resize(1143, 746)
    await asyncio.to_thread(pc.play_album, "Long Hours")
    link = await h.starts(pc)
    jo = await h.guest(link, "Jo")
    same(await h.wants(jo, "Copper Two"), "added", "asked for")
    pc.press("Requests")
    for step in range(1, 9):
        pc.key("Tab")
        time.sleep(0.4)
        h.picture(pc, f"81-on-tab-{step}")
    jam_open(h, pc)
    h.ends(pc)
    return json.dumps(said) + "; the pictures 80-* and 81-* show where the keys went"


@scene
async def a_server_restarted_mid_jam(h):
    """The server restarted while a Jam is on (an update), then restarted without NEXUS_JAMS: what the real page
    and the host are told, each second for 40 s, and what the page says when loaded again."""
    if not h.chromium:
        return "NOT RUN: no --chromium"
    pc, rows = h.pc, {}
    await asyncio.to_thread(pc.play_album, "Long Hours")
    try:
        for jams in (True, False):
            label = "on" if jams else "off"
            link = await h.starts(pc)
            # (With Jams off the old link is a path there is not: the browser's complaint of that 400 is the finding.)
            async with phones(h, link, ("Ottoline",), allowed=("status of 400",)) as (one,):
                await one.find("copper")
                await one.press("Add Copper Two")
                await asyncio.sleep(4)
                added = (await one.page.locator("#said").text_content() or "").strip()
                await one.look(f"89-asked-jams-{label}")
                h.run.jams = jams
                began = time.time()
                rig.stop_backend(h.run)
                rig.start_backend(h.run)
                seen, last, told = [], None, None
                while time.time() - began < 40:
                    await asyncio.sleep(1)
                    said = (await one.page.locator("#said").text_content() or "").strip()
                    playing = (await one.page.locator("#playing").text_content() or "").strip()[:40]
                    if (said, playing) != last:
                        seen.append((round(time.time() - began), said, playing))
                        last = (said, playing)
                        await one.look(f"90-restart-jams-{label}-at-{round(time.time() - began)}s")
                    if told is None and noted(pc):
                        told = round(time.time() - began)
                        h.picture(pc, f"91-host-told-jams-{label}")
                try:
                    await one.page.reload()
                    await asyncio.sleep(3)
                    again = (await one.page.locator("body").text_content() or "").strip()[:160]
                    await one.look(f"92-reloaded-jams-{label}")
                except Exception as error:  # noqa: BLE001 - what the browser itself makes of the answer is the finding
                    again = f"the browser's own error page ({str(error).splitlines()[0][:120]})"
                    await one.page.screenshot(path=f"{h.shots}/92-reloaded-jams-{label}-browser-error.png")
            rows[f"restart, Jams {label}"] = {"asked for Copper Two, the page said": added, "page (s, said, playing)": seen, "host told at s": told, "reloaded, the page says": again}
            if jams:
                # Restarted with Jams on: the Jam is over for the page, and its link is nobody's.
                assert any(said == "The Jam has ended, or its link was replaced." for _, said, _ in seen), seen
                assert again.startswith("This link no longer works"), again
                assert told is not None, "the host was not told"
            if pc.says("Copy link"):
                h.ends(pc)
            await asyncio.sleep(15)
    finally:
        if not h.run.jams:
            h.run.jams = True
            rig.stop_backend(h.run)
            rig.start_backend(h.run)
            await asyncio.sleep(15)
    h.figures["restarted"] = rows
    return json.dumps(rows)


@scene
async def past_jams_say_how_each_ended(h):
    """J5b, last of all: Past Jams at both sizes, with the Jams the scenes before left there: ended by the host, a
    quarter hour of silence, twelve hours (as four minutes), the host's line lost, signed out, and a server restarted
    mid-Jam. Each row is matched to its own Jam in the history by when it began, and says how that one ended:
    nothing but its length for a whole one (End, sign-out), its reason for the server's own ends, and "Incomplete"
    only where the history may truly lack its end."""
    pc = h.pc
    kept = jams_kept(h.run)
    wanted = [first_words(ended, complete) for _, ended, complete in kept]
    # Every kind of end the scenes before made is there to be read. (An end the app delivers is stored as `ended`,
    # whatever ended it: End and sign-out are both whole `ended` Jams; sign-out's is known by when it began.)
    for word, complete in (("ended", 1), ("quiet", 0), ("twelve_hours", 0), ("host_lost", 0)):
        assert any(ended == word and done == complete for _, ended, done in kept), f"no {word} Jam in the history: {kept}"
    assert "Incomplete" in wanted, f"no Jam that may lack its end: {kept}"
    signed_out = h.figures.get("signed out, the Jam began, ms")
    assert signed_out, "the sign-out scene did not run before this one"
    signed_out = min((jam for jam in kept if jam[0] >= signed_out - 5_000), key=lambda jam: jam[0])
    same(signed_out[1:], ("ended", 1), "the signed-out Jam, as stored")
    assert sum(1 for _, ended, done in kept if (ended, done) == ("ended", 1)) >= 2, f"End and sign-out, both whole: {kept}"
    jam_open(h, pc)
    pc.press("Past Jams")
    assert until_true(lambda: pc.says("person"), 10), str([row[0] for row in pc.panel()])   # ("1 request" or "2 requests")
    rows, matched = {}, {}
    for size in ((820, 560), (1143, 746)):
        pc.resize(*size)
        await asyncio.sleep(1)
        left, top, width, height = pc.panel_at()
        # (On the list's scroll bar, not on a row: the row under the mouse is lit, and its words are read worse.)
        pc.cmd("xdotool", "mousemove", str(left + width - 20), str(top + height // 2))
        pairs, last = set(), None
        # Down the list a little at a time, the newest first, to its end.
        for step in range(60):
            now = pc.panel()
            pairs |= past_rows(now)
            if step in (0, 8, 16):
                h.picture(pc, f"95-past-jams-{size[0]}-{step}")
            texts = [row[0] for row in now]
            if texts == last:
                # At the end of what is loaded: twenty to a page (JAMS_PAGE), and "Show more" for the rest, which a
                # person presses (16 Dec: a full pass leaves about thirty).
                if not pc.says("Show more"):
                    break
                pc.press("Show more")
                assert until_true(lambda: not pc.says("Reading"), 10), "more Jams not read in 10 s"
                pc.cmd("xdotool", "mousemove", str(left + width - 20), str(top + height // 2))
            last = texts
            pc.cmd("xdotool", "click", "--repeat", "2", "5")
            await asyncio.sleep(0.6)
        # Each Jam kept, found by when it began, says its own end. (Jams begun in one minute are compared together.)
        whens = when_words(kept, pairs)
        by_minute = {}
        for (started, ended, complete), when in zip(kept, whens):
            by_minute.setdefault(when, set()).add(first_words(ended, complete))
        seen = {}
        for when, about in pairs:
            if said_first(about) is not None:
                seen.setdefault(when, set()).add(said_first(about))
        missing = {when: words for when, words in by_minute.items() if seen.get(when) != words}
        rows[f"{size[0]}x{size[1]}"] = sorted(pairs)[:80]
        matched[f"{size[0]}x{size[1]}"] = {when: sorted(words) for when, words in by_minute.items() if when not in missing}
        assert not missing, f"{size}: each Jam's end, by when it began: wanted {missing}, read {[(w, sorted(seen.get(w, ())), sorted(about for when, about in pairs if when == w)) for w in missing]}"
        pc.cmd("xdotool", "click", "--repeat", "60", "4")
        await asyncio.sleep(0.6)
    pc.key("Escape")
    # Read on the account's other PC, which hosted none of them: the Jam whose host the server lost is not blamed
    # on "this PC", in the row and in its own view.
    other = h.pc2
    jam_open(h, other)
    other.press("Past Jams")
    assert until_true(lambda: other.says("person"), 10), str([row[0] for row in other.panel()])
    place = None
    for _ in range(40):
        rows_there = " ".join(row[0] for row in other.panel())
        assert "this PC lost" not in rows_there, rows_there
        place = other.find("Ended when the server lost")
        if place:
            break
        other.cmd("xdotool", "click", "--repeat", "2", "5")
        await asyncio.sleep(0.6)
    assert place, "no Jam on the other PC says the server lost contact"
    h.picture(other, "96-past-jams-other-pc-row")
    other.click(place, "the Jam whose host was lost")
    assert until_true(lambda: other.says("Ended when the server lost contact"), 10), str([row[0] for row in other.panel()])
    detail = " ".join(row[0] for row in other.panel())
    assert "this PC" not in detail, detail
    h.picture(other, "96-past-jams-other-pc-detail")
    other.key("Escape")
    other.key("Escape")
    h.figures["past jams, how each ended"] = {"matched": matched, "rows": rows, "the other PC's detail": detail[:300]}
    return json.dumps({"matched": matched, "the other PC": "row and detail: the server lost contact with the host"})


# ---- J6: guests steer -----------------------------------------------------------------------------

def coming(guest):
    return [entry["title"] for entry in guest.view["queue"]]


def entry_of(guest, title, nth=0):
    return [entry["entry"] for entry in guest.view["queue"] if entry["title"] == title][nth]


def on_song(guest):
    return (guest.view["now"] or {}).get("song")


async def steered(guest, action, **what):
    """A guest's steer, on the view it was last sent: what it was answered."""
    for _ in range(4):
        n = await guest.change("steer", revision=guest.view["revision"], do={action: what})
        said = await answer(guest, n)
        print(f"  steer {action} {what} at revision {guest.view['revision']}: {said}", flush=True)
        if said != "result: too_fast":
            return said
        # (The server's limits: play, pause, skip, back, jump and seek 12 a minute, 3 at once.
        # A person told "too fast" waits a little.)
        await asyncio.sleep(6)
    return said


async def adds(guest, title, next=False):
    """A guest's add, to play next or not, paced as `steered` is: what it was answered."""
    found = await guest.search(title)
    handle = [song["handle"] for song in found if song["title"] == title][0]
    for _ in range(4):
        said = await answer(guest, await guest.change("add", handle=handle, next=next))
        print(f"  add {title} next={next}: {said}", flush=True)
        if said != "result: too_fast":
            return said
        await asyncio.sleep(7)
    return said


async def plays(h, guest, title):
    await until(f"{title} shown playing", lambda: (guest.view["now"] or {}).get("title") == title, 10)


def steer_switch(pc):
    """The switch at the end of the People tab's "Guests can steer" row: where it is (level with
    its words, the row's only line)."""
    place = wait_for(lambda: pc.find("Guests can steer"), 8, 0.5)
    assert place, f"no Guests can steer in the panel: {[row[0] for row in pc.panel()]}"
    left, _, width, _ = pc.panel_at()
    return left + width - 40, place[1] + 2


@scene
async def guests_steer_the_pc(h):
    """J6: a guest steers this PC's player and queue, each of the eleven and a song to play next, and the PC does each as
    the person's own press would; the host switches it off in the People tab (the guest is refused, adding goes on) and
    on again in Settings; the Start notice says what guests can do, with the same switch."""
    pc = h.pc
    told = {}
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    link = await h.starts(pc)
    h.home(pc)   # (the album played and the Jam started at 1143x746, as the kit finds them; the steering at the scene's size)
    jo = await h.guest(link, "Jo")
    await until("the queue shown", lambda: coming(jo) == ["Hour Two", "Hour Three", "Hour Four"], 10)
    same(jo.view["steer"], True, "steering on, as it is unless switched off")

    # The player.
    told["pause"] = await steered(jo, "pause", song=on_song(jo))
    await asyncio.sleep(2)
    told["sounds after pause"] = pc.sounding(1.5)
    h.picture(pc, "80-paused-by-a-guest")
    told["play"] = await steered(jo, "play", song=on_song(jo))
    await h.sounds(pc, "Hour One")
    told["seek"] = await steered(jo, "seek", song=on_song(jo), to_ms=300_000)
    await asyncio.sleep(3)
    told["times after seek"] = player_times(pc)
    await asyncio.sleep(12)   # (room for two at once within the server's limit: Back must come at Hour Two's start)
    told["skip"] = await steered(jo, "skip", song=on_song(jo))
    await plays(h, jo, "Hour Two")
    # As the PC's own Back: at a song's start it goes to the one before; a few seconds in, it
    # begins the song again.
    told["back"] = await steered(jo, "back", song=on_song(jo))
    await h.sounds(pc, "Hour One")
    await plays(h, jo, "Hour One")
    await asyncio.sleep(6)
    told["times before a late back"] = player_times(pc)
    told["late back"] = await steered(jo, "back", song=on_song(jo))
    await asyncio.sleep(1)
    told["times after a late back"] = player_times(pc)
    await h.sounds(pc, "Hour One")

    # The queue, by the entries' handles.
    await until("the queue shown", lambda: coming(jo) == ["Hour Two", "Hour Three", "Hour Four"], 10)
    told["remove"] = await steered(jo, "remove", entry=entry_of(jo, "Hour Three"))
    await h.queued(pc, ["Hour One", "Hour Two", "Hour Four"], "after remove")
    await until("shown", lambda: coming(jo) == ["Hour Two", "Hour Four"], 10)
    told["move"] = await steered(jo, "move", entry=entry_of(jo, "Hour Four"), after=None)
    await h.queued(pc, ["Hour One", "Hour Four", "Hour Two"], "after move to play next")
    h.picture(pc, "81-moved-by-a-guest")
    await until("shown", lambda: coming(jo) == ["Hour Four", "Hour Two"], 10)
    told["jump"] = await steered(jo, "jump", entry=entry_of(jo, "Hour Two"))
    await h.sounds(pc, "Hour Two")
    await h.queued(pc, ["Hour Two", "Hour Four"], "after jump: what was queued by hand stays next")

    # A song to play next, then shuffle, repeat and clear.
    await plays(h, jo, "Hour Two")
    told["add next"] = await adds(jo, "Copper Two", next=True)
    await h.queued(pc, ["Hour Two", "Copper Two", "Hour Four"], "a song to play next goes first")
    told["shuffle"] = await steered(jo, "shuffle", on=True)
    told["repeat"] = await steered(jo, "repeat", mode="all")
    await asyncio.sleep(2)
    told["settings after shuffle, repeat"] = (pc.settings().get("shuffle"), pc.settings().get("repeat"))
    await until("shown", lambda: jo.view["shuffle"] and jo.view["repeat"] == "all", 10)
    h.picture(pc, "82-shuffle-repeat-by-a-guest")
    told["shuffle off"] = await steered(jo, "shuffle", on=False)
    told["repeat off"] = await steered(jo, "repeat", mode="off")
    await until("shown", lambda: not jo.view["shuffle"] and jo.view["repeat"] == "off", 10)
    told["clear"] = await steered(jo, "clear")
    await h.queued(pc, ["Hour Two"], "after clear")
    h.picture(pc, "83-cleared-by-a-guest")
    await h.sounds(pc, "Hour Two")

    # Switched off in the People tab: refused, and adding goes on.
    pc.press("People")
    steer_switch(pc)
    h.both_sizes(pc, "84-people-steer-on")
    h.home(pc)
    pc.click(steer_switch(pc), "the Guests can steer switch")
    await until("steering off shown", lambda: jo.view["steer"] is False, 10)
    told["file after off"] = bool(pc.settings().get("jam_steer_off"))
    h.both_sizes(pc, "85-people-steer-off")
    h.home(pc)
    told["pause while off"] = await steered(jo, "pause", song=on_song(jo))
    told["sounds after refused pause"] = pc.sounding(1.5)
    told["add while off"] = await adds(jo, "Glass Harbour")
    told["add next while off"] = await adds(jo, "Copper Three", next=True)

    # On again, in Settings > Account. (Pressed at 1143x746: the kit finds Settings there; its row is pictured at both.)
    pc.resize(1143, 746)
    steer_setting(h, pc, True)
    h.home(pc)
    await until("steering on shown", lambda: jo.view["steer"] is True, 10)
    told["file after on"] = pc.settings().get("jam_steer_off")
    told["pause after on"] = await steered(jo, "pause", song=on_song(jo))
    await asyncio.sleep(2)
    told["sounds after pause again"] = pc.sounding(1.5)
    told["play after on"] = await steered(jo, "play", song=on_song(jo))
    jam_open(h, pc)
    h.ends(pc)
    # The Start notice, with the same switch.
    h.both_sizes(pc, "86-start-notice")
    h.home(pc)
    h.figures["steer"] = told
    same((told["pause"], told["sounds after pause"], told["sounds after pause again"]), ("result: done", False, False), "pause")
    same((told["play"], told["seek"], told["skip"], told["back"], told["late back"]), ("result: done", "result: done", "result: skipped", "result: done", "result: done"), "transport")
    # (The bar is read with the song's length, 10:00, among its times, and not always last: the smallest is the place.)
    place = lambda times: min(map(seconds_of, times))
    same(place(told["times after seek"]) >= 300, True, f"sought to 5:00: {told['times after seek']}")
    same(place(told["times after a late back"]) < place(told["times before a late back"]), True, "a late back begins the song again")
    same((told["remove"], told["move"], told["jump"], told["add next"]), ("result: removed", "result: moved", "result: done", "result: added"), "queue")
    same((told["shuffle"], told["repeat"], told["clear"]), ("result: done", "result: done", "result: cleared"), "settings and clear")
    same(told["settings after shuffle, repeat"], (True, 1), "the PC's own shuffle and repeat")
    same((told["pause while off"], told["sounds after refused pause"], told["add while off"], told["add next while off"]),
         ("result: not_allowed", True, "result: added", "result: not_allowed"), "switched off")
    same((told["file after off"], told["file after on"], told["pause after on"]), (True, None, "result: done"), "on again")
    return json.dumps(told)


def steer_setting(h, pc, on):
    """Settings > Account's "Guests can steer", found and pressed if it is not so already."""
    found = account_row(h, pc, "Guests can steer", (260, 130, 840, 700))
    pc.cmd("xdotool", "mousemove", "700", "420", "click", "5")   # (its sentence too)
    time.sleep(0.6)

    def is_on():
        return not pc.settings().get("jam_steer_off")
    h.picture(pc, f"87-setting-steer-{'on' if is_on() else 'off'}")
    if is_on() is not on:
        # (Its switch is at the end of the row, beside its two lines; the queue or the Jam panel
        # beside it makes the row shorter.)
        beside = pc.words("Queue", box=(842, 70, 930, 115)) or pc.words("Jam", box=(842, 70, 930, 115))
        pc.click((790 if beside else 1095, found()[1] + 19), "Guests can steer")
        assert until_true(lambda: is_on() is on, 10), "it did not switch"
        time.sleep(0.5)
        h.picture(pc, f"87-setting-steer-{'on' if on else 'off'}")
        # At the smaller size the Jam panel lies over Settings: put away, and the row found again.
        pc.resize(820, 560)
        if pc.words("End", box=(540, 60, 820, 120)):
            pc.click((788, 90), "close the Jam panel")
            time.sleep(0.6)
        for _ in range(8):
            if pc.words("Guests can steer", box=(240, 60, 820, 470)):
                break
            pc.cmd("xdotool", "mousemove", "400", "300", "click", "5")
            time.sleep(0.4)
        h.picture(pc, f"87-setting-steer-{'on' if on else 'off'}")
        pc.resize(1143, 746)


@scene
async def the_menu_follows_its_song(h):
    """J6 (the lead's 09:36 input): the host opens a queue song's menu, a guest moves that song to play next while it is
    open, and "Remove from queue" takes that song from where it is now, not the one now in its old place. Then the
    keyboard: a row clicked, a guest takes another, and Delete takes the row's song."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Copper Rooms")
    await h.sounds(pc, "Copper One")
    link = await h.starts(pc)
    h.home(pc)   # (the album played and the Jam started at 1143x746, as the kit finds them; the rest at the scene's size)
    jo = await h.guest(link, "Jo")
    await until("the queue shown", lambda: coming(jo) == ["Copper Two", "Copper Three", "Copper Four", "Copper Five"], 10)
    pc.key("Escape")   # (the queue in the Jam panel's place)
    left, top, width, height = pc.panel_at()
    queue_box = (left, 60, left + width, top + height)
    row = wait_for(lambda: pc.words("Copper Four", box=queue_box), 8, 0.5)
    if not row and pc.size == (820, 560):
        # (At 820x560 the Jam panel lies over the page and Escape leaves it: put away with its X,
        # and the queue opened from the player bar, as a person there would.)
        if pc.words("End", box=(540, 60, 820, 120)):
            pc.click((788, 90), "close the Jam panel")
            time.sleep(0.6)
        pc.click((666, 526), "the queue")
        row = wait_for(lambda: pc.words("Copper Four", box=queue_box), 8, 0.5)
    if not row:
        h.picture(pc, "88-no-copper-four-in-the-queue")
    assert row, "no Copper Four in the queue"
    pc.cmd("xdotool", "mousemove", *row, "click", "3")
    item = wait_for(lambda: pc.words("Remove from queue"), 6, 0.5)
    assert item, "no Remove from queue in its menu"
    h.picture(pc, "88-menu-open-on-copper-four")
    moved = await steered(jo, "move", entry=entry_of(jo, "Copper Four"), after=None)
    await h.queued(pc, ["Copper One", "Copper Four", "Copper Two", "Copper Three", "Copper Five"], "moved under the open menu")
    h.picture(pc, "89-moved-under-the-menu")
    pc.click(item, "Remove from queue")
    await h.queued(pc, ["Copper One", "Copper Two", "Copper Three", "Copper Five"], "the menu's own song taken")
    h.picture(pc, "90-the-menus-song-taken")

    # The keyboard, by entry: Copper Three clicked; a guest takes Copper Two; Delete takes Copper Three.
    await until("shown", lambda: coming(jo) == ["Copper Two", "Copper Three", "Copper Five"], 10)
    row = wait_for(lambda: pc.words("Copper Three", box=queue_box), 8, 0.5)
    pc.click(row, "Copper Three")
    removed = await steered(jo, "remove", entry=entry_of(jo, "Copper Two"))
    await h.queued(pc, ["Copper One", "Copper Three", "Copper Five"], "a guest took Copper Two")
    pc.key("Delete")
    await h.queued(pc, ["Copper One", "Copper Five"], "Delete took the row's song")
    h.picture(pc, "91-deleted-by-key")
    jam_open(h, pc)
    h.ends(pc)
    same((moved, removed), ("result: moved", "result: removed"), "the guest's")
    return "the menu followed its song to play next; Delete took the clicked song after a guest took the one above it"


def shown_titles(guest):
    """What a guest is shown to come, in the stretch shown and after it."""
    return [entry["title"] for entry in guest.view["queue"]] + [entry["title"] for entry in guest.view.get("later") or []]


def line_times(h, since, op_word="apply"):
    """For each change sent to the PC since `since`: how long the PC took to answer it on its line, ms."""
    sent = {what["op"]: when for when, word, what in h.jam_words("down", since) if word == op_word}
    answered = {what["op"]: (when, word, what.get("why")) for when, word, what in h.jam_words("up", since) if word in ("applied", "refused")}
    return {op: (round((answered[op][0] - when) * 1000), answered[op][1], answered[op][2]) for op, when in sent.items() if op in answered}


@scene
async def steering_while_nothing_plays(h):
    """J6 slice 1's fixes as a person meets them: with the host's own album paused part way, never heard in the Jam, a
    guest's Shuffle and Repeat are refused and change nothing, and a Clear takes the request shown and none of the
    album; a guest's Play begins the next request (how long the PC takes is read from its line), and the album's song
    comes back from where it was paused (H1). Then, switched off, every control is refused, and adding and taking back
    go on."""
    pc = h.pc
    told = {}
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    await asyncio.sleep(25)
    pc.key("space", "pause")
    assert until_true(lambda: not pc.sounding(1), 8), "not paused"
    await asyncio.sleep(2)
    told["paused at"], told["album"] = player_times(pc), h.queue(pc)
    settings_before = (pc.settings().get("shuffle"), pc.settings().get("repeat"))
    link = await h.starts(pc)
    jo, sam = await h.guest(link, "Jo"), await h.guest(link, "Sam")
    same(h.board(jo), ("waiting", None, []), "at first")
    same(await h.wants(jo, "Copper Two"), "added", "asked for")
    await until("shown to Sam", lambda: shown_titles(sam) == ["Copper Two"], 10)
    h.home(pc)
    h.picture(pc, "92-a-request-beside-the-paused-album")

    # Shuffle and repeat are the host's own while nothing plays; a Clear takes what was shown.
    told["shuffle"] = await steered(sam, "shuffle", on=True)
    told["repeat"] = await steered(sam, "repeat", mode="all")
    await asyncio.sleep(2)
    told["settings after"] = (pc.settings().get("shuffle"), pc.settings().get("repeat"))
    told["clear"] = await steered(sam, "clear")
    await until("cleared", lambda: shown_titles(jo) == [], 10)
    await asyncio.sleep(1)
    told["album after clear"] = h.queue(pc)
    told["sounds after clear"] = pc.sounding(1.5)
    h.both_sizes(pc, "93-cleared-while-nothing-plays")
    h.home(pc)

    # Nothing of a song before it has been heard: the paused album, steered around, never reached a guest.
    album_words = ("Hour One", "Hour Two", "Hour Three", "Hour Four", "Long Hours")
    told["album told to the guests"] = [word for word in album_words if word in json.dumps([jo.said, jo.view, sam.said, sam.view])]
    same(told["album told to the guests"], [], "told of the paused album before it was heard")

    # A guest's Play begins the next request: how long the PC takes to begin it, from its line.
    same(await h.wants(jo, "Copper Three"), "added", "asked for again")
    since, began = time.time(), time.monotonic()
    told["play"] = await steered(sam, "play", song=None)
    told["play answered at the guest in, s"] = round(time.monotonic() - began - 0.3, 2)   # (less the guest's own 0.3 s pause)
    await h.sounds(pc, "Copper Three")
    told["play at the PC: ms, answer"] = list(line_times(h, since).values())
    await h.queued(pc, ["Copper Three", *told["album"]], "the request before the album")
    await plays(h, jo, "Copper Three")
    # The album's song comes back where it was paused (H1).
    pc.key("Escape")
    pc.key("ctrl+Right", "next")
    await h.sounds(pc, "Hour One")
    await asyncio.sleep(3)
    told["the paused song again at"] = player_times(pc)
    h.picture(pc, "94-the-paused-song-carries-on")

    # Switched off in the People tab: every control is refused; adding and taking back go on.
    await plays(h, jo, "Hour One")
    jam_open(h, pc)
    pc.press("People")
    pc.click(steer_switch(pc), "the Guests can steer switch")
    await until("steering off shown", lambda: jo.view["steer"] is False, 10)
    h.both_sizes(pc, "95-steering-off")
    h.home(pc)
    song, ahead = on_song(jo), entry_of(jo, "Hour Two")
    off = {}
    for action, what in (("pause", {"song": song}), ("play", {"song": song}), ("skip", {"song": song}), ("back", {"song": song}),
                         ("seek", {"song": song, "to_ms": 60_000}), ("remove", {"entry": ahead}), ("move", {"entry": ahead, "after": None}),
                         ("jump", {"entry": ahead}), ("clear", {}), ("shuffle", {"on": True}), ("repeat", {"mode": "one"})):
        off[action] = await steered(jo, action, **what)
    told["while off"] = off
    told["sounds while off"] = pc.sounding(1.5)
    told["queue while off"] = h.queue(pc)
    told["add while off"] = await h.wants(sam, "Glass Harbour")
    pick = next(p["pick"] for p in sam.view["picks"] if p["title"] == "Glass Harbour")
    await asyncio.sleep(7)   # (two changes at once, and then one every six seconds)
    told["take back while off"] = await sam.withdraw(pick)
    pc.click(steer_switch(pc), "the Guests can steer switch")
    await until("steering on shown", lambda: jo.view["steer"] is True, 10)
    jam_open(h, pc)
    h.ends(pc)
    h.figures["while nothing plays"] = told

    same((told["shuffle"], told["repeat"], told["settings after"]), ("result: changed", "result: changed", settings_before), "shuffle and repeat while nothing plays")
    same((told["clear"], told["album after clear"], told["sounds after clear"]), ("result: cleared", told["album"], False), "a clear while nothing plays")
    same(told["play"], "result: done", "a guest's play")
    same(min(map(seconds_of, told["the paused song again at"])) >= min(map(seconds_of, told["paused at"])), True,
         f"from where it was paused: {told['paused at']} then {told['the paused song again at']}")
    same(off, {action: "result: not_allowed" for action in off}, "switched off")
    same((told["sounds while off"], told["queue while off"][:2], told["add while off"], told["take back while off"]),
         (True, ["Hour One", "Hour Two"], "added", "withdrawn"), "nothing done while off; adding goes on")
    return json.dumps(told)


@scene
async def steers_kept_by_name(h):
    """What guests did at the PC is kept under their names: Past Jams says who paused, skipped, moved, took out and
    shuffled, at both sizes; with "Keep a history of my Jams" off, none of it is kept."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Copper Rooms")
    await h.sounds(pc, "Copper One")
    link = await h.starts(pc)
    jo, sam = await h.guest(link, "Jo"), await h.guest(link, "Sam")
    await until("the queue shown", lambda: coming(jo) == ["Copper Two", "Copper Three", "Copper Four", "Copper Five"], 10)
    done = {}
    done["pause"] = await steered(jo, "pause", song=on_song(jo))
    done["play"] = await steered(jo, "play", song=on_song(jo))
    done["move"] = await steered(sam, "move", entry=entry_of(sam, "Copper Four"), after=None)
    await until("moved", lambda: coming(jo)[:1] == ["Copper Four"], 10)
    done["remove"] = await steered(jo, "remove", entry=entry_of(jo, "Copper Three"))
    done["shuffle"] = await steered(sam, "shuffle", on=True)
    done["shuffle off"] = await steered(sam, "shuffle", on=False)
    done["skip"] = await steered(sam, "skip", song=on_song(sam))
    await asyncio.sleep(2)
    jam_open(h, pc)
    h.ends(pc)
    await asyncio.sleep(1)
    events = events_kept(h.run)
    words = [(what, actor) for what, actor, *_ in events if actor is not None]

    h.opens(pc)
    pc.press("Past Jams")
    assert until_true(lambda: pc.says("requests"), 10), str([row[0] for row in pc.panel()])
    place = pc.panel_at()
    pc.click((place[0] + 120, place[1] + 78), "the newest")
    assert until_true(lambda: pc.says("What was done"), 15), str([row[0] for row in pc.panel()])
    lines = set()
    for size in ((1143, 746), (820, 560)):
        pc.resize(*size)
        for page in range(8):
            lines |= {row[0] for row in pc.panel()}
            h.picture(pc, f"96-past-jam-by-name-{page}")
            left, top, width, height = pc.panel_at()
            pc.cmd("xdotool", "mousemove", str(left + width // 2), str(top + height // 2), *(["click", "5"] * 4))
            time.sleep(0.6)
        if size[0] == 1143:
            # (From its top again for the smaller size: opened again from the list.)
            pc.key("Escape", "back to the list")
            pc.click((place[0] + 120, place[1] + 78), "the newest")
            assert until_true(lambda: pc.says("What was done"), 15)
    pc.resize(1143, 746)
    said = " | ".join(sorted(lines))
    named = {wanted: wanted.casefold().replace(" ", "") in said.casefold().replace(" ", "")
             for wanted in ("Jo paused", "Jo played", "Sam moved", "Jo took", "Sam turned shuffle on", "Sam turned shuffle off", "Sam skipped")}
    pc.key("Escape", "back to the list")
    pc.key("Escape", "back to the panel")
    pc.key("Escape", "closed")
    h.figures["kept by name"] = {"done": done, "kept words with an actor": words, "read in Past Jams": named}
    same(set(done.values()) <= {"result: done", "result: moved", "result: removed", "result: skipped"}, True, f"steered: {done}")
    same(sorted({what for what, _ in words}), sorted({"paused", "resumed", "moved", "removed", "shuffle", "skipped"}), "kept with an actor")
    same(named, {wanted: True for wanted in named}, f"named in Past Jams: {said}")
    return json.dumps(named)


@scene
async def steers_not_kept_with_history_off(h):
    """With "Keep a history of my Jams" off, a guest's steering at the PC writes nothing."""
    pc = h.pc
    after = kept(h.run)
    await asyncio.to_thread(keeps, h, pc, False)
    pc.key("Escape")
    await asyncio.to_thread(pc.play_album, "Copper Rooms")
    await h.sounds(pc, "Copper One")
    link = await h.starts(pc)
    jo = await h.guest(link, "Jo")
    await until("the queue shown", lambda: coming(jo)[:1] == ["Copper Two"], 10)
    off = {}
    off["pause"] = await steered(jo, "pause", song=on_song(jo))
    off["play"] = await steered(jo, "play", song=on_song(jo))
    off["remove"] = await steered(jo, "remove", entry=entry_of(jo, "Copper Three"))
    off["shuffle"] = await steered(jo, "shuffle", on=True)
    off["shuffle off"] = await steered(jo, "shuffle", on=False)
    off["skip"] = await steered(jo, "skip", song=on_song(jo))
    jam_open(h, pc)
    h.ends(pc)
    await asyncio.sleep(1)
    unkept = kept(h.run)
    pc.key("Escape")
    await asyncio.to_thread(keeps, h, pc, True)
    h.figures["history off"] = {"steered": off, "rows before, after": [after, unkept]}
    same(set(off.values()) <= {"result: done", "result: removed", "result: skipped"}, True, f"steered with history off: {off}")
    same(unkept, after, "nothing kept with history off")
    return json.dumps({"off": off, "rows": unkept})



LATE_ALBUM = ("Tin Orchard", "Late Arrivals", 2026, [("Late Lantern", 240, 1250), ("Late Meadow", 240, 1410), ("Late Harbour", 240, 1590)])


@contextlib.contextmanager
def an_album_the_copies_lack(h):
    """On the music server, and in neither PC's own copy of its library, which is not fetched again meanwhile."""
    run, had = h.run, library.ALBUMS[:]
    hold, folder = run.controls / "hold-search3-pc", run.library / "music" / LATE_ALBUM[0]
    try:
        library.ALBUMS[:] = [LATE_ALBUM]
        made = library.make(run.root / "library-late")
        library.ALBUMS[:] = [*had, LATE_ALBUM]
        hold.touch()
        shutil.copytree(made / LATE_ALBUM[0], folder, dirs_exist_ok=True)
        rig.subsonic(run, "startScan")
        assert until_true(lambda: rig.scanned(run), 60, 1), "the album was not scanned"
        yield
    finally:
        library.ALBUMS[:] = had
        shutil.rmtree(folder, ignore_errors=True)
        rig.subsonic(run, "startScan")
        until_true(lambda: rig.scanned(run), 60, 1)
        hold.unlink(missing_ok=True)


def play_here_offered(copy):
    """Where "Play on this computer" is, on the strip under the bar, or None. (Its pill is too small for the reading of
    the whole window: the strip alone is read, enlarged, as in the linking set's `offer_point`.)"""
    copy.pin()
    image = copy.cmd("sh", "-c", "import -window root -crop 560x34+590+748 +repage png:- | convert png:- -resize 300% -colorspace Gray -negate png:-", check=False).stdout
    said = subprocess.run(["tesseract", "stdin", "stdout", "--psm", "7"], input=image, capture_output=True).stdout.decode(errors="replace").casefold()
    return (1063, 765 - copy.dy) if "this computer" in said or "play on" in said else None


@scene
async def play_here_when_the_other_is_gone(h):
    """A song pressed for the other PC, which does not answer, and "Play on this computer": this PC's copy of the library
    lacks the song. Nobody has it, or the server says nothing for its three seconds: that it couldn't, and nothing
    plays. Had, it plays, and its list with it. (The other PC stands still, as one that went to sleep.)"""
    pc, pc2 = h.pc, h.pc2
    tapped, took = "Late Meadow", {}
    with an_album_the_copies_lack(h):
        had = pc2.library_copy()[0]
        ident = rig.song_ids(h.run)[tapped]
        await asyncio.to_thread(pc.play_album, "Long Hours")
        await h.sounds(pc, "Hour One")
        pc2.key("Escape")
        home = pc2.words("Home", box=(0, 120, 260, 220))
        assert home, "no Home in the side bar"
        pc2.click(home, "Home")
        pc2.key("F5", "Home, again")
        card = pc2.find_on_page("Late Arrivals", 20)
        assert card, "the new album is not on Home"
        pc2.click(card, "Late Arrivals")
        assert pc2.find_on_page(tapped, 15, box=(280, 330, 830, 690)), "its page did not open"
        for what, control in (("nobody has it", f"refuse-{ident}"), ("a slow server", "hold-getSong-pc"), ("had", None)):
            fault = control and h.run.controls / control
            if fault:
                fault.touch()
            subprocess.run(["docker", "pause", pc.name], check=True, capture_output=True)
            try:
                await asyncio.to_thread(pc2.play_row, tapped)
                offer = await asyncio.to_thread(wait_for, lambda: play_here_offered(pc2), 25)
                h.picture(pc2, "f3-offer-" + what.replace(" ", "-"))
                assert offer, f"no offer to play here: {what}"
                pc2.click(offer, "Play on this computer")
                began = time.monotonic()
                if fault:
                    assert await asyncio.to_thread(until_true, lambda: pc2.message("couldn't do that"), 9), f"not said that it couldn't: {what}"
                    took[what] = round(time.monotonic() - began, 1)
                    h.picture(pc2, "f3-offer-refused-" + what.replace(" ", "-"))
                    await asyncio.sleep(2)
                    assert not pc2.sounding(1.5), f"{pc2.song()!r} plays, and {tapped!r} was pressed: {what}"
                else:
                    await h.sounds(pc2, tapped, 12)
                    took[what] = round(time.monotonic() - began, 1)
                    h.picture(pc2, "f3-offer-taken")
                    same((pc2.queue() or ([], 0))[0], [title for title, *_ in LATE_ALBUM[3]], "its list")
                    same(pc2.library_copy()[0], had, "songs in its own copy of the library")
                    pc2.key("space", "pause")
            finally:
                if fault:
                    fault.unlink(missing_ok=True)
                subprocess.run(["docker", "unpause", pc.name], check=True, capture_output=True)
            if fault:   # (the press reaches the other PC now, late: whatever it makes of it, it is there again)
                assert await asyncio.to_thread(until_true, lambda: pc.sounding(1), 25), "the other PC is quiet after it came back"
                await asyncio.sleep(6)
        await asyncio.sleep(3)
        if pc.sounding(1):
            pc.key("Escape")
            pc.key("space", "pause")
    return f"refused twice and nothing played; then {tapped!r} played here with its list; seconds after the press on the offer: {took}"


@scene
async def another_program_and_back(h):
    """Your stats at 820x560, the keyboard on 2023 in the row of years: another program is brought in front, and back. The
    mark is on 2023 still, and an arrow goes on from there."""
    pc, year = h.pc, 365 * 86_400_000
    now = int(time.time() * 1000)
    events = [{"id": f"{n:032x}", "at_ms": now - n * year, "event": {
        "kind": "start", "song_id": "a", "title": "Hour One", "artist": "Slow Signal", "album": "Long Hours", "genres": ["Ambient"],
        "from": {"kind": "queue"}, "began": "pressed_here", "sound": "streamed", "position_ms": 0}, "sequence": n} for n in (1, 2, 3)]
    rig.edit_account(h.run, "INSERT OR IGNORE INTO listening_events (account, device, event_id, at_ms, is_start, line, raw_event, received_ms) "
                     "SELECT number, 99, json_extract(value, '$.id'), json_extract(value, '$.at_ms'), 1, value, NULL, json_extract(value, '$.at_ms') + 500 "
                     "FROM accounts, json_each(?) WHERE email = 'wren@example.org'", (json.dumps(events),))
    def told(bare):
        """Wine's window takes a bare change of the focus for the front, as Alt+Tab gives it on Windows. (By itself it is
        told that it lost the front, and that it has it again only by a press, which here is a choice left.)"""
        pc.close()
        with (pc.home / "wine" / "user.reg").open("a") as reg:
            reg.write('\n[Software\\\\Wine\\\\X11 Driver] 1797770000\n"UseTakeFocus"="%s"\n' % ("N" if bare else "Y"))
        pc.start(keep_home=True)
        assert until_true(lambda: pc.words("Albums"), 60), "not in after the start"
    await asyncio.to_thread(told, True)
    try:
        pc.resize(820, 560)
        pc.ocr()   # (where its content stands)
        ours = str(pc.window()[0])
        pc.cmd("xdotool", "windowfocus", ours)
        time.sleep(1)
        left, top = pc.PLACE
        pc.open_stats()
        time.sleep(2)
        pc.click((left + 291, 100), "Today")
        time.sleep(1)
        pc.cmd("xdotool", "mousemove", str(left + 170), str(top + 30))   # (away from the rows)
        row = lambda: (time.sleep(0.8), pc.cmd("import", "-window", "root", "-crop", f"536x36+{left + 256}+{122 + pc.dy}", "+repage", "-depth", "8", "rgb:-").stdout)[1]
        pc.key("Tab")
        for _ in range(3):
            pc.key("Right")
        pc.key("Return", "All time")
        time.sleep(3)   # (the chips are not always read: that the years are there shows below)
        pc.key("Tab")
        bare = row()
        for _ in range(7):
            pc.key("Right")
            time.sleep(0.2)
        on_2023 = row()
        h.picture(pc, "f3-ring-on-2023")
        pc.key("Left")
        on_2024 = row()
        pc.key("Right")
        assert len({bare, on_2023, on_2024}) == 3 and row() == on_2023, "NOT PROVED: the mark does not go along the years by the arrows"
        pc.cmd("bash", "-c", "(xmessage -geometry 200x80+1000+700 other & echo $! > /tmp/other) > /dev/null 2>&1")
        try:
            other = wait_for(lambda: pc.cmd("xdotool", "search", "--name", "xmessage", check=False).stdout.split(), 8)
            assert other, "no other program"
            pc.cmd("xdotool", "windowfocus", other[0].decode())
            time.sleep(1)
            same(pc.cmd("xdotool", "getwindowfocus").stdout.split()[0], other[0], "the program in front")
            h.picture(pc, "f3-ring-while-away")
            away = row()
            pc.cmd("xdotool", "windowfocus", ours)
            time.sleep(1)
            h.picture(pc, "f3-ring-after-another-program")
            beside = lambda seen: [seen[at:at + 460 * 3] for at in range(0, len(seen), 536 * 3)]   # (all but 2023 itself)
            assert beside(away) == beside(on_2023), "the row slid back while the other program was in front"
            assert row() == on_2023, "back from another program the mark on 2023 is gone, or elsewhere"
            pc.key("Left")
            assert row() == on_2024, "the arrow does not go on from 2023"
            h.picture(pc, "f3-ring-goes-on")
        finally:
            pc.cmd("bash", "-c", "kill $(cat /tmp/other)", check=False)
    finally:
        await asyncio.to_thread(told, False)
    return "the mark on 2023 is there after another program was in front, and goes on from there"



@scene
async def a_guests_play_while_nothing_plays_timed(h):
    """How long the PC takes to begin a guest's Play while nothing plays, from its own line (the apply down to its
    answer up), five times, each in a Jam of its own beside the host's paused album: the figure the host's early
    giving up is set against."""
    pc = h.pc
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    times = []
    for title in ("Copper Two", "Copper Three", "Copper Four", "Copper Five", "Glass Harbour"):
        if pc.sounding(1):
            pc.key("Escape")
            pc.key("space", "pause")
            assert until_true(lambda: not pc.sounding(1), 8), "not paused"
        link = await h.starts(pc)
        jo = await h.guest(link, "Jo")
        await until("waiting", lambda: jo.view["state"] == "waiting", 10)
        same(await h.wants(jo, title), "added", "asked for")
        since = time.time()
        said = await steered(jo, "play", song=None)
        await h.sounds(pc, title)
        times += [(title, said, *answer) for answer in line_times(h, since).values()]
        jam_open(h, pc)
        h.ends(pc)
        h.let_go()
    h.figures["a guest's play while nothing plays, at the PC"] = times
    same([said for _, said, *_ in times], ["result: done"] * 5, f"each begun: {times}")
    return json.dumps(times)

@scene
async def guests_steer_the_pc_at_820(h):
    """guests_steer_the_pc at 820x560, the size the owner runs (the switch on again in Settings is pressed at 1143x746)."""
    h.size = (820, 560)
    try:
        return await guests_steer_the_pc(h)
    finally:
        h.size = (1143, 746)
        h.home(h.pc)



@scene
async def the_menu_follows_its_song_at_820(h):
    """the_menu_follows_its_song at 820x560, the size the owner runs."""
    h.size = (820, 560)
    try:
        return await the_menu_follows_its_song(h)
    finally:
        h.size = (1143, 746)
        h.home(h.pc)


async def main():
    words = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    words.add_argument("--windows", type=Path)
    words.add_argument("--image", default="")
    words.add_argument("--only", default="")
    words.add_argument("--shots", type=Path)
    words.add_argument("--chromium", default="")
    words.add_argument("--keep", action="store_true", help="leave it all up (and --only again finds it so; the_line_away needs a rig of its own run: it restarts a server that lives on that run's Python)")
    words.add_argument("--keep-homes", action="store_true", help="stop it all, but leave the copies' homes for three days")
    words.add_argument("--down", action="store_true")
    asked = words.parse_args()
    slice_name = os.environ.get("NEXUS_SLICE", "jam")
    run = Run(slice=slice_name, root=Path.home() / ".cache" / f"nexus-walk-hosting-{slice_name}", server_image=asked.image, jams=True)
    run.run_dir = run.root / "state"
    front.certificate(run)   # (the guests trust it, and the folder may be new)
    house = House(run, asked.windows or Path("none"), asked.shots)
    house.chromium = asked.chromium
    rows = []

    def down():
        for copy in (house.pc, house.pc2):
            copy.close()
        rig.down(run)
        ends("kept (--keep-homes)" if asked.keep_homes else "")

    def ends(keep):
        print(homes.end_of_walk([("PC", run.homes)], run.slice, homes.Places(), keep), flush=True)
    if asked.down:
        down()
        return 0
    if asked.shots:
        asked.shots.mkdir(parents=True, exist_ok=True)
    try:
        if house.pc.running():
            house.pc.attach(), house.pc2.attach()
        else:
            rig.down(run)
            rig.up(run)
            (run.controls / "every-frame").touch()
            for copy in (house.pc, house.pc2):
                copy.start()
                copy.sign_in()
                assert until_true(lambda: (copy.library_copy() or (0,))[0] == sum(1 for _ in library.songs()), 90), f"{copy.device_name} has no library"
        wanted = set(filter(None, asked.only.split(",")))
        for work in SCENES:
            if wanted and work.__name__ not in wanted:
                continue
            began = time.monotonic()
            for copy in (house.pc, house.pc2):
                copy.resize(1143, 746)
            # (Left on by a scene that failed: its Requests tab and its End button together. Past Jams' rows say
            # "requests", and End alone was once found where no Jam was on.)
            if house.pc.says("Requests") and house.pc.find("End"):
                house.pc.key("Escape") if house.pc.asks("Cancel") else None
                house.ends(house.pc)
            try:
                for copy in (house.pc2, house.pc):
                    await asyncio.to_thread(house.emptied, copy)
                said = await work(house)
                # A scene that could not be walked is told apart, counted, and never passes.
                good = "SKIP" if isinstance(said, str) and said.startswith("NOT RUN") else True
            except Exception as error:  # noqa: BLE001 - a scene that fails in any way has failed
                line = next((f.lineno for f in reversed(traceback.extract_tb(error.__traceback__)) if f.filename.endswith("hosting.py")), 0)
                said, good = f"{type(error).__name__}: {error} (hosting.py:{line})", False
                if asked.shots:
                    house.pc.shot(asked.shots / f"failed-{work.__name__}.png")
            house.let_go()
            rows.append(good)
            print(f"{'SKIP' if good == 'SKIP' else 'PASS' if good else 'FAIL'}  {work.__name__} ({time.monotonic() - began:.0f} s): {said}", flush=True)
            if good is False:
                break
        print(json.dumps(house.figures))
        print(f"scenes: {rows.count(True)} passed, {rows.count(False)} failed, {rows.count('SKIP')} not run")
        print(f"the busiest second on a line, from the app: {busiest(run)} messages (all, the line's own, the Jam's)")
    finally:
        if asked.keep:
            ends("left running (--keep)")
        else:
            down()
    # Green only if every scene asked for was walked and passed: one not run is not a pass.
    return 0 if rows and all(row is True for row in rows) else 1


def busiest(run, since=0.0):
    """The most messages one copy sent in any second (the line is closed at the twenty-first): of
    all, of the line's own, and of the Jam's."""
    times = {}
    for line in (run.evidence / "live.jsonl").read_text().splitlines():
        row = json.loads(line)
        if row["event"] == "frame" and row["side"] == "up" and row["time"] >= since:
            times.setdefault(row["line"], []).append((row["time"], row["word"] == "jam"))

    def most(wanted):
        lines = [[at for at, jam in every if wanted(jam)] for every in times.values()]
        return max((sum(1 for later in all_[at:at + 60] if later - began < 1) for all_ in lines for at, began in enumerate(all_)), default=0)
    return most(lambda jam: True), most(lambda jam: not jam), most(lambda jam: jam)


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
