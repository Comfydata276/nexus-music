"""The faults the kit can put in on purpose (`walks/run --break <name>`), to show its checks can
fail: each says what it breaks, when, and which checks it is meant to make fail.

When a fault is in force:
- "start": from before bring-up, for the whole run;
- "late": from the end of readiness, for the whole run;
- a tuple of check ids: only while those checks run, put in as the check begins (or, if
  `armed`, once the check has reached its starting point) and taken out as it ends, so the
  checks before and after meet a sound rig.

Two kinds of fault. Faults of the world the apps live in: a stand-in that stops, holds or
refuses (the live line, the music server, the backend, a broken exe). And presses that never
arrive, or arrive changed (the drivers' `hook`): these show that a check judges what the app
did, never what the kit pressed. Every fault is written in the evidence of each check it
touched."""
import subprocess
import time
from dataclasses import dataclass

SETTLE = 4      # seconds after a hold is taken out: what it held back arrives late, before the next check


@dataclass
class Break:
    what: str
    when: object                # "start", "late" or a tuple of check ids
    targets: dict               # check id -> the result it should give: "FAIL", "NOT RUN", "rig" (NOT RUN, the
                                # rig's own), "not PASS" or "PASS"
    apply: object = None        # (walk, args) -> None
    undo: object = None         # (walk, args) -> None
    armed: bool = False         # scoped: put in only when the check reaches its starting point (w.arm())


def control(name):
    def apply(w, args):
        w.run.controls.mkdir(parents=True, exist_ok=True)
        (w.run.controls / name).touch()

    def undo(w, args):
        held = (w.run.controls / name).exists() and name.startswith("hold-")
        (w.run.controls / name).unlink(missing_ok=True)
        if held:
            time.sleep(SETTLE)
    return apply, undo


def press(device, kind, label, action="drop", exact=True):
    """A press on `device` ("pc" or "phone") of `kind` whose label is `label`: dropped, typed as
    other text (action "garble"), or let through after holding the phone's frames ("hold")."""
    def matches(k, what):
        return k == kind and ((what == label) if exact else (label in (what or "")))

    def apply(w, args):
        target = getattr(w, device)

        def hook(k, what):
            if not matches(k, what):
                return None
            if action == "garble":
                return "qzxv"
            if action == "hold":
                w.run.controls.mkdir(parents=True, exist_ok=True)
                (w.run.controls / f"hold-{device}-up").touch()
                return None
            return "drop"
        target.hook = hook

    def undo(w, args):
        getattr(w, device).hook = None
        held = w.run.controls / f"hold-{device}-up"
        if held.exists():
            held.unlink()
            time.sleep(SETTLE)
    return apply, undo


def host_gone_after_take(seconds=1.5):
    """F16: Windows' This computer is clicked, what the PC sends is held, and the phone (the
    host) leaves the line `seconds` later (its app stopped): the take must end in words that
    say the host can't be reached. The phone's app is started again afterwards."""
    hold_apply, hold_undo = press("pc", "click", "Connect: This computer", "hold")

    def apply(w, args):
        hold_apply(w, args)
        held = w.pc.hook

        def hook(k, what):
            answer = held(k, what)
            if (w.run.controls / "hold-pc-up").exists() and not getattr(w, "_host_gone", None):
                import threading
                w._host_gone = threading.Timer(seconds, w.phone.stop_app)
                w._host_gone.start()
            return answer
        w.pc.hook = hook

    def undo(w, args):
        hold_undo(w, args)
        timer = getattr(w, "_host_gone", None)
        if timer is not None:
            timer.cancel()
            w._host_gone = None
            w.phone.launch()
    return apply, undo


def line_closed_while_take_waits(seconds=1.5):
    """F16 second closing round (M3): what the PC sends is held, the PC's Next goes out (and is
    held), then Connect's This computer is clicked: the take waits behind the Next. `seconds`
    later the live-line tap is stopped, so the PC's line closes while the take waits. What the
    PC says then is what L16 records. The tap is started again afterwards."""
    def apply(w, args):
        def hook(k, what):
            if k == "click" and what == "Connect: This computer" and not getattr(w, "_line_close", None):
                import threading
                import rig
                w.run.controls.mkdir(parents=True, exist_ok=True)
                (w.run.controls / "hold-pc-up").touch()
                w.pc.key("ctrl+Right", "Next on the phone (its message held)")
                time.sleep(.5)
                w._line_close = threading.Timer(seconds, lambda: rig.stop_unit(w.run, "tap"))
                w._line_close.start()
            return None
        w.pc.hook = hook

    def undo(w, args):
        import rig
        w.pc.hook = None
        timer = getattr(w, "_line_close", None)
        if timer is not None:
            timer.cancel()
            w._line_close = None
        if not rig.unit_active(w.run, "tap"):
            rig.start_unit(w.run, "tap", rig.KIT / "standins" / "tap.py", w.run.state, w.run.tap, w.run.backend)
        (w.run.controls / "hold-pc-up").unlink(missing_ok=True)
        time.sleep(SETTLE)
    return apply, undo


def paused(part):
    """A stand-in container paused (a server that stops answering), then resumed."""
    def apply(w, args):
        subprocess.run(["docker", "pause", w.run.name(part)], capture_output=True, check=True)

    def undo(w, args):
        subprocess.run(["docker", "unpause", w.run.name(part)], capture_output=True)
    return apply, undo


def stopped(part):
    """The backend stopped behind the front (the front answers 502), then started again on
    its data."""
    assert part == "backend"

    def apply(w, args):
        import rig
        rig.stop_backend(w.run)

    def undo(w, args):
        import rig
        rig.start_backend(w.run)
    return apply, undo


def broken_exe(w, args):
    """Half of the exe, as a download cut short would leave it."""
    broken = w.out / f"broken-{args.windows.name}"
    with open(args.windows, "rb") as whole, open(broken, "wb") as half:
        half.write(whole.read(args.windows.stat().st_size // 2))
    args.windows = broken


def stop_tap(w, args):
    import rig
    rig.stop_unit(w.run, "tap")


def front_frames(whole):
    """The live line's frames to Wine as whole TLS records (F16's false L16 fault on demand), or
    back in small ones: the front's configuration rewritten and nginx told to read it again."""
    def change(w, args):
        import front
        (w.run.state / "front.conf").write_text(front.config(w.run, whole_frames=whole))
        subprocess.run(["docker", "exec", w.run.name("front"), "nginx", "-s", "reload", "-c", "/state/front.conf"],
                       capture_output=True, check=True)
        time.sleep(1)
    return change


def car_step(match, to="drop"):
    """A step of the car probe (walks/car.py's hook) that never reaches the app (`to` "drop"), or
    reaches it as another step (`to` a function of the walk giving the step). `match`: the
    step's start (e.g. "next", "find:copper")."""
    def apply(w, args):
        def hook(kind, step):
            if not step.startswith(match):
                return None
            return "drop" if to == "drop" else to(w)
        w.car.hook = hook

    def undo(w, args):
        if getattr(w, "car", None) is not None:
            w.car.hook = None
    return apply, undo


def unstar_liked(w, args):
    import rig
    ids = rig.song_ids(w.run)
    for title in rig.CAR_LIKED:
        rig.subsonic(w.run, "unstar", id=ids[title])


def an_undownloaded_song(w):
    """Hour One, chosen as from Long Hours' list (as a car still showing an older list would)."""
    return f"media:track/0/{w.song_ids['Hour One']}/album/{w.car_library['albums']['Long Hours']}"


def missing_song(w, args):
    control(f"refuse-{w.song_ids['Hour One']}")[0](w, args)


BREAKS = {
    # -- whole-run faults ------------------------------------------------------------------
    "relay": Break("after readiness, the live-line tap is stopped (the apps cannot reach each other)", "late",
                   {"L1": "FAIL", **{f"L{n}": "not PASS" for n in range(2, 11)}}, stop_tap),
    "phone-held": Break("after readiness, everything the phone sends on the live line is held back", "late",
                        {"L1": "PASS", "L2": "FAIL", "L4": "FAIL", "L6": "FAIL", "L7": "FAIL", "L8": "FAIL",
                         "L10": "FAIL", "L3": "not PASS", "L9": "not PASS"}, *control("hold-phone-up")),
    "missing-song": Break("after readiness, the music server answers 404 for Hour One (a song it does not have)",
                          "late", {"W3": "FAIL"}, missing_song),
    "library-held": Break("Windows' requests for the whole library (search3) are held from the start", "start",
                          {"W2": "FAIL"}, *control("hold-search3-pc")),
    "phone-library-held": Break("the phone's requests for the whole library (search3) are held from the start",
                                "start", {"P1": "FAIL"}, *control("hold-search3-phone")),
    "exe-broken": Break("Windows is given half of its exe, as a download cut short would leave it", "start",
                        {"W1": "FAIL"}, broken_exe),
    "wine-whole-frames": Break("from the start, the live line's frames reach Wine as whole TLS records: one over "
                               "about 1 KB is held by Wine until more data comes (F16); the kit must say NOT RUN "
                               "(rig), never PASS or FAIL, for a check it touches (L16: Hour One's Full is over "
                               "1 KB)", "start",
                               {"L16": "rig"}, front_frames(True), front_frames(False)),
    "no-wait": Break("readiness is not waited for: checks start as soon as each app has signed in", "start", {}),
    # -- faults for one check --------------------------------------------------------------
    "recap-accept-lost": Break("R1, R2: Windows' clicks on the yearly recap notice's OK never arrive", ("R1", "R2"),
                               {"R1": "FAIL", "R2": "FAIL"}, *press("pc", "click", "the yearly recap notice (A2): OK", exact=False),
                               armed=True),
    "pause-lost": Break("W4: Windows' Space never arrives", ("W4",), {"W4": "FAIL"}, *press("pc", "key", "space")),
    "next-lost": Break("W5: Windows' Ctrl+Right never arrives", ("W5",), {"W5": "FAIL"},
                       *press("pc", "key", "ctrl+Right")),
    "menu-lost": Break("W6: the click on the row menu's Add to queue never arrives", ("W6",), {"W6": "FAIL"},
                       *press("pc", "click", "Add to queue")),
    "typing-garbled": Break("W7: what is typed into Windows' search arrives as other letters", ("W7",),
                            {"W7": "FAIL"}, *press("pc", "type", "glaswork", "garble")),
    "backend-paused": Break("W8 and P7: the Nexus backend stops answering while the stats page loads",
                            ("W8", "P7"), {"W8": "FAIL", "P7": "FAIL"}, *paused("backend")),
    "phone-stream-refused": Break("P2: the music server refuses the phone's streams (404)", ("P2",), {"P2": "FAIL"},
                                  *control("refuse-stream-phone")),
    "phone-pause-lost": Break("P3: the phone's Pause tap never arrives", ("P3",), {"P3": "FAIL"},
                              *press("phone", "tap", "Pause")),
    "phone-next-lost": Break("P4: the phone's Next tap never arrives", ("P4",), {"P4": "FAIL"},
                             *press("phone", "tap", "Next")),
    "phone-menu-lost": Break("P5 and L11: the tap on the song menu's Add to queue never arrives", ("P5", "L11"),
                             {"P5": "FAIL", "L11": "FAIL"}, *press("phone", "tap", "Add to queue")),
    "phone-typing-garbled": Break("P6: what is typed into the phone's search arrives as other letters", ("P6",),
                                  {"P6": "FAIL"}, *press("phone", "type", "glaswork", "garble")),
    "play-held": Break("L3: the phone's Play is pressed, and its message to the PC held back", ("L3",),
                       {"L3": "FAIL"}, *press("phone", "tap", "Play", "hold")),
    "handback-held": Break("L9 and L21: the phone's pick of the PC is pressed, and its message held back",
                           ("L9", "L21"), {"L9": "FAIL", "L21": "FAIL"}, *press("phone", "tap", "device row Porch", "hold")),
    "play-next-lost": Break("L13: the tap on the song menu's Play next never arrives", ("L13",), {"L13": "FAIL"},
                            *press("phone", "tap", "Play next")),
    "seek-held": Break("L12 and L25: the phone's seek is pressed, and its message held back", ("L12", "L25"),
                       {"L12": "FAIL", "L25": "FAIL"}, *press("phone", "tap", "Seek ", "hold", exact=False)),
    "previous-held": Break("L14: the phone's Previous is pressed, and its message held back", ("L14",),
                           {"L14": "FAIL"}, *press("phone", "tap", "Previous", "hold")),
    "connect-held": Break("L15: Windows' Connect pick of the phone is clicked, and its message held back", ("L15",),
                          {"L15": "FAIL"}, *press("pc", "click", "Connect: sdk_gphone64_x86_64", "hold")),
    "takeback-held": Break("L16: Windows' This computer is clicked, and its message to the phone held back", ("L16",),
                           {"L16": "FAIL"}, *press("pc", "click", "Connect: This computer", "hold")),
    "takeback-host-gone": Break("L16: Windows' This computer is clicked, its message to the phone held back, and "
                                "the phone's app stopped 1.5 s later (the host leaves the line)", ("L16",),
                                {"L16": "FAIL"}, *host_gone_after_take()),
    "takeback-line-closed": Break("L16: what the PC sends is held, its Next goes out, This computer is clicked "
                                  "(the take waits behind the Next), and the live-line tap is stopped 1.5 s later "
                                  "(the PC's line closes while the take waits)", ("L16",),
                                  {"L16": "FAIL"}, *line_closed_while_take_waits()),
    "pc-up-held": Break("L17 to L19: everything the PC sends on the live line is held back", ("L17", "L18", "L19"),
                        {"L17": "FAIL", "L18": "FAIL", "L19": "FAIL"}, *control("hold-pc-up"), armed=True),
    "phone-move-held": Break("L20: the phone's pick of This phone is pressed, and its message held back", ("L20",),
                             {"L20": "FAIL"}, *press("phone", "tap", "device row This phone", "hold")),
    "songs-row-held": Break("L23: the tap on a row of the phone's Songs is pressed, and its message held back",
                            ("L23",), {"L23": "FAIL"}, *press("phone", "tap", "row Copper Four", "hold")),
    "remove-lost": Break("L24: the tap on Remove from queue never arrives", ("L24",), {"L24": "FAIL"},
                         *press("phone", "tap", "Remove from queue")),
    "link-down-held": Break("L31: what the PC tells the phone is held back while the phone links", ("L31",),
                            {"L31": "FAIL"}, *control("hold-phone-down"), armed=True),
    # -- the car set (checks/car.py) ------------------------------------------------------
    "car-liked-gone": Break("C1: before the phone signs in, the server's Liked songs are emptied (unstarred): "
                            "Home's Liked songs is not the 3 songs C1 expects", "start", {"C1": "FAIL"},
                            unstar_liked),
    "car-next-lost": Break("C3: the car's Next never reaches the app", ("C3",), {"C3": "FAIL"}, *car_step("next")),
    "car-order-lost": Break("C4: the car's choice of Title in the order row never reaches the app", ("C4",),
                            {"C4": "FAIL"}, *car_step("open:order/")),
    "car-picks-undownloaded": Break("C5: the car's choice of a downloaded song reaches the app as Hour One (not "
                                    "downloaded), as from an older list", ("C5",), {"C5": "FAIL"},
                                    *car_step("choose:downloads-album/", an_undownloaded_song)),
    "car-search-garbled": Break("C7: the car's search words reach the app as other letters", ("C7",),
                                {"C7": "FAIL"}, *car_step("find:copper", lambda w: "find:qzxv")),
    "close-unheard": Break("L29: what reaches the phone is held back while the PC closes", ("L29",), {"L29": "FAIL"},
                           *control("hold-phone-down")),
}


def put_in(w, args, when):
    """Puts in the run-wide faults given for `when` ("start" or "late")."""
    for name in args.breaks:
        b = BREAKS[name]
        if b.when == when and b.apply:
            b.apply(w, args)
            w.log("gates", f"broken on purpose: {name}: {b.what}")


def scoped(args):
    """{check id: [(name, Break)]} for the faults that live only while one check runs."""
    found = {}
    for name in args.breaks:
        b = BREAKS[name]
        if isinstance(b.when, tuple):
            for check in b.when:
                found.setdefault(check, []).append((name, b))
    return found


def take_out_all(w, args):
    for name in args.breaks:
        b = BREAKS[name]
        if b.undo:
            try:
                b.undo(w, args)
            except Exception:  # noqa: BLE001 - tear-down follows anyway
                pass

