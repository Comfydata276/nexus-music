"""Linking checks L11 to L31: the rest of X14 section C that an emulator and a Wine copy can
judge, on the same starting point as L1 to L10 (the PC playing, the phone following), and one
more met while building the kit (L31: the phone links while the PC is already playing).

What decides each verdict, as before: which device sounds and what (Windows' sound names the
song; Android's media session gives the phone's own title, state and position, also with its
screen off), the PC's saved queue, the positions the PC reports on the live line, and, only
where nothing else shows it, the phone's screen. Kept to the end, in this order, because they
change the world for the checks after them: freezing the PC (L27, L28), restarting the phone
(L31), signing out (L30), closing the PC (L29)."""
import subprocess
import threading
import time

import live
from checks.linking import start_pc_playing
from config import PC_NAME, PEOPLE, PHONE_NAME
from walk import Fail, NotRun, staying, until

NEEDS = ["pc", "phone", "linked"]
LINK_SHOWN = 15          # seconds: the small player must say "Playing on <PC>" this soon after linking


def linking_more_checks(w):
    pc, ph, run = w.pc, w.phone, w.run

    def pc_playing():
        return start_pc_playing(w)

    def long_hours():
        """The PC playing Long Hours from Hour One (songs of ten minutes: none ends in a check)."""
        pc_playing()
        pc.open_album("Long Hours")
        pc.play_row("Hour One")
        if until(lambda: pc.song() == "Hour One" and pc.sounding(1), 12) is None:
            raise NotRun(f"could not first start Long Hours on the PC (it plays {pc.song() or 'nothing'})")
        pc.key("Escape")
        return "Hour One"

    def phone_hosting():
        """The phone playing as the host, the PC quiet, and the move settled: held for 3 s (a
        check that begins in the middle of the last one's hand-over would test that, not
        itself; L16 once took back 1.7 s after L15 handed over, and the PC stayed quiet)."""
        if not (ph.sounding() or pc.sounding()) and ph.session()["state"] == "paused":
            # Both quiet with the phone's player paused (the last check's held presses can
            # arrive late and pause a phone host): Play on the phone first.
            try:
                ph.open_now_playing()
                ph.tap("Play")
            except Exception:  # noqa: BLE001 - judged just below
                pass
            until(lambda: ph.sounding() or pc.sounding(), 6, .5)
        if not (ph.sounding() and not pc.sounding()):
            pc_playing()
            ph.play_on("This phone")
        if not until(lambda: ph.sounding() and not pc.sounding(), 12, .5):
            raise NotRun("could not first hand playback to the phone")
        if not staying(lambda: ph.sounding() and not pc.sounding(), 3, .5):
            raise NotRun("the phone did not hold the playback for 3 s")
        return ph.session()["title"]

    def queue_titles():
        q = pc.queue()
        return (q[0], q[1]) if q else ([], None)

    def evidence(name):
        return w.out / "evidence" / w.current / name

    # -- L11 to L14: the phone's song menus and transport while following ------------------
    def add_to_queue():
        long_hours()
        ph.search("Copper Four")
        ph.song_menu("Copper Four", "Add to queue")
        found = until(lambda: "Copper Four" in queue_titles()[0], 8)
        if not found:
            raise Fail(f"Copper Four is not in the PC's saved queue 8 s after Add to queue on the phone ({queue_titles()[0]})")
        if ph.sounding():
            raise Fail("the phone sounds")
        return f"the PC's saved queue: {queue_titles()[0]}"

    def seek():
        song = long_hours()          # ten minutes: 80% is 480 s, well past the 300 s judged
        since = time.time()
        ph.seek(0.8)
        got = until(lambda: (p := live.position(run, "pc", since + 0.5)) and p[2] > 300 and p, 10, .5)
        if not got:
            last = live.position(run, "pc", since)
            raise Fail(f"10 s after a seek to 80% on the phone the PC reports {last[2]:.0f} s" if last
                       else "the PC reported no position after the phone's seek")
        heard = until(pc.song, 6)          # (a seek leaves a moment of quiet)
        if heard != song:
            raise Fail(f"the PC moved from {song} to {heard or 'quiet'} on a seek")
        return f"the PC reports {got[2]:.0f} s of {song} after a seek to 80% (480 s); still sounding it"

    def play_next():
        long_hours()
        ph.search("Copper Five")
        ph.song_menu("Copper Five", "Play next")
        got = until(lambda: (q := queue_titles()) and q[1] is not None and len(q[0]) > q[1] + 1
                    and q[0][q[1] + 1] == "Copper Five" and q, 8)
        if not got:
            titles, at = queue_titles()
            raise Fail(f"after Play next on the phone the PC's queue is {titles} (playing #{(at or 0) + 1}), Copper Five not next")
        return f"Copper Five is next in the PC's queue: {got[0]}"

    def previous():
        # The app's rule (as a CD player): a few seconds into a song Previous restarts it;
        # pressed again at once, it goes to the song before. Two presses a second apart.
        song = pc_playing()
        ph.open_now_playing()
        ph.tap("Next")
        moved = until(lambda: (s := pc.song()) and s != song and s, 10)
        if not moved:
            raise NotRun(f"the phone's Next did not first move the PC on from {song}")
        time.sleep(4)
        button = ph.find("Previous", 4)          # found once: the second press must follow at once
        if button is None:
            raise NotRun("no Previous on Now Playing")
        ph.tap_xy(*ph.point(button), what="Previous")
        time.sleep(.8)
        ph.tap_xy(*ph.point(button), what="Previous")
        back = until(lambda: pc.song() == song and song, 10)
        if not back:
            raise Fail(f"after Next ({song} → {moved}) two Previous presses on the phone left the PC on "
                       f"{pc.song() or 'nothing'}")
        return f"{song} → {moved}; Previous twice on the phone (restart, then back): the PC plays {song}"

    # -- L15 to L19: Windows' Connect, and the PC steering the phone ------------------------
    def pc_hands_to_phone():
        song = pc_playing()
        pc.connect(PHONE_NAME)
        if not until(ph.sounding, 10, .5):
            pc.close_connect()
            raise Fail(f"the phone's player did not start 10 s after Windows' Connect picked {PHONE_NAME}")
        pc.close_connect()
        if not until(lambda: not pc.sounding(), 6):
            raise Fail("the phone plays, and the PC still sounds 6 s later")
        title = ph.session()["title"]
        if title != song:
            raise Fail(f"the PC played {song}; the phone plays {title}")
        return f"the phone plays {song}; the PC is quiet"

    def pc_takes_back():
        song = phone_hosting()
        pc.connect("This computer")
        clicked = time.time()
        time.sleep(1.5)
        pc.shot(evidence("pc-connect.png"))      # what Connect showed just after the click
        # What Connect says while the PC is quiet, each time it changes (F16: whether a press
        # that does not go says why, and for how long the words stay).
        said, heard = [], None
        while time.time() - clicked < 11.5 and not (heard := pc.song()):
            words = pc.connect_text()
            if not said or words != said[-1][1]:
                said.append((time.time() - clicked, words))
                pc.note(f"(Connect at +{said[-1][0]:.1f} s: {words})")
        if not heard:
            pc.shot(evidence("pc-connect-after.png"))
            # Whether what Connect says about it stays to be read: a notice with its reason is
            # kept until read, no timer takes it (F16 second closing round), so it is watched to
            # +30 s and pictured then.
            pictured = False
            while time.time() - clicked < 31:
                words = pc.connect_text()
                if words != said[-1][1]:
                    said.append((time.time() - clicked, words))
                    pc.note(f"(Connect at +{said[-1][0]:.1f} s: {words})")
                if not pictured and time.time() - clicked >= 30:
                    pc.shot(evidence("pc-connect-30s.png"))
                    pc.note(f"(Connect at +30 s: {words})")
                    pictured = True
                time.sleep(.2)
        pc.close_connect()
        if not heard:
            raise Fail("the PC stayed quiet 11.5 s after This computer in Windows' Connect; Connect said (to +30 s): "
                       + " | ".join(f"+{at:.0f} s {words[-90:]}" for at, words in said)
                       + " (pictures: pc-connect.png, pc-connect-after.png, pc-connect-30s.png)")
        if not until(lambda: not ph.sounding(), 6, .5):
            raise Fail(f"the PC plays {heard}, and the phone's player is still started 6 s later")
        if heard != song:
            raise Fail(f"the phone played {song}; the PC took over with {heard}")
        return f"the PC plays {song} again; the phone stopped"

    # -- L16a to L16c (F16 third closing round): a kept "nothing was moved", and what ends it ---
    def kept_on_screen():
        """The take's kept words on the PC's screen (its toast, Connect closed)."""
        text = pc.text().casefold().replace("\u2019", "'")
        return "nothing was moved" in text or "get the queue" in text

    def hold_pc(on):
        run.controls.mkdir(parents=True, exist_ok=True)
        held = run.controls / "hold-pc-up"
        if on:
            held.touch()
        elif held.exists():
            held.unlink()
            time.sleep(4)          # what it held back arrives, before the next step

    def kept_take(before_click=None):
        """The phone hosting; what the PC sends held; Connect's This computer clicked and Connect
        closed at once: the take times out (10 s) and its words are kept, as a toast. The hold
        stays in force (the caller lets it go), so the take's request cannot reach the phone late
        and end the words itself."""
        song = phone_hosting()
        hold_pc(True)
        if not pc.words("Connect", box=pc.CONNECT):
            pc.key("ctrl+shift+d", "Connect")
        if before_click:
            before_click()
        pc.connect("This computer")
        clicked = time.time()
        time.sleep(.6)
        pc.close_connect()
        if not until(kept_on_screen, 16, .5):
            pc.shot(evidence("pc-no-kept.png"))
            raise NotRun(f"no kept 'nothing was moved' on the PC 16 s after This computer (screen: "
                         f"{pc.text()[-160:]}; picture: pc-no-kept.png)")
        pc.note(f"(kept words shown {time.time() - clicked:.1f} s after This computer)")
        time.sleep(3)
        if not kept_on_screen():
            raise NotRun("the kept 'nothing was moved' went on its own within 3 s")
        return song

    def kept_then_play_here():
        """(a) The kept words, then the phone leaves (its app stopped) so the PC's own player is
        its own, then Play (Space) on the PC: the words go and the PC plays. Space is a press, and
        a press reads the kept words first: this shows a press reads them. L16c and L16d are the
        checks of the typed signal (the PC's player starting, with no press on the PC)."""
        kept_take()
        try:
            ph.stop_app()
            time.sleep(8)          # the phone's leaving reaches the PC
            hold_pc(False)
            pc.shot(evidence("pc-kept.png"))
            if not kept_on_screen():
                raise NotRun("the kept words went when the phone left, before Play was pressed (picture: pc-kept.png)")
            pc.key("space", "Play on the PC's own player")
            pressed = time.time()
            heard = until(lambda: pc.sounding() and pc.song(), 10, .5)
            time.sleep(1)
            pc.shot(evidence("pc-after-play.png"))
            if not heard:
                raise Fail("the PC stayed quiet 10 s after Play on its own player (pictures: pc-kept.png, pc-after-play.png)")
            if kept_on_screen():
                raise Fail(f"the PC plays {heard} and the kept 'nothing was moved' is still up "
                           f"{time.time() - pressed:.0f} s after Play (picture: pc-after-play.png)")
            return (f"the phone left, Play on the PC: the PC plays {heard}; the kept words are gone; "
                    f"the screen says: {pc.text()[-160:]} (pictures: pc-kept.png, pc-after-play.png)")
        finally:
            hold_pc(False)
            since = time.time()
            ph.launch()
            until(lambda: live.ready_since(run, "phone", since), 40, 1)
            ph.home()

    strip_read = []

    def offer_point():
        """Where the offer is, or None. Its small pill is not read by OCR of the whole screen,
        so the strip alone is read, enlarged; the pill is the strip's last item, at its right
        end (measured on the walk's window: x 996 to 1130, y 757 to 773 of the screen)."""
        pc.pin()
        shot = pc.screenshot()
        img = shot and subprocess.run(["docker", "exec", "-i", pc.name, "convert", "png:-", "-crop", "560x34+590+748",
                                       "+repage", "-resize", "300%", "-colorspace", "Gray", "-negate", "png:-"],
                                      input=shot, capture_output=True).stdout
        strip_read.clear()
        strip_read.append(img)
        if not img:
            return None
        out = subprocess.run(["tesseract", "stdin", "stdout", "--psm", "7"], input=img, capture_output=True)
        words = out.stdout.decode(errors="replace").casefold()
        strip_read.append(words)
        return (1063, 765 - pc.dy) if "this computer" in words or "play on" in words else None

    def kept_then_offer():
        """(b) The offer shows only for a press the host did not answer, for 15 s, and a press
        made after the kept words reads them; so: what the PC sends held, the album's Play
        pressed (it goes to the phone host, unanswered: "isn't answering" and the offer at 5 s),
        then This computer: its take times out 10 s later and its words are kept while the offer
        is still up; the offer is pressed: the words are read."""
        phone_hosting()
        hold_pc(True)
        try:
            pc.open_album("Long Hours")
            if not pc.words("Connect", box=pc.CONNECT):
                pc.key("ctrl+shift+d", "Connect")
            until(lambda: pc.words("This computer", box=pc.CONNECT), 8, .5)
            pc.click((322, 296), "Play Long Hours (its message held)")
            pressed = time.time()
            if not until(offer_point, 25, .3):
                pc.shot(evidence("pc-no-offer.png"))
                if strip_read and strip_read[0]:
                    evidence("strip.png").write_bytes(strip_read[0])
                pc.note(f"(the strip read as {strip_read[1:]!r}; {len(strip_read[0]) if strip_read else 0} bytes of picture)")
                raise NotRun(f"no 'Play on this computer' offer 25 s after the album's Play went unanswered "
                             f"(screen: {pc.text()[-200:]}; picture: pc-no-offer.png)")
            pc.note(f"(the offer shown {time.time() - pressed:.1f} s after Play)")
            pc.connect("This computer")
            time.sleep(.6)
            pc.close_connect()
            if not until(kept_on_screen, 14, .3):
                pc.shot(evidence("pc-no-kept.png"))
                raise NotRun(f"no kept 'nothing was moved' 14 s after This computer (screen: {pc.text()[-200:]}; "
                             f"picture: pc-no-kept.png)")
            offer = offer_point()
            pc.shot(evidence("pc-kept-offer.png"))
            if not offer:
                raise NotRun(f"the offer went before the kept words came ({time.time() - pressed:.0f} s after Play; "
                             f"picture: pc-kept-offer.png)")
            pc.click(offer, "the offer: Play on this computer")
            time.sleep(1.2)
            pc.shot(evidence("pc-after-offer.png"))
            if kept_on_screen():
                raise Fail("the kept 'nothing was moved' is still up 1.2 s after the offer was pressed "
                           "(pictures: pc-kept-offer.png, pc-after-offer.png)")
            return (f"the offer pressed with the kept words up: they are read (gone); the screen says: "
                    f"{pc.text()[-200:]} (pictures: pc-kept-offer.png, pc-after-offer.png)")
        finally:
            hold_pc(False)

    def kept_then_phone_moves():
        """(c) The kept words, then the phone moves the music onto the PC: the PC plays, the words
        go; what the PC says then is recorded."""
        song = kept_take()
        try:
            pc.shot(evidence("pc-kept.png"))
            ph.play_on(PC_NAME)
            moved = time.time()
            heard = until(lambda: pc.sounding() and pc.song(), 10, .5)
            pc.shot(evidence("pc-moved.png"))
            said = pc.text()
            time.sleep(3)
            pc.shot(evidence("pc-moved-3s.png"))
            if not heard:
                raise Fail("the PC stayed quiet 10 s after the phone moved the music onto it "
                           "(pictures: pc-kept.png, pc-moved.png)")
            if kept_on_screen():
                raise Fail(f"the PC plays {heard} (moved from the phone) and the kept 'nothing was moved' is still "
                           f"up {time.time() - moved:.0f} s later (pictures: pc-moved.png, pc-moved-3s.png)")
            return (f"the phone moved {song} onto the PC: it plays {heard}; the kept words are gone; as it started "
                    f"the screen said: {said[-200:]} (pictures: pc-kept.png, pc-moved.png, pc-moved-3s.png)")
        finally:
            hold_pc(False)

    def refused_then_phone_moves():
        """(M7, the reader's sequence) The phone hosting goes offline; while the PC still shows it
        (not live), This computer is pressed: refused at the press, "… can't be reached, so
        nothing was moved." is kept. The phone comes back and moves the music onto the PC: the
        PC's player starts (no press on the PC) and the words go."""
        song = phone_hosting()
        if not pc.words("Connect", box=pc.CONNECT):
            pc.key("ctrl+shift+d", "Connect")
        row = until(lambda: pc.words("This computer", box=pc.CONNECT), 8, .5)
        if not row:
            raise NotRun("no This computer in Connect")
        # This computer is clicked 1.5 s after the Offline switch is tapped, while the PC still
        # shows the phone (not live); some seconds later the PC lets the host go, and the press
        # would start the PC's own player instead.
        clicked = []

        def hook(kind, what):
            if kind == "tap" and what == "Offline mode on" and not clicked:
                clicked.append(threading.Timer(1.5, lambda: pc.click(row, "Connect: This computer (the phone just offline)")))
                clicked[0].start()
            return None
        offline = True
        ph.hook = hook
        try:
            try:
                ph.set_offline(True)
            finally:
                ph.hook = None
            if not clicked:
                raise NotRun("the Offline switch was not tapped")
            clicked[0].join()
            time.sleep(.6)
            pc.close_connect()
            if not until(kept_on_screen, 8, .5):
                pc.shot(evidence("pc-no-kept.png"))
                raise NotRun(f"no kept 'nothing was moved' 8 s after This computer with the phone offline (screen: "
                             f"{pc.text()[-200:]}; picture: pc-no-kept.png)")
            text = pc.text()
            at = text.casefold().find("nothing was moved")
            said = text[max(0, at - 60):at + 18] if at >= 0 else text[-120:]
            since = time.time()
            ph.set_offline(False)
            offline = False
            if not until(lambda: live.ready_since(run, "phone", since), 40, 1):
                raise NotRun("the phone's line did not come back within 40 s of offline off")
            time.sleep(3)
            pc.shot(evidence("pc-kept.png"))
            if not kept_on_screen():
                raise NotRun("the kept words went when the phone came back, before the move (picture: pc-kept.png)")
            if not ph.sounding():
                raise NotRun("the phone does not play after offline and back: nothing to move")
            ph.play_on(PC_NAME)
            moved = time.time()
            heard = until(lambda: pc.sounding() and pc.song(), 12, .5)
            time.sleep(1)
            pc.shot(evidence("pc-moved.png"))
            if not heard:
                raise Fail("the PC stayed quiet 12 s after the phone moved the music onto it (pictures: pc-kept.png, pc-moved.png)")
            if kept_on_screen():
                raise Fail(f"the PC plays {heard} (moved from the phone) under the kept 'nothing was moved', "
                           f"{time.time() - moved:.0f} s later (pictures: pc-kept.png, pc-moved.png)")
            return (f"refused at the press with the phone offline (kept: {said!r}); the phone back moved {song} "
                    f"onto the PC: it plays {heard}, the words are gone (pictures: pc-kept.png, pc-moved.png)")
        finally:
            if offline:
                ph.set_offline(False)
            ph.home()

    def pc_steers_phone():
        song = phone_hosting()
        w.arm()
        pc.key("space", "pause the phone")
        if not until(lambda: not ph.sounding(), 8, .5):
            raise Fail("the phone still plays 8 s after Space on the PC")
        pc.key("space", "play the phone")
        if not until(ph.sounding, 8, .5):
            raise Fail("the phone stayed quiet 8 s after a second Space on the PC")
        pc.key("ctrl+Right", "next on the phone")
        after = until(lambda: (t := ph.session()["title"]) != song and t, 8, .5)
        if not after:
            raise Fail(f"the phone still plays {song} 8 s after Ctrl+Right on the PC")
        if pc.sounding():
            raise Fail("the PC sounds too")
        return f"the PC paused, played and moved the phone on ({song} → {after}); the PC stayed quiet"

    def screen_off_host():
        phone_hosting()
        w.arm()
        ph.screen_off()
        try:
            time.sleep(2)
            pc.key("space", "pause the phone")
            if not until(lambda: not ph.sounding(), 8, .5):
                raise Fail("with its screen off, the phone still plays 8 s after Space on the PC")
            pc.key("space", "play the phone")
            if not until(ph.sounding, 8, .5):
                raise Fail("with its screen off, the phone stayed quiet 8 s after a second Space on the PC")
            if pc.sounding():
                raise Fail("the PC sounds too")
        finally:
            ph.screen_on()
        return "screen off, the phone paused and played again from the PC's Space; the PC stayed quiet"

    def pc_page_play():
        phone_hosting()
        w.arm()
        pc.play_album("Copper Rooms")
        got = until(lambda: ph.sounding() and ph.session()["title"] == "Copper One", 10, .5)
        pc.key("Escape")
        if not got:
            s = ph.session()
            raise Fail(f"10 s after Play on Windows' Copper Rooms page the phone plays {s['title']} ({s['state']})"
                       + ("; the PC sounds" if pc.sounding() else ""))
        if pc.sounding():
            raise Fail("the phone plays Copper One, and the PC sounds too")
        return "Windows' album Play went to the phone: it plays Copper One; the PC is quiet"

    # -- L20 to L26 --------------------------------------------------------------------------
    def paused_to_phone():
        song = pc_playing()
        pc.key("space", "pause")
        if not until(lambda: not pc.sounding(), 6):
            raise NotRun("could not first pause the PC")
        ph.play_on("This phone")
        time.sleep(4)
        if pc.sounding() or ph.sounding():
            raise Fail("a move of paused music made " + ("the PC" if pc.sounding() else "the phone") + " sound")
        ph.open_now_playing()
        ph.tap("Play")
        if not until(ph.sounding, 8, .5):
            raise Fail("after the paused move, the phone's Play left the phone quiet"
                       + (" and started the PC" if pc.sounding() else ""))
        if pc.sounding():
            raise Fail("the phone's Play started the phone and the PC")
        return f"paused {song} moved to the phone with both quiet; Play then started only the phone"

    def paused_to_pc():
        phone_hosting()
        ph.open_now_playing()
        ph.tap("Pause")
        if not until(lambda: not ph.sounding(), 6, .5):
            raise NotRun("could not first pause the phone")
        ph.play_on(PC_NAME)
        time.sleep(4)
        if pc.sounding() or ph.sounding():
            raise Fail("a move of paused music made " + ("the PC" if pc.sounding() else "the phone") + " sound")
        ph.open_now_playing()
        ph.tap("Play")
        if not until(lambda: pc.sounding(1), 8):
            raise Fail("after the paused move to the PC, the phone's Play left the PC quiet"
                       + (" and started the phone" if ph.sounding() else ""))
        if ph.sounding():
            raise Fail("the phone's Play started the PC and the phone")
        return "paused music moved to the PC with both quiet; the phone's Play then started only the PC"

    def no_offer():
        pc_playing()
        ph.home()
        offers = []

        def quiet():
            seen = [x for x in ph.labels() if "Continue here" in x or "Play here" in x]
            offers.extend(seen)
            return not seen
        if not staying(quiet, 10, 1):
            raise Fail(f"while the PC played and the phone followed, the phone offered {offers[0]!r}")
        if ph.sounding():
            raise Fail("the phone sounds")
        return "10 s of the PC playing: the phone made no offer to continue here and stayed quiet"

    def songs_page():
        pc_playing()
        ph.library_tab("Songs")
        ph.tap_row("Copper Four", 12)
        got = until(lambda: pc.song() == "Copper Four", 10)
        if not got:
            raise Fail(f"10 s after Copper Four was tapped in the phone's Songs, the PC plays {pc.song() or 'nothing'}")
        if ph.sounding():
            raise Fail("the phone sounds too")
        return "a row of the phone's Songs page played on the PC (Copper Four); the phone stayed quiet"

    def remove_from_queue():
        long_hours()
        ph.open_now_playing()
        ph.tap("Queue")
        ph.song_menu("Hour Three", "Remove from queue")
        ph.home()
        got = until(lambda: (t := queue_titles()[0]) and "Hour Three" not in t and t, 8)
        if not got:
            raise Fail(f"8 s after Remove on the phone the PC's queue still holds Hour Three ({queue_titles()[0]})")
        return f"the PC's saved queue without Hour Three: {got}"

    def seek_after_next():
        song = long_hours()
        ph.open_now_playing()
        since = time.time()
        ph.tap("Next")
        time.sleep(.3)
        ph.seek(0.5)
        got = until(lambda: (p := live.position(run, "pc", since + 1)) and p[1] != song and p[2] > 200 and p, 10, .5)
        if not got:
            last = live.position(run, "pc", since)
            raise Fail(f"after Next and a seek to half way, the PC reports {last[1]} at {last[2]:.0f} s" if last
                       else "the PC reported no position after Next and a seek")
        return f"Next then a seek 0.3 s later: the PC plays {got[1]} from {got[2]:.0f} s (half way is 300 s)"

    def offline_follower():
        song = pc_playing()
        ph.set_offline(True)
        try:
            time.sleep(1)
            if not staying(lambda: pc.sounding() and not ph.sounding(), 6, .5):
                raise Fail("the phone going offline " + ("started the phone" if ph.sounding() else "stopped the PC"))
        finally:
            ph.set_offline(False)
        if not until(lambda: ph.now_playing()["line"] == f"Playing on {PC_NAME}", 30, 1):
            ph.home()
            raise Fail(f"offline off again, the phone did not follow {PC_NAME} again within 30 s")
        ph.home()
        return f"offline on the phone left the PC playing {song} and the phone quiet; off again, it follows again"

    # -- L27, L28: a frozen PC -------------------------------------------------------------
    def frozen():
        # A frozen PC is found out by a press it does not answer (X14 daily 9: a song chosen on
        # the phone): the phone's Now Playing then says "Porch isn't answering." with an offer.
        pc_playing()
        subprocess.run(["docker", "pause", pc.name], capture_output=True, check=True)
        w.frozen = True
        ph.search("Copper Two")
        ph.tap_result("Copper Two")
        ph.open_now_playing()
        said = until(lambda: next((x for x in ph.labels() if "answering" in x), None), 15, 1)
        ph.shot(evidence("phone-frozen.png"))
        if not said:
            raise Fail("15 s after Copper Two was chosen on the phone with the PC frozen, the phone said nothing "
                       "of the PC not answering (picture: phone-frozen.png)")
        return f"the phone said {said!r} after a song was chosen with the PC frozen (picture: phone-frozen.png)"

    def after_freeze():
        if not getattr(w, "frozen", False):
            pc_playing()
            subprocess.run(["docker", "pause", pc.name], capture_output=True, check=True)
            w.frozen = True
            ph.search("Copper Two")
            ph.tap_result("Copper Two")
            ph.open_now_playing()
            time.sleep(10)
        try:
            ph.open_now_playing()
            if ph.find("Play on this phone", 4, True) is not None:
                ph.tap("Play on this phone", contains=True)
            else:
                ph.play_on("This phone")
            if not until(ph.sounding, 12, .5):
                raise Fail("with the PC frozen, the phone's offer left the phone quiet")
            title = ph.session()["title"]
        finally:
            subprocess.run(["docker", "unpause", pc.name], capture_output=True)
            w.frozen = False
        # The PC playing again is sound held for 2 s. As it thaws, Wine writes out the sound it
        # had buffered before the freeze in one go (0.2 s of its old song was seen): a blip a
        # person hears, written in what was seen, but not playback taken back.
        blip = []

        def only_phone():
            if pc.sounding():
                blip.append(True)
            return ph.sounding() and not pc.sounding(2)
        if not staying(only_phone, 8, .5):
            raise Fail("after the PC thawed, " + ("the PC plays again" if pc.sounding(2) else "the phone stopped"))
        if title != "Copper Two":
            raise Fail(f"the phone took over with {title}, not the song chosen (Copper Two)")
        return ("with the PC frozen the phone took over with the song chosen (Copper Two); after the thaw only the "
                "phone plays" + (" (the PC gave a blip of its old song as it thawed)" if blip else ""))

    # -- L31, L30, L29 -----------------------------------------------------------------------
    def links_while_playing():
        pc_playing()
        w.arm()
        ph.stop_app()
        since = time.time()
        ph.launch()
        came = until(lambda: live.ready_since(run, "phone", since), 40, 1)
        if not came:
            raise NotRun("the phone's line did not come up within 40 s of starting it again")
        ph.home()
        shown = until(lambda: ph.mini()[2] == f"Playing on {PC_NAME}", max(1, came + LINK_SHOWN - time.time()), .5)
        ph.shot(evidence("phone-mini.png"))
        seen = ph.mini()
        if not shown:
            raise Fail(f"{LINK_SHOWN} s after the phone linked with the PC playing, its small player shows "
                       f"{seen[0]!r}, {seen[1]}, and no 'Playing on {PC_NAME}' line (picture: phone-mini.png)")
        return (f"'Playing on {PC_NAME}' in the small player {time.time() - came:.0f} s after the phone linked "
                f"(within {LINK_SHOWN} s; picture: phone-mini.png)")

    def sign_out_in():
        pc_playing()
        ph.sign_out()
        person = PEOPLE["wren"]
        ph.sign_in(run.nexus_origin, person["email"], person["password"])
        ph.clear_notices()
        if not until(lambda: ph.now_playing()["line"] == f"Playing on {PC_NAME}", 40, 1):
            ph.home()
            raise Fail(f"signed out and in again, the phone does not follow {PC_NAME} within 40 s")
        ph.home()
        return f"signed out to the sign-in screen and in again as {person['email']}; follows {PC_NAME} again"

    def pc_closed():
        pc_playing()
        if not until(lambda: ph.mini()[2] == f"Playing on {PC_NAME}", 10, 1):
            raise NotRun(f"the small player did not first show 'Playing on {PC_NAME}'")
        closed = time.time()
        pc.close()
        gone = until(lambda: ph.mini()[2] is None, 10, .5)
        if not gone:
            raise Fail(f"10 s after the PC closed, the phone still shows {ph.mini()[2]!r}")
        if ph.sounding():
            raise Fail("the PC closed and the phone started playing")
        return f"the PC closed; the phone dropped 'Playing on {PC_NAME}' {time.time() - closed:.1f} s later and stayed quiet"

    return [
        ("L11", "Add to queue on the phone reaches the PC's queue", NEEDS, add_to_queue),
        ("L12", "Seek from the phone", NEEDS, seek),
        ("L13", "Play next on the phone reaches the PC's queue", NEEDS, play_next),
        ("L14", "Previous from the phone", NEEDS, previous),
        ("L15", "Windows' Connect hands playback to the phone", NEEDS, pc_hands_to_phone),
        ("L16", "Windows' Connect takes it back (This computer)", NEEDS, pc_takes_back),
        ("L16a", "A kept 'nothing was moved' is read by Play on the PC (a press reads it)", NEEDS, kept_then_play_here),
        ("L16b", "A kept 'nothing was moved' is read when the offer is pressed", NEEDS, kept_then_offer),
        ("L16c", "A kept 'nothing was moved' goes when the phone moves the music onto the PC", NEEDS,
         kept_then_phone_moves),
        ("L16d", "Refused at the press (phone offline), kept; the phone back moves the music: it goes", NEEDS,
         refused_then_phone_moves),
        ("L17", "The PC steers the phone as host (pause, play, next)", NEEDS, pc_steers_phone),
        ("L18", "The PC steers the phone with its screen off", NEEDS, screen_off_host),
        ("L19", "An album's Play on Windows goes to the phone host", NEEDS, pc_page_play),
        ("L20", "Paused music moved to the phone stays paused", NEEDS, paused_to_phone),
        ("L21", "Paused music moved to the PC stays paused", NEEDS, paused_to_pc),
        ("L22", "No offer to continue here while following", NEEDS, no_offer),
        ("L23", "A row of the phone's Songs page plays on the PC", NEEDS, songs_page),
        ("L24", "Remove from the queue on the phone", NEEDS, remove_from_queue),
        ("L25", "Seek right after Next from the phone", NEEDS, seek_after_next),
        ("L26", "Offline on the following phone leaves the PC playing", NEEDS, offline_follower),
        ("L27", "A frozen PC: the phone says so", NEEDS, frozen),
        ("L28", "A frozen PC: the phone takes over, the PC stays quiet after", NEEDS, after_freeze),
        ("L31", f"The phone links while the PC plays: 'Playing on' within {LINK_SHOWN} s", NEEDS, links_while_playing),
        ("L30", "Sign out and in on the phone; it follows again", NEEDS, sign_out_in),
        ("L29", "The PC closes: the phone lets it go", NEEDS, pc_closed),
    ]


__all__ = ["linking_more_checks", "threading"]
