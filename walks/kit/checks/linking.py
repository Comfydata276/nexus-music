"""The first ten linking checks: an ordinary PC and phone on one account, the PC playing, the
phone following and steering it. Chosen from the thirty that X14's section C scripted, by what
a pair meets most (the rest come in a later piece).

What decides each verdict: which device sounds, and what (Windows' sound names the walk song
by its tone and gives its level; Android says whether the phone's player is started), and what
the phone shows. Every check starts from "the PC is playing and the phone follows it"; if that
cannot be had first, the check is NOT RUN, never PASS."""
import time

from config import PC_NAME
from walk import Fail, NotRun, staying, until

NEEDS = ["pc", "phone", "linked"]


def start_pc_playing(w):
    """The starting point of every check: the PC sounding, the phone quiet and following."""
    pc, ph = w.pc, w.phone
    for _ in range(3):
        if pc.sounding(1) and not ph.sounding():
            break
        if ph.sounding():
            # Left playing by an earlier check (it handed playback to the phone): back to the PC.
            try:
                ph.play_on(PC_NAME)
            except Exception:  # noqa: BLE001 - judged just below
                pass
            until(lambda: pc.sounding(1) and not ph.sounding(), 12, .5)
            continue
        # A PC that has only just started is not yet a second into its sound: Space then
        # would pause it. Give it time first, and press only on a PC that is quiet. (If the
        # phone was left as the host, paused, this plays the phone: the next turn moves it.)
        if not until(lambda: pc.sounding(1), 3) and not pc.sounding(0.3):
            pc.key("space", "set-up: play")
            until(lambda: pc.sounding(1) or ph.sounding(), 6, .5)
    song = until(lambda: pc.sounding(1) and pc.song(), 6)
    queue = pc.queue()
    if song and queue and queue[1] >= len(queue[0]) - 2:
        # Fewer than two songs after this one (an earlier check left a short queue): Next
        # would end in quiet, rightly, and the checks would judge that. Long Hours instead.
        pc.open_album("Long Hours")
        pc.play_row("Hour One")
        song = until(lambda: pc.sounding(1) and pc.song() == "Hour One" and "Hour One", 12)
        pc.key("Escape")
    if not song or ph.sounding():
        raise NotRun(f"could not first have the PC playing and the phone quiet (PC: {song or 'quiet'}, "
                     f"phone {'sounding' if ph.sounding() else 'quiet'})")
    return song


def linking_checks(w):
    pc, ph = w.pc, w.phone

    def pc_playing():
        return start_pc_playing(w)

    def follows():
        song = pc_playing()
        np = until(lambda: (n := ph.now_playing()) and n["title"] == song and n["line"] and n, 15, .5)
        if not np:
            n = ph.now_playing()
            raise Fail(f"PC plays {song}; the phone shows {n['title']!r}, {n['line'] or 'no device line'}")
        if np["line"] != f"Playing on {PC_NAME}":
            raise Fail(f"the phone shows {np['line']!r}")
        if ph.sounding():
            raise Fail("the phone sounds too")
        return f"PC plays {song}; phone shows {song}, '{np['line']}', button {np['button']}, phone quiet"

    def phone_pause():
        song = pc_playing()
        ph.open_now_playing()
        ph.tap("Pause")
        if not until(lambda: not pc.sounding(), 8):
            raise Fail(f"the PC still sounds {song} 8 s after the phone's Pause")
        if not staying(lambda: not pc.sounding(), 2):
            raise Fail("the PC went quiet, then sounded again")
        shown = until(lambda: ph.now_playing()["button"] == "Play", 6, .5)
        return "PC quiet within 8 s; phone shows Play" if shown else "PC quiet within 8 s (but the phone still shows Pause)"

    def phone_play():
        song = pc_playing()
        ph.open_now_playing()
        ph.tap("Pause")
        if not until(lambda: not pc.sounding(), 8):
            raise NotRun("could not first pause the PC from the phone")
        until(lambda: ph.now_playing()["button"] == "Play", 6, .5)
        ph.tap("Play")
        again = until(pc.song, 8)
        if not again:
            raise Fail("the PC stayed quiet 8 s after the phone's Play")
        if again != song:
            raise Fail(f"the PC resumed on {again}, not {song}")
        if ph.sounding():
            raise Fail("the phone sounds too")
        return f"PC sounding {song} again within 8 s; phone quiet"

    def phone_next():
        song = pc_playing()
        ph.open_now_playing()
        ph.tap("Next")
        after = until(lambda: (s := pc.song()) and s != song and s, 10)
        if not after:
            raise Fail(f"the PC still plays {song} 10 s after the phone's Next" if pc.song() == song
                       else f"the PC played {song}; 10 s after the phone's Next it is "
                            + ("quiet" if not pc.sounding() else "sounding no walk song"))
        shown = until(lambda: ph.now_playing()["title"] == after, 8, .5)
        if not shown:
            raise Fail(f"the PC moved to {after} but the phone shows {ph.now_playing()['title']}")
        return f"PC {song} → {after}; the phone shows {after}"

    def pc_transport():
        song = pc_playing()
        ph.open_now_playing()
        pc.key("space", "pause")
        if not until(lambda: ph.now_playing()["button"] == "Play", 10, .5):
            raise Fail("the PC paused but the phone still shows Pause after 10 s")
        pc.key("space", "play")
        if not until(lambda: ph.now_playing()["button"] == "Pause", 10, .5):
            raise Fail("the PC played again but the phone still shows Play after 10 s")
        pc.key("ctrl+Right", "next")
        after = until(lambda: (s := pc.song()) and s != song and s, 10)
        if not after:
            raise NotRun(f"the PC's Ctrl+Right did not move on from {song}")
        if not until(lambda: ph.now_playing()["title"] == after, 10, .5):
            raise Fail(f"the PC moved to {after}; the phone shows {ph.now_playing()['title']} after 10 s")
        return f"the phone showed the PC's pause, play and next ({song} → {after})"

    def phone_song():
        pc_playing()
        ph.search("Copper Three")
        ph.tap_result("Copper Three")
        song = until(lambda: pc.song() == "Copper Three" and "Copper Three", 10)
        toast = [x for x in ph.labels() if "couldn" in x.lower()]
        if not song:
            raise Fail(f"the PC plays {pc.song() or 'nothing'} 10 s after Copper Three was tapped on the phone"
                       + (f"; the phone says {toast[0]!r}" if toast else ""))
        if ph.sounding():
            raise Fail("the phone sounds too")
        return "the PC plays Copper Three; the phone stays quiet"

    def phone_album():
        pc_playing()
        ph.open_album("Glasswork")
        ph.tap("Play Glasswork")
        song = until(lambda: pc.song() == "Glass Harbour" and "Glass Harbour", 10)
        if not song:
            toast = [x for x in ph.labels() if "couldn" in x.lower()]
            raise Fail(f"the PC plays {pc.song() or 'nothing'} 10 s after Play Glasswork on the phone"
                       + (f"; the phone says {toast[0]!r}" if toast else ""))
        if ph.sounding():
            raise Fail("the phone sounds too")
        return "the PC plays Glass Harbour (the album's first); the phone stays quiet"

    def to_phone():
        song = pc_playing()
        ph.play_on("This phone")
        if not until(ph.sounding, 10, .5):
            raise Fail("the phone's player did not start within 10 s of picking This phone")
        if not until(lambda: not pc.sounding(), 6):
            raise Fail("the phone plays, and the PC still sounds 6 s later")
        title = ph.now_playing()["title"]
        if title != song:
            raise Fail(f"the PC played {song}; the phone plays {title}")
        return f"the phone plays {song}; the PC is quiet"

    def back_to_pc():
        if not ph.sounding():
            song = pc_playing()
            ph.play_on("This phone")
            if not until(lambda: ph.sounding() and not pc.sounding(), 12, .5):
                raise NotRun("could not first hand playback to the phone")
        song = ph.now_playing()["title"]
        ph.play_on(PC_NAME)
        heard = until(pc.song, 12)
        if not heard:
            raise Fail(f"the PC stayed quiet 12 s after picking {PC_NAME} on the phone")
        if heard != song:
            raise Fail(f"the phone played {song}; the PC plays {heard}")
        if not until(lambda: not ph.sounding(), 6, .5):
            raise Fail("the PC plays, and the phone's player is still started")
        return f"the PC plays {song} again; the phone stopped"

    def volume():
        pc_playing()
        ph.open_now_playing()
        time.sleep(1.5)
        before = pc.level(1.5)
        for _ in range(3):
            ph.key("KEYCODE_VOLUME_DOWN")
        lower = until(lambda: (lv := pc.level(1.0)) < before * 0.8 and lv, 8, .5)
        if not lower:
            raise Fail(f"the PC's level stayed at {pc.level():.4f} (from {before:.4f}) 8 s after three volume-down presses")
        for _ in range(3):
            ph.key("KEYCODE_VOLUME_UP")
        back = until(lambda: (lv := pc.level(1.0)) > lower * 1.15 and lv, 8, .5)
        if not back:
            raise Fail(f"down worked ({before:.4f} → {lower:.4f}); up did not bring it back within 8 s")
        return f"PC level {before:.4f} → {lower:.4f} → {back:.4f} with the phone's volume keys"

    return [
        ("L1", "Phone follows the PC", NEEDS, follows),
        ("L2", "Pause from the phone", NEEDS, phone_pause),
        ("L3", "Play from the phone", NEEDS, phone_play),
        ("L4", "Next from the phone", NEEDS, phone_next),
        ("L5", "PC's pause, play, next shown on the phone", NEEDS, pc_transport),
        ("L6", "A song chosen on the phone while the PC plays", NEEDS, phone_song),
        ("L7", "An album's Play from the phone", NEEDS, phone_album),
        ("L8", "Hand playback to the phone (Devices)", NEEDS, to_phone),
        ("L9", "Hand it back to the PC (phone's Devices)", NEEDS, back_to_pc),
        ("L10", "Volume from the phone", NEEDS, volume),
    ]
