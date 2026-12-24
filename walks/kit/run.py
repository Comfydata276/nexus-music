"""The one command: from nothing to one page of results, unattended. See walks/README.md.

    walks/run --windows <exe> [--apk <apk>] [--set m1|fresh|local|linking|presses|all|recap|car|deeds|backend] [--break <fault>]...

Brings up the stand-in servers, the Windows copy and (for any set but a Windows-only local
one) the phone; waits until each is truly ready (signed in, its own copy of the library whole,
linked), each with a deadline; runs the checks; writes `report.md` (one row per check) in a
new folder under <walks dir>/runs/; tears everything down, after a failure or an interrupt
too. Exit 0 only if every check passed (a RECORD row counts as no failure); 1 if any failed or
could not run; 2 for a wrong command; 3 if it could not start (no emulator slot, an input
missing: every missing input is named at once, before anything starts); 5 if the emulator image
it would use is held by another walk or container (one line names both)."""
import argparse
import os
import shutil
import signal
import sys
import time
from pathlib import Path

import apk
import library
import old_servers
import rig
from checks import fresh, fresh_pc, m1
from checks.linking import linking_checks
from checks.linking_more import linking_more_checks
from checks.presses import presses_checks
from checks.local import phone_checks, windows_checks
from checks.recap import recap_checks
from checks.deeds import deeds_checks
from checks.car import car_checks
from checks.backend import backend_checks
from image import HELD, LOCK as IMAGE_LOCK, Held, ImageLock, emulator_cache
import home
import homes
from config import PC_NAME, PEOPLE, Run
from breaks import BREAKS, put_in, scoped, take_out_all
from walk import Walk, page, until
from windows import Windows

N = sum(1 for _ in library.songs())


def main(argv=None):
    parser = argparse.ArgumentParser(prog="walks/run", description=__doc__.split("\n\n")[1])
    parser.add_argument("--windows", type=Path, help="the Windows portable exe to walk (left out: the m1 set walks the phone alone)")
    parser.add_argument("--apk", type=Path, help="the phone APK to walk (needed for linking and all)")
    parser.add_argument("--old-apk", type=Path, help="fresh set: the 0.9.x APK that --apk is installed over (the same signer)")
    parser.add_argument("--old-windows", type=Path, help="fresh set: the 0.41.x exe in whose profile --windows (1.x) is started")
    parser.add_argument("--old-server-image", default=old_servers.OLD_IMAGE, help="fresh set: the 0.x Nexus server's image")
    parser.add_argument("--set", default="all", choices=["m1", "fresh", "local", "linking", "presses", "all", "recap", "car", "deeds", "backend"], dest="which")
    parser.add_argument("--break", action="append", default=[], dest="breaks", choices=sorted(BREAKS),
                        help="break the rig on purpose, to show the checks can fail")
    parser.add_argument("--server-image", default="", help="the Nexus backend image (default: built from this commit)")
    parser.add_argument("--phone-repo", type=Path, default=Path(os.environ.get("NEXUS_PHONE_REPO", "")),
                        help="the phone repository (its walks/ drives the phone); or NEXUS_PHONE_REPO")
    parser.add_argument("--probe", type=Path, help="the car probe APK (car and fresh sets; default: the phone repository's "
                        "tools/carprobe build, or NEXUS_CAR_PROBE)")
    parser.add_argument("--no-phone", action="store_true", help="local and m1 sets: Windows only")
    parser.add_argument("--keep", action="store_true", help="leave everything running at the end (for looking)")
    parser.add_argument("--keep-homes", action="store_true", help="stop everything at the end, but leave the PC's and the "
                        "phone's homes for three days, to look at a failed walk or to walk again soon")
    parser.add_argument("--only", default="", help="only these checks of the set, in the set's order (L13,L14,L16)")
    parser.add_argument("--skip", default="", help="leave these checks of the set out (C8)")
    parser.add_argument("--repeat", type=int, default=1, help="run the chosen checks this many times (rows #2, #3...)")
    parser.add_argument("--seed", type=Path, help="start the Windows copy from a copy of this kept profile from "
                        "before the backend (its config/ and data/; its music server renamed as the rig's)")
    args = parser.parse_args(argv)
    only = {c.strip() for c in args.only.split(",") if c.strip()}
    skip = {c.strip() for c in args.skip.split(",") if c.strip()}

    if not args.windows and (args.which not in ("m1", "fresh") or args.no_phone):
        parser.error("--windows is needed (only the m1 and fresh sets walk the phone alone)")
    pair = (args.apk and args.old_apk, args.windows and args.old_windows)
    if args.which == "fresh" and (sum(map(bool, pair)) != 1 or any((args.apk, args.old_apk) if pair[1] else (args.windows, args.old_windows))):
        parser.error("the fresh set walks one app: --apk (1.x) with --old-apk (0.9.x), or --windows (1.x) with --old-windows (0.41.x)")
    run = Run(server_image=args.server_image)
    use_phone = args.which in ("linking", "presses", "all", "car") or (args.which == "fresh" and not args.windows) or (args.which in ("local", "m1") and not args.no_phone)
    if use_phone and not args.apk:
        parser.error("--apk is needed for this set (or --no-phone with --set local or m1)")
    walked = ", ".join(f"{name} {file.name}" for name, file in (("Windows", args.windows), ("phone", use_phone and args.apk)) if file)
    missing = preflight(args, run, use_phone)
    if missing:
        # Every input that is missing, in one go, before anything has started (D).
        print("walk: not started; these are needed first:", file=sys.stderr)
        for line in missing:
            print(f"walk:   - {line}", file=sys.stderr)
        return 3
    lock = None
    if use_phone:
        sys.path.insert(0, str(args.phone_repo / "walks"))
        emulators = [n for n in rig.sh("docker", "ps", "--format", "{{.Names}}").stdout.split()
                     if n.startswith("nexus-emu-") and n != f"nexus-emu-{run.slice}-phone"]
        if len(emulators) >= 2:
            return say_and_exit(f"two emulators are running already ({', '.join(emulators)}); "
                                "at most two on this machine. Not started.", 3)
        # The image this walk's emulator would start from: held by another walk or container,
        # stop now, in one line (C). Held for the whole run, so nothing starts on it meanwhile.
        try:
            lock = ImageLock(emulator_cache(run)).take(
                f"walks/run --set {args.which} (slice {run.slice}, ports {run.base})", f"nexus-emu-{run.slice}-phone")
        except Held as why:
            return say_and_exit(str(why) + ". Give this walk its own NEXUS_ANDROID_CACHE (walks/README.md, "
                                "'A second walk beside another').", HELD)

    # The slice's Windows home: another live run of this slice (or its kept Windows copy) has
    # it, stop now, in one line (F). Held for the whole run; the home is this run's own.
    try:
        claim = home.HomeClaim(run).take(f"walks/run --set {args.which} (slice {run.slice}, ports {run.base})")
    except Held as why:
        if lock is not None:
            lock.release()
        return say_and_exit(str(why) + ". Give this walk its own NEXUS_SLICE (walks/README.md, "
                            "'A second walk beside another').", HELD)

    out = run.root / "runs" / time.strftime("%Y%m%d-%H%M%S")
    out.mkdir(parents=True)
    run.run_dir = out
    claim.write(run.homes)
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
        say(f"walk: {args.which} set, {walked}"
            + (f", breaks {', '.join(args.breaks)}" if args.breaks else "") + f"; results in {out}")
        began = time.time()
        bring_up(w, run, args, use_phone, out)
        lap("bring-up")
        put_in(w, args, "late")
        sets = []
        w.began = began
        if args.which == "m1":
            sets.append(m1.server_checks(w) + (m1.windows_checks(w) if w.pc else []))
            if use_phone and w.pc:
                sets.append(m1.linked_checks(w))
        if args.which in ("local", "all"):
            sets.append(windows_checks(w))
        if args.which in ("linking", "all"):
            sets.append(linking_checks(w) + linking_more_checks(w))
        if args.which == "presses":
            # (Not in "all": thirty timed trials, about a quarter of an hour.)
            sets.append(presses_checks(w))
        if args.which == "recap":
            sets.append(recap_checks(w))
        if args.which == "deeds":
            # (Not in "all": it puts a stand-in before the backend while it runs.)
            sets.append(deeds_checks(w))
        if args.which == "car":
            sets.append(car_checks(w))
        if args.which == "fresh":
            sets.append((fresh if use_phone else fresh_pc).fresh_checks(w))
        if args.which == "backend":
            sets.append(backend_checks(w))
        for checks in sets:
            checks = [c for c in checks if (not only or c[0] in only) and c[0] not in skip]
            for turn in range(1, max(1, args.repeat) + 1):
                for id, name, needs, body in checks:
                    if turn > 1:
                        # A repeat is its own row and evidence folder; a fault scoped to the
                        # check stays in force for each of its turns.
                        w.faults.setdefault(f"{id}#{turn}", w.faults.get(id, []))
                        id = f"{id}#{turn}"
                    result = w.check(id, name, needs, body)
                    say(f"  {id:4} {result.status:7} {result.seen[:110]}")
        if use_phone and args.which in ("local", "all", "m1") and (args.which == "m1" or not only):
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
            for id, name, needs, body in m1.phone_checks(w) if args.which == "m1" else phone_checks(w):
                if (only and id not in only) or id in skip:
                    continue
                result = w.check(id, name, needs, body)
                say(f"  {id:4} {result.status:7} {result.seen[:110]}")
        lap("checks")
    except KeyboardInterrupt as why:
        note.append(f"Interrupted ({why}); the checks not reached are not in the table.")
        lap("checks")
    finally:
        if args.keep:
            note.append("Left running (--keep): tear down with `walks/run --down`.")
            say("walk: " + homes.end_of_walk(own_homes(run, use_phone), run.slice, homes.Places(), "left running (--keep)"))
        else:
            tear_down(w, run, use_phone, args)
        if lock is not None:
            lock.release()
        claim.release()
        lap("tear-down")
    passed = sum(r.status == "PASS" for r in w.results)
    failed = sum(r.status == "FAIL" for r in w.results)
    rig_rows = sum(r.rig for r in w.results)
    not_run = sum(r.status == "NOT RUN" and not r.rig for r in w.results)
    recorded = sum(r.status == "RECORD" for r in w.results)
    summary = (f"{passed} passed, {failed} failed, {not_run} not run, {rig_rows} rig, {recorded} recorded, "
               f"of {len(w.results)} checks"
               f" — {args.which} set, {walked}"
               + (f"; broken on purpose: {', '.join(args.breaks)}" if args.breaks else "")
               + (f"; only {args.only}" if only else "") + (f", {args.repeat} times" if args.repeat > 1 else ""))
    gates = [f"Readiness: " + "; ".join(f"{k} {'ready' if v is None else 'NOT ready: ' + v}"
                                       for k, v in w.gates.items() if not k.endswith("-seen"))]
    faults = [f"Broken on purpose: {name}: {BREAKS[name].what}" for name in args.breaks]
    report = page(out, w.results, "Walk " + out.name, summary, times, gates + faults + note)
    say(f"walk: {summary}\nwalk: {report}")
    return 0 if w.results and passed + recorded == len(w.results) else 1


def preflight(args, run, use_phone):
    """Every input this run needs that is missing, as plain lines (none: all there)."""
    import subprocess
    missing = []
    if args.windows and not args.windows.is_file():
        missing.append(f"the Windows exe: no such file {args.windows}")
    if args.seed and not (args.seed / "config" / "settings.json").is_file():
        missing.append(f"the kept profile: {args.seed} has no config/settings.json")
    if use_phone and args.apk and not args.apk.is_file():
        missing.append(f"the phone APK: no such file {args.apk}")
    phone_walks = args.phone_repo / "walks" if str(args.phone_repo) not in ("", ".") else None
    if use_phone and (phone_walks is None or not (phone_walks / "phone.py").is_file()):
        missing.append("the phone repository (its walks/ drives the phone): give --phone-repo <dir> or set "
                       "NEXUS_PHONE_REPO" + (f" ({args.phone_repo} has no walks/phone.py)" if phone_walks else ""))
    if args.which == "fresh":
        missing += fresh_missing(args)
    if use_phone and args.which in ("car", "fresh"):
        if phone_walks is not None and (phone_walks / "phone.py").is_file() and not (phone_walks / "car.py").is_file():
            missing.append(f"the car driver: {phone_walks / 'car.py'} is not there (a phone repository from before "
                           "the car set)")
        probe = car_probe(args)
        if probe is None or not probe.is_file():
            missing.append("the car probe APK: give --probe <apk> or NEXUS_CAR_PROBE, or build it in the phone "
                           "repository (scripts/dx ./gradlew --no-daemon -p tools :carprobe:assembleDebug, through "
                           "build-turn)" + (f"; {probe} is not there" if probe else ""))
    if not args.server_image:
        head = subprocess.run(["git", "-C", str(rig.KIT), "rev-parse", "--short=7", "HEAD"], capture_output=True, text=True)
        if head.returncode:
            missing.append(f"the backend image: give --server-image <image> (this kit, {rig.KIT.parent}, is not in a "
                           "git checkout, so no image can be named from its commit)")
        else:
            args.server_image = f"nexus-music-server:build-{head.stdout.strip()}"
            run.server_image = args.server_image
    if args.server_image and subprocess.run(["docker", "image", "inspect", args.server_image],
                                            capture_output=True).returncode:
        missing.append(f"the backend image {args.server_image} is not on this machine (build it through build-turn: "
                       "docker build -f server/Dockerfile -t <image> .)")
    return missing


def fresh_missing(args):
    """What the fresh set needs besides: a 0.9.x APK that 1.x can go over, and the 0.x server's image."""
    import subprocess
    app, before = ("exe", args.old_windows) if args.windows else ("APK", args.old_apk)
    if not before.is_file():
        return [f"the {'0.41.x' if args.windows else '0.9.x'} {app}: no such file {before}"]
    missing = []
    if args.apk and args.apk.is_file() and (apk.signer(args.apk) is None or apk.signer(args.apk) != apk.signer(args.old_apk)):
        missing.append("two APKs made with one key: these two have different signers, and Android would not install one over the other")
    if subprocess.run(["docker", "image", "inspect", args.old_server_image], capture_output=True).returncode:
        missing.append(f"the 0.x server's image {args.old_server_image} (--old-server-image)")
    return missing


def car_probe(args):
    """The car probe APK: --probe, NEXUS_CAR_PROBE, or the phone repository's own build."""
    if args.probe:
        return args.probe
    if os.environ.get("NEXUS_CAR_PROBE"):
        return Path(os.environ["NEXUS_CAR_PROBE"])
    if str(args.phone_repo) in ("", "."):
        return None
    return args.phone_repo / "tools" / "carprobe" / "build" / "outputs" / "apk" / "debug" / "carprobe-debug.apk"


def bring_up(w, run, args, use_phone, out):
    rig.down(run, say=lambda *_: None)          # whatever an interrupted run left
    w.gate("servers", lambda: rig.up(run, say=say, breaker=args.which == "backend") and None)
    if w.gates["servers"] is not None:
        return
    w.song_ids = rig.song_ids(run)
    if args.which == "car":
        # Liked songs and a playlist on the server before either app signs in.
        w.gate("car-library", lambda: setattr(w, "car_library", rig.car_library(run)))
    if args.which == "fresh":
        w.old, w.probe = old_servers.Old(run, args.old_server_image), car_probe(args)
        say(f"servers: the 0.x ones beside them ({args.old_server_image})")
        w.gate("old-servers", lambda: w.old.up())
    if args.which == "m1":
        w.gate("m1-playlist", lambda: m1.prepare(w))
    put_in(w, args, "start")                    # after rig.up, which makes the controls afresh

    w.wine_in = bool(args.windows)
    if args.windows:
        w.pc = Windows(run, args.windows, seed=args.seed)
    if args.windows and args.which != "fresh":       # (that set starts its two versions itself, in one home)
        w.pc.extra = dict(bitrate=m1.KBPS) if args.which == "m1" else {}
    started = time.monotonic()
    if w.pc and args.which != "fresh" and w.gate("pc-start", lambda: w.pc.start(say=say)):
        w.gates["pc-start-seen"] = f"the window drew {time.monotonic() - started:.1f} s after the container started"
        w.gate("pc", lambda: windows_ready(w.pc, "no-wait" in args.breaks, "leave" if args.which == "recap" else "accept"))
    if args.which in ("linking", "presses", "m1") and w.gates.get("pc", "no Windows") is None:
        # The linking set starts with the PC playing: Long Hours, from its first song.
        w.gate("pc-playing", lambda: pc_plays(w.pc))
        if w.gates["pc-playing"] is not None:
            w.gates["pc"] = "could not start the PC playing: " + w.gates["pc-playing"]
    if use_phone:
        from phone import Phone
        w.phone = Phone(run.slice)
        ours = homes.free_for(homes.phone_home(emulator_cache(run)), run.slice, homes.Places())
        try:
            up = w.gate("emulator", lambda: emulator(args.phone_repo, run, "up", (w.old.music_front, w.old.nexus_front) if w.old else ()))
        finally:                                # (Ctrl+C in that minute too: else nobody may ever delete it)
            if ours:
                label_phone(run)
        if up and args.which != "fresh":         # (that set installs its own two versions, one after the other)
            w.gate("phone", lambda: phone_ready(w, args.apk, "no-wait" in args.breaks))
            if args.which in ("linking", "presses", "all", "car", "m1") and w.gates.get("pc", "no Windows") is None and w.gates.get("phone") is None:
                w.gate("linked", lambda: linked(w))
            if args.which == "car" and w.gates.get("phone") is None:
                w.gate("car", lambda: car_ready(w, args))


def car_ready(w, args):
    """The car probe installed and trusted as Android Auto is, and the phone told a car is
    plugged in (Android Auto's car-connection provider: projecting)."""
    from car import Car
    if w.gates.get("car-library") is not None:
        return "the server's Liked songs and playlist were not made: " + w.gates["car-library"]
    w.car = Car(w.phone, car_probe(args))
    w.car.install()
    w.car.connected(True)
    return None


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
               + ("" if have else " (no library.json)") + library_stall(pc.run)
    return None


def library_stall(run):
    """Words for a library copy that never came, from the music requests: a start that takes the
    library in asks for the starred songs (getStarred2) within a second of the whole-library
    answer (search3). Seen 7 Dec twice in about a dozen starts, each while another Wine copy and
    an emulator were busy: search3 answered, nothing of the library asked after it, the copy never
    written. The same shape as Wine's Schannel holding a record (memory
    "wine-github-download-stall": the X15/X16 false linking faults), so probably the rig."""
    try:
        rows = [line.split() for line in (run.evidence / "music.log").read_text().splitlines()]
    except OSError:
        return ""
    pc = [r[3] for r in rows if len(r) >= 4 and r[2] == "pc"]
    if "search3" in pc and "getStarred2" not in pc[pc.index("search3"):]:
        return ("; the library's answer (search3) went out and Windows asked nothing of the library after it "
                "(no getStarred2): the shape of Wine holding a TLS record, probably the rig, not the app")
    return ""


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
    if w.args.which == "m1":
        m1.phone_settings(ph)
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


def emulator(phone_repo, run, what, more=()):
    import subprocess
    env = {**os.environ, "NEXUS_SLICE": run.slice,
           "NEXUS_ANDROID_CACHE": os.environ.get("NEXUS_ANDROID_CACHE", str(run.cache / "emulator"))}
    args = [str(phone_repo / "walks" / "emulator"), what]
    if what == "up":
        args += [str(run.tls / "front.pem"), str(run.music_front), str(run.nexus_front), *map(str, more), str(run.github)]
    result = subprocess.run(args, env=env, capture_output=True, text=True, timeout=900)
    run.evidence.mkdir(parents=True, exist_ok=True)
    (run.evidence / "emulator.out").open("a").write(result.stdout + result.stderr)
    if result.returncode:
        return f"walks/emulator {what} failed ({result.returncode}): {(result.stderr or result.stdout).strip().splitlines()[-1:]}"
    return None


def tear_down(w, run, use_phone, args):
    say("walk: tearing down")
    take_out_all(w, args)                       # a paused backend resumed, before it is removed
    copied = []                                 # the apps' own records, before any home is deleted
    for step in (lambda: w.pc and w.pc.close(),
                 lambda: (keep_windows_logs(w), copied.append("PC")),
                 lambda: (use_phone and keep_phone_logs(w), copied.append("phone")),
                 # NEXUS_KEEP_EMULATOR=1: a sequence of runs keeps its one emulator (and its
                 # slot) from run to run; the caller stops it (walks/emulator down) at the end.
                 lambda: use_phone and not os.environ.get("NEXUS_KEEP_EMULATOR") and emulator(args.phone_repo, run, "down"),
                 lambda: rig.down(run, say=lambda *_: None),
                 lambda: w.old and w.old.down(),
                 lambda: shutil.rmtree(run.controls, ignore_errors=True),
                 lambda: say("walk: " + end_homes(run, use_phone, args, copied))):
        try:
            step()
        except Exception as error:  # noqa: BLE001 - tear down the rest whatever one did
            say(f"walk: tear-down step failed: {error}")


def own_homes(run, use_phone):
    """This walk's own homes: its Windows copy's, and the phone it started."""
    return [("PC", run.homes)] + ([("phone", homes.phone_home(emulator_cache(run)))] if use_phone else [])


def label_phone(run):
    """The phone's home labelled, once it has started: from then on it's this walk's to delete. Never one that was
    there before and is somebody's (`homes.free_for`, asked before the start). (Not where
    phones are kept for everybody, the nightly's own among them: `homes.allowed`.)"""
    cache = emulator_cache(run)
    homes.write_label(homes.phone_home(cache), "phone", run.slice, run.homes.name, [f"nexus-emu-{run.slice}-phone"],
                      Path(os.path.abspath(cache)) / IMAGE_LOCK, homes.Places())


def end_homes(run, use_phone, args, copied):
    """The homes deleted, or left with the reason, in one line."""
    keep = "kept (--keep-homes)" if args.keep_homes else "" if len(copied) == 2 else "an app's records could not be copied out"
    if keep or not os.environ.get("NEXUS_KEEP_EMULATOR"):
        return homes.end_of_walk(own_homes(run, use_phone), run.slice, homes.Places(), keep)
    # One phone for several walks in a row: it goes with the last, or with its label's time.
    said = homes.end_of_walk(own_homes(run, False), run.slice, homes.Places())
    return said + ("; the phone stays for the next walk (NEXUS_KEEP_EMULATOR)" if use_phone else "")


def keep_windows_logs(w):
    """Windows' own records (its diagnostics record, crash log and Wine's output) into the
    evidence before its home is deleted: what to read when a check or a gate says something
    went wrong inside the app."""
    if not w.pc:
        return
    into = w.out / "evidence" / "windows"
    into.mkdir(parents=True, exist_ok=True)
    data = w.pc.folder("data")
    for path in [w.pc.home / "wine.log", *data.glob("*.txt"), *data.glob("*.log")]:
        if path.is_file() and path.stat().st_size < 20 * 2**20:
            shutil.copy2(path, into / path.name)


def keep_phone_logs(w):
    """The phone's log, its list of crashes, and the app's own records, before the emulator stops and its home goes."""
    if not w.phone or w.gates.get("emulator", "not up") is not None:
        return
    into = w.out / "evidence" / "phone"
    into.mkdir(parents=True, exist_ok=True)
    for name, words in (("logcat.txt", ("logcat", "-d")), ("crashes.txt", ("logcat", "-b", "crash", "-d"))):
        (into / name).write_bytes(w.phone.adb(*words))
    from phone import DATA
    # (Each only if it is there: the app's log, what the car asked, and where an app that didn't answer stood.)
    # (1.x keeps its own in files/v1; a phone that had both has both.)
    places = " ".join(f"{DATA}/files/{part}{name}" for part in ("v1/", "") for name in ("diagnostics.txt", "car-record.json"))
    for path in w.phone.sh(f"ls {places} /data/anr/* 2>/dev/null").split():
        (into / (("v1-" if "/files/v1/" in path else "") + Path(path).name)).write_bytes(w.phone.adb("exec-out", "cat", path))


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
        r.run_dir = r.root / "state"
        old_servers.Old(r).down()
        r.run_dir = None
        repo = os.environ.get("NEXUS_PHONE_REPO")
        if repo and (Path(repo) / "walks" / "emulator").exists():
            emulator(Path(repo), r, "down")
        shutil.rmtree(r.controls, ignore_errors=True)
        home.remove_slice(r)
        say("walk: " + homes.end_of_walk([("phone", homes.phone_home(emulator_cache(r)))], r.slice, homes.Places()))
        sys.exit(0)
    if sys.argv[1:] in (["--sweep"], ["--sweep", "--dry-run"]):
        homes.sweep(homes.Places(), dry=len(sys.argv) > 2)
        sys.exit(0)
    sys.exit(main())
