#!/usr/bin/env python3
"""The Windows app joining a Jam (JAM-W1): one copy hosts on one server; the other, signed in on a
**second server** that has no Jams, joins by the link; a guest's page in a real browser is there too.

    walks/jam/joining.py --windows <portable exe, --one-host --jam-guest> [--image <backend image>]
        [--only <scene>,…] [--shots <folder>] --chromium <binary> [--second-jams]
        [--keep | --keep-homes] | --down

The joined copy finds every Nexus name at a relay of this walk's (127.0.0.7), so that its line to the
Jam can be cut while its own server stays. Every person, song and address is made up."""
import argparse
import asyncio
import base64
import hashlib
import json
import os
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
import traceback
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / "kit")]
import front  # noqa: E402
import homes  # noqa: E402
import library  # noqa: E402
import rig  # noqa: E402
from config import Run  # noqa: E402
from hosting import Copy, House, jam_open, phones, same, steer_switch  # noqa: E402
from people import until  # noqa: E402
from windows import until_true, wait_for  # noqa: E402

RELAY = "127.0.0.7"
SCENES = []


def scene(work):
    SCENES.append(work)
    return work


class Relay:
    """Bytes from 127.0.0.7 to the pacer, port for port; `cut` ends what is open and refuses the rest; `stall` lets nothing
    through and says nothing of it, as a line does that is dying."""

    def __init__(self, ports):
        self.shut, self.hung, self.stalled, self.open, self.listening = set(), set(), set(), {}, {}
        for port in ports:
            self.listen(port)

    def listen(self, port):
        self.listening[port] = listener = socket.create_server((RELAY, port))
        threading.Thread(target=self.take, args=(listener, port), daemon=True).start()

    def take(self, listener, port):
        while True:
            try:
                one, _ = listener.accept()
            except OSError:
                return
            if port in self.shut:
                one.close()
                continue
            if port in self.hung:   # (taken, and never answered)
                self.open.setdefault(port, []).append(one)
                continue
            try:
                two = socket.create_connection((rig.PACER, port), timeout=5)
            except OSError:
                one.close()
                continue
            two.settimeout(None)
            self.open.setdefault(port, []).extend((one, two))
            for here, there in ((one, two), (two, one)):
                threading.Thread(target=self.carry, args=(here, there, port), daemon=True).start()

    def carry(self, here, there, port):
        try:
            while data := here.recv(65536):
                while port in self.stalled and port not in self.shut:
                    time.sleep(0.02)
                if port in self.shut:   # (what was held as the line was cut never arrives)
                    break
                there.sendall(data)
        except OSError:
            pass
        for one in (here, there):
            try:
                one.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def cut(self, port):
        self.shut.add(port)
        for one in self.open.pop(port, []):
            try:
                one.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass

    def refuse(self, port):
        """Nobody listens there: a connection is refused, not taken and closed."""
        self.cut(port)
        self.leave(self.listening.pop(port))

    @staticmethod
    def leave(listener):
        listener.shutdown(socket.SHUT_RDWR)   # (closed alone, it goes on taking in its thread)
        listener.close()

    def stall(self, port):
        self.stalled.add(port)

    def hang(self, port):
        self.hung.add(port)

    def mend(self, port):
        self.shut.discard(port)
        self.stalled.discard(port)
        self.hung.discard(port)
        if port not in self.listening:
            self.listen(port)

    def close(self):
        for listener in self.listening.values():
            self.leave(listener)


def opens_and_is_gone(port):
    """In the stopped backend's place: a Jam's line is opened, and lost before anything is said on it. Ends when closed."""
    listener = socket.create_server(("127.0.0.1", port))

    def one(line):
        head = b""
        while b"\r\n\r\n" not in head and (more := line.recv(4096)):
            head += more
        key = next((row.split(b":", 1)[1].strip() for row in head.split(b"\r\n") if row.lower().startswith(b"sec-websocket-key:")), None)
        if head.startswith(b"GET /jam/") and key:
            accept = base64.b64encode(hashlib.sha1(key + b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest())
            line.sendall(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " + accept + b"\r\n\r\n")
            time.sleep(0.5)
        line.close()

    def take():
        while True:
            try:
                line, _ = listener.accept()
            except OSError:
                return
            threading.Thread(target=one, args=(line,), daemon=True).start()
    threading.Thread(target=take, daemon=True).start()
    return lambda: Relay.leave(listener)


class Own(Copy):
    """A copy that plays an album from its first song, whatever it played before."""

    def play_album(self, album):
        super().play_album(album)
        first = next(song["title"] for song in library.songs() if song["album"] == album)
        time.sleep(2)   # (what sounded before is still in the ear for a second)
        if not until_true(lambda: self.song() == first, 5):   # (the page's button pauses a list that plays already)
            self.play_row(first)

    def on_bar(self, x, what, y=75):
        """A press on the bar: `x` from the window's middle."""
        left, top = self.PLACE
        self.note(f"{what}, on the bar")
        self.cmd("xdotool", "mousemove", str(left + self.size[0] // 2 + x), str(top + self.size[1] - y), "click", "1")
        time.sleep(0.3)

    def frames(self, x, y, seconds, side=24):
        """A small square of the screen, again and again: [(ms, its pixels)]."""
        said = self.cmd("bash", "-c", f"end=$(($(date +%s%3N) + {int(seconds * 1000)})); while now=$(date +%s%3N); [ $now -lt $end ]; do echo $now; "
                        f"import -window root -crop {side}x{side}+{x - side // 2}+{y - side // 2} +repage -depth 8 rgb:-; done", check=False).stdout
        size, seen, at = side * side * 3, [], 0
        while at + 14 + size <= len(said):
            seen.append((int(said[at:at + 13]), said[at + 14:at + 14 + size]))
            at += 14 + size
        assert seen, "the button could not be read at all"
        return seen

    def nearly_over(self, title):
        """To the last seconds of its song, on its own bar."""
        self.on_bar(177 if library.by_title(title)["seconds"] > 300 else 172, f"near the end of {title}", 43)


class Guest(Own):
    """The copy that joins."""
    nexus_at = RELAY
    finding = False   # "Find a song" is the page shown

    def press(self, text, *args, **kw):
        super().press(text, *args, **kw)
        self.finding = text == "Find a song" or self.finding and text not in ("Queue", "People", "Leave", "Join a Jam")

    def search(self, words):
        """The window's own search. (It begins with an Escape, which puts the Jam's panel away: opened again, so that a
        page is as wide as where the kit looks.)"""
        super().search(words)
        left, top = self.PLACE
        if self.says("people here", (left + self.size[0] // 2, top + self.size[1] - 26, self.size[0] // 2, 26)) and not self.inside():
            self.side("Jam")

    def little(self):
        """The mini player, a window of its own: (id, left, top, width, height), or None."""
        said = self.cmd("bash", "-c", "for w in $(xdotool search --onlyvisible --class '^app\\.exe$'); do xdotool getwindowgeometry --shell $w; echo; done", check=False).stdout.decode()
        places = [dict(line.split("=", 1) for line in block.split() if "=" in line) for block in said.split("\n\n")]
        found = [tuple(int(place[key]) for key in ("WINDOW", "X", "Y", "WIDTH", "HEIGHT")) for place in places if place.get("HEIGHT")]
        return next((one for one in found if 100 < one[4] < 180), None)

    def full(self):
        """The mini player's own button, at the right of its foot, brings the full window back."""
        little = self.little()
        if little:
            self.cmd("xdotool", "mousemove", str(little[1] + 352), str(little[2] + 96), "click", "1")
            assert until_true(lambda: not self.little(), 8), "the mini player stays"
            time.sleep(1)
            self.pin()

    def title(self):
        """The window's title: the Jam's song while in one, seen or not."""
        self.handle = getattr(self, "handle", None) or self.window()[0]
        return self.cmd("xdotool", "getwindowname", self.handle, check=False).stdout.decode().strip()

    def start(self, *args, **kw):
        self.handle = None
        super().start(*args, **kw)

    def says(self, text, place=None):
        """These words are there, on one line or broken over two, one under the other."""
        wanted = text.casefold().replace(" ", "")
        rows = [(row[0].casefold().replace(" ", ""), row[2]) for row in self.panel(place)]
        return any(wanted in one for one, _ in rows) or any(wanted in one + two for one, y in rows for two, under in rows if 8 < under - y < 28)

    def panel(self, place=None):
        """(Whole, though a link is on it: there is no code to spoil the reading here.)"""
        return super().panel(place or self.panel_at())

    def inside(self):
        """In a Jam, by the panel's heading or its Leave ("Join a Jam" holds "in a Jam" too)."""
        return any(row[0].casefold().replace(" ", "").startswith(("inajam", "leave")) for row in self.panel())

    def glimpse(self, place, only=None):
        """One small word or clock, read by itself: at three times the size, as one line (of these letters `only`)."""
        left, top, width, height = place
        image = self.cmd("sh", "-c", f"import -window root -crop {width}x{height}+{left}+{top} +repage png:- | "
                         "convert png:- -colorspace Gray -negate -resize 300% -bordercolor white -border 24 png:-", check=False).stdout
        assert image, "the window could not be read at all"
        letters = ["-c", f"tessedit_char_whitelist={only}"] if only else []
        return subprocess.run(["tesseract", "stdin", "stdout", "--psm", "7", *letters], input=image, capture_output=True).stdout.decode().strip()

    def calling(self):
        """Joining: Cancel stands beside the button (whose "Joining…" is too dim to be read)."""
        return self.glimpse((self.panel_at()[0] + 149, self.PLACE[1] + self.size[1] - 128, 72, 24)) == "Cancel"

    def sees(self, text):
        """These words are anywhere in the window: in a message, on the page, on the strip."""
        left, top = self.PLACE
        width, height = self.size
        return self.message(text) or any(self.says(text, place) for place in ((left, top, width, height), (left + width // 4, top + height - 26, width * 3 // 4, 26)))

    def below(self):
        """The panel without its heading, which says "Join a Jam" too."""
        left, top, width, height = self.panel_at()
        return left, top + 50, width, height - 50

    def door(self):
        """The join page, from wherever this is: the panel shut, the page before it, or how the last Jam ended."""
        for _ in range(5):
            if self.says("Jam link"):
                return
            if self.find("Join a Jam", box=self.below()):   # (its own start page, or what the last one ended with)
                self.press("Join a Jam", box=self.below())
            else:
                self.side("Jam")
            until_true(lambda: self.says("Jam link"), 2)
        assert self.says("Jam link"), f"no join page: {[row[0] for row in self.panel()]}"

    def has_keys(self, title):
        """Whether this row of the panel has the keyboard: the accent's line down its left edge."""
        # (The row with the keyboard shows its Remove as well: a long title is cut shorter there, at 820x560 within a word.)
        rows, first = self.panel(), title.rfind(" ") + 2
        place = next((place for end in range(len(title), first - 1 if first > 2 else len(title) - 1, -1) if (place := self.find(title[:end], rows=rows))), None)
        if not place:
            return False
        inside = 4 if self.size[0] >= 1100 else 25   # (the panel over the page is narrower)
        image = self.cmd("import", "-window", "root", "-crop", f"20x30+{self.panel_at()[0] + inside}+{place[1] - 8}", "+repage", "-depth", "8", "rgb:-", check=False).stdout
        near = sum(1 for at in range(0, len(image) - 2, 3) if all(abs(got - want) < 40 for got, want in zip(image[at:at + 3], (0x8B, 0x5C, 0xF6))))
        return near >= 20

    def tabs_to(self, title):
        """The keyboard to a row of the panel, by Tab, as a person goes there."""
        for count in range(1, 120):
            self.key("Tab")
            time.sleep(0.1)
            if self.has_keys(title):
                return count
        raise AssertionError(f"{title!r} is never come to by Tab")

    def fills(self, label, value):
        left, _, _, _ = self.panel_at()
        place = wait_for(lambda: self.find(label), 6, 0.5)
        assert place, f"no box {label!r}"
        self.click((left + 60, place[1] + 32 - self.dy), label)
        time.sleep(0.3)
        self.key("ctrl+a")
        self.type(value)
        time.sleep(0.3)

    def joins(self, link, name="Sam", again=False):
        """By the page: the link and a name are typed, and Join is pressed."""
        self.door()
        self.fills("Jam link", link)
        self.fills("Your name", name)
        began = time.monotonic()
        # (Light words on the accent: the reader does not see them. The button stands where it does at the panel's foot.)
        self.note("Join")
        self.cmd("xdotool", "mousemove", str(self.panel_at()[0] + 65), str(self.PLACE[1] + self.size[1] - 116), "click", "1")
        assert until_true(self.inside, 20), f"not in: {[row[0] for row in self.panel()]}"
        self.finding = False
        return round(time.monotonic() - began, 1)

    def hears(self, *words, seconds=10):
        """The panel comes to say one of these."""
        assert until_true(lambda: any(self.says(one) for one in words), seconds), f"none of {words}: {[row[0] for row in self.panel()]}"

    def plays(self, title, seconds=12):
        """The Jam's song is this, by the window's title."""
        assert until_true(lambda: self.title().startswith(title), seconds), f"{title!r} is not its title: {self.title()!r}"

    def row(self, title, button="3"):
        """A row of the panel, right-clicked, or double-clicked (what was searched for stands in the box too)."""
        left, top, width, height = self.panel_at()
        box = (left, top + 160, width, height - 160) if self.finding else None
        place = wait_for(lambda: self.find(title, box=box), 8, 0.5)
        assert place, f"no row {title!r}: {[row[0] for row in self.panel()]}"
        self.note(f"row {title} button {button}")
        self.cmd("xdotool", "mousemove", *place, "click", *(["3"] if button == "3" else ["--repeat", "2", "--delay", "90", "1"]))
        time.sleep(0.8)

    def drags(self, one, onto):
        """A row of the panel, from one place there to just under another."""
        self.note(f"drag {one} onto {onto}")
        self.cmd("xdotool", "mousemove", *one, "mousedown", "1")
        for step in range(1, 9):
            self.cmd("xdotool", "mousemove", str(one[0]), str(int(one[1] + (onto[1] - one[1] + 6) * step / 8)))
            time.sleep(0.06)
        self.cmd("xdotool", "mouseup", "1")

    def picks(self, item):
        """An entry of the menu that is open."""
        place = wait_for(lambda: self.words(item, box=(500, 30, 1160, 800)), 6, 0.5)
        assert place, f"no {item!r} in the menu"
        self.click(place, item)
        time.sleep(0.5)

    def looks_for(self, words):
        self.press("Find a song")
        # (The box has the keyboard then.)
        self.key("ctrl+a")
        self.type(words)
        self.key("Return")
        time.sleep(1.5)

    def cover_has_keys(self):
        """The light ring about the bar's cover, by the line down its left side."""
        left, top = self.PLACE
        image = self.cmd("import", "-window", "root", "-crop", f"2x40+{left + 9}+{top + self.size[1] - 84}", "+repage", "-depth", "8", "rgb:-", check=False).stdout
        return len(image) == 240 and sum(image) / 240 > 150

    def page_shown(self):
        """The middle of the window, as it is: to tell one page from another."""
        left, top = self.PLACE
        return self.cmd("import", "-window", "root", "-crop", f"240x240+{left + 290}+{top + 60}", "+repage", "-depth", "8", "rgb:-", check=False).stdout

    def out_of_the_panel(self):
        """The keyboard to the window, where Space is the player's: a press on the side bar's empty foot."""
        self.click((130, 650) if self.size[1] > 700 else (222, 94), "the side bar, where it is empty")
        time.sleep(0.2)


ONLY_HERE = "Only Here"


def own_album():
    return library.by_title("Short One")["album"]


def one_of_its_own(run):
    """The second server's library: the same songs, but that one of them is called something the first has not."""
    song = library.by_title("Short One")
    music = library.make(run.library)
    file = music / song["path"]
    if ONLY_HERE.encode() in file.read_bytes()[:4096]:
        return
    subprocess.run(["docker", "run", "--rm", "--network", "none", "--user", f"{os.getuid()}:{os.getgid()}", "-v", f"{file.parent}:/m", "--entrypoint", "sh",
                    library.NAVIDROME_IMAGE, "-c", f"ffmpeg -loglevel error -y -i {library.sh_quote('/m/' + file.name)} -codec copy -id3v2_version 3 "
                    f"-metadata title={library.sh_quote(ONLY_HERE)} /m/new.mp3 && mv /m/new.mp3 {library.sh_quote('/m/' + file.name)}"], check=True)


def a_cover(run):
    """One album of the host's has a picture (the kit's library has none): a made-up one, four quarters of colour."""
    file = library.make(run.library) / Path(library.by_title("Copper Two")["path"]).parent / "cover.png"
    if file.exists():
        return
    side, colours = 256, ((0xE0, 0x7A, 0x2F), (0x2F, 0x9E, 0x8F), (0xF2, 0xD0, 0x5C), (0x7A, 0x2F, 0x5C))
    rows = b"".join(b"\0" + b"".join(bytes(colours[2 * (y >= side // 2) + (x >= side // 2)]) for x in range(side)) for y in range(side))
    chunk = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    file.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", side, side, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


class Second(Run):
    """The second server's rig: its own library, and everything else beside the first's."""
    @property
    def library(self):
        return self.root / "library-b"


class Rooms(House):
    def __init__(self, run, second, exe, shots):
        super().__init__(run, exe, shots)
        self.second = second
        self.pc, self.pc2 = Own(run, exe, "pc", "Porch", 0), Guest(second, exe, "pc2", "Kitchen", 1)

    async def begins(self, album="Long Hours", first="Hour One", name="Sam"):
        """The host plays an album and starts a Jam; the other copy joins it."""
        await asyncio.to_thread(self.pc.play_album, album)
        await self.sounds(self.pc, first)
        link = await self.starts(self.pc)
        took = self.pc2.joins(link, name)
        self.figures.setdefault("Join to in, s", []).append(took)
        self.pc2.plays(first)
        self.steers()
        return link

    def steers(self):
        """With steering on, whatever a scene that stopped half-way left: the host's app keeps that switch."""
        if self.pc2.says("The host is choosing"):
            self.pc.press("People")
            self.pc.click(steer_switch(self.pc), "the Guests can steer switch")
            self.pc2.hears("You can choose")

    def over(self):
        """Whatever a scene left: the guest out, the host's Jam ended."""
        if self.pc2.running():
            self.pc2.full()
        if self.pc2.running() and self.pc2.inside():
            self.pc2.press("Leave")
        for copy in (self.pc,):
            if copy.running() and jam_open(self, copy) is None and not copy.says("Before you start"):
                self.ends(copy)

    def silent(self, copy, what):
        assert until_true(lambda: not copy.sounding(1), 8), f"{copy.device_name} sounds: {what}"


def offline(copy, on):
    """Offline mode, by its switch in Settings."""
    if bool(copy.settings().get("offline")) is on:
        return
    shown = lambda: copy.words("Settings", box=(260, 40, 600, 130))
    if not shown():
        copy.click((974, 32), "Settings")
    assert wait_for(shown, 8, 0.5), "no Settings"
    copy.click((594, 154), "Storage")
    time.sleep(1)
    copy.click((789, 231), "Offline mode")
    assert until_true(lambda: bool(copy.settings().get("offline")) is on, 10), "it did not switch"


def clears(copy, before=lambda: None):
    copy.press("Clear queue")
    assert wait_for(lambda: copy.asks("Clear the whole queue"), 6, 0.5), "Clear did not ask"
    before()
    copy.key("Tab")
    copy.key("Return", "Clear")


class Face:
    """What stands on the guest's play button, ▶ or ❚❚: learnt from the host paused and playing, and then read many times a second."""

    def __init__(self, h, x=None, y=None):
        (left, top), (width, height) = h.pc2.PLACE, h.pc2.size
        self.h, self.at, self.looks = h, (x or left + width // 2, y or top + height - 75), {}

    async def learns(self):
        pc = self.h.pc
        for name in ("play", "pause"):
            pc.key("space", "at the host")
            assert until_true(lambda: pc.sounding(1) == (name == "pause"), 10), "the host did not " + name
            await asyncio.sleep(2.5)
            self.looks[name] = self.h.pc2.frames(*self.at, 0.4)[-1][1]
        assert self.far(*self.looks.values()) > 5000, "NOT PROVED: the two buttons look alike"
        return self

    @staticmethod
    def far(one, two):
        return sum(abs(a - b) for a, b in zip(one, two))

    def is_play(self, frame):
        return self.far(frame, self.looks["play"]) < self.far(frame, self.looks["pause"])

    async def watched(self, seconds, act):
        """What it shows while `act` is done, a second from the start: [(ms after the act, whether that is ▶)]."""
        watching = asyncio.create_task(asyncio.to_thread(self.h.pc2.frames, *self.at, seconds + 1))
        await asyncio.sleep(1)
        began = time.time() * 1000
        await act()
        return [(int(ms - began), self.is_play(frame)) for ms, frame in await watching]

    async def turns(self, play, seconds):
        """How long until it shows ▶ (or ❚❚), in seconds; None if it does not."""
        began = time.monotonic()
        while time.monotonic() - began < seconds:
            if self.is_play((await asyncio.to_thread(self.h.pc2.frames, *self.at, 0.1))[-1][1]) is play:
                return round(time.monotonic() - began, 1)
        return None


def kept_back(h, *titles):
    """The host's music server keeps these songs back while their files are there."""
    songs = rig.song_ids(h.run)
    holds = {title: h.run.controls / f"hold-{songs[title]}" for title in titles}
    for hold in holds.values():
        hold.touch()
    return holds


# A guest shows a song on its way as playing for three seconds at most; a second and a half more for the way here and the reading.
LATE = 4.5


def told(copy, *words, seconds=6):
    """Said beside the panel: a toast, as a person sees it (the panel's own lines do not count)."""
    assert until_true(lambda: copy.message(*words), seconds), f"none of {words} is said"


@scene
async def in_and_steering(h):
    """Joined while music of its own played; the controls are the host's; steering off, and flipped mid-song."""
    pc, pc2 = h.pc, h.pc2
    pc2.door()
    h.both_sizes(pc2, "w1-door")
    pc2.resize(1143, 746)
    await asyncio.to_thread(pc2.play_album, "Glasswork")
    await h.sounds(pc2, "Glass Harbour")
    mine = h.queue(pc2)
    await h.begins()
    h.silent(pc2, "its own music, in a Jam")
    h.both_sizes(pc2, "w1-in")
    pc2.resize(1143, 746)
    pc2.out_of_the_panel()
    pc2.key("space", "pause")
    h.silent(pc, "paused by the guest")
    pc2.key("space", "play")
    await h.sounds(pc, "Hour One")
    pc2.key("ctrl+Right", "next")
    await h.sounds(pc, "Hour Two")
    pc2.plays("Hour Two")
    pc2.row("Hour Four")
    h.picture(pc2, "w1-row-menu")
    pc2.picks("Play now")
    await h.sounds(pc, "Hour Four")
    pc2.plays("Hour Four")
    pc2.key("ctrl+Left", "previous")
    if not until_true(lambda: pc.song() == "Hour Three", 4):   # (well into a song, Previous begins it again first)
        pc2.key("ctrl+Left", "previous, again")
    await h.sounds(pc, "Hour Three")
    pc2.plays("Hour Three")
    pc2.key("ctrl+Right", "next")
    await h.sounds(pc, "Hour Four")
    pc2.plays("Hour Four")
    # The host alone chooses, from the middle of a song.
    pc.press("People")
    pc.click(steer_switch(pc), "the Guests can steer switch")
    pc2.hears("The host is choosing")
    h.both_sizes(pc2, "w1-steering-off")
    pc2.resize(1143, 746)
    pc2.out_of_the_panel()
    pc2.key("space", "pause, not allowed")
    await asyncio.sleep(3)
    assert pc.sounding(1.5), "a guest paused it with steering off"
    h.picture(pc2, "w1-steering-off-pressed")
    pc.click(steer_switch(pc), "the Guests can steer switch")
    pc2.hears("You can choose")
    pc2.out_of_the_panel()
    pc2.key("space", "pause")
    h.silent(pc, "paused with steering on again")
    pc2.key("space", "play")
    await h.sounds(pc, "Hour Four")
    pc2.press("Leave")
    told(pc2, "You left the Jam")
    pc2.hears("Jam link")
    await asyncio.sleep(3)
    assert not pc2.sounding(1), "its own music began by itself"
    same(h.queue(pc2), mine, "its own queue")
    pc2.plays("Glass Harbour")
    pc2.out_of_the_panel()
    pc2.key("space", "play its own")
    await h.sounds(pc2, "Glass Harbour")
    pc2.key("space", "pause its own")
    jam_open(h, pc)
    h.ends(pc)
    return "own music paused, and left as it was; pause, play, next, previous and Play now on the host; none with steering off; on again mid-song"


@scene
async def finding_and_adding(h):
    """Find, its own pages, a whole list, five waiting and one taken back, beside a guest in a browser."""
    pc, pc2 = h.pc, h.pc2
    link = await h.begins()
    async with phones(h, link, ["Jo"], allowed=("violates", "Content Security", "eval")) as (jo,):
        assert pc2.sees("3 people here"), "the strip does not count the browser's guest and the host"
        pc2.press("People")
        assert until_true(lambda: pc2.find("Jo"), 10), "Jo is not in the list"
        h.both_sizes(pc2, "w1-people")
        pc2.resize(1143, 746)
        pc2.looks_for("zzyzx")
        pc2.hears("No song like that here")
        h.picture(pc2, "w1-find-nothing")
        pc2.looks_for("copper")
        pc2.hears("Copper Two")
        h.both_sizes(pc2, "w1-find")
        pc2.resize(1143, 746)
        pc2.row("Copper Two")
        pc2.picks("Add to queue")
        await jo.shown("Copper Two")
        # Play now, from Find, and from its own album page: the one song, on the host.
        pc2.row("Copper Three", "1")
        await h.sounds(pc, "Copper Three", 25)
        pc2.plays("Copper Three")
        await jo.shown("Copper Three")
        # The song that is playing, tapped again: it goes on, and why is said.
        pc2.row("Copper Three", "1")
        told(pc2, "That song has already begun")
        # And the one that waits: it plays, and is not there twice.
        pc2.row("Copper Two", "1")
        await h.sounds(pc, "Copper Two", 25)
        assert "Copper Two" not in h.queue(pc)[1:], f"added twice: {h.queue(pc)}"
        await asyncio.to_thread(pc2.open_album, "Glasswork")
        pc2.play_row("Glass Meadow")
        await h.sounds(pc, "Glass Meadow", 25)
        assert not pc2.sounding(1), "it played here"
        # One of its own that the host has not: the search opens on it, and nothing begins.
        await asyncio.to_thread(pc2.open_album, own_album())
        pc2.play_row(ONLY_HERE)
        pc2.hears("No song like that here", seconds=15)
        pc2.finding = True   # (it opened by itself)
        h.picture(pc2, "w1-not-at-the-host")
        assert pc.song() == "Glass Meadow" and pc.sounding(1) and not pc2.sounding(1), f"something began: {pc.song()}"
        # From its own page's menu: next, and at the end.
        await asyncio.to_thread(pc2.open_album, "Glasswork")
        pc2.row_menu("Glass Lantern", "Play next")
        await until("next at the host", lambda: h.queue(pc)[1:2] == ["Glass Lantern"], 15)
        pc2.row_menu("Glass Harbour", "Add to queue")
        await until("at the host", lambda: "Glass Harbour" in h.queue(pc), 15)
        for title in ("Glass Lantern", "Glass Harbour"):
            pc2.press("Queue")
            pc2.row(title)
            pc2.picks("Take back")
            await until(f"{title} taken back", lambda title=title: title not in h.queue(pc), 12)
        await asyncio.to_thread(pc2.open_album, "Glasswork")
        # A whole list is not a Jam's: it asks.
        pc2.click((322, 296), "Play Glasswork")
        assert wait_for(lambda: pc2.asks("Leave the Jam and play here"), 6, 0.5), "no question"
        h.both_sizes(pc2, "w1-leave-question")
        pc2.resize(1143, 746)
        pc2.key("Escape", "Stay")
        assert pc.sounding(1) and not pc2.sounding(1)
        # Five waiting, and no more. (Under a song long enough for it: a tap on one that waits plays it.)
        pc2.press("Queue")
        pc2.row("Hour Two", "1")
        await h.sounds(pc, "Hour Two", 25)
        titles = [title for title in ("Copper Four", "Copper One", "Copper Five", "Copper Two", "Glass Lantern")]
        for title in titles:
            pc2.looks_for(title)
            pc2.row(title)
            pc2.picks("Add to queue")
            await until(f"{title} waits", lambda title=title: title in h.queue(pc), 12)
            await asyncio.sleep(4)
        waiting = [one for one in h.queue(pc)[1:] if one in titles]
        same(len(waiting), 5, "its own waiting")
        # The sixth: refused where it is pressed, and not sent.
        before = h.queue(pc)
        pc2.looks_for("Short One")
        pc2.row("Short One")
        pc2.picks("Add to queue")
        told(pc2, "the most at once")
        await asyncio.sleep(3)
        same(h.queue(pc), before, "the host's queue, after a sixth")
        h.both_sizes(pc2, "w1-five")
        pc2.resize(1143, 746)
        pc2.press("Queue")
        pc2.press("Take back")
        assert until_true(lambda: len([one for one in h.queue(pc)[1:] if one in titles]) == 4, 12), "not taken back"
        # And for its own music it leaves, if it says so.
        await asyncio.to_thread(pc2.open_album, "Glasswork")
        pc2.click((322, 296), "Play Glasswork")
        assert wait_for(lambda: pc2.asks("Leave the Jam and play here"), 6, 0.5), "no question"
        pc2.key("Tab", "Stay")
        pc2.key("Tab")
        pc2.key("Return", "Leave and play")
        await h.sounds(pc2, "Glass Harbour")
        assert pc.sounding(1), "the host's music stopped"
        await jo.so("Sam gone from the browser's list", "!document.getElementById('people').textContent.includes('Sam')")
        pc2.out_of_the_panel()
        pc2.key("space", "pause its own")
    jam_open(h, pc)
    h.ends(pc)
    return ("found, or not; added; played now from Find and from its own page, one that waited, and not one that plays; one the host has not opens the search; "
            "next and last from its own page's menu; asked before a whole list; a sixth refused; one taken back; left to play its own")


@scene
async def every_ending(h):
    """Clear, removed and in again, the link replaced, and the end: each said where the person looks."""
    pc, pc2 = h.pc, h.pc2
    link = await h.begins()
    full = h.queue(pc)
    pc2.press("Clear queue")
    assert wait_for(lambda: pc2.asks("Clear the whole queue"), 6, 0.5), "Clear did not ask"
    h.both_sizes(pc2, "w1-clear-question")
    pc2.resize(1143, 746)
    pc2.key("Return", "Cancel")   # (the question opens on it)
    await asyncio.sleep(3)
    same(h.queue(pc), full, "the host's queue, after Cancel")
    pc2.press("Clear queue")
    assert wait_for(lambda: pc2.asks("Clear the whole queue"), 6, 0.5), "Clear did not ask again"
    pc2.key("Tab")
    pc2.key("Return", "Clear")
    await h.queued(pc, ["Hour One"], "after the guest's Clear")
    told(pc2, "Queue cleared")
    pc2.hears("The queue is empty")
    pc.press("People")
    pc.press("Remove")
    pc2.hears("The host removed you")
    h.both_sizes(pc2, "w1-removed")
    pc2.resize(1143, 746)
    # (No way back in is offered to somebody the host removed; the link is still good, and lets in a new guest.)
    assert not pc2.says("Join again"), "Join again, after a removal"
    pc2.press("Join a Jam", box=pc2.below())
    pc2.joins(link)
    began = time.time()
    pc.press("Replace link")
    h.agree(pc, "Replace link", "Replace the")
    pc2.hears("This link no longer works")
    h.both_sizes(pc2, "w1-replaced")
    pc2.resize(1143, 746)
    new = await h.link(began)
    pc2.press("Join a Jam", box=pc2.below())
    pc2.joins(new)
    # Ended with the panel closed: the strip says it, and opens the panel.
    pc2.press("Queue")
    left, top, width, _ = pc2.panel_at()
    pc2.cmd("xdotool", "mousemove", left + width - 28, top + 24, "click", "1")
    await asyncio.sleep(1)
    h.picture(pc2, "w1-panel-closed")
    h.ends(pc)
    await asyncio.sleep(2)
    h.both_sizes(pc2, "w1-ended-closed")
    pc2.resize(1143, 746)
    assert pc2.sees("The Jam has ended"), "the end is not said"
    assert not pc2.sounding(1), "its own music began by itself"
    # Ended with the panel open: said on it, until it is pressed away.
    await h.begins()
    h.ends(pc)
    pc2.hears("The Jam has ended", seconds=8)
    await asyncio.sleep(12)
    assert pc2.says("The Jam has ended") and not pc2.says("Join again"), "gone by itself, or Join again"
    h.both_sizes(pc2, "w1-ended-open")
    pc2.resize(1143, 746)
    # Ended behind Connect, which leaves the panel open under it: said all the same.
    await h.begins()
    pc2.key("Escape")
    jam_open(h, pc2)
    pc2.key("ctrl+shift+d", "Connect")
    assert wait_for(lambda: pc2.says("Connect"), 8, 0.5), "no Connect"
    h.both_sizes(pc2, "w1-connect-in-a-jam")
    pc2.resize(1143, 746)
    h.ends(pc)
    assert until_true(lambda: pc2.sees("The Jam has ended"), 8), "the end is not said beside Connect"
    h.picture(pc2, "w1-ended-behind-connect")
    pc2.key("Escape")
    return "cleared by a guest who was asked first; removed and in again; replaced; ended, said with the panel closed"


@scene
async def the_line_cut(h):
    """Its line to the Jam cut for ten seconds and for three minutes: the same guest again each time."""
    pc, pc2 = h.pc, h.pc2
    await h.begins()

    async def adds(*titles):
        for title in titles:
            pc2.looks_for(title)
            pc2.row(title)
            pc2.picks("Add to queue")
            await until(f"{title} waits", lambda title=title: title in h.queue(pc), 12)
        pc2.press("Queue")
    await adds("Copper Two", "Copper Three")   # (a guest's songs come before the rest of the host's album)
    now = "Hour One"
    for seconds in (10, 180):
        if seconds == 180:   # (a song long enough for it, and one of the guest's own that waits)
            pc.key("Escape")
            for title in ("Copper Three", "Hour Two"):
                pc.key("ctrl+Right", "next")
                await h.sounds(pc, title)
            await adds("Copper Four")
            now = "Hour Two"
        assert not pc2.sees("Connected again"), "Connected again, with nothing lost"
        h.relay.cut(h.run.nexus_front)
        began = time.monotonic()
        pc2.hears("Reconnecting", seconds=15)
        if seconds == 10:
            h.both_sizes(pc2, "w1-reconnecting")
            pc2.resize(1143, 746)
        assert not pc2.sounding(1), "its own music, with the line lost"
        if seconds == 10:   # (the host goes on meanwhile)
            pc.key("Escape")
            pc.key("ctrl+Right", "next")
            await h.sounds(pc, "Copper Two")
            now = "Copper Two"
        await asyncio.sleep(max(0, seconds - (time.monotonic() - began)))
        if seconds == 180:
            h.picture(pc2, "w1-three-minutes")
        h.relay.mend(h.run.nexus_front)
        began = time.monotonic()
        assert until_true(lambda: pc2.sees("Connected again"), 25), f"not back, or not said: {[row[0] for row in pc2.panel()]}"
        took = round(time.monotonic() - began, 1)
        h.figures.setdefault("back after a cut, s", []).append((seconds, took))
        assert took < 20, f"back after {took} s; it asks every 15 at the latest"
        assert until_true(lambda: not pc2.says("Reconnecting") and pc2.says("You can choose"), 5), "said to be back, and not"
        pc2.plays(now)
        assert pc2.says("Take back"), "its own waiting song is no longer its own"
        pc2.press("People")
        pc2.hears("You're in as Sam")
        assert not pc2.says("Sam (2)"), "in twice"
        pc2.press("Queue")
        pc2.out_of_the_panel()
        pc2.key("space", "pause")
        h.silent(pc, "paused after the cut")
        pc2.key("space", "play")
        assert until_true(lambda: pc.sounding(1), 10)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return "back by itself after ten seconds and three minutes, said each time, at the host's song of then, as the same guest with its song, and steering"


@scene
async def unseen_for_over_a_minute(h):
    """The window put away for 75 seconds while the host goes on: the title, the taskbar's and tray's own words' source,
    follows; and the mini player shows and steers the Jam."""
    pc, pc2 = h.pc, h.pc2
    await h.begins()
    window = pc2.window()[0]
    pc2.handle = window
    pc2.cmd("xdotool", "windowunmap", window)
    try:
        await asyncio.sleep(40)
        pc.key("Escape")
        pc.key("ctrl+Right", "next")
        await h.sounds(pc, "Hour Two")
        await asyncio.sleep(35)
        pc2.plays("Hour Two")
        assert not pc2.sounding(1), "its own music, unseen"
    finally:
        pc2.cmd("xdotool", "windowmap", window)
    await asyncio.sleep(2)
    assert pc2.inside(), "out of the Jam, for not being looked at"
    h.picture(pc2, "w1-seen-again")
    # The mini player, in the full window's place.
    width, height = pc2.size
    left, top = pc2.PLACE
    pc2.click((left + width - 96, top + height - 64), "Mini player")
    little = wait_for(pc2.little, 8, 0.5)
    assert little, "no mini player"
    await asyncio.sleep(1)
    h.picture(pc2, "w1-mini")
    named = lambda song: pc2.cmd("xdotool", "getwindowname", str(little[0]), check=False).stdout.decode().startswith(song)
    assert named("Hour Two"), "the mini player does not name the Jam's song"
    # (By its own buttons. Its keys are not walked: nothing in it takes the keyboard, in a Jam or out of one.)
    def presses(x, what):
        pc2.note(f"{what}, in the mini player")
        pc2.cmd("xdotool", "mousemove", str(little[1] + x), str(little[2] + 96), "click", "1")
    presses(247, "Pause")
    h.silent(pc, "paused from the mini player")
    presses(247, "Play")
    assert until_true(lambda: pc.sounding(1), 10), "not playing again"
    presses(283, "Next")
    await h.sounds(pc, "Hour Three")
    assert until_true(lambda: named("Hour Three"), 8), "the mini player does not follow"
    pc2.full()
    h.picture(pc2, "w1-after-mini")
    assert pc2.inside() and pc2.title().startswith("Hour Three"), "the full window is not in the Jam"
    jam_open(h, pc)
    h.ends(pc)
    return "in the Jam after 75 s unseen, its title the host's song; the mini player steers it"


@scene
async def by_the_keyboard(h):
    """The join page by keys alone, with what is wrong said and the keys still in the box; the queue's button beside it,
    on a server with no Jams of its own; and Delete going on down the queue."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    link = await h.starts(pc)
    pc2.door()   # (past whatever the last scene left there)
    pc2.key("Escape")
    assert until_true(lambda: not pc2.says("Jam link"), 5), "Escape does not put the join page away"
    for size, queue in (((820, 560), (666, 548)), ((1143, 746), None)):
        pc2.resize(*size)
        pc2.side("Jam")
        assert until_true(lambda: pc2.says("Jam link"), 8), "no join page"
        h.picture(pc2, "w1-before-queue")
        if queue:
            pc2.click(queue, "Queue, beside the join page")
            assert until_true(lambda: not pc2.says("Jam link"), 6), "the queue's button does nothing beside the join page"
            h.picture(pc2, "w1-queue-in-its-place")
            pc2.click(queue, "Queue, away again")
            await asyncio.sleep(1)
    pc2.type("not a link")
    pc2.key("Return")
    pc2.hears("That isn't a Jam link", "That isn’t a Jam link")
    # Join pressed on the button itself, and refused: the next link is typed where the last one was.
    pc2.key("ctrl+a")
    pc2.type(f"{h.front.origin}/jam/{'0f' * 24}")
    for _ in range(3):   # (Paste, the name, Join)
        pc2.key("Tab")
    h.picture(pc2, "w1-keys-on-join")
    pc2.key("space", "Join")
    pc2.hears("This link no longer works", seconds=12)
    h.picture(pc2, "w1-keys-refused")
    pc2.key("ctrl+a")
    pc2.type(link)
    pc2.key("Return")
    assert until_true(pc2.inside, 20), "not in"
    pc2.plays("Hour One")
    # Delete, and Delete again: two rows of the queue, one after the other.
    before = h.queue(pc)
    assert wait_for(lambda: pc2.find(before[1]), 8, 0.5), f"no row {before[1]!r}"
    tabs = pc2.tabs_to(before[1])
    h.picture(pc2, "w1-keys-on-a-row")
    pc2.key("Delete")
    await until("one gone", lambda: len(h.queue(pc)) == len(before) - 1, 12)
    await asyncio.sleep(1.5)
    h.picture(pc2, "w1-keys-after-delete")
    assert pc2.has_keys(before[2]), "the next row has not the keyboard"
    pc2.key("Delete")
    await until("two gone", lambda: len(h.queue(pc)) == len(before) - 2, 12)
    same(h.queue(pc), [before[0], *before[3:]], "the host's queue, after two Deletes")
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"refused and joined by keys alone; the queue comes in the join page's place; {tabs} Tabs to the first row, and two rows by two Deletes"


@scene
async def a_page_of_its_own(h):
    """A song's radio asks to leave; a page's Shuffle is this PC's; a row is dragged and one removed."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc2.play_album, "Glasswork")
    await h.sounds(pc2, "Glass Harbour")
    await h.begins()
    h.silent(pc2, "its own music, in a Jam")
    hosts, shuffled = h.queue(pc), pc.settings().get("shuffle")
    await asyncio.to_thread(pc2.open_album, "Glasswork")
    mine = pc2.settings().get("shuffle")
    pc2.click((385, 296), "Shuffle, on its own page")
    await asyncio.sleep(3)
    h.picture(pc2, "w1-page-shuffle")
    same((h.queue(pc), pc.settings().get("shuffle")), (hosts, shuffled), "the host's order, after a page's Shuffle")
    assert pc2.settings().get("shuffle") != mine, "its own list's Shuffle did not change"
    pc2.click((385, 296), "Shuffle, off again")
    row = pc2.find_on_page("Glass Lantern", box=(280, 330, 830, 690))
    assert row, "no Glass Lantern on the page"
    pc2.cmd("xdotool", "mousemove", *pc2.at(row), "click", "3")
    entry = wait_for(lambda: pc2.words("radio", box=(300, 130, 1100, 780)), 6, 0.5)   # (the side bar says Radio too)
    assert entry, "no radio in the song's menu"
    pc2.click(entry, "the song's radio")
    asks = wait_for(lambda: pc2.asks("Leave the Jam and play here") or pc2.sees("No similar songs"), 15, 0.5)
    h.picture(pc2, "w1-radio")
    assert asks, "neither asked nor answered"
    await asyncio.sleep(2)
    assert pc.song() == "Hour One" and pc.sounding(1), f"a radio cut off the host's song: {pc.song()}"
    asked = pc2.asks("Leave the Jam and play here")
    if asked:
        pc2.key("Escape", "Stay")
    pc2.press("Queue")
    first, third = wait_for(lambda: pc2.find(hosts[1]), 8, 0.5), wait_for(lambda: pc2.find(hosts[3]), 8, 0.5)
    pc2.drags(first, third)
    await h.queued(pc, [hosts[0], hosts[2], hosts[3], hosts[1]], "dragged by the guest")
    pc2.row(hosts[2])
    pc2.picks("Remove")
    await h.queued(pc, [hosts[0], hosts[3], hosts[1]], "removed by the guest")
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"a page's Shuffle left the host's order alone; a radio {'asked' if asked else 'found nothing like it (NOT PROVED here)'}; dragged; removed"


@scene
async def the_host_away(h):
    """The host's own line cut: said, nothing pressed comes of it, and why; and back by itself."""
    pc, pc2 = h.pc, h.pc2
    await h.begins()
    refuse = h.run.controls / "refuse-pc"
    refuse.touch()
    subprocess.run(["systemctl", "--user", "restart", h.run.name("tap") + ".service"], check=True)
    try:
        pc2.hears("Waiting for the host", seconds=8)
        h.picture(pc2, "w1-host-away")
        pc2.out_of_the_panel()
        pc2.key("space", "pause, with the host away")
        assert until_true(lambda: pc2.sees("The host is away"), 5), "no reason said"
        h.picture(pc2, "w1-host-away-pressed")
        assert pc.sounding(1), "the host's music stopped"
    finally:
        refuse.unlink()
    pc2.hears("You can choose", seconds=25)
    await asyncio.sleep(3)
    assert pc.sounding(1), "a press made while it was away came late"
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return "the host's line cut: said, a press answered with why and never sent late, and back by itself"


@scene
async def offline_and_the_sleep_timer(h):
    """Offline mode in a Jam: out at once, and what is said; no way in while it is on."""
    pc, pc2 = h.pc, h.pc2
    link = await h.begins()
    await asyncio.to_thread(offline, pc2, True)
    h.picture(pc2, "w1-offline-pressed")
    said = [words for words in ("You left the Jam", "offline") if pc2.sees(words)]
    assert until_true(lambda: not pc2.inside(), 5), "still in it"
    jam_open(h, pc)
    pc.press("People")
    # ("sam" is in "the same link" too)
    assert until_true(lambda: pc.says("Nobody has joined yet"), 8), "the host still sees it"
    pc2.key("Escape")
    pc2.door()
    pc2.fills("Jam link", link)
    pc2.key("Return")
    pc2.hears("Offline mode is on")
    h.picture(pc2, "w1-offline-join")
    await asyncio.to_thread(offline, pc2, False)
    h.ends(pc)
    return f"out at once; said: {said}; and no way in while it is on"


@scene
async def wrong_ways_in(h):
    """What is wrong with a link or a name is said under its box, and its own music plays on through all of it."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc2.play_album, "Long Hours")
    await h.sounds(pc2, "Hour One")
    pc2.door()
    dead = f"{h.front.origin}/jam/{'0f' * 24}"
    said = []
    for link, name, words in (("hello", "Sam", "a Jam link"), (dead, "", "Type a name first"), (dead, "Host", "Pick another"), (dead, "A" * 25, "24 characters or fewer"),
                              (dead, "Sam", "This link no longer works")):
        pc2.fills("Jam link", link)
        pc2.fills("Your name", name)
        if not name:
            pc2.key("ctrl+a")
            pc2.key("BackSpace")
        pc2.key("Return")
        pc2.hears(words, seconds=12)
        said.append(words)
        h.picture(pc2, "w1-wrong-" + words.split()[0].lower() + str(len(said)))
        assert pc2.sounding(1), f"its own music stopped at {words!r}"
        if not pc2.says("Jam link"):
            pc2.press("Join a Jam", box=pc2.below())
    same(pc2.song(), "Hour One", "its own song")
    pc2.out_of_the_panel()
    pc2.key("space", "pause its own")
    return f"said: {said}; its own music played on through all of it"


@scene
async def joined_over_its_own_music(h):
    """Five joins while its own music plays: never taken for music started here, which would leave the Jam."""
    pc, pc2 = h.pc, h.pc2
    link = await h.begins()
    pc2.press("Leave")
    for _ in range(5):
        pc2.hears("Jam link")
        await asyncio.to_thread(pc2.play_album, "Glasswork")
        await h.sounds(pc2, "Glass Harbour")
        pc2.joins(link)
        h.silent(pc2, "its own music, in a Jam")
        await asyncio.sleep(5)
        assert pc2.inside(), "out of the Jam by joining over its own music"
        pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return "in, and still in after five seconds, five times running"


@scene
async def steering_off(h):
    """The host alone chooses: every grey thing says why, and a song may still be added and taken back."""
    pc, pc2 = h.pc, h.pc2
    await h.begins()
    pc.press("People")
    pc.click(steer_switch(pc), "the Guests can steer switch")
    pc2.hears("The host is choosing")
    before = h.queue(pc)
    left, top, (width, height) = *pc2.PLACE, pc2.size
    row = pc2.find(before[2])
    assert row, "no queue to be seen with steering off"

    async def refused(what, act):
        # (The one before is let go first, so that each is seen to say it.)
        assert until_true(lambda: not pc2.message("The host is choosing"), 15), "the last one stays"
        act()
        pressed = time.monotonic()
        told(pc2, "The host is choosing")
        h.picture(pc2, "w1-off-" + what)
        same(h.queue(pc), before, f"the host's queue, after {what}")
        return pressed
    pc2.out_of_the_panel()
    began = await refused("next-key", lambda: pc2.key("ctrl+Right"))
    assert until_true(lambda: not pc2.message("The host is choosing"), 15), "it stays"
    h.figures.setdefault("a message stands, s (and the reader's own second or so)", []).append(round(time.monotonic() - began, 1))
    await refused("seek-key", lambda: pc2.key("Right"))
    await refused("play-button", lambda: pc2.cmd("xdotool", "mousemove", str(left + width // 2), str(top + height - 75), "click", "1"))
    await refused("seek-bar", lambda: pc2.cmd("xdotool", "mousemove", str(left + width // 2 + 60), str(top + height - 43), "click", "1"))
    # A row of the queue is only read then: nothing in it to press, so nothing is said, and it has no menu.
    assert until_true(lambda: not pc2.message("The host is choosing"), 15), "the last one stays"
    pc2.row(before[2], "1")
    assert not until_true(lambda: pc2.message("The host is choosing"), 3), "said of a row that is only read"
    pc2.row(before[2])
    h.picture(pc2, "w1-off-row-menu")
    same(h.queue(pc), before, "the host's queue, after a row's two clicks")
    assert pc.sounding(1) and pc.song() == "Hour One", "the host's music was changed"
    pc2.looks_for("Copper Two")
    pc2.row("Copper Two")
    h.picture(pc2, "w1-off-found-menu")
    pc2.picks("Add to queue")
    await until("it waits", lambda: "Copper Two" in h.queue(pc), 12)
    pc2.press("Queue")
    pc2.press("Take back")
    await h.queued(pc, before, "taken back")
    pc.press("People")
    pc.click(steer_switch(pc), "the Guests can steer switch")
    pc2.hears("You can choose")
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return "next, the seek keys, play and the seek bar each say why and change nothing; a row is only read; added and taken back"


@scene
async def cleared_twice(h):
    """Two Clears in a minute, a third refused and never done later; and one confirmed with the line cut, never sent late."""
    pc, pc2 = h.pc, h.pc2
    await h.begins()

    async def refilled(first):
        await asyncio.to_thread(pc.play_album, "Glasswork" if first else "Long Hours")   # (not the album with a cover: the kit cannot read its page's heading)
        await until("the queue is full again", lambda: len(h.queue(pc)) > 2, 15)
        await asyncio.sleep(2)
    began = time.monotonic()
    clears(pc2)
    await until("cleared", lambda: len(h.queue(pc)) == 1, 12)
    await refilled(True)
    clears(pc2)
    await until("cleared again", lambda: len(h.queue(pc)) == 1, 12)
    await refilled(False)
    clears(pc2)
    third = round(time.monotonic() - began)
    said = until_true(lambda: pc2.sees("The queue can be cleared twice a minute"), 6)
    h.picture(pc2, "w1-third-clear")
    kept = h.queue(pc)
    assert third < 55, f"NOT PROVED: the third came {third} s after the first"
    assert said and len(kept) > 2, f"the third: said {bool(said)}, the queue {kept}"
    await asyncio.sleep(90)
    same(h.queue(pc), kept, "the host's queue, 90 s after a refused Clear")
    # Confirmed with the line gone.
    clears(pc2, lambda: h.relay.cut(h.run.nexus_front))
    await asyncio.sleep(2)
    h.picture(pc2, "w1-clear-with-no-line")
    await asyncio.sleep(58)
    h.relay.mend(h.run.nexus_front)
    assert until_true(lambda: pc2.says("You can choose"), 45), "not back"
    await asyncio.sleep(30)
    same(h.queue(pc), kept, "the host's queue, after a Clear confirmed with the line cut")
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"two done; the third, {third} s after the first, said why and never came; nor did one confirmed with no line"


def still_plays(copy, title, seconds=3):
    """None if this song is what sounded for these seconds, and what was heard if not. By all the samples, and to within one
    wave of each (as the kit counted when this was written: Hour One was read as 213 Hz now and then; since 23 Dec it measures)."""
    def named(frames, hertz):
        best = min(library.songs(), key=lambda song: abs(song["hertz"] - hertz))
        return best["title"] if abs(best["hertz"] - hertz) <= max(best["hertz"] * 0.03, 1.01 * 48000 / min(frames, 12000)) else None
    recent = copy.sound.recent(seconds)
    names = [named(frames, hertz) for _, frames, level, hertz in recent if level > 1e-3 and hertz]
    others = any(one not in (None, title) and one == two for one, two in zip(names, names[1:]))
    if copy.sounding(seconds) and len(names) >= 8 and names.count(title) >= 0.8 * len(names) and not others:
        return None
    return [(frames, round(level, 3), hertz and round(hertz)) for _, frames, level, hertz in recent]


@scene
async def play_now_and_the_line_cut(h):
    """Play now pressed once the line is gone: refused at once, and nothing comes of it later. And pressed on a line that
    has died unnoticed, back after a minute and after 20 s: the host's song is not cut off, then or later, and what became of the
    press is said."""
    pc, pc2 = h.pc, h.pc2
    await h.begins()
    def pointed_at():
        pc2.looks_for("Copper Three")
        pc2.row("Copper Three")
        place = wait_for(lambda: pc2.words("Play now", box=(500, 30, 1160, 800)), 6, 0.5)
        assert place, "no Play now"
        return place
    place = pointed_at()
    before = h.queue(pc)
    h.relay.cut(h.run.nexus_front)
    await asyncio.sleep(1)
    pc2.click(place, "Play now, the line gone")
    refused = until_true(lambda: pc2.message("Reconnecting"), 3)
    h.picture(pc2, "w1-play-now-with-no-line")
    await asyncio.sleep(15)
    h.relay.mend(h.run.nexus_front)
    assert until_true(lambda: not pc2.says("Reconnecting"), 45), "not back"
    await asyncio.sleep(10)
    same(h.queue(pc), before, "the host's queue, after a press refused")
    assert refused, "nothing was said of a press with no line"
    # On its way as the line dies: back after a minute, when the server no longer keeps what was found, and then sooner.
    for away, wanted, queued in ((60, "too old", False), (20, "up next", True)):
        place = pointed_at()
        h.relay.stall(h.run.nexus_front)
        pc2.click(place, f"Play now, on a line that is dying, {away} s")
        await asyncio.sleep(1)
        h.relay.cut(h.run.nexus_front)
        pc2.hears("Reconnecting", seconds=15)
        await asyncio.sleep(away)
        h.relay.mend(h.run.nexus_front)
        assert until_true(lambda: not pc2.says("Reconnecting"), 45), "not back"
        said = wait_for(lambda: next((one for one in ("too old", "up next", "go through") if pc2.message(one)), None), 12, 0.3)
        h.picture(pc2, f"w1-back-after-play-now-{away}s")
        upcoming = h.queue(pc)[1:2] == ["Copper Three"]
        assert (said, upcoming) == (wanted, queued), f"after {away} s, said: {said}; next at the host: {upcoming}; the queue {h.queue(pc)}"
        for _ in range(6 if queued else 4):   # (a Play now is dropped for good half a minute after its press)
            await asyncio.sleep(10)
            told = still_plays(pc, "Hour One")
            assert told is None, f"the host's song was cut off: {told}"
        assert ("Copper Three" in h.queue(pc)) == queued, f"after {away} s, later: {h.queue(pc)}"
    pc2.looks_for("Copper Three")
    pc2.row("Copper Three", "1")
    await h.sounds(pc, "Copper Three", 25)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"refused at once with no line; on a dying line, back after a minute, the results were too old and nothing was queued; back after 20 s it was next; the host's song played on both times; tapped again, it plays"


@scene
async def ended_while_away(h):
    """The Jam ended, and then the link replaced, while its line was cut: the one sentence for both, and no Join again."""
    pc, pc2 = h.pc, h.pc2
    for how in ("ended", "replaced"):
        await h.begins()
        h.relay.cut(h.run.nexus_front)
        pc2.hears("Reconnecting", seconds=15)
        jam_open(h, pc)
        if how == "ended":
            h.ends(pc)
        else:
            pc.press("People")
            pc.press("Replace link")
            h.agree(pc, "Replace link", "Replace the")
        h.relay.mend(h.run.nexus_front)
        assert until_true(lambda: pc2.says("or its link was replaced"), 45), f"{how}: {[row[0] for row in pc2.panel()]}"
        h.picture(pc2, f"w1-{how}-while-away")
        assert not pc2.says("Join again"), f"Join again, after it was {how}"
        assert not pc2.sounding(1), "its own music began by itself"
        if how == "replaced":
            h.ends(pc)
    return "ended, and replaced, while the line was cut: said once back, no Join again, its own music quiet"


@scene
async def the_rest_of_the_bar(h):
    """A host whose song is paused, begun by the guest; the seek bar, Shuffle and Repeat; and volume, which is nobody's."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    link = await h.starts(pc)
    pc2.joins(link)
    h.steers()
    assert until_true(lambda: pc2.sees("2 people here"), 6), "the strip does not count the host and itself"
    # Joined while the host is paused, with nothing else in the queue: Wine's Schannel holds a message of over 1 KB
    # until the next one comes, and from a paused host none does (kit/standins/pacer.py). The answer to joining is
    # 1,030 bytes with three songs waiting; real Windows reads it.
    clears(pc2)
    await h.queued(pc, ["Hour One"], "cleared by the guest")
    pc.key("Escape")
    pc.key("space", "pause, at the host")
    h.silent(pc, "paused at the host")
    pc2.press("Leave")
    pc2.joins(link)
    pc2.plays("Hour One")
    pc2.on_bar(0, "Play")
    began = time.monotonic()
    await h.sounds(pc, "Hour One")
    assert until_true(lambda: not pc2.sees("Changing music"), 3), "Changing music, with the host's song playing"
    took = round(time.monotonic() - began, 1)
    h.picture(pc2, "w1-begun-by-the-guest")
    # The seek bar, pressed two thirds along.
    pc2.on_bar(60, "the seek bar", 43)
    await asyncio.sleep(3)
    h.picture(pc2, "w1-seeked")
    place = place_of(pc2)
    assert place and 370 <= place <= 430, f"the guest's bar stands at {place} s of 600, not near 400"
    # Shuffle and Repeat are the host's.
    own = (pc2.settings().get("shuffle"), pc2.settings().get("repeat"))
    before = (pc.settings().get("shuffle"), pc.settings().get("repeat"))
    pc2.on_bar(-92, "Shuffle")
    await until("shuffled at the host", lambda: pc.settings().get("shuffle") != before[0], 12)
    pc2.on_bar(90, "Repeat")
    await until("repeating at the host", lambda: pc.settings().get("repeat") != before[1], 12)
    await asyncio.sleep(2)
    h.picture(pc2, "w1-shuffle-and-repeat")
    same((pc2.settings().get("shuffle"), pc2.settings().get("repeat")), own, "its own Shuffle and Repeat")
    pc2.on_bar(-92, "Shuffle, off")
    await until("not shuffled", lambda: pc.settings().get("shuffle") == before[0], 12)
    # (Back round to where it was: each press once the host has the one before. `a_third_change_waits` presses faster.)
    while pc.settings().get("repeat") != before[1]:
        was = pc.settings().get("repeat")
        pc2.on_bar(90, "Repeat, on")
        await until("repeat, a step on", lambda was=was: pc.settings().get("repeat") == (was + 1) % 3, 12)
        await asyncio.sleep(5)
    # Volume is nobody's here.
    loud = pc.level(2)
    pc2.out_of_the_panel()
    for _ in range(4):
        pc2.key("ctrl+Down", "quieter")
    await asyncio.sleep(3)
    assert abs(pc.level(2) - loud) < loud * 0.1, f"the host's volume: {loud:.3f}, then {pc.level(2):.3f}"
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"a paused host begun by the guest, shown {took} s after it sounds; the seek bar at {place} s; Shuffle and Repeat are the host's alone; volume does nothing"


@scene
async def a_third_change_waits(h):
    """The server takes two changes at once from a guest and then one every six seconds (docs/JAMS.md). Repeat pressed three
    times: two steps at once; the third is said to be on its way, and comes by itself."""
    pc, pc2 = h.pc, h.pc2
    await h.begins()
    await asyncio.sleep(13)   # (so that both of the two are there to be used)
    took, repeat = [], lambda: pc.settings().get("repeat")
    for press in range(3):
        was, began = repeat(), time.monotonic()
        pc2.on_bar(90, "Repeat")
        if press == 2:
            await asyncio.sleep(1)
            h.picture(pc2, "w1-a-third-change")
            assert pc2.sees("Working"), "nothing says that the third is on its way"
            assert repeat() == was, "NOT PROVED: the third went at once"
        await until("a step on", lambda: repeat() == (was + 1) % 3, 12)
        took.append(round(time.monotonic() - began, 1))
        await asyncio.sleep(1.5)
    assert took[0] < 2 and took[1] < 2 and 3 < took[2] < 10, f"at the host after {took} s"
    await asyncio.sleep(8)
    same(repeat(), (was + 1) % 3, "Repeat at the host, eight seconds on")
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"at the host after {took} s, one step for each press"


def place_of(copy):
    """Where the clock before the bar stands, in seconds."""
    left, top, (width, height) = *copy.PLACE, copy.size
    minutes, _, seconds = copy.glimpse((left + width // 2 - 235, top + height - 55, 49, 24), "0123456789:").partition(":")
    return int(minutes) * 60 + int(seconds) if minutes.isdigit() and seconds.isdigit() else None


@scene
async def called_off_while_joining(h):
    """A server that does not answer: its own music plays on through "Joining…", and Cancel brings the page back, unsaid."""
    pc2 = h.pc2
    await asyncio.to_thread(pc2.play_album, "Glasswork")
    await h.sounds(pc2, "Glass Harbour")
    pc2.door()
    pc2.fills("Jam link", f"{h.front.origin}/jam/{'0f' * 24}")
    pc2.fills("Your name", "Sam")
    h.relay.hang(h.run.nexus_front)
    try:
        for how in ("Cancel", "Escape"):
            pc2.press("Jam link", box=None)
            pc2.fills("Your name", "Sam")
            pc2.key("Return")
            assert until_true(pc2.calling, 5), "no Cancel beside Joining…"
            assert pc2.sounding(1.5), "its own music stopped before it was in"
            h.picture(pc2, f"w1-joining-{how.lower()}")
            if how == "Cancel":
                pc2.click((pc2.panel_at()[0] + 185, pc2.PLACE[1] + pc2.size[1] - 116), "Cancel")
            else:
                pc2.key("Escape")
                await asyncio.sleep(1)
                pc2.side("Jam")
            assert until_true(lambda: pc2.says("Jam link") and not pc2.calling(), 6), f"not called off by {how}"
            await asyncio.sleep(2)
            h.picture(pc2, f"w1-called-off-{how.lower()}")
            assert not pc2.sees("connection was lost") and not pc2.sees("You left the Jam"), "something is said of it"
            assert pc2.sounding(1), "its own music stopped"
    finally:
        h.relay.mend(h.run.nexus_front)
    pc2.out_of_the_panel()
    pc2.key("space", "pause its own")
    return "its own music played on through Joining…; called off by Cancel and by Escape, with nothing said"


@scene
async def picked_by_one_who_left(h):
    """The song that plays was asked for by a guest who has left since: the name stays, in the bar, the queue and Now Playing.
    ("Someone who left" is for one whose name was let go: the last 256 are kept, docs/JAMS.md. The app's tests draw it.)"""
    pc, pc2 = h.pc, h.pc2
    link = await h.begins()
    bo = await h.guest(link, "Bo")
    for title in ("Copper Two", "Copper Three"):
        same(await h.wants(bo, title), "added", title)
    pc2.press("Queue")
    pc2.row("Copper Two")
    pc2.picks("Play now")
    await h.sounds(pc, "Copper Two")
    pc2.plays("Copper Two")
    assert until_true(lambda: pc2.sees("Picked by Bo"), 8), "not said whose it is"
    h.both_sizes(pc2, "w1-picked-by-bo")
    await bo.line.send({"leave": {}})
    pc2.resize(1143, 746)
    assert until_true(lambda: pc2.sees("2 people here"), 15), "still counted"
    await asyncio.sleep(3)
    assert pc2.sees("Picked by Bo"), "the name went with Bo"
    h.both_sizes(pc2, "w1-picked-by-one-who-left")
    pc2.resize(1143, 746)
    left, top = pc2.PLACE
    pc2.cmd("xdotool", "mousemove", str(left + 40), str(top + pc2.size[1] - 64), "click", "1")
    await asyncio.sleep(2)
    h.both_sizes(pc2, "w1-now-playing")
    pc2.resize(1143, 746)
    pc2.cmd("xdotool", "mousemove", str(left + 40), str(top + pc2.size[1] - 64), "click", "1")
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return "said by name while there and after: Bo is counted out, and the songs stay Bo's"


class Station:
    """A made-up radio station: one of the library's tones, over and over, at the pace it plays."""

    def __init__(self, song):
        import http.server
        body = song.read_bytes()

        class Answer(http.server.BaseHTTPRequestHandler):
            def do_GET(self):  # noqa: N802 - the library's name
                self.send_response(200)
                self.send_header("Content-Type", "audio/mpeg")
                self.end_headers()
                try:
                    while True:
                        for at in range(0, len(body), 8192):
                            self.wfile.write(body[at:at + 8192])
                            time.sleep(0.8)   # (twice the pace of its 32 kbit/s)
                except OSError:
                    pass

            def log_message(self, *_):
                pass
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Answer)
        self.server.daemon_threads = True
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_port}/made-up.mp3"


@scene
async def a_station(h):
    """The host plays a radio station: there is no queue to change, and a song is added and not played now."""
    pc, pc2 = h.pc, h.pc2
    song = library.by_title("Glass Meadow")
    station = Station(h.run.library / "music" / song["path"])
    rig.subsonic(h.run, "createInternetRadioStation", streamUrl=station.url, name="Walk Radio")
    try:
        await h.begins()
        pc.key("Escape")
        pc.side("Radio")
        await asyncio.sleep(2)
        pc.play_row("Walk Radio")
        await h.sounds(pc, "Glass Meadow", 25)
        pc2.press("Queue")
        assert until_true(lambda: pc2.sees("A station is playing"), 20), "not said that a station is playing"   # (in the bar)
        h.both_sizes(pc2, "w1-station")
        pc2.resize(1143, 746)
        assert not pc2.says("Clear queue"), "Clear queue, on a station"
        pc2.out_of_the_panel()
        pc2.key("ctrl+Right", "next, on a station")
        await asyncio.sleep(2)
        h.picture(pc2, "w1-station-next")
        assert pc.sounding(1) and pc.song() == "Glass Meadow", "a Next cut off the station"
        pc2.looks_for("Copper Two")
        pc2.row("Copper Two")
        h.picture(pc2, "w1-station-found-menu")
        pc2.key("Escape")
        pc2.row("Copper Two", "1")
        await asyncio.sleep(6)
        h.picture(pc2, "w1-station-tapped")
        assert pc.song() == "Glass Meadow", "a tapped song cut off the station"
        pc2.press("Leave")
        jam_open(h, pc)
        h.ends(pc)
    finally:
        for one in rig.subsonic(h.run, "getInternetRadioStations")["internetRadioStations"].get("internetRadioStation", []):
            rig.subsonic(h.run, "deleteInternetRadioStation", id=one["id"])
        station.server.shutdown()
    return "said, at both sizes; Next and a tapped song leave the station alone"


@scene
async def nothing_queued_at_the_host(h):
    """A Jam begun with nothing queued: the first song is waited for, and a guest's plays."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(h.emptied, pc)
    link = await h.starts(pc)
    pc2.joins(link)
    h.steers()
    assert until_true(lambda: pc2.sees("Waiting for the first song"), 8), "not said that the first song is waited for"
    pc2.out_of_the_panel()
    pc2.key("space", "play, with nothing there")
    pc2.key("ctrl+Right", "next, with nothing there")
    await asyncio.sleep(2)
    assert not pc.sounding(1) and not pc2.sounding(1), "something plays"
    h.both_sizes(pc2, "w1-first-song")
    pc2.resize(1143, 746)
    pc2.looks_for("Copper Two")
    pc2.row("Copper Two", "1")
    await h.sounds(pc, "Copper Two", 25)
    began = time.monotonic()
    pc2.plays("Copper Two", 15)
    took = round(time.monotonic() - began, 1)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"waited for; a found song plays at the host, and is the guest's title {took} s after it sounds"


def settings_tab(copy, tab):
    shown = lambda: copy.words("Settings", box=(260, 40, 600, 130))
    if not shown():
        copy.click((974, 32), "Settings")
    assert wait_for(shown, 8, 0.5), "no Settings"
    place = wait_for(lambda: copy.words(tab, box=(260, 130, 1100, 180)), 4, 0.5)   # (the chosen tab's chip is not read)
    if place:
        copy.click(place, tab)
    time.sleep(1)


@scene
async def signed_out_and_closed(h):
    """Closed whole in a Jam, and signed out in one: the host sees it go at once, and nothing of it is kept or shown."""
    pc, pc2 = h.pc, h.pc2
    name = "Quillfeather"
    link = await h.begins(name=name)
    pc.press("People")
    assert until_true(lambda: pc.says(name), 8), "the host does not see it"
    await asyncio.to_thread(pc2.close)
    gone = until_true(lambda: not pc.says(name), 10)
    h.picture(pc, "w1-host-after-a-close")
    assert gone, "the host still sees it, ten seconds after it closed"
    profile = pc2.profile()
    key = link.rsplit("/", 1)[1]
    held = [str(path.relative_to(profile)) for path in profile.rglob("*") if path.is_file() and (key.encode() in (data := path.read_bytes()) or name.encode() in data)]
    await asyncio.to_thread(lambda: pc2.start(keep_home=True))
    assert until_true(lambda: pc2.words("Albums"), 60), "not in after the start"
    assert not pc2.sounding(1.5), "its own music began by itself"
    pc2.resize(1143, 746)
    pc2.door()
    h.picture(pc2, "w1-door-after-a-close")
    assert not pc2.says("http") and not pc2.says(name) and not pc2.sees("You left the Jam"), f"something of the last Jam: {[row[0] for row in pc2.panel()]}"
    same(held, [], "files that hold the link or the name")
    pc2.joins(link, name)
    assert until_true(lambda: pc.says(name), 8), "the host does not see it"
    await asyncio.to_thread(signs_out, pc2)
    assert until_true(lambda: not pc.says(name), 10), "the host still sees it, ten seconds after it signed out"
    await asyncio.to_thread(pc2.sign_in)   # (the same person: the kit makes one on each server)
    pc2.door()
    h.picture(pc2, "w1-door-after-signing-in")
    assert pc2.says("Wren") and not pc2.says("http") and not pc2.says(name), f"the last person's: {[row[0] for row in pc2.panel()]}"
    jam_open(h, pc)
    h.ends(pc)
    return "gone from the host's list at once, both ways; nothing kept in a file, nor on the page after signing in again"


@scene
async def the_sleep_timer(h):
    """The sleep timer set before joining runs out in the Jam: the host plays on, and this PC is quiet afterwards."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc2.play_album, "Glasswork")
    await h.sounds(pc2, "Glass Harbour")
    for x in (878, 844):
        pc2.click((x, 734), "Sleep timer")
        place = wait_for(lambda: pc2.words("5 minutes"), 3, 0.5)
        if place:
            break
        pc2.key("Escape")
    assert place, "no sleep timer"
    pc2.click(place, "5 minutes")
    began = time.monotonic()
    await h.begins()
    while time.monotonic() - began < 345:
        assert pc.sounding(2), f"the host's music stopped {time.monotonic() - began:.0f} s after the timer was set"
        await asyncio.sleep(3)
        if 298 < time.monotonic() - began < 306:
            h.picture(pc2, "w1-sleep-timer-out")
    assert pc2.inside() and not pc2.sounding(1), "out of the Jam, or sounding"
    pc2.press("Leave")
    await asyncio.sleep(3)
    assert not pc2.sounding(1.5), "its own music began by itself"
    jam_open(h, pc)
    h.ends(pc)
    return "the host played on without a gap; still in the Jam, quiet; quiet after leaving"


@scene
async def tab_goes_everywhere(h):
    """By Tab alone, at both sizes: to the last row of a queue longer than the panel, each row in sight as it is come to;
    to the last song found; and to the bar's cover, where Return opens Now Playing and closes it."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc2.play_album, "Glasswork")   # (its own music, for the end)
    await h.sounds(pc2, "Glass Harbour")
    pc.key("Escape")
    pc.side("Songs")
    await asyncio.sleep(2)
    pc.click((322, 296), "Play all songs")
    assert until_true(lambda: pc.sounding(1) and len(h.queue(pc)) > 10, 20), f"it does not play them all: {h.queue(pc)}"
    link = await h.starts(pc)
    pc2.joins(link)
    h.steers()
    waiting, missing, took = h.queue(pc)[1:], [], {}
    assert len(waiting) >= 10, f"NOT PROVED: only {len(waiting)} waiting"
    # (The long one is not shown whole; and at its row the reader takes ▶ and its first word for one.)
    short = lambda title: title if len(title) < 20 else " ".join(title.split()[1:3])
    alike = lambda one, two: sum(abs(a - b) > 24 for a, b in zip(one, two)) < len(one) * 0.05
    in_find = lambda: (pc2.panel_at()[0], pc2.PLACE[1] + 160, pc2.panel_at()[2], pc2.size[1] - 270)   # (what is found, and not the bar's own title)
    lowest, found = None, [song["title"] for song in library.songs() if song["title"].startswith("Copper")]
    for size in ((1143, 746), (820, 560)):
        pc2.resize(*size)
        pc2.press("Queue")
        pc2.out_of_the_panel()
        try:
            took[f"queue {size[0]}"] = pc2.tabs_to(short(waiting[-1]))
        except AssertionError as error:
            missing.append(f"{size[0]}: {error}")
        h.picture(pc2, "f3-tab-end-of-queue")
        if size[0] == 1143 and not missing:
            # The keyboard on the last row: the wheel goes back up and stays there, and a row is dragged as before.
            panel_left, panel_top, panel_width, _ = pc2.panel_at()
            pc2.cmd("xdotool", "mousemove", str(panel_left + panel_width // 2), str(panel_top + 350), "click", "--repeat", "40", "--delay", "20", "4")
            await asyncio.sleep(2)
            h.picture(pc2, "f3-wheel-after-tab")
            first, third = pc2.find(short(waiting[1])), pc2.find(short(waiting[3]))
            assert first and third, "the wheel does not go up, or the list went back to the row with the keyboard"
            pc2.drags(first, third)
            await until("dragged by the guest", lambda: h.queue(pc)[2:5] == [waiting[2], waiting[3], waiting[1]], 12)
            h.picture(pc2, "f3-drag-after-tab")
        pc2.looks_for("copper")
        # (The last one found is below the fold at 820x560: in sight once Tab is at its buttons.)
        lowest = lowest or max((place[1], title) for title in found if (place := pc2.find(title, box=in_find())))[1]
        came = next((count for count in range(31) if pc2.find(lowest, box=in_find()) or pc2.key("Tab")), None)
        took[f"found {size[0]}"] = came
        if came is None:
            missing.append(f"{size[0]}: {lowest!r}, the last one found, never comes into sight by Tab")
        elif size[0] == 820 and not came:
            missing.append(f"NOT PROVED: at 820 {lowest!r}, the last one found, is in sight before any press of Tab")
        h.picture(pc2, "f3-tab-end-of-found")
        pc2.press("Queue")
        pc2.key("Tab", "from a row of Find that is gone")
        await asyncio.sleep(0.5)
        h.picture(pc2, "f3-tab-after-the-page-changed")
        pc2.out_of_the_panel()
        took[f"cover {size[0]}"] = next((count for count in range(1, 150) if pc2.key("Tab") or pc2.cover_has_keys()), None)
        if took[f"cover {size[0]}"] is None:
            missing.append(f"{size[0]}: the bar's cover is never come to by Tab")
            continue
        h.picture(pc2, "f3-cover-keys")
        before = pc2.page_shown()
        pc2.key("Return", "the cover")
        await asyncio.sleep(1.5)
        h.picture(pc2, "f3-cover-opened")
        assert not alike(before, pc2.page_shown()), "Return on the cover opened nothing"
        assert pc2.cover_has_keys(), "the keyboard left the cover"
        pc2.key("Return", "the cover, again")
        await asyncio.sleep(1.5)
        assert alike(before, pc2.page_shown()), "Return on the cover did not close Now Playing"
        assert pc.sounding(1), "the host's music stopped"
    pc2.resize(1143, 746)
    h.figures["presses of Tab"] = took
    # The Jam ends while the keyboard is at the cover (which had it last, at 820x560): Space is this PC's own player's then.
    pc2.press("Queue")
    pc2.out_of_the_panel()
    assert next((True for _ in range(150) if pc2.key("Tab") or pc2.cover_has_keys()), False), "the cover is not come to again"
    jam_open(h, pc)
    h.ends(pc)
    assert until_true(lambda: not pc2.inside(), 8) and not pc2.sounding(1), "still in, or its own music began by itself"
    h.picture(pc2, "f3-ended-at-the-cover")
    pc2.key("space", "play its own")
    await h.sounds(pc2, "Glass Harbour")
    pc2.key("space", "pause its own")
    h.silent(pc2, "paused by the same key")
    assert not missing, "; ".join(missing)
    return f"presses of Tab: {took}; the wheel and a drag as before; the cover opens Now Playing and closes it; ended there, Space plays its own music"


@scene
async def the_host_changes_song(h):
    """What a guest's button shows while the host goes from one song to the next: read many times a second, in the bar
    and in the mini player, with a song the music server gives at once and with one it keeps back for a second (or a
    fast PC would prove nothing); a pause, shown at once; and that a browser guest's page doesn't say Paused meanwhile."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(h.emptied, pc)   # (and nothing kept of the songs: one held back is really waited for)
    holds = kept_back(h, "Hour Three", "Glass Lantern")
    left, top = pc2.PLACE
    wrong, seen = [], h.figures.setdefault("a change of song", {})

    async def goes_on(face, where, title):
        async def next_song():
            pc.key("ctrl+Right", "next, at the host")
            if title in holds:
                await asyncio.sleep(1.2)
                assert not pc.sounding(0.5), f"NOT PROVED: {title} was held back, and the host sounds"
                holds[title].unlink()
        looks = await face.watched(7, next_song)
        await h.sounds(pc, title)
        plays = [ms for ms, play in looks if play]
        seen[f"{where}, {title}" + (", held back" if title in holds else "")] = {"looks": len(looks), "of them ▶": len(plays), "from-to ms": plays[:1] + plays[-1:]}
        if plays:
            wrong.append(f"{where}, {title}: ▶ in {len(plays)} of {len(looks)} looks, {plays[0]} to {plays[-1]} ms after the press")
    try:
        link = await h.begins()
        async with phones(h, link, ["Jo"], allowed=("violates", "Content Security", "eval")) as (jo,):
            pc.key("Escape")
            bar = await Face(h).learns()
            await jo.page.evaluate("""() => { window.said = []; const at = document.getElementById("heard"), began = performance.now();
                new MutationObserver(() => window.said.push([Math.round(performance.now() - began), at.textContent])).observe(at, {childList: true, characterData: true, subtree: true}); }""")
            await goes_on(bar, "bar", "Hour Two")
            await goes_on(bar, "bar", "Hour Three")
            seen["a browser's page over those two, (ms, words)"] = words = await jo.page.evaluate("window.said")
            if any(word == "Paused" for _, word in words):
                wrong.append("a browser's page says Paused between them")
            # Another album at the host. (No song is shown meanwhile, and the button is grey: looked at, not judged.)
            await asyncio.to_thread(pc.open_album, "Glasswork")

            async def another():
                pc.click((322, 296), "Play Glasswork")
            looks = await bar.watched(5, another)
            seen["another album"] = {"looks": len(looks), "of them ▶": sum(1 for _, play in looks if play)}
            await h.sounds(pc, "Glass Harbour")
            pc2.plays("Glass Harbour")
            pc2.click((left + pc2.size[0] - 96, top + pc2.size[1] - 64), "Mini player")
            little = wait_for(pc2.little, 8, 0.5)
            assert little, "no mini player"
            await asyncio.sleep(1)
            pc.key("Escape")
            await goes_on(await Face(h, little[1] + 247, little[2] + 96).learns(), "mini player", "Glass Lantern")
            h.picture(pc2, "f3-mini")
            pc2.full()

            # A pause is one at once, and so is its end.
            async def space():
                pc.key("space", "at the host")
            for play, what in ((True, "a pause"), (False, "its end")):
                looks = await bar.watched(4, space)
                first = next((ms for ms, is_play in looks if ms > 0 and is_play is play), None)
                seen[f"{what}, ms until it is shown"] = first
                if first is None or first > 1500:
                    wrong.append(f"{what} at the host shown after {first} ms")
                h.picture(pc2, "f3-host-" + what.replace(" ", "-"))
            h.silent(pc2, "its own music, in a Jam")
    finally:
        for hold in holds.values():
            hold.unlink(missing_ok=True)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    assert not wrong, f"{'; '.join(wrong)}. {seen}"
    return f"❚❚ all through, in the bar and in the mini player, and a pause shown at once; {seen}"


@scene
async def a_browsers_page_follows_the_host(h):
    """The browser guest's own page, by its words and their times: a pause at the host and its end are there at once, twice;
    and at the end of the host's queue "Paused" comes when a song on its way would have had its three seconds."""
    pc = h.pc
    await asyncio.to_thread(pc.open_album, "Glasswork")
    pc.play_row("Glass Meadow")
    await h.sounds(pc, "Glass Meadow")
    link = await h.starts(pc)
    pc.key("Escape")
    seen, wrong = h.figures.setdefault("a browser's page", {}), []
    async with phones(h, link, ["Jo"], allowed=("violates", "Content Security", "eval")) as (jo,):
        await jo.shown("Glass Meadow")
        await jo.page.evaluate("""() => { window.said = []; const [heard, told] = ["heard", "told"].map(id => document.getElementById(id));
            const look = () => { const now = [heard.textContent, told.textContent], was = window.said.at(-1);
                if (!was || was[1] !== now[0] || was[2] !== now[1]) window.said.push([Date.now(), ...now]); };
            look(); new MutationObserver(look).observe(document.getElementById("playing"), {childList: true, characterData: true, subtree: true}); }""")

        async def after(began, words, title, seconds):
            """When the page said this of that song, in ms from `began`; None if it never did."""
            def there(said):
                return next((round(ms - began) for ms, heard, told in said if ms >= began and heard == words and told.startswith(title)), None)
            end = time.monotonic() + seconds
            while (ms := there(await jo.page.evaluate("window.said"))) is None and time.monotonic() < end:
                await asyncio.sleep(0.2)
            return ms
        await asyncio.sleep(3)
        for words, what in (("Paused", "a pause at the host"), ("Now playing", "its end")) * 2:
            began = time.time() * 1000
            pc.key("space", what)
            ms = await after(began, words, "Glass Meadow", 6)
            seen.setdefault(what + ", ms after the key", []).append(ms)
            if ms is None or ms > 1500:
                wrong.append(f"{what} on the page after {ms} ms")
            await asyncio.sleep(4)
        await jo.look("s1-page-playing")
        began = time.time() * 1000
        pc.nearly_over("Glass Meadow")
        changed = await after(began, "Now playing", "Glass Harbour", 30)
        assert changed is not None, f"the queue did not end: {await jo.page.evaluate('window.said')}"
        paused = await after(began, "Paused", "Glass Harbour", 8)
        late = seen["Paused after the first song is back, at the end of the queue, ms"] = paused and paused - changed
        assert not pc.sounding(1), "NOT PROVED: the host plays on"
        await jo.look("s1-page-end-of-the-queue")
        if late is None or not 2_500 <= late <= 4_000:
            wrong.append(f"Paused {late} ms after the end of the queue")
        seen["all it said"] = [[round(ms - began), *rest] for ms, *rest in await jo.page.evaluate("window.said")]
    jam_open(h, pc)
    h.ends(pc)
    assert not wrong, f"{'; '.join(wrong)}. {seen}"
    return f"{seen}"


@scene
async def back_to_a_paused_song(h):
    """The host's own song is paused part way; a guest's request is played by the press, and then the host's song goes on
    from where it was, kept back by the music server a second, while another request comes in: the guest's button is ❚❚ all
    through. Then the host picks another album, and it is ❚❚ then too."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(h.emptied, pc)
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    await asyncio.sleep(8)
    pc.key("space", "pause")
    h.silent(pc, "paused part way")
    # (Before the Jam: only then does the host's panel offer to play the first request. No guest is told of that song yet.)
    link = await h.starts(pc)
    pc2.joins(link)
    pc2.hears("You can choose", "The host is choosing", "The queue is empty")
    h.steers()
    jo = await h.guest(link, "Jo")
    same(await h.wants(jo, "Copper Two"), "added", "asked for")
    assert until_true(lambda: pc.sees("1 request"), 8), "the host has no request"
    pc.click((1025, 175), "Requests")   # (with its number beside it, it is not read)
    pc.press("Play first request")
    await h.sounds(pc, "Copper Two")
    pc2.plays("Copper Two")
    pc.key("Escape")
    face = await Face(h).learns()
    # (Not from what the app keeps of it: it is waited for.)
    shutil.rmtree(pc.profile() / "cache" / "songs", ignore_errors=True)
    hold = kept_back(h, "Hour One")["Hour One"]
    wrong, seen = [], h.figures.setdefault("back to a paused song", {})

    def judged(what, looks, since):
        plays = [ms for ms, play in looks if play]
        seen[what] = {"looks": len(looks), "of them ▶": len(plays), "from-to ms": plays[:1] + plays[-1:],
                      "Jo was told (song, sounding, place)": [((v["now"] or {}).get("title"), (v["now"] or {}).get("sounding"), (v["now"] or {}).get("position_ms"))
                                                              for _, word, v in jo.said[since:] if word == "view"]}
        if plays:
            wrong.append(f"{what}: ▶ in {len(plays)} of {len(looks)} looks, {plays[0]} to {plays[-1]} ms after the press")
    try:
        async def goes_on():
            pc.key("ctrl+Right", "next, at the host")
            await asyncio.sleep(0.3)
            asking = asyncio.create_task(h.wants(jo, "Copper Three"))
            await asyncio.sleep(1.2)
            seen["silent meanwhile"] = not pc.sounding(0.5)
            hold.unlink()
            same(await asking, "added", "asked for meanwhile")
        since = len(jo.said)
        looks = await face.watched(8, goes_on)
        judged("back to the paused song", looks, since)
        await h.sounds(pc, "Copper Three" if pc2.title().startswith("Copper Three") else "Hour One")
        h.picture(pc2, "f4-back-to-the-paused-song")
        await asyncio.to_thread(pc.open_album, "Glasswork")

        async def another():
            pc.click((322, 296), "Play Glasswork")
        since = len(jo.said)
        judged("another album", await face.watched(5, another), since)
        await h.sounds(pc, "Glass Harbour")
        pc2.plays("Glass Harbour")
        h.picture(pc2, "f4-another-album")
    finally:
        hold.unlink(missing_ok=True)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    assert not wrong, f"{'; '.join(wrong)}. {seen}"
    return f"❚❚ all through: {seen}"


@scene
async def pressed_while_a_song_loads(h):
    """The host's next song is kept back by the music server: the host pauses it meanwhile, and then a guest does. It stays
    paused both times when it has come, the guest's button is ▶ within its few seconds, and one press then plays it."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(h.emptied, pc)
    holds = kept_back(h, "Hour Two", "Hour Three")
    took = {}
    try:
        await h.begins()
        pc.key("Escape")
        face = await Face(h).learns()
        for title, who in (("Hour Two", "the host"), ("Hour Three", "the guest")):
            pc.key("ctrl+Right", "next, at the host")
            await asyncio.sleep(1)
            assert not pc.sounding(0.5), f"NOT PROVED: {title} was held back, and the host sounds"
            pc2.plays(title)
            if who == "the host":
                pc.key("space", "pause, at the host")
            else:
                shown = await face.turns(False, 0.5)
                assert shown is not None, "the guest's button is not ❚❚ while the song loads"
                pc2.on_bar(0, "Pause")
            took[f"▶ after {who}'s pause, s"] = shown = await face.turns(True, LATE)
            h.picture(pc2, "f3-paused-while-it-loads-" + who.replace(" ", "-"))
            assert shown is not None, f"❚❚ still, {LATE} s after {who} paused a song that loads"
            holds[title].unlink()
            await asyncio.sleep(4)
            assert not pc.sounding(1) and pc.song() is None, f"{title} played when it came, though {who} had paused it"
            assert await face.turns(True, 0.5) is not None, "the button does not say that it is paused"
            pc2.on_bar(0, "Play")
            await h.sounds(pc, title)
            assert await face.turns(False, 3) is not None, "the button does not say that it plays"
    finally:
        for hold in holds.values():
            hold.unlink(missing_ok=True)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"paused both ways while it loads, and quiet when it has come; begun by the guest's one press; {took}"


@scene
async def songs_that_will_not_load(h):
    """The music server refuses one song: the host goes on to the next, and so does the guest. It refuses three running:
    the host gives up, the guest's button is ▶ within its few seconds, and one press plays once they can be had."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(h.emptied, pc)
    songs, took = rig.song_ids(h.run), {}
    refusals = {title: h.run.controls / f"refuse-{songs[title]}" for title in ("Hour Two", "Glass Harbour", "Glass Lantern", "Glass Meadow")}
    for refusal in refusals.values():
        refusal.touch()
    try:
        await h.begins()
        pc.key("Escape")
        face = await Face(h).learns()
        looks = await face.watched(8, lambda: asyncio.to_thread(pc.key, "ctrl+Right", "next, at the host"))
        await h.sounds(pc, "Hour Three", 30)
        pc2.plays("Hour Three")
        plays = [ms for ms, play in looks if play]
        took["one refused, ▶ from-to ms"] = plays[:1] + plays[-1:]
        assert await face.turns(False, 2) is not None, "the button does not say that the next one plays"
        await asyncio.to_thread(pc.open_album, "Glasswork")
        pc.click((322, 296), "Play Glasswork")
        began = time.monotonic()
        assert until_true(lambda: pc2.title().startswith("Glass Meadow"), 60), f"the host did not come to its last: {pc2.title()!r}"
        took["the third refused after, s"] = round(time.monotonic() - began, 1)
        took["▶ after that, s"] = shown = await face.turns(True, LATE + 6)   # (each is tried again before it is given up)
        h.picture(pc2, "f3-gave-up")
        assert shown is not None, "❚❚ still, with the host stopped"
        assert not pc.sounding(1), "the host sounds"
        for refusal in refusals.values():
            refusal.unlink()
        pc2.on_bar(0, "Play")
        assert until_true(lambda: pc.sounding(1), 15), "the guest's Play did nothing at the host"
        took["then played"] = pc.song()
        assert await face.turns(False, 3) is not None, "the button does not say that it plays"
    finally:
        for refusal in refusals.values():
            refusal.unlink(missing_ok=True)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"one refused is passed over; after three the host stops, ▶ is shown, and one press plays; {took}"


@scene
async def the_end_of_the_hosts_queue(h):
    """The host's last song ends, and the host stands stopped at its first; and its sleep timer stops it at a song's end:
    the guest's button is ▶ within its few seconds, and one press then plays. Pressed before that it is a pause that is
    there already: ▶ at once, and the host stays quiet."""
    pc, pc2 = h.pc, h.pc2
    took = {}
    await asyncio.to_thread(pc.open_album, "Glasswork")
    pc.play_row("Glass Meadow")
    await h.sounds(pc, "Glass Meadow")
    link = await h.starts(pc)
    pc2.joins(link)
    h.steers()
    pc2.plays("Glass Meadow")
    pc.key("Escape")
    face = await Face(h).learns()

    def ends(title):
        pc.nearly_over(title)
        time.sleep(1.2)   # (it may be quiet for a moment as it goes there)
        assert until_true(lambda: not pc.sounding(0.7), 25), f"{title} does not end"
    for early in (False, True):
        ends("Glass Meadow")
        pc2.plays("Glass Harbour")
        if early:
            assert await face.turns(False, 0.5) is not None, "NOT PROVED: ▶ already, so nothing to press before it"
            pc2.on_bar(0, "Pause, that is there already")
        what = "pressed before that, ▶ after, s" if early else "▶ after the last song's end, s"
        took[what] = shown = await face.turns(True, 1.5 if early else LATE)
        h.picture(pc2, "f3-end-of-the-queue")
        assert shown is not None, "❚❚ still, with the host at the end of its queue"
        await asyncio.sleep(2)
        assert not pc.sounding(1), "the host began by itself, or by a pause"
        pc2.on_bar(0, "Play")
        await h.sounds(pc, "Glass Harbour")
        if not early:   # (its last song again)
            await asyncio.to_thread(pc.open_album, "Glasswork")
            pc.play_row("Glass Meadow")
            await h.sounds(pc, "Glass Meadow")
            pc2.plays("Glass Meadow")
            pc.key("Escape")
    # The sleep timer, at the end of a song with one after it.
    for x in (878, 844):
        pc.click((x, 712), "Sleep timer")   # (the Jam's strip under the bar puts it so much higher)
        place = wait_for(lambda: pc.words("End of this song"), 3, 0.5)
        if place:
            break
        pc.key("Escape")
    assert place, "no sleep timer"
    pc.click(place, "End of this song")
    await asyncio.sleep(1)
    ends("Glass Harbour")
    pc2.plays("Glass Lantern")
    took["▶ after the sleep timer, s"] = shown = await face.turns(True, LATE)
    h.picture(pc2, "f3-sleep-timer-at-the-host")
    assert shown is not None, "❚❚ still, with the host stopped by its sleep timer"
    await asyncio.sleep(2)
    assert not pc.sounding(1), "the host went on"
    pc2.on_bar(0, "Play")
    await h.sounds(pc, "Glass Lantern")
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"stopped at the end of the queue and by the sleep timer, shown so, and begun by one press: {took}"


@scene
async def a_server_never_reached(h):
    """A Jam's server that is not there: that is said, and not that a connection was lost; the link and the name stay.
    One that opens the line and is gone before it is in: that is a connection lost."""
    pc2 = h.pc2
    words, was = "server can't be reached", "connection was lost"
    dead, port, said, took = "/jam/" + "0f" * 24, h.run.nexus_front, {}, {}
    await asyncio.to_thread(pc2.play_album, "Glasswork")
    await h.sounds(pc2, "Glass Harbour")

    async def tries(what, link):
        # (First other words in their place, so that none is read that an earlier try left.)
        pc2.door()
        pc2.fills("Jam link", "hello")
        pc2.fills("Your name", "Sam")
        pc2.key("Return")
        pc2.hears("a Jam link", seconds=6)
        assert not pc2.says(words) and not pc2.says(was), f"the words of the last try stay: {[row[0] for row in pc2.panel()]}"
        pc2.fills("Jam link", link)
        pc2.key("Return")
        began = time.monotonic()
        said[what] = wait_for(lambda: next((one for one in (words, was) if pc2.says(one)), None), 25, 0.5)
        took[what] = round(time.monotonic() - began, 1)
        h.both_sizes(pc2, "f3-unreached-" + what.replace(" ", "-"))
        pc2.resize(1143, 746)
        assert pc2.sounding(1), f"its own music stopped: {what}"
        if said[what] == words:
            assert pc2.says("Jam link"), "the boxes are gone"
    await tries("no such name", "https://nowhere.example.org" + dead)
    for what, breaks in (("refused", h.relay.refuse), ("taken and closed", h.relay.cut), ("no answer", h.relay.hang)):
        breaks(port)
        try:
            await tries(what, h.front.origin + dead)
        finally:
            h.relay.mend(port)
    rig.stop_backend(h.run)
    try:
        await tries("502", h.front.origin + dead)
        over = opens_and_is_gone(h.run.backend)
        try:
            await tries("opened and gone", h.front.origin + dead)
        finally:
            over()
    finally:
        rig.start_backend(h.run)
    pc2.out_of_the_panel()
    pc2.key("space", "pause its own")
    same(said, {what: was if what == "opened and gone" else words for what in said}, "what was said")
    return f"said after so many seconds: {took}, and of the last alone that the connection was lost; its own music played on"


@scene
async def a_paused_host_with_a_song_waiting(h):
    """Joined while the host's song is paused and one more waits. (One, so that the answer to joining is under the
    1,000 bytes of which Wine holds a message until the next one comes; with three it cannot be walked here.)"""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc.play_album, "Long Hours")
    await h.sounds(pc, "Hour One")
    for title in ("Hour Two", "Hour Three"):
        pc.key("ctrl+Right", "next")
        await h.sounds(pc, title)
    link = await h.starts(pc)
    pc.key("Escape")
    pc.key("space", "pause, at the host")
    h.silent(pc, "paused at the host")
    took = pc2.joins(link)
    pc2.plays("Hour Three")
    assert until_true(lambda: pc2.find("Hour Four"), 8), "what waits is not shown"
    await asyncio.sleep(12)
    assert pc2.inside() and not pc2.sees("connection was lost") and not pc.sounding(1), "not in, or the host was begun"
    h.both_sizes(pc2, "f3-paused-host")
    pc2.resize(1143, 746)
    h.steers()
    pc2.on_bar(0, "Play")
    await h.sounds(pc, "Hour Three")
    pc2.row("Hour Four", "1")
    await h.sounds(pc, "Hour Four")
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"in after {took} s, the song and the one waiting shown; begun by the guest, and then the one that waited"


@scene
async def a_radio_asks_first(h):
    """A song's radio from its own page, with songs like it on its own server: asked, Stay leaves the host alone, and
    Leave and play plays it here. (The kit's Navidrome may ask nobody what is alike: the music gate answers.)"""
    pc, pc2 = h.pc, h.pc2
    songs = [song for song in rig.subsonic(h.second, "search3", query="Copper", songCount=20)["searchResult3"]["song"] if song["title"].startswith("Copper")]
    answer = h.second.controls / "answer-getSimilarSongs2"
    answer.write_text(json.dumps({"subsonic-response": {"status": "ok", "version": "1.16.1", "similarSongs2": {"song": songs}}}))
    try:
        await h.begins()
        before = h.queue(pc)

        async def radio():
            await asyncio.to_thread(pc2.open_album, "Glasswork")
            row = pc2.find_on_page("Glass Lantern", box=(280, 330, 830, 690))
            assert row, "no Glass Lantern on the page"
            pc2.cmd("xdotool", "mousemove", *pc2.at(row), "click", "3")
            entry = wait_for(lambda: pc2.words("radio", box=(300, 130, 1100, 780)), 6, 0.5)
            assert entry, "no radio in the song's menu"
            pc2.click(entry, "the song's radio")
            assert wait_for(lambda: pc2.asks("Leave the Jam and play here"), 15, 0.5), "not asked"
        await radio()
        h.both_sizes(pc2, "f3-radio-asks")
        pc2.resize(1143, 746)
        pc2.key("Escape", "Stay")
        await asyncio.sleep(3)
        assert pc2.inside() and pc.sounding(1) and not pc2.sounding(1), "Stay did not stay"
        same(h.queue(pc), before, "the host's queue, after Stay")
        await radio()
        pc2.key("Tab", "Stay")
        pc2.key("Tab")
        pc2.key("Return", "Leave and play")
        assert until_true(lambda: pc2.sounding(1), 20), "the radio did not begin here"
        assert not pc2.inside(), "still in the Jam"
        own = h.queue(pc2)
        assert any(title.startswith("Copper") for title in own), f"not the radio's songs: {own}"
        assert pc.sounding(1), "the host's music stopped"
        same(h.queue(pc), before, "the host's queue, after it left")
        h.picture(pc2, "f3-radio-here")
        pc2.out_of_the_panel()
        pc2.key("space", "pause its own")
    finally:
        answer.unlink()
    jam_open(h, pc)
    h.ends(pc)
    return "asked; Stay changed nothing; Leave and play plays the radio here and leaves the host's music alone"


def signs_out(copy):
    """From Settings, and its question."""
    copy.key("Escape")
    settings_tab(copy, "Account")
    out = None
    for _ in range(12):
        out = copy.words("Sign out", box=(260, 130, 1143, 700))
        if out:
            break
        copy.cmd("xdotool", "mousemove", "700", "420", "click", "5")
        time.sleep(0.4)
    assert out, "no Sign out"
    copy.click(out, "Sign out")
    time.sleep(1)
    copy.key("Tab")
    copy.key("Return", "Sign out (the question)")


@scene
async def another_person_signs_in(h):
    """Signed out in a Jam, and somebody else signs in on the same PC: gone at the host at once; nothing of the last
    person's Jam is theirs; and they join by the link as themselves."""
    pc, pc2 = h.pc, h.pc2
    rig.another_account(h.second, "gannet")
    name = "Quillfeather"
    link = await h.begins(name=name)
    pc.press("People")
    assert until_true(lambda: pc.says(name), 8), "the host does not see it"
    await asyncio.to_thread(signs_out, pc2)
    assert until_true(lambda: not pc.says(name), 10), "the host still sees it, ten seconds after it signed out"
    await asyncio.to_thread(pc2.sign_in, "gannet")
    try:
        assert not pc2.inside() and not pc2.sounding(1), "in the Jam, or sounding, for the next person"
        assert not pc2.sees("You left the Jam") and not pc2.sees("In a Jam"), "the last person's Jam is spoken of"
        pc2.door()
        h.both_sizes(pc2, "f3-door-another-person")
        pc2.resize(1143, 746)
        assert pc2.says("Gannet"), f"not their own name: {[row[0] for row in pc2.panel()]}"
        assert not pc2.says("http") and not pc2.says(name) and not pc2.says("Wren"), f"the last person's: {[row[0] for row in pc2.panel()]}"
        pc2.joins(link, "Gannet")
        pc2.plays("Hour One")
        assert until_true(lambda: pc.says("Gannet"), 8) and not pc.says(name), "the host does not see them as themselves"
        h.picture(pc, "f3-host-sees-another-person")
        assert not pc2.says("Take back"), "something waiting is said to be theirs"
        await asyncio.to_thread(signs_out, pc2)
        assert until_true(lambda: not pc.says("Gannet"), 10), "the host still sees them"
    finally:
        if pc2.words("Sign in to Nexus Music"):
            await asyncio.to_thread(pc2.sign_in)
    jam_open(h, pc)
    h.ends(pc)
    return "gone at the host at once; the next person's join page is their own, and they are in as themselves"


async def its_own_server_has_jams(h):
    """(With --second-jams alone.) Joined from beside its own start page; in a Jam it offers no start, and hosting no way in."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc2.play_album, "Glasswork")
    await h.sounds(pc2, "Glass Harbour")
    pc2.side("Jam")
    assert until_true(lambda: pc2.says("Start a Jam"), 10), "no Jams on its own server"
    h.both_sizes(pc2, "w1-own-start-page")
    pc2.resize(1143, 746)
    await h.begins()
    assert not pc2.sees("Start a Jam"), "Start a Jam, in one"
    h.both_sizes(pc2, "w1-in-with-jams-of-its-own")
    pc2.resize(1143, 746)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    pc2.key("Escape")
    pc2.side("Jam")
    # (Not h.starts, which reads the new link where it passes the first server.)
    assert until_true(lambda: pc2.says("Before you start"), 8), "not back at its own start page"
    pc2.press("Start a Jam")
    # (The code's squares spoil the reading of everything about them: read above them, then hidden.)
    left, top, width, _ = pc2.panel_at()
    assert until_true(lambda: pc2.says("Anyone you give this link", (left, top, width, 275)), 15), "its own Jam did not start"
    pc2.press("Hide code", box=(left, top, width, 275))
    time.sleep(0.5)
    assert pc2.says("Anyone you give this link") and not pc2.says("Join a Jam"), "a way in beside its own Jam, or the panel could not be read"
    h.picture(pc2, "w1-hosting-on-its-own")
    pc2.key("ctrl+shift+d", "Connect")
    assert wait_for(lambda: pc2.says("Connect"), 8, 0.5), "no Connect"
    h.picture(pc2, "w1-connect-while-hosting")
    assert not pc2.says("Join a Jam") and not pc2.says("Start a Jam"), "a way in from Connect while hosting"
    pc2.key("Escape")
    jam_open(h, pc2)
    h.ends(pc2)
    return "joined from beside its own start page; while hosting no way in is offered, in the panel or in Connect"


def homes_end(runs, places, keep=""):
    """The host's home and the joining copy's (each of its own server's run), deleted or left: the line for the hand-in."""
    return "; ".join(homes.end_of_walk([(what, run.homes)], run.slice, places, keep)
                     for what, run in zip(("the host's PC", "the joining PC"), runs, strict=True))


async def main():
    words = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    words.add_argument("--windows", type=Path)
    words.add_argument("--image", default="")
    words.add_argument("--only", default="")
    words.add_argument("--shots", type=Path)
    words.add_argument("--chromium", default="")
    words.add_argument("--second-jams", action="store_true", help="the joining copy's own server offers Jams too: that scene alone")
    words.add_argument("--keep", action="store_true", help="leave it all up (and --only again finds it so)")
    words.add_argument("--keep-homes", action="store_true", help="stop it all, but leave the copies' homes for three days")
    words.add_argument("--down", action="store_true")
    asked = words.parse_args()
    name = os.environ.get("NEXUS_SLICE", "jam-w1")
    root = Path.home() / ".cache" / f"nexus-walk-joining-{name}"
    run = Run(slice=name, root=root, server_image=asked.image, jams=True)
    second = Second(slice=name + "-b", base=run.base + 40, root=root, server_image=asked.image, jams=asked.second_jams)
    run.run_dir, second.run_dir = root / "state", root / "state-b"
    front.certificate(run)
    house = Rooms(run, second, asked.windows or Path("none"), asked.shots)
    house.chromium = asked.chromium

    def down():
        for copy in (house.pc, house.pc2):
            copy.close()
        for one in (run, second):
            rig.down(one)
        ends("kept (--keep-homes)" if asked.keep_homes else "")

    def ends(keep):
        print(homes_end((run, second), homes.Places(), keep), flush=True)
    if asked.down:
        down()
        return 0
    if asked.shots:
        asked.shots.mkdir(parents=True, exist_ok=True)
    rows = []
    house.relay = Relay([run.nexus_front, second.nexus_front])
    try:
        if house.pc.running():
            house.pc.attach(), house.pc2.attach()
            for copy in (house.pc, house.pc2):
                if copy.words("Sign in to Nexus Music"):   # (a scene stopped between signing out and in)
                    copy.sign_in()
            house.over()
            offline(house.pc2, False)
        else:
            for one in (run, second):
                rig.down(one)
                (one_of_its_own if one is second else a_cover)(one)
                rig.up(one)
            (run.controls / "every-frame").touch()
            for copy in (house.pc, house.pc2):
                copy.start()
                copy.sign_in()
                assert until_true(lambda: (copy.library_copy() or (0,))[0] == sum(1 for _ in library.songs()), 90), f"{copy.device_name} has no library"
        wanted = set(filter(None, asked.only.split(",")))
        for work in [its_own_server_has_jams] if asked.second_jams else SCENES:
            if wanted and work.__name__ not in wanted:
                continue
            began = time.monotonic()
            for copy in (house.pc, house.pc2):
                copy.resize(1143, 746)
            try:
                said, good = await work(house), True
            except Exception as error:  # noqa: BLE001 - a scene that fails in any way has failed
                line = next((f.lineno for f in reversed(traceback.extract_tb(error.__traceback__)) if f.filename.endswith("joining.py")), 0)
                said, good = f"{type(error).__name__}: {error} (joining.py:{line})", False
                if asked.shots:
                    for copy in (house.pc, house.pc2):
                        copy.shot(asked.shots / f"failed-{work.__name__}-{copy.label}.png")
            house.let_go()
            rows.append(good)
            print(f"{'PASS' if good else 'FAIL'}  {work.__name__} ({time.monotonic() - began:.0f} s): {said}", flush=True)
            if not good:
                house.relay.mend(run.nexus_front)
                try:
                    house.over()
                    offline(house.pc2, False)
                except AssertionError as error:
                    print(f"      (left as it is: {error})"[:400], flush=True)
        print(json.dumps(house.figures))
        print(f"scenes: {rows.count(True)} passed, {rows.count(False)} failed")
    finally:
        if asked.keep:
            ends("left running (--keep)")
        else:
            down()
        house.relay.close()
    return 0 if rows and all(rows) else 1


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
