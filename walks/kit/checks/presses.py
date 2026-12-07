"""Presses in a row from the phone (the phone's P70, core's C50), one-host linking on: the PC
plays Long Hours, the phone follows it, and the person presses on the phone's Now Playing.

- R1 to R6: Next, Next and Next then Pause, the two fingers going down 60, 150 and 300 ms apart
  (measured on the phone), five times each. What the person meant: Next, Next skips two songs;
  Next then Pause pauses the next song; nothing said.
- R7: a Next held across a song change made on the PC (finger down, the PC's Ctrl+Right, finger
  up): nothing more is skipped, and the phone says once that the song changed.
- R8: a queue row tapped during a chain: the PC's answers held, Next, then a row of the queue as
  painted; the PC ends on the tapped song, nothing said. If the PC's line closes while its answers
  are held (the row reached past the PC's ~9 s link timeout), NOT RUN: the chain was not tried.

The touches are made through the phone's kernel input device in one shell (walks/phone.py,
`taps_apart`), so their spacing is the phone's own clock, not adb's. Verdicts: which song the PC
sounds and whether it sounds (its tone), the phone's commands on the live line (`live.jsonl`),
and every notice the phone's screen shows in the five seconds after (read from its tree). Each
trial's line goes to `presses.log`; a check passes only if every trial did what was meant (the
counts are in its line either way)."""
import json
import time

from config import PC_NAME
from walk import Fail, NotRun, until

NEEDS = ["pc", "phone", "linked"]
ORDER = ["Hour One", "Hour Two", "Hour Three", "Hour Four"]
TIMES = 5


def presses_checks(w):
    pc, ph = w.pc, w.phone
    trace = w.run.evidence / "live.jsonl"

    def frames_since(mark):
        try:
            lines = trace.read_text().splitlines()[mark:]
        except OSError:
            return []
        out = []
        for line in lines:
            try:
                out.append(json.loads(line))
            except ValueError:
                pass
        return out

    def wire_mark():
        try:
            return len(trace.read_text().splitlines())
        except OSError:
            return 0

    def commands_up(mark):
        """The commands the phone sent since `mark` (its own lane, towards the PC)."""
        return [f.get("verb") for f in frames_since(mark) if f.get("event") == "peer" and f.get("lane") == "phone"
                and f.get("side") == "up" and isinstance(f.get("payload"), dict) and "do" in f["payload"]]

    def pc_reported(mark):
        """The PC's last state as it reached the phone since `mark`: (title, playing)."""
        last = (None, None)
        for f in frames_since(mark):
            if f.get("event") != "peer" or f.get("lane") != "phone" or f.get("side") != "down":
                continue
            payload = f.get("payload") if isinstance(f.get("payload"), dict) else {}
            state = payload.get("state", payload)
            if isinstance(state, dict) and state.get("title"):
                last = (state["title"], state.get("playing"))
        return last

    def notices(baseline, seconds=5.0):
        """Every sentence the phone's screen showed in the next `seconds` that was not there
        before (its notices, read from the tree as TalkBack reads them)."""
        seen, end = [], time.monotonic() + seconds
        while time.monotonic() < end:
            for label in ph.labels():
                if label not in baseline and label not in seen and " " in label and label.rstrip().endswith((".", "…")):
                    seen.append(label)
            time.sleep(.2)
        return seen

    def steady_song(seconds=8):
        """The PC's song once it has stayed the same for 1.5 s (None if quiet)."""
        last, since, end = None, time.monotonic(), time.monotonic() + seconds
        while time.monotonic() < end:
            now = pc.song() if pc.sounding() else None
            if now != last:
                last, since = now, time.monotonic()
            elif time.monotonic() - since >= 1.5:
                return now
            time.sleep(.3)
        return last

    def start(at_most):
        """The PC sounding a song of Long Hours no later than `at_most` in it, and the phone's
        Now Playing open on that song. Returns the song."""
        song = pc.song() if pc.sounding(1) else None
        if song not in ORDER[:ORDER.index(at_most) + 1]:
            pc.open_album("Long Hours")
            pc.play_row("Hour One")
            song = until(lambda: pc.song() == "Hour One" and "Hour One", 15)
            if not song:
                raise NotRun(f"could not start Long Hours on the PC ({pc.song() or 'quiet'})")
        if not until(lambda: ph.now_playing()["title"] == song, 15, .5):
            raise NotRun(f"the PC plays {song}; the phone shows {ph.now_playing()['title']!r}")
        time.sleep(1.0)
        return song

    def point(label):
        node = ph.find(label, 5)
        if node is None:
            raise NotRun(f"no {label} on the phone's Now Playing")
        return ph.point(node)

    def log(line):
        w.log("presses", line)

    def in_a_row(second, gap):
        """Five trials of Next then `second` ("Next" or "Pause"), the downs `gap` ms apart."""
        def body():
            outcomes, meant = [], 0
            for trial in range(1, TIMES + 1):
                before = start("Hour Two")
                baseline = set(ph.labels())
                first_at, second_at = point("Next"), point(second)
                mark = wire_mark()
                spacing = ph.taps_apart(first_at, second_at, gap)
                said = notices(baseline)
                after = steady_song()
                sounding = pc.sounding(1)
                sent = commands_up(mark)
                moved = (ORDER.index(after) - ORDER.index(before)) % len(ORDER) if after in ORDER else None
                if second == "Next":
                    ok = moved == 2 and sounding and not said
                    seen = f"{'skipped ' + str(moved) if moved is not None else 'PC quiet'}"
                else:
                    # Paused: the PC is quiet; the song it paused on is the one it last reported
                    # (a Pause right behind a Next may stop the next song before it sounds).
                    title, playing = pc_reported(mark)
                    paused = not sounding and playing is False
                    moved = (ORDER.index(title) - ORDER.index(before)) % len(ORDER) if title in ORDER else None
                    ok = paused and moved == 1 and not said
                    seen = f"{'paused' if paused else 'playing'} on {title} (moved {moved})"
                meant += ok
                line = (f"trial {trial}: downs {spacing:.0f} ms apart on {before}; sent {sent}; PC {seen}"
                        f" (now {after or 'quiet'}); said {said or 'nothing'}")
                outcomes.append(line)
                log(f"Next then {second}, {gap} ms: {line}")
                if second == "Pause" and not pc.sounding(1):
                    pc.key("space", "resume after the trial")
                    until(lambda: pc.sounding(1), 6)
            summary = f"{meant} of {TIMES} as meant. " + " | ".join(outcomes)
            if meant < TIMES:
                raise Fail(summary)
            return summary
        return body

    def held_next():
        outcomes, meant = [], 0
        for trial in range(1, 4):
            before = start("Hour Two")
            baseline = set(ph.labels())
            at = point("Next")
            mark = wire_mark()
            ph.touches([("down", *at)])
            pc.key("ctrl+Right", "next on the PC while the phone's finger is down")
            changed = until(lambda: (s := pc.song()) and s != before and s, 8)
            time.sleep(1.5)
            ph.touches([("up",)])
            said = notices(baseline)
            after = steady_song()
            sent = commands_up(mark)
            ok = changed and after == changed and "next" not in sent and len(said) == 1 and "changed" in said[0]
            meant += bool(ok)
            line = f"trial {trial}: on {before}, the PC moved to {changed}; after the finger lifted the PC plays {after}; sent {sent}; said {said or 'nothing'}"
            outcomes.append(line)
            log(f"held Next: {line}")
        summary = f"{meant} of 3 as meant. " + " | ".join(outcomes)
        if meant < 3:
            raise Fail(summary)
        return summary

    def touches_land():
        """The kit's own check: a tap written to the phone's input device opens the queue."""
        start("Hour Four")
        at = point("Queue")
        ph.touches([("tap", *at)])
        # (`is not None`: an XML node without children is false.)
        opened = until(lambda: ph.find("Close sheet", 0, nodes=ph.nodes(windows=True)) is not None, 8, .3)
        ph.back()
        if not opened:
            raise Fail(f"a tap written at {at} did not open the queue ({ph.labels()[:8]})")
        return f"a tap written at {at} opened the queue"

    def row_in_chain():
        before = start("Hour One")
        baseline = set(ph.labels())
        hold = w.run.controls / "hold-pc-up"
        mark = wire_mark()
        try:
            hold.touch()
            ph.tap("Next")
            ph.tap("Queue")
            # (Each read of the screen takes ~2.5 s while a press waits: allow several.)
            found = until(lambda: [n for n in [ph.find("Hour Four", 0, contains=True, nodes=ph.nodes(windows=True))]
                                   if n is not None], 15, .3)   # (a list: an XML node without children is false)
            row = found[0] if found else None
            if row is None:
                raise NotRun("the queue as painted shows no Hour Four")
            ph.tap_xy(*ph.point(row), what="Hour Four in the queue as painted")
            time.sleep(1.0)
        finally:
            hold.unlink(missing_ok=True)
        said = notices(baseline)
        after = steady_song()
        sent = commands_up(mark)
        ph.back()
        line = f"on {before}: sent {sent}; the PC plays {after or 'nothing'}; said {said or 'nothing'}"
        log(f"row in a chain: {line}")
        # The kit holds the PC's answers until the row is tapped; when reading the queue takes
        # long (7 Dec: the row tapped 11 s after Next, against 5 s), the PC's link gives up on its
        # held frames after about 9 s and joins again, and the phone then rightly says it is
        # waiting for the PC. The chain was never tried: no verdict, and the reason in the row.
        closed = [f for f in frames_since(mark) if f.get("event") == "close" and f.get("lane") == "pc"]
        if closed and (after != "Hour Four" or said):
            raise NotRun(f"the PC's line closed while the kit held its answers (the row tapped too late, past "
                         f"the PC's link timeout), so the chain was not tried: {line}")
        if after != "Hour Four" or said:
            raise Fail(line)
        return line

    return [
        ("R0", "The kit's written taps land on the phone", NEEDS, touches_land),
        ("R1", "Next, Next 60 ms apart", NEEDS, in_a_row("Next", 60)),
        ("R2", "Next, Next 150 ms apart", NEEDS, in_a_row("Next", 150)),
        ("R3", "Next, Next 300 ms apart", NEEDS, in_a_row("Next", 300)),
        ("R4", "Next then Pause 60 ms apart", NEEDS, in_a_row("Pause", 60)),
        ("R5", "Next then Pause 150 ms apart", NEEDS, in_a_row("Pause", 150)),
        ("R6", "Next then Pause 300 ms apart", NEEDS, in_a_row("Pause", 300)),
        ("R7", "A Next held across a song change on the PC", NEEDS, held_next),
        ("R8", "A queue row tapped during a chain", NEEDS, row_in_chain),
    ]
