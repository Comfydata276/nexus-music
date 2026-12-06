"""The plain local set: each app alone (the other not running or not signed in): start, sign in,
play, pause, next, queue, search, the stats page.

Each verdict comes from something the app cannot fake by drawing: Windows' sound (the walk
song's tone names it), its saved queue and its own copy of the library; Android's record that
the phone's player is started. The screen is read only to find what to press, and for pages
that only the screen shows (search results, stats)."""
import time

import library
from walk import Fail, NotRun, staying, until

N = sum(1 for _ in library.songs())


# ---- Windows -----------------------------------------------------------------------------
def windows_checks(w):
    pc = w.pc

    def start():
        # This check is the start itself: a window that never drew is its FAIL; a rig that
        # could not try (no image, no exe) is NOT RUN.
        why = w.gates.get("pc-start", "not reached")
        if why:
            if "did not draw" in why or "exited at start" in why:
                raise Fail(why)
            raise NotRun(why)
        return w.gates.get("pc-start-seen", "") or "the window drew"

    def sign_in():
        # Signed in and its own copy of the library whole: what the readiness gate waited for.
        why = w.gates.get("pc", "not reached")
        if why:
            raise (Fail if "library is not whole" in why else NotRun)(why)
        copy = pc.library_copy()
        return f"signed in as {pc.settings().get('sign_in_email')}; its copy of the library holds {copy[0]} of {N} songs"

    def play():
        pc.open_album("Long Hours")
        pc.play_row("Hour One")
        song = until(pc.song, 15)
        if song != "Hour One":
            raise Fail(f"no sound of Hour One within 15 s after a double-click on its row (heard: {song or 'nothing'})")
        until(lambda: pc.sounding(1), 5)
        queue = until(pc.queue, 5)
        return f"Hour One sounding; saved queue {queue[0] if queue else '?'}"

    def pause():
        if not until(lambda: pc.sounding(1), 5):
            raise NotRun("Windows was not playing before the press")
        pc.key("space", "pause")
        if not until(lambda: not pc.sounding(), 5):
            raise Fail("still sounding 5 s after Space")
        if not staying(lambda: not pc.sounding(), 2):
            raise Fail("went quiet, then sounded again within 2 s")
        return "quiet within 5 s of Space, and stayed quiet"

    def next_():
        if not pc.sounding(1):
            pc.key("space", "play")
        before = until(lambda: pc.sounding(1) and pc.song(), 6)
        if not before:
            raise NotRun("Windows did not resume before the press")
        pc.key("ctrl+Right", "next")
        queue = pc.queue()
        titles = queue[0] if queue else []
        expected = titles[titles.index(before) + 1] if before in titles[:-1] else None
        after = until(lambda: (s := pc.song()) != before and s, 10)
        if not after:
            raise Fail(f"still {before} 10 s after Ctrl+Right")
        if expected and after != expected:
            raise Fail(f"went from {before} to {after}, not to the next in the queue ({expected})")
        return f"{before} → {after} within 10 s of Ctrl+Right"

    def queue():
        pc.search("Copper Two")
        pc.row_menu("Copper Two", "Add to queue")
        found = until(lambda: (q := pc.queue()) and "Copper Two" in q[0] and q, 6)
        if not found:
            raise Fail("Copper Two is not in the saved queue 6 s after Add to queue")
        titles, place = found
        return f"saved queue now {titles} (playing #{place + 1}); Copper Two added"

    def search():
        # A typing mistake: only the app's own copy of the library forgives it.
        pc.search("glaswork")
        if not pc.find_on_page("Glasswork", 8):
            raise Fail("searching 'glaswork' found no Glasswork")
        return "'glaswork' (a typo) found the album Glasswork"

    def stats():
        pc.key("Escape")
        pc.open_stats()
        # "1 song start" on a new server, "2 song starts" after.
        loaded = until(lambda: pc.words("song starts") or pc.words("song start") or pc.words("Couldn't reach"), 25, 1)
        if not loaded or pc.words("Couldn't reach"):
            raise Fail("the stats page said it couldn't reach the Nexus server" if loaded
                       else "the stats page showed no figures within 25 s")
        return "Your stats drew its figures (song starts)"

    return [
        ("W1", "Windows: starts", ["servers"], start),
        ("W2", "Windows: signs in, holds its library", ["pc-start"], sign_in),
        ("W3", "Windows: plays an album's song", ["pc"], play),
        ("W4", "Windows: pause", ["pc"], pause),
        ("W5", "Windows: next", ["pc"], next_),
        ("W6", "Windows: add to queue", ["pc"], queue),
        ("W7", "Windows: search (with a typo)", ["pc"], search),
        ("W8", "Windows: stats page loads", ["pc"], stats),
    ]


# ---- the phone ---------------------------------------------------------------------------
def phone_checks(w):
    ph = w.phone

    def sign_in():
        why = w.gates.get("phone", "not reached")
        if why:
            raise (Fail if "library is not whole" in why else NotRun)(why)
        count, complete = ph.library_copy()
        return f"signed in; its copy of the library holds {count} of {N} songs, complete={complete}"

    def play():
        ph.open_album("Long Hours")
        ph.tap("Play Long Hours")
        if not until(ph.sounding, 10, .5):
            raise Fail("the phone's player did not start within 10 s of Play")
        title, button, line = ph.mini()
        if line:
            raise Fail(f"it played elsewhere ({line})")
        if title != "Hour One":
            raise Fail(f"the phone plays {title}, not Hour One")
        return "the phone's own player started on Hour One"

    def pause():
        if not until(ph.sounding, 5, .5):
            raise NotRun("the phone was not playing before the press")
        ph.home()
        ph.tap("Pause")
        if not until(lambda: not ph.sounding(), 5, .5):
            raise Fail("the phone's player still started 5 s after Pause")
        return "the phone's player stopped"

    def next_():
        np = ph.now_playing()
        if np["button"] == "Play":
            ph.tap("Play")
        if not until(ph.sounding, 6, .5):
            raise NotRun("the phone did not resume before the press")
        before = ph.now_playing()["title"]
        ph.tap("Next")
        after = until(lambda: (t := ph.now_playing()["title"]) != before and t, 8, .5)
        if not after:
            raise Fail(f"still {before} 8 s after Next")
        if not ph.sounding():
            raise Fail(f"moved to {after} but the player is not started")
        return f"{before} → {after}, playing"

    def queue():
        ph.search("Copper Two")
        ph.song_menu("Copper Two", "Add to queue")
        ph.open_now_playing()
        ph.tap("Queue")
        if ph.find("Copper Two", 6) is None:
            raise Fail("Copper Two is not in the queue after Add to queue")
        ph.back()
        return "Copper Two is in the queue"

    def search():
        screen = ph.search("glaswork")
        if "Glasswork" not in screen:
            raise Fail("searching 'glaswork' found no Glasswork")
        return "'glaswork' (a typo) found Glasswork"

    def stats():
        ph.open_stats()
        figures = ("song starts", "song start")
        loaded = until(lambda: (s := ph.labels()) and (any(f in s for f in figures) or any("couldn" in x.lower() for x in s)) and s, 20, 1)
        if not loaded or not any(f in loaded for f in figures):
            raise Fail("the stats page showed no figures within 20 s" if not loaded else
                       "the stats page said: " + next(x for x in loaded if "couldn" in x.lower()))
        return "Your stats drew its figures (song starts)"

    return [
        ("P1", "Phone: signs in, holds its library", ["emulator"], sign_in),
        ("P2", "Phone: plays an album", ["phone"], play),
        ("P3", "Phone: pause", ["phone"], pause),
        ("P4", "Phone: next", ["phone"], next_),
        ("P5", "Phone: add to queue", ["phone"], queue),
        ("P6", "Phone: search (with a typo)", ["phone"], search),
        ("P7", "Phone: stats page loads", ["phone"], stats),
    ]
