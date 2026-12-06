"""The one command: from nothing to one page of results, unattended. See walks/README.md.

    walks/run --windows <exe> [--apk <apk>] [--set local|linking|presses|all] [--break <fault>]...

Brings up the stand-in servers, the Windows copy and (for any set but a Windows-only local
one) the phone; waits until each is truly ready (signed in, its own copy of the library whole,
linked), each with a deadline; runs the checks; writes `report.md` (one row per check) in a
new folder under <walks dir>/runs/; tears everything down, after a failure or an interrupt
too. Exit 0 only if every check passed; 1 if any failed or could not run; 2 for a wrong
command; 3 if it could not start (no emulator slot, no image, no exe)."""
import argparse
import os
import signal
import sys
import time
from pathlib import Path

import library
import rig
from checks.linking import linking_checks
from checks.linking_more import linking_more_checks
from checks.presses import presses_checks
from checks.local import phone_checks, windows_checks
from checks.recap import recap_checks
from config import PC_NAME, PEOPLE, Run
from breaks import BREAKS, put_in, scoped, take_out_all
from walk import Walk, page, until
from windows import Windows

N = sum(1 for _ in library.songs())


def main(argv=None):
    parser = argparse.ArgumentParser(prog="walks/run", description=__doc__.split("\n\n")[1])
    parser.add_argument("--windows", required=True, type=Path, help="the Windows portable exe to walk")
    parser.add_argument("--apk", type=Path, help="the phone APK to walk (needed for linking and all)")
    parser.add_argument("--set", default="all", choices=["local", "linking", "presses", "all", "recap"], dest="which")
    parser.add_argument("--break", action="append", default=[], dest="breaks", choices=sorted(BREAKS),
                        help="break the rig on purpose, to show the checks can fail")
    parser.add_argument("--server-image", default="", help="the Nexus backend image (default: built from this commit)")
    parser.add_argument("--phone-repo", type=Path, default=Path(os.environ.get("NEXUS_PHONE_REPO", "")),
                        help="the phone repository (its walks/ drives the phone); or NEXUS_PHONE_REPO")
    parser.add_argument("--no-phone", action="store_true", help="local set: Windows only")
    parser.add_argument("--keep", action="store_true", help="leave everything running at the end (for looking)")
    parser.add_argument("--only", default="", help="only these checks of the set, in the set's order (L13,L14,L16)")
    parser.add_argument("--repeat", type=int, default=1, help="run the chosen checks this many times (rows #2, #3...)")
    args = parser.parse_args(argv)
    only = {c.strip() for c in args.only.split(",") if c.strip()}

    run = Run(server_image=args.server_image)
    use_phone = args.which in ("linking", "presses", "all") or (args.which == "local" and not args.no_phone)
    if use_phone and not args.apk:
        parser.error("--apk is needed for this set (or --set local --no-phone)")
    for path in [args.windows] + ([args.apk] if use_phone else []):
        if not path.is_file():
            return say_and_exit(f"no such file: {path}", 3)
    if use_phone:
        phone_walks = args.phone_repo / "walks"
        if not (phone_walks / "phone.py").is_file():
            return say_and_exit("the phone repository's walks/ is needed: give --phone-repo or NEXUS_PHONE_REPO", 3)
        sys.path.insert(0, str(phone_walks))
        emulators = [n for n in rig.sh("docker", "ps", "--format", "{{.Names}}").stdout.split()
                     if n.startswith("nexus-emu-") and n != f"nexus-emu-{run.slice}-phone"]
        if len(emulators) >= 2:
            return say_and_exit(f"two emulators are running already ({', '.join(emulators)}); "
                                "at most two on this machine. Not started.", 3)

    out = run.root / "runs" / time.strftime("%Y%m%d-%H%M%S")
    out.mkdir(parents=True)
    run.run_dir = out
    w = Walk(out=out, run=run, breaks=tuple(args.breaks), faults=scoped(args), args=args)
    times = {}
    phase = [time.monotonic()]

    def lap(name):
        now = time.monotonic()
        times[name] = times.get(name, 0) + now - phase[0]
        phase[0] = now

    def interrupted(signum, frame):
        raise KeyboardInterrupt(f"signal {signum}")
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGHUP, interrupted)

    note = []
    try:
        say(f"walk: {args.which} set, Windows {args.windows.name}" + (f", phone {args.apk.name}" if use_phone else "")
            + (f", breaks {', '.join(args.breaks)}" if args.breaks else "") + f"; results in {out}")
        bring_up(w, run, args, use_phone, out)
        lap("bring-up")
        put_in(w, args, "late")
        sets = []
        if args.which in ("local", "all"):
            sets.append(windows_checks(w))
        if args.which in ("linking", "all"):
            sets.append(linking_checks(w) + linking_more_checks(w))
        if args.which == "presses":
            # (Not in "all": thirty timed trials, about a quarter of an hour.)
            sets.append(presses_checks(w))
        if args.which == "recap":
            sets.append(recap_checks(w))
        for checks in sets:
            checks = [c for c in checks if not only or c[0] in only]
            for turn in range(1, max(1, args.repeat) + 1):
                for id, name, needs, body in checks:
                    if turn > 1:
                        # A repeat is its own row and evidence folder; a fault scoped to the
                        # check stays in force for each of its turns.
                        w.faults.setdefault(f"{id}#{turn}", w.faults.get(id, []))
                        id = f"{id}#{turn}"
                    result = w.check(id, name, needs, body)
                    say(f"  {id:4} {result.status:7} {result.seen[:110]}")
        if use_phone and args.which in ("local", "all") and not only:
            # The phone alone: the PC closed as a person would close it.
            lap("checks")
            if w.pc:
                w.pc.close()
                try:
                    until(lambda: not w.phone.now_playing()["line"], 20, 1)
                    w.phone.home()
                except Exception:  # noqa: BLE001 - P1 to P7 judge the phone as they find it
                    pass
            lap("bring-up")
            w.wine_in = False
            for id, name, needs, body in phone_checks(w):
                result = w.check(id, name, needs, body)
                say(f"  {id:4} {result.status:7} {result.seen[:110]}")
        lap("checks")
    except KeyboardInterrupt as why:
        note.append(f"Interrupted ({why}); the checks not reached are not in the table.")
        lap("checks")
    finally:
        if args.keep:
            note.append("Left running (--keep): tear down with `walks/run --down`.")
        else:
            tear_down(w, run, use_phone, args)
        lap("tear-down")
    passed = sum(r.status == "PASS" for r in w.results)
    failed = sum(r.status == "FAIL" for r in w.results)
    rig_rows = sum(r.rig for r in w.results)
    not_run = sum(r.status == "NOT RUN" and not r.rig for r in w.results)
    summary = (f"{passed} passed, {failed} failed, {not_run} not run, {rig_rows} rig, of {len(w.results)} checks"
               f" — {args.which} set, Windows {args.windows.name}" + (f", phone {args.apk.name}" if use_phone else "")
               + (f"; broken on purpose: {', '.join(args.breaks)}" if args.breaks else "")
               + (f"; only {args.only}" if only else "") + (f", {args.repeat} times" if args.repeat > 1 else ""))
    gates = [f"Readiness: " + "; ".join(f"{k} {'ready' if v is None else 'NOT ready: ' + v}"
                                       for k, v in w.gates.items() if not k.endswith("-seen"))]
    faults = [f"Broken on purpose: {name}: {BREAKS[name].what}" for name in args.breaks]
    report = page(out, w.results, "Walk " + out.name, summary, times, gates + faults + note)
    say(f"walk: {summary}\nwalk: {report}")
    return 0 if w.results and passed == len(w.results) else 1


def bring_up(w, run, args, use_phone, out):
    rig.down(run, say=lambda *_: None)          # whatever an interrupted run left
    w.gate("servers", lambda: rig.up(run, say=say) and None)
    if w.gates["servers"] is not None:
        return
    w.song_ids = rig.song_ids(run)
    put_in(w, args, "start")                    # after rig.up, which makes the controls afresh

    w.pc = Windows(run, args.windows)
    started = time.monotonic()
    if w.gate("pc-start", lambda: w.pc.start(say=say)):
        w.gates["pc-start-seen"] = f"the window drew {time.monotonic() - started:.1f} s after the container started"
        w.gate("pc", lambda: windows_ready(w.pc, "no-wait" in args.breaks, "leave" if args.which == "recap" else "accept"))
    if args.which in ("linking", "presses") and w.gates.get("pc") is None:
        # The linking set starts with the PC playing: Long Hours, from its first song.
        w.gate("pc-playing", lambda: pc_plays(w.pc))
        if w.gates["pc-playing"] is not None:
            w.gates["pc"] = "could not start the PC playing: " + w.gates["pc-playing"]
    if use_phone:
        from phone import Phone
        w.phone = Phone(run.slice)
        if w.gate("emulator", lambda: emulator(args.phone_repo, run, "up")):
            w.gate("phone", lambda: phone_ready(w, args.apk, "no-wait" in args.breaks))
            if args.which in ("linking", "presses", "all") and w.gates.get("pc") is None and w.gates.get("phone") is None:
                w.gate("linked", lambda: linked(w))


def windows_ready(pc, no_wait, recap="accept"):
    pc.sign_in(recap=recap)
    for _ in range(3):
        if not pc.accept_notice(recap):
            break
    if no_wait:
        return None
    copy = until(lambda: (c := pc.library_copy()) and c[0] == N and c[1] == N and c, 90, 1)
    if not copy:
        have = pc.library_copy()
        return f"Windows' own copy of the library is not whole after 90 s: {have[0] if have else 0} of {N} songs" \
               + ("" if have else " (no library.json)")
    return None


def pc_plays(pc):
    # (Right after sign-in the search may not hold the library yet: look again a little later.)
    for attempt in range(3):
        try:
            pc.open_album("Long Hours")
            break
        except Exception:  # (the driver's WindowsError)
            if attempt == 2:
                raise
            time.sleep(5)
    pc.play_row("Hour One")
    return None if until(lambda: pc.song() == "Hour One", 15) else f"no sound of Hour One 15 s after its row was played ({pc.song()})"


def phone_ready(w, apk, no_wait):
    ph = w.phone
    ph.install(apk)
    person = PEOPLE["wren"]
    ph.sign_in(w.run.nexus_origin, person["email"], person["password"])
    ph.clear_notices()
    if no_wait:
        return None
    copy = until(lambda: (c := ph.library_copy()) and c[0] == N and c[1] and c, 90, 1)
    if not copy:
        have = ph.library_copy()
        return f"the phone's copy of the library is not whole after 90 s: {have}"
    return None


def linked(w):
    """The phone's live line is up and lists the PC, and the phone shows the PC playing."""
    import json
    trace = w.run.evidence / "live.jsonl"

    def line_up():
        rows = [json.loads(x) for x in trace.read_text().splitlines() if x.strip()] if trace.exists() else []
        phone = [r for r in rows if r.get("lane") == "phone" and r["event"] == "ready" and PC_NAME in (r.get("places") or [])]
        closed = {r["line"] for r in rows if r["event"] == "close"}
        return [r for r in phone if r["line"] not in closed]
    if not until(line_up, 45, 1):
        return f"the phone's live line never came up listing {PC_NAME} within 45 s"
    if w.pc.sounding(1):
        # Read on Now Playing's device button: the mini player of 0.9.9 writes no "Playing on"
        # line when the PC was already playing as the phone linked.
        shown = until(lambda: w.phone.now_playing()["line"] == f"Playing on {PC_NAME}", 30, 1)
        seen = w.phone.now_playing()
        w.phone.home()
        if not shown:
            return f"the phone's Now Playing never showed 'Playing on {PC_NAME}' within 30 s (it shows {seen})"
    return None


def emulator(phone_repo, run, what):
    import subprocess
    env = {**os.environ, "NEXUS_SLICE": run.slice,
           "NEXUS_ANDROID_CACHE": os.environ.get("NEXUS_ANDROID_CACHE", str(run.cache / "emulator"))}
    args = [str(phone_repo / "walks" / "emulator"), what]
    if what == "up":
        args += [str(run.tls / "front.pem"), str(run.music_front), str(run.nexus_front), str(run.github)]
    result = subprocess.run(args, env=env, capture_output=True, text=True, timeout=900)
    run.evidence.mkdir(parents=True, exist_ok=True)
    (run.evidence / "emulator.out").open("a").write(result.stdout + result.stderr)
    if result.returncode:
        return f"walks/emulator {what} failed ({result.returncode}): {(result.stderr or result.stdout).strip().splitlines()[-1:]}"
    return None


def tear_down(w, run, use_phone, args):
    say("walk: tearing down")
    take_out_all(w, args)                       # a paused backend resumed, before it is removed
    for step in (lambda: w.pc and w.pc.close(),
                 lambda: keep_windows_logs(w),
                 # NEXUS_KEEP_EMULATOR=1: a sequence of runs keeps its one emulator (and its
                 # slot) from run to run; the caller stops it (walks/emulator down) at the end.
                 lambda: use_phone and not os.environ.get("NEXUS_KEEP_EMULATOR") and emulator(args.phone_repo, run, "down"),
                 lambda: rig.down(run, say=lambda *_: None),
                 lambda: clear(run)):
        try:
            step()
        except Exception as error:  # noqa: BLE001 - tear down the rest whatever one did
            say(f"walk: tear-down step failed: {error}")


def keep_windows_logs(w):
    """Windows' own records (its diagnostics record, crash log and Wine's output) into the
    evidence before its home is deleted: what to read when a check or a gate says something
    went wrong inside the app."""
    import shutil
    if not w.pc:
        return
    into = w.out / "evidence" / "windows"
    into.mkdir(parents=True, exist_ok=True)
    data = w.pc.home / "profile" / "data"
    for path in [w.pc.home / "wine.log", *data.glob("*.txt"), *data.glob("*.log")]:
        if path.is_file() and path.stat().st_size < 20 * 2**20:
            shutil.copy2(path, into / path.name)


def clear(run):
    """Controls removed, and the Windows home (its Wine copy) deleted: it is copied afresh."""
    import shutil
    shutil.rmtree(run.controls, ignore_errors=True)
    shutil.rmtree(run.homes, ignore_errors=True)


def say(line):
    print(line, flush=True)


def say_and_exit(line, code):
    print(f"walk: {line}", file=sys.stderr, flush=True)
    return code


if __name__ == "__main__":
    if sys.argv[1:] == ["--down"]:
        r = Run()
        r.evidence.mkdir(parents=True, exist_ok=True)   # (the emulator's tear-down writes there)
        rig.down(r)
        rig.sh("docker", "rm", "-f", r.name("pc"), check=False)
        repo = os.environ.get("NEXUS_PHONE_REPO")
        if repo and (Path(repo) / "walks" / "emulator").exists():
            emulator(Path(repo), r, "down")
        clear(r)
        sys.exit(0)
    sys.exit(main())
