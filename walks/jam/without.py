#!/usr/bin/env python3
"""The app against a server that offers no Jams, beside another build of it against the same:
nothing of a Jam may be seen, asked for or sent, and the two must say and show the same things.

    walks/jam/without.py --windows <portable exe, one-host> --against <an older one> [--image <backend image>] [--shots <folder>]

Two copies on one account play, steer each other and hold a key down. Compared are the names of
all the headers the line is opened with, the words each message is made of, every address asked
of either server, how many times each was, and the Connect panel, pixel by pixel. **Any
difference fails the walk**, but in the counts of what is in `VARIES`, each with its reason."""
import argparse
import json
import os
import re
import shutil
import sys
import time
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / "kit")]
import homes  # noqa: E402
import library  # noqa: E402
import rig  # noqa: E402
from config import Run  # noqa: E402
from windows import Windows, until_true  # noqa: E402


# What is said or asked as many times as a clock or the machine has it, and not by the steps:
# (the words it is known by, why). Its count is printed; that it is there at all is compared.
# (Seen on 13 Dec 2026, in seven runs of two builds, some of one build beside itself: one to four
# more or fewer, now on this side and now on that.)
VARIES = [
    (("up sound.",), "the sound is looked at ten times a second: a gap between two songs is caught or not"),
    (("down host.",), "the server says it again for each report of the sound"),
    (("peer.payload.want",), "the other PC asks every five seconds, from when the machine had got so far"),
    (("peer.payload.do",), "a held key gives as many steps as the machine has time for"),
    (("peer.payload.already_so",), "one answer to each of those"),
    (("peer.payload.artist", "peer.payload.intends"), "what the player does: one for each ask, for each step of a held key and for a gap in the sound"),
    (("stream",), "the song after the one that plays is fetched ahead, if the next album is not there first"),
    (("getAlbum",), "a card under the pointer for 90 ms has its album read ahead, and Home may be drawn under it"),
    (("getArtist",), "the same"),
    (("ping",), "the music server is looked at once a minute while music plays (`src/playback.rs`, `tick`)"),
    (("heartbeat",), "one every thirty seconds, and how long the screen takes to be read is the machine's"),
]
# What a PC says of its player has these words or not by the moment it is said in: its whole queue
# if that was asked for, where in the song it is once the song sounds, and, when the sound breaks
# off or comes back, a short word with none of the rest. Such messages are one kind here, and each
# of these words is looked for by itself; all but `sound_notice` must be there in both. (That one
# came at 6 of 48 presses of "next" in one build and at 4 of 48 in the other, 33ca915d.)
BY_THE_MOMENT = ("peer.payload.full.", "peer.payload.applied.position_ms", "peer.payload.applied.list.", "peer.payload.applied.muted",
                 "peer.payload.applied.sound_notice")


class Copy(Windows):
    """A copy of the app, looked at where Connect is, at any size of its window."""

    def place(self, width, height):
        left, top = self.PLACE
        return left + width - 308, top + 36 + self.dy, 308, height - 36 - 96

    def connect_text_at(self, width, height):
        x, y, w, h = self.place(width, height)
        return " ".join(word[4] for row in self.ocr() for word in row if x <= word[0] <= x + w and y <= word[1] <= y + h)

    def panel_pixels(self, width, height, shot=None):
        x, y, w, h = self.place(width, height)
        where = ("import", "-window", "root", "-crop", f"{w}x{h}+{x}+{y}", "+repage")
        if shot:
            shot.write_bytes(self.cmd(*where, "png:-", check=False).stdout)
        pixels = self.cmd(*where, "-depth", "8", "rgb:-", check=False).stdout
        assert len(pixels) == w * h * 3, f"Connect at {width}x{height} was not captured: {len(pixels)} bytes, not {w * h * 3}"
        return pixels


def why_varies(what):
    return next((why for words, why in VARIES if all(word in what for word in words)), None)


def jam_by_a_letter(copy):
    """Every letter with Ctrl and with Ctrl+Shift but those that close it: none opens a Jam. What was seen of one, and
    after which: looked for after each, as the next may shut it again, and with the reader that sees a main button. One
    of them, Ctrl+Shift+D, opens Connect: read after it, or no letter came to the app and nothing was looked at."""
    place, seen, there = copy.place(1143, 746), [], []
    for letter in "bdegijkmnprtuy":
        for with_ in ("ctrl+", "ctrl+shift+"):
            copy.key(with_ + letter)
            time.sleep(0.4)
            before, there = there, copy.seen_in(place, "Start a Jam", "Before you start", "Past Jams")
            if there and not before:
                seen.append(f"after {with_}{letter}: {', '.join(there)}")
            if (with_, letter) == ("ctrl+shift+", "d"):
                assert until_true(lambda: copy.seen_in(place, "This computer"), 4), "ctrl+shift+d opened no Connect: do the letters reach the app?"
    return seen


def one(exe, what, image, shots):
    """One build's go: what it was seen to say."""
    slice_name = os.environ.get("NEXUS_SLICE", "jam") + "-no"
    run = Run(slice=slice_name, root=Path.home() / ".cache" / f"nexus-walk-hosting-{slice_name}", server_image=image, jams=False)
    run.run_dir = run.root / what
    pc, pc2 = Copy(run, exe, "pc", "Porch"), Copy(run, exe, "pc2", "Kitchen")
    pc2.display = f":{run.base // 10 + 1}"
    try:
        rig.down(run)
        shutil.rmtree(run.run_dir, ignore_errors=True)   # (else what was written last time is counted too)
        rig.up(run)
        (run.controls / "every-frame").touch()
        for copy in (pc, pc2):
            copy.start()
            copy.sign_in()
            assert until_true(lambda: (copy.library_copy() or (0,))[0] == sum(1 for _ in library.songs()), 90), "no library"
        seen = [pc.words("Jam"), pc.words("Jams")]
        pc.play_album("Long Hours")
        assert until_true(lambda: pc.song() == "Hour One", 20), f"plays {pc.song()}"
        pc2.play_album("Copper Rooms")   # (which plays on the first)
        assert until_true(lambda: pc.song() == "Copper One", 20), f"plays {pc.song()}"
        for _ in range(2):
            for key in ("Down", "Up"):
                pc2.cmd("xdotool", "keydown", f"ctrl+{key}", check=False)
                time.sleep(2)
                pc2.cmd("xdotool", "keyup", f"ctrl+{key}", check=False)
        pc.key("ctrl+Right", "next")
        assert until_true(lambda: pc.song() == "Copper Two", 20), f"plays {pc.song()}"
        seen += jam_by_a_letter(pc2)
        pc2.key("Escape")
        # Connect is another place where a Jam may be offered: the panel and what is about it.
        panels = {}
        for width, height in ((820, 560), (1143, 746)):
            pc.resize(width, height)
            pc.key("ctrl+shift+d", "Connect")
            assert until_true(lambda: "This computer" in pc.connect_text_at(width, height), 8), "no Connect"
            time.sleep(1.5)
            panels[width, height] = pc.panel_pixels(width, height, shots and shots / f"connect-{what}-{width}x{height}.png")
            pc.key("ctrl+shift+d", "close Connect")
            time.sleep(0.5)
        if shots:
            for size in ((820, 560), (1143, 746)):
                pc.resize(*size)
                pc.shot(shots / f"without-{what}-{size[0]}x{size[1]}.png")
        time.sleep(35)                   # (a heartbeat or two, and what is asked by the half-minute)
        seen += [pc.words("Jam"), pc.words("Jams")]
        for copy in (pc2, pc):
            copy.close()
        time.sleep(2)
        rows = [json.loads(line) for line in (run.evidence / "live.jsonl").read_text().splitlines()]
        frames = [row for row in rows if row["event"] == "frame"]
        asked = Counter()
        for line in (run.evidence / "front.log").read_text().splitlines():
            words = line.split()
            path = re.sub(r"/[0-9a-f-]{16,}|/\d+", "/…", words[4].split("?")[0])
            asked[f"{words[3]} {path}"] += 1
        for line in (run.evidence / "music.log").read_text().splitlines():
            words = line.split()
            asked[f"{words[2]} {words[3]}"] += 1
        return dict(seen=[place for place in seen if place], asked=asked,
                    headers=Counter(" ".join(row["names"]) for row in rows if row["event"] == "upgrade"),
                    said=Counter(f"{row['side']} {' '.join(w for w in row['form'] if not w.startswith(BY_THE_MOMENT))}" for row in frames),
                    words=Counter({f"{row['side']} {word}": 1 for row in frames for word in row["form"] if not word.endswith(".sound_notice")}), panels=panels)
    finally:
        for copy in (pc, pc2):
            copy.close()
        rig.down(run)
        print(homes.end_of_walk([("PC", run.homes)], run.slice, homes.Places()), flush=True)


def main():
    words = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    words.add_argument("--windows", type=Path, required=True)
    words.add_argument("--against", type=Path, required=True)
    words.add_argument("--image", default="")
    words.add_argument("--shots", type=Path)
    asked = words.parse_args()
    if asked.shots:
        asked.shots.mkdir(parents=True, exist_ok=True)
    new, old = (one(exe, what, asked.image, asked.shots) for exe, what in ((asked.windows, "new"), (asked.against, "old")))
    faults = [f"seen of a Jam: {place}" for place in new["seen"]]
    for kind, name in (("headers", "opening"), ("said", "message"), ("words", "word in a message"), ("asked", "address")):
        here, there = new[kind], old[kind]
        print(f"{name}: {len(here)} kinds and {len(there)}, {sum(here.values())} in all and {sum(there.values())}")
        for what in sorted(here.keys() | there.keys()):
            why = why_varies(what)
            if "jam" in what.casefold():
                faults.append(f"{name} of a Jam: {what}")
            if not here[what] or not there[what]:
                faults.append(f"{name} in {'this build' if here[what] else 'the older'} only: {what}")
            elif here[what] != there[what] and not why:
                faults.append(f"{name} {here[what]} times and {there[what]} in the older: {what}")
            elif here[what] != there[what]:
                print(f"  {here[what]} times and {there[what]}, as {why}: {what}")
    for size, pixels in new["panels"].items():
        print(f"Connect at {size[0]}x{size[1]}: {'the same' if pixels == old['panels'][size] else 'not the same'}, {len(pixels)} bytes")
        if pixels != old["panels"][size]:
            faults.append(f"Connect at {size[0]}x{size[1]} is drawn otherwise")
    for fault in faults:
        print(f"  {fault}")
    good = not faults
    print("PASS" if good else f"FAIL: {len(faults)}")
    return 0 if good else 1


if __name__ == "__main__":
    sys.exit(main())
