#!/usr/bin/env python3
"""The app against a server that offers no Jams, beside another build of it against the same:
nothing of a Jam may be seen, asked for or sent, and the two must say the same things.

    walks/jam/without.py --windows <portable exe, one-host> --against <an older one> [--image <backend image>] [--shots <folder>]

Two copies on one account play, steer each other and hold a key down. Compared are the
headers the line is opened with, the words each message is made of, and every address asked of
either server. A message seen from one build only is said, and fails the walk if it or the
address has to do with a Jam."""
import argparse
import json
import os
import re
import shutil
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / "kit")]
import library  # noqa: E402
import rig  # noqa: E402
from config import Run  # noqa: E402
from windows import Windows, until_true  # noqa: E402


def one(exe, what, image, shots):
    """One build's go: what it was seen to say."""
    slice_name = os.environ.get("NEXUS_SLICE", "jam") + "-no"
    run = Run(slice=slice_name, root=Path.home() / ".cache" / f"nexus-walk-hosting-{slice_name}", server_image=image, jams=False)
    run.run_dir = run.root / what
    pc, pc2 = Windows(run, exe, "pc", "Porch"), Windows(run, exe, "pc2", "Kitchen")
    pc2.display = f":{run.base // 10 + 1}"
    try:
        rig.down(run)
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
        # Every letter with Ctrl and with Ctrl+Shift but those that close it: none opens a Jam.
        for letter in "bdegijkmnprtuy":
            for with_ in ("ctrl+", "ctrl+shift+"):
                pc2.key(with_ + letter)
        time.sleep(1)
        seen += [pc2.words("Start a Jam"), pc2.words("Before you start")]
        pc2.key("Escape")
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
        asked = set()
        for line in (run.evidence / "front.log").read_text().splitlines():
            words = line.split()
            path = re.sub(r"/[0-9a-f-]{16,}|/\d+", "/…", words[4].split("?")[0])
            asked.add(f"{words[3]} {path}")
        for line in (run.evidence / "music.log").read_text().splitlines():
            words = line.split()
            asked.add(f"{words[2]} {words[3]}")
        return dict(seen=[place for place in seen if place], asked=asked,
                    headers={" ".join(row["asked"]) for row in rows if row["event"] == "upgrade"},
                    said={(row["side"], " ".join(row["form"])) for row in rows if row["event"] == "frame"},
                    frames=sum(1 for row in rows if row["event"] == "frame" and row["side"] == "up"))
    finally:
        for copy in (pc, pc2):
            copy.close()
        rig.down(run)
        shutil.rmtree(run.homes, ignore_errors=True)


def main():
    words = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    words.add_argument("--windows", type=Path, required=True)
    words.add_argument("--against", type=Path, required=True)
    words.add_argument("--image", default="")
    words.add_argument("--shots", type=Path)
    asked = words.parse_args()
    new, old = (one(exe, what, asked.image, asked.shots) for exe, what in ((asked.windows, "new"), (asked.against, "old")))
    good = not new["seen"] and new["headers"] == old["headers"]
    print(f"opened with: {sorted(new['headers'])}" + ("" if new["headers"] == old["headers"] else f", the older with {sorted(old['headers'])}"))
    print(f"messages sent: {new['frames']} and {old['frames']}; forms {len(new['said'])} and {len(old['said'])}; addresses {len(new['asked'])} and {len(old['asked'])}")
    for kind in ("said", "asked"):
        for which, here, there in (("only this build", new, old), ("only the older", old, new)):
            for what in sorted(map(str, here[kind] - there[kind])):
                print(f"  {which}: {what}")
        good = good and not any("jam" in str(what).casefold() for what in new[kind])
    print("PASS" if good else f"FAIL {new['seen']}")
    return 0 if good else 1


if __name__ == "__main__":
    sys.exit(main())
