#!/usr/bin/env python3
"""The Windows app joining a Jam (JAM-W1): one copy hosts on one server; the other, signed in on a
**second server** that has no Jams, joins by the link; a guest's page in a real browser is there too.

    walks/jam/joining.py --windows <portable exe, --one-host --jam-guest> [--image <backend image>]
        [--only <scene>,…] [--shots <folder>] --chromium <binary> [--second-jams] [--keep] | --down

The joined copy finds every Nexus name at a relay of this walk's (127.0.0.7), so that its line to the
Jam can be cut while its own server stays. Every person, song and address is made up."""
import argparse
import asyncio
import json
import os
import shutil
import socket
import subprocess
import sys
import threading
import time
import traceback
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / "kit")]
import front  # noqa: E402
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
    """Bytes from 127.0.0.7 to the pacer, port for port; `cut` ends what is open and refuses the rest."""

    def __init__(self, ports):
        self.shut, self.open, self.listening = set(), {}, []
        for port in ports:
            listener = socket.create_server((RELAY, port))
            self.listening.append(listener)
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
            try:
                two = socket.create_connection((rig.PACER, port), timeout=5)
            except OSError:
                one.close()
                continue
            two.settimeout(None)
            self.open.setdefault(port, []).extend((one, two))
            for here, there in ((one, two), (two, one)):
                threading.Thread(target=self.carry, args=(here, there), daemon=True).start()

    @staticmethod
    def carry(here, there):
        try:
            while data := here.recv(65536):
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

    def mend(self, port):
        self.shut.discard(port)

    def close(self):
        for listener in self.listening:
            listener.close()


class Guest(Copy):
    """The copy that joins."""
    nexus_at = RELAY

    def title(self):
        """The window's title: the Jam's song while in one, seen or not."""
        self.handle = getattr(self, "handle", None) or self.window()[0]
        return self.cmd("xdotool", "getwindowname", self.handle, check=False).stdout.decode().strip()

    def start(self, *args, **kw):
        self.handle = None
        super().start(*args, **kw)

    def door(self):
        if not self.says("Jam link"):
            self.side("Jam")
        if self.run.jams and not self.says("Jam link"):   # (its own server offers Jams: the page is one press on)
            self.press("Join a Jam")
        assert until_true(lambda: self.says("Jam link"), 8), f"no join page: {[row[0] for row in self.panel()]}"

    def fills(self, label, value):
        left, _, _, _ = self.panel_at()
        place = wait_for(lambda: self.find(label), 6, 0.5)
        assert place, f"no box {label!r}"
        self.click((left + 60, place[1] + 32 - self.dy), label)
        time.sleep(0.3)
        self.key("ctrl+a")
        self.type(value)
        time.sleep(0.3)

    def foot(self):
        left, top, width, height = self.panel_at()
        return left, top + height - 130, width, 130

    def joins(self, link, name="Sam", again=False):
        """By the page: the link and a name are typed, and Join is pressed."""
        self.door()
        self.fills("Jam link", link)
        self.fills("Your name", name)
        left, top, width, height = self.foot()
        place = wait_for(lambda: next(((x, y) for text, x, y, _ in self.panel((left, top, width, height)) if "join" in text.casefold()), None), 6, 0.5)
        assert place, "no Join button"
        began = time.monotonic()
        self.cmd("xdotool", "mousemove", *place, "click", "1")
        assert until_true(lambda: self.says("In a Jam"), 20), f"not in: {[row[0] for row in self.panel()]}"
        return round(time.monotonic() - began, 1)

    def hears(self, *words, seconds=10):
        """The panel comes to say one of these."""
        assert until_true(lambda: any(self.says(one) for one in words), seconds), f"none of {words}: {[row[0] for row in self.panel()]}"

    def plays(self, title, seconds=12):
        """The Jam's song is this, by the window's title."""
        assert until_true(lambda: self.title().startswith(title), seconds), f"{title!r} is not its title: {self.title()!r}"

    def row(self, title, button="3"):
        """A row of the panel, right-clicked, or double-clicked."""
        place = wait_for(lambda: self.find(title), 8, 0.5)
        assert place, f"no row {title!r}: {[row[0] for row in self.panel()]}"
        self.note(f"row {title} button {button}")
        self.cmd("xdotool", "mousemove", *place, "click", *(["3"] if button == "3" else ["--repeat", "2", "--delay", "90", "1"]))
        time.sleep(0.8)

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

    def out_of_the_panel(self):
        """The keyboard to the window, where Space is the player's: a press on the side bar's empty foot."""
        self.click((130, 650), "the side bar's empty foot")
        time.sleep(0.2)


class Rooms(House):
    def __init__(self, run, second, exe, shots):
        super().__init__(run, exe, shots)
        self.second = second
        self.pc2 = Guest(second, exe, "pc2", "Kitchen", 1)

    async def begins(self, album="Long Hours", first="Hour One", name="Sam"):
        """The host plays an album and starts a Jam; the other copy joins it."""
        await asyncio.to_thread(self.pc.play_album, album)
        await self.sounds(self.pc, first)
        link = await self.starts(self.pc)
        took = self.pc2.joins(link, name)
        self.figures.setdefault("Join to in, s", []).append(took)
        self.pc2.plays(first)
        return link

    def over(self):
        """Whatever a scene left: the guest out, the host's Jam ended."""
        if self.pc2.running() and self.pc2.says("In a Jam"):
            self.pc2.press("Leave")
        for copy in (self.pc,):
            if copy.running() and jam_open(self, copy) is None and not copy.says("Before you start"):
                self.ends(copy)

    def silent(self, copy, what):
        assert until_true(lambda: not copy.sounding(1), 8), f"{copy.device_name} sounds: {what}"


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
    return "own music paused, and left as it was; pause, play, next and Play now on the host; none with steering off; on again mid-song"


@scene
async def finding_and_adding(h):
    """Find, its own pages, a whole list, five waiting and one taken back, beside a guest in a browser."""
    pc, pc2 = h.pc, h.pc2
    link = await h.begins()
    async with phones(h, link, ["Jo"], allowed=("violates", "Content Security", "eval")) as (jo,):
        pc2.press("People")
        pc2.hears("Jo")
        h.both_sizes(pc2, "w1-people")
        pc2.resize(1143, 746)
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
        await asyncio.to_thread(pc2.open_album, "Glasswork")
        pc2.play_row("Glass Meadow")
        await h.sounds(pc, "Glass Meadow", 25)
        assert not pc2.sounding(1), "it played here"
        # A whole list is not a Jam's: it asks.
        pc2.click((322, 296), "Play Glasswork")
        assert wait_for(lambda: pc2.asks("Leave the Jam and play here"), 6, 0.5), "no question"
        h.both_sizes(pc2, "w1-leave-question")
        pc2.resize(1143, 746)
        pc2.key("Escape", "Stay")
        assert pc.sounding(1) and not pc2.sounding(1)
        # Five waiting, and no more.
        titles = [title for title in ("Copper Four", "Copper One", "Short One", "Glass Lantern")]
        for title in titles:
            pc2.looks_for(title)
            pc2.row(title)
            pc2.picks("Add to queue")
            await until(f"{title} waits", lambda title=title: title in h.queue(pc), 12)
            await asyncio.sleep(4)
        waiting = [one for one in h.queue(pc)[1:] if one in ("Copper Two", *titles)]
        same(len(waiting), 5, "its own waiting")
        pc2.looks_for("Hour Three")
        pc2.hears("5 songs waiting")
        h.both_sizes(pc2, "w1-five")
        pc2.resize(1143, 746)
        pc2.press("Queue")
        pc2.press("Take back")
        assert until_true(lambda: len([one for one in h.queue(pc)[1:] if one in ("Copper Two", *titles)]) == 4, 12), "not taken back"
        # And for its own music it leaves, if it says so.
        await asyncio.to_thread(pc2.open_album, "Glasswork")
        pc2.click((322, 296), "Play Glasswork")
        assert wait_for(lambda: pc2.asks("Leave the Jam and play here"), 6, 0.5), "no question"
        pc2.key("Tab")
        pc2.key("Return", "Leave and play")
        await h.sounds(pc2, "Glass Harbour")
        assert pc.sounding(1), "the host's music stopped"
        await jo.so("Sam gone from the browser's list", "!document.getElementById('people').textContent.includes('Sam')")
        pc2.out_of_the_panel()
        pc2.key("space", "pause its own")
    jam_open(h, pc)
    h.ends(pc)
    return "found, added, played now from Find and from its own page; asked before a whole list; five at most, one taken back; left to play its own"


@scene
async def every_ending(h):
    """Clear, removed and in again, the link replaced, and the end: each said where the person looks."""
    pc, pc2 = h.pc, h.pc2
    link = await h.begins()
    pc2.press("Clear queue")
    assert wait_for(lambda: pc2.asks("Clear the whole queue"), 6, 0.5), "Clear did not ask"
    h.both_sizes(pc2, "w1-clear-question")
    pc2.resize(1143, 746)
    pc2.key("Tab")
    pc2.key("Return", "Clear")
    await h.queued(pc, ["Hour One"], "after the guest's Clear")
    pc2.hears("The queue is empty")
    pc.press("People")
    pc.press("Remove")
    pc2.hears("The host removed you")
    h.both_sizes(pc2, "w1-removed")
    pc2.resize(1143, 746)
    # (No way back in is offered to somebody the host removed; the link is still good, and lets in a new guest.)
    assert not pc2.says("Join again"), "Join again, after a removal"
    pc2.press("Join a Jam", box=(pc2.panel_at()[0], pc2.panel_at()[1] + 50, pc2.panel_at()[2], 200))
    pc2.joins(link)
    began = time.time()
    pc.press("Replace link")
    h.agree(pc, "Replace link", "Replace the")
    pc2.hears("This link no longer works")
    h.both_sizes(pc2, "w1-replaced")
    pc2.resize(1143, 746)
    new = await h.link(began)
    pc2.press("Join a Jam", box=(pc2.panel_at()[0], pc2.panel_at()[1] + 50, pc2.panel_at()[2], 200))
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
    assert pc2.words("The Jam has ended"), "the end is not said"
    assert not pc2.sounding(1), "its own music began by itself"
    # Ended behind Connect, which leaves the panel open under it: said all the same.
    await h.begins()
    pc2.key("Escape")
    jam_open(h, pc2)
    pc2.key("ctrl+shift+d", "Connect")
    assert wait_for(lambda: pc2.says("Connect"), 8, 0.5), "no Connect"
    h.both_sizes(pc2, "w1-connect-in-a-jam")
    pc2.resize(1143, 746)
    h.ends(pc)
    assert until_true(lambda: pc2.words("The Jam has ended"), 8), "the end is not said beside Connect"
    h.picture(pc2, "w1-ended-behind-connect")
    pc2.key("Escape")
    return "cleared by a guest who was asked first; removed and in again; replaced; ended, said with the panel closed"


@scene
async def the_line_cut(h):
    """Its line to the Jam cut for ten seconds and for three minutes: the same guest again each time."""
    pc, pc2 = h.pc, h.pc2
    await h.begins()
    for seconds in (10, 180):
        h.relay.cut(h.run.nexus_front)
        began = time.monotonic()
        pc2.hears("Reconnecting", seconds=15)
        if seconds == 10:
            h.both_sizes(pc2, "w1-reconnecting")
            pc2.resize(1143, 746)
        assert not pc2.sounding(1), "its own music, with the line lost"
        await asyncio.sleep(max(0, seconds - (time.monotonic() - began)))
        if seconds == 180:
            h.picture(pc2, "w1-three-minutes")
        h.relay.mend(h.run.nexus_front)
        began = time.monotonic()
        assert until_true(lambda: not pc2.says("Reconnecting") and pc2.says("You can choose"), 45), f"not back: {[row[0] for row in pc2.panel()]}"
        h.figures.setdefault("back after a cut, s", []).append((seconds, round(time.monotonic() - began, 1)))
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
    return "back by itself after ten seconds and three minutes, as the same guest, and steering"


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
    assert pc2.says("In a Jam"), "out of the Jam, for not being looked at"
    h.picture(pc2, "w1-seen-again")
    # The mini player, in the full window's place.
    width, height = pc2.size
    left, top = pc2.PLACE
    pc2.click((left + width - 61, top + height - 64), "Mini player")
    await asyncio.sleep(2)
    h.picture(pc2, "w1-mini")
    pc2.key("space", "pause, in the mini player")
    h.silent(pc, "paused from the mini player")
    pc2.key("space", "play, in the mini player")
    assert until_true(lambda: pc.sounding(1), 10), "not playing again"
    pc2.key("Escape")
    await asyncio.sleep(1)
    h.picture(pc2, "w1-after-mini")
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
    pc2.key("Escape")
    if pc2.says("Jam link"):
        pc2.side("Jam")
        await asyncio.sleep(1)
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
    pc2.key("ctrl+a")
    pc2.type(link)
    pc2.key("Return")
    pc2.hears("In a Jam", seconds=20)
    pc2.plays("Hour One")
    # Delete, and Delete again: two rows of the queue, one after the other.
    before = h.queue(pc)
    place = wait_for(lambda: pc2.find(before[1]), 8, 0.5)
    assert place, f"no row {before[1]!r}"
    pc2.cmd("xdotool", "mousemove", *place, "click", "1")
    pc2.key("Tab")
    h.picture(pc2, "w1-keys-on-a-row")
    pc2.key("Delete")
    await until("one gone", lambda: len(h.queue(pc)) == len(before) - 1, 12)
    await asyncio.sleep(1.5)
    h.picture(pc2, "w1-keys-after-delete")
    pc2.key("Delete")
    await until("two gone", lambda: len(h.queue(pc)) == len(before) - 2, 12)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"refused and joined by keys alone; the queue comes in the join page's place; two rows by two Deletes: {before} then {h.queue(pc)}"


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
    pc2.click((374, 296), "Shuffle, on its own page")
    await asyncio.sleep(3)
    h.picture(pc2, "w1-page-shuffle")
    same((h.queue(pc), pc.settings().get("shuffle")), (hosts, shuffled), "the host's order, after a page's Shuffle")
    assert pc2.settings().get("shuffle") != mine, "its own list's Shuffle did not change"
    pc2.click((374, 296), "Shuffle, off again")
    pc2.row_menu("Glass Lantern", "radio")
    asks = wait_for(lambda: pc2.asks("Leave the Jam and play here") or pc2.words("No similar songs"), 15, 0.5)
    h.picture(pc2, "w1-radio")
    assert asks, "neither asked nor answered"
    await asyncio.sleep(2)
    assert pc.song() == "Hour One" and pc.sounding(1), f"a radio cut off the host's song: {pc.song()}"
    asked = pc2.asks("Leave the Jam and play here")
    if asked:
        pc2.key("Escape", "Stay")
    pc2.press("Queue")
    first, third = wait_for(lambda: pc2.find(hosts[1]), 8, 0.5), wait_for(lambda: pc2.find(hosts[3]), 8, 0.5)
    pc2.note(f"drag {hosts[1]} onto {hosts[3]}")
    pc2.cmd("xdotool", "mousemove", *first, "mousedown", "1")
    for step in range(1, 9):
        pc2.cmd("xdotool", "mousemove", str(first[0]), str(int(first[1] + (third[1] - first[1] + 6) * step / 8)))
        time.sleep(0.06)
    pc2.cmd("xdotool", "mouseup", "1")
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
        assert until_true(lambda: pc2.words("The host is away"), 5), "no reason said"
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

    def switch(on):
        shown = lambda: pc2.words("Settings", box=(260, 40, 600, 130))
        if not shown():
            pc2.click((974, 32), "Settings")
        assert wait_for(shown, 8, 0.5), "no Settings"
        pc2.click((594, 154), "Storage")
        time.sleep(1)
        pc2.click((789, 231), "Offline mode")
        assert until_true(lambda: pc2.settings().get("offline") is on, 10), "it did not switch"
    await asyncio.to_thread(switch, True)
    h.picture(pc2, "w1-offline-pressed")
    said = [words for words in ("You left the Jam", "offline") if pc2.words(words)]
    assert until_true(lambda: not pc2.says("In a Jam"), 5), "still in it"
    jam_open(h, pc)
    pc.press("People")
    assert until_true(lambda: not pc.says("Sam"), 8), "the host still sees it"
    pc2.key("Escape")
    pc2.door()
    pc2.fills("Jam link", link)
    pc2.key("Return")
    pc2.hears("Offline mode is on")
    h.picture(pc2, "w1-offline-join")
    await asyncio.to_thread(switch, False)
    h.ends(pc)
    return f"out at once; said: {said}; and no way in while it is on"


def told(copy, *words, seconds=6):
    """Said beside the panel: a toast, as a person sees it (the panel's own lines do not count)."""
    left, top = copy.PLACE
    box = (left, top, copy.panel_at()[0], top + copy.size[1])
    assert until_true(lambda: any(copy.words(one, box=box) for one in words), seconds), f"none of {words} is said"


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
            pc2.press("Join a Jam", box=(pc2.panel_at()[0], pc2.panel_at()[1] + 50, pc2.panel_at()[2], 200))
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
        assert pc2.says("In a Jam"), "out of the Jam by joining over its own music"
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
        box = (left, top, pc2.panel_at()[0], top + height)
        assert until_true(lambda: not pc2.words("The host is choosing", box=box), 15), "the last one stays"
        act()
        told(pc2, "The host is choosing")
        h.picture(pc2, "w1-off-" + what)
        same(h.queue(pc), before, f"the host's queue, after {what}")
    pc2.out_of_the_panel()
    await refused("next-key", lambda: pc2.key("ctrl+Right"))
    await refused("seek-key", lambda: pc2.key("Right"))
    await refused("play-button", lambda: pc2.cmd("xdotool", "mousemove", str(left + width // 2), str(top + height - 75), "click", "1"))
    await refused("seek-bar", lambda: pc2.cmd("xdotool", "mousemove", str(left + width // 2 + 60), str(top + height - 43), "click", "1"))
    await refused("a-row", lambda: pc2.cmd("xdotool", "mousemove", *row, "click", "--repeat", "2", "--delay", "90", "1"))
    assert pc.sounding(1) and pc.song() == "Hour One", "the host's music was changed"
    pc2.row(before[2])
    h.picture(pc2, "w1-off-row-menu")
    pc2.key("Escape")
    pc2.looks_for("Copper Two")
    pc2.row("Copper Two")
    h.picture(pc2, "w1-off-found-menu")
    pc2.picks("Add to queue")
    await until("it waits", lambda: "Copper Two" in h.queue(pc), 12)
    pc2.press("Queue")
    pc2.press("Take back")
    await h.queued(pc, before[1:], "taken back")
    pc.press("People")
    pc.click(steer_switch(pc), "the Guests can steer switch")
    pc2.hears("You can choose")
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return "next, the seek keys, play, the seek bar and a row each say why and change nothing; added and taken back"


@scene
async def cleared_twice(h):
    """Two Clears in a minute, a third refused and never done later; and one confirmed with the line cut, never sent late."""
    pc, pc2 = h.pc, h.pc2
    await h.begins()

    async def refilled(first):
        await asyncio.to_thread(pc.play_album, "Copper Rooms" if first else "Long Hours")
        await until("the queue is full again", lambda: len(h.queue(pc)) > 2, 15)
        await asyncio.sleep(2)

    def clears(before=lambda: None):
        pc2.press("Clear queue")
        assert wait_for(lambda: pc2.asks("Clear the whole queue"), 6, 0.5), "Clear did not ask"
        before()
        pc2.key("Tab")
        pc2.key("Return", "Clear")
    began = time.monotonic()
    clears()
    await until("cleared", lambda: len(h.queue(pc)) == 1, 12)
    await refilled(True)
    clears()
    await until("cleared again", lambda: len(h.queue(pc)) == 1, 12)
    await refilled(False)
    clears()
    third = round(time.monotonic() - began)
    said = until_true(lambda: pc2.words("The queue can be cleared twice a minute"), 6)
    h.picture(pc2, "w1-third-clear")
    kept = h.queue(pc)
    assert third < 55, f"NOT PROVED: the third came {third} s after the first"
    assert said and len(kept) > 2, f"the third: said {bool(said)}, the queue {kept}"
    await asyncio.sleep(90)
    same(h.queue(pc), kept, "the host's queue, 90 s after a refused Clear")
    # Confirmed with the line gone.
    clears(lambda: h.relay.cut(h.run.nexus_front))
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


@scene
async def play_now_and_the_line_cut(h):
    """Play now pressed as the line goes, back after a minute: the host's song is not cut off, then or later."""
    pc, pc2 = h.pc, h.pc2
    await h.begins()
    pc2.looks_for("Copper Three")
    pc2.row("Copper Three")
    place = wait_for(lambda: pc2.words("Play now", box=(500, 30, 1160, 800)), 6, 0.5)
    assert place, "no Play now"
    h.relay.cut(h.run.nexus_front)
    pc2.click(place, "Play now")
    pc2.hears("Reconnecting", seconds=15)
    await asyncio.sleep(60)
    h.relay.mend(h.run.nexus_front)
    assert until_true(lambda: not pc2.says("Reconnecting"), 45), "not back"
    said = [one for one in ("It's up next", "That didn't go through") if until_true(lambda one=one: pc2.words(one), 3)]
    h.picture(pc2, "w1-back-after-play-now")
    for _ in range(12):
        await asyncio.sleep(10)
        assert pc.song() == "Hour One" and pc.sounding(1), f"the host's song was cut off: {pc.song()}"
    waits = "Copper Three" in h.queue(pc)
    pc2.looks_for("Copper Three")
    pc2.row("Copper Three", "1")
    await h.sounds(pc, "Copper Three", 25)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    return f"the host's song played on for two minutes after; the song waits: {waits}; said: {said}; tapped again, it plays"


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
            pc.press("Replace link")
            h.agree(pc, "Replace link", "Replace the")
        h.relay.mend(h.run.nexus_front)
        assert until_true(lambda: pc2.says("or its link was replaced") or pc2.says("The Jam has ended"), 45), f"{how}: {[row[0] for row in pc2.panel()]}"
        h.picture(pc2, f"w1-{how}-while-away")
        assert not pc2.says("Join again"), f"Join again, after it was {how}"
        assert not pc2.sounding(1), "its own music began by itself"
        if how == "replaced":
            h.ends(pc)
    return "ended, and replaced, while the line was cut: said once back, no Join again, its own music quiet"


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
        pc2.hears("A station is playing", seconds=20)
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
    pc2.hears("Waiting for the first song", "The queue is empty")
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
    assert not pc2.says("http") and not pc2.says(name) and not pc2.words("You left the Jam"), f"something of the last Jam: {[row[0] for row in pc2.panel()]}"
    same(held, [], "files that hold the link or the name")
    pc2.joins(link, name)
    assert until_true(lambda: pc.says(name), 8), "the host does not see it"
    pc2.key("Escape")
    settings_tab(pc2, "Account")
    out = None
    for _ in range(12):
        out = pc2.words("Sign out", box=(260, 130, 1143, 700))
        if out:
            break
        pc2.cmd("xdotool", "mousemove", "700", "420", "click", "5")
        time.sleep(0.4)
    assert out, "no Sign out"
    pc2.click(out, "Sign out")
    await asyncio.sleep(1)
    h.picture(pc2, "w1-sign-out-asked")
    pc2.key("Tab")
    pc2.key("Return", "Sign out (the question)")
    assert until_true(lambda: not pc.says(name), 10), "the host still sees it, ten seconds after it signed out"
    await asyncio.to_thread(pc2.sign_in, "gannet")
    pc2.door()
    h.picture(pc2, "w1-door-of-another")
    assert pc2.says("Gannet") and not pc2.says("http") and not pc2.says(name), f"the last person's: {[row[0] for row in pc2.panel()]}"
    jam_open(h, pc)
    h.ends(pc)
    return "gone from the host's list at once, both ways; nothing kept in a file; the next account's page is its own"


@scene
async def the_sleep_timer(h):
    """The sleep timer set before joining runs out in the Jam: the host plays on, and this PC is quiet afterwards."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc2.play_album, "Glasswork")
    await h.sounds(pc2, "Glass Harbour")
    for x in (844, 878, 810):
        pc2.click((x, 706), "Sleep timer")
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
    assert pc2.says("In a Jam") and not pc2.sounding(1), "out of the Jam, or sounding"
    pc2.press("Leave")
    await asyncio.sleep(3)
    assert not pc2.sounding(1.5), "its own music began by itself"
    jam_open(h, pc)
    h.ends(pc)
    return "the host played on without a gap; still in the Jam, quiet; quiet after leaving"


async def its_own_server_has_jams(h):
    """(With --second-jams alone.) Hosting and joining refuse each other, in words; and joined from beside its own start."""
    pc, pc2 = h.pc, h.pc2
    await asyncio.to_thread(pc2.play_album, "Glasswork")
    await h.sounds(pc2, "Glass Harbour")
    pc2.side("Jam")
    assert until_true(lambda: pc2.says("Start a Jam"), 10), "no Jams on its own server"
    h.both_sizes(pc2, "w1-own-start-page")
    pc2.resize(1143, 746)
    await h.begins()
    assert not pc2.words("Start a Jam"), "Start a Jam, in one"
    h.both_sizes(pc2, "w1-in-with-jams-of-its-own")
    pc2.resize(1143, 746)
    pc2.press("Leave")
    jam_open(h, pc)
    h.ends(pc)
    pc2.key("Escape")
    pc2.side("Jam")
    await h.starts(pc2)
    link = f"{h.front.origin}/jam/{'0f' * 24}"
    offered = pc2.find("Join a Jam")
    if offered:
        pc2.press("Join a Jam")
        if pc2.says("Jam link"):
            pc2.fills("Jam link", link)
            pc2.key("Return")
        assert until_true(lambda: pc2.words("hosting a Jam"), 6), "joined, or nothing said, while hosting"
        h.picture(pc2, "w1-join-while-hosting")
    jam_open(h, pc2)
    h.ends(pc2)
    return f"joined from beside its own start page; while hosting the way in is {'there and refused in words' if offered else 'not offered at all'}"


async def main():
    words = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    words.add_argument("--windows", type=Path)
    words.add_argument("--image", default="")
    words.add_argument("--only", default="")
    words.add_argument("--shots", type=Path)
    words.add_argument("--chromium", default="")
    words.add_argument("--second-jams", action="store_true", help="the joining copy's own server offers Jams too: that scene alone")
    words.add_argument("--keep", action="store_true")
    words.add_argument("--down", action="store_true")
    asked = words.parse_args()
    name = os.environ.get("NEXUS_SLICE", "jam-w1")
    root = Path.home() / ".cache" / f"nexus-walk-joining-{name}"
    run = Run(slice=name, root=root, server_image=asked.image, jams=True)
    second = Run(slice=name + "-b", base=run.base + 40, root=root, server_image=asked.image, jams=asked.second_jams)
    run.run_dir, second.run_dir = root / "state", root / "state-b"
    front.certificate(run)
    house = Rooms(run, second, asked.windows or Path("none"), asked.shots)
    house.chromium = asked.chromium

    def down():
        for copy in (house.pc, house.pc2):
            copy.close()
        for one in (run, second):
            rig.down(one)
            shutil.rmtree(one.homes, ignore_errors=True)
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
        else:
            for one in (run, second):
                rig.down(one)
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
                house.over()
        print(json.dumps(house.figures))
        print(f"scenes: {rows.count(True)} passed, {rows.count(False)} failed")
    finally:
        if not asked.keep:
            down()
        house.relay.close()
    return 0 if rows and all(rows) else 1


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
