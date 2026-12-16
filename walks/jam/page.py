"""The guests' page in a real browser, against a scripted host behind the walk's own servers: each
state it has, at two sizes of phone, in light and in dark, upright and on its side, and with the
text at twice its size; what it keeps, what it asks of the network, and that the browser itself
complains of nothing (the policy, the digests).

    PYTHONPATH=<playwright> python3 walks/jam/page.py --chromium <binary> [--port 8313] [--image …] [--shots <folder>] [--crossed]
    Add --scripted to exercise steering in all four size/colour pairs with a local guest socket fixture.
    Add --before <commit> to measure the same stall on that page before walking the current one."""
import argparse
import asyncio
import base64
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

from people import ARTIST, TITLES, Guest, Host, fresh, until
from servers import Rig, ready, sh

LONG = "The Long Road Home Through the Valley of Small Hours and Other Unfinished Business (Live at the Old Boathouse)"
RIGHT_TO_LEFT = "דרך ארוכה הביתה (Live)"
MARKUP = "<img src=x onerror=alert(1)><b>Bold</b>"
SIZES = {"light": (360, 640), "dark": (412, 915)}


def colours():
    """A picture as the host sends it: 64 by 64, three bytes a dot."""
    return base64.b64encode(bytes(part for y in range(64) for x in range(64) for part in (40 + 3 * x, 30 + 2 * y, 190 - x - y))).decode()


class Phone:
    """One browser of one guest, at one size."""

    def __init__(self, browser, scheme, shots, said, calls):
        self.browser, self.scheme, self.shots, self.said, self.calls = browser, scheme, shots, said, calls
        self.size = SIZES[scheme]
        self.sent, self.told = [], []

    async def open(self, link, prepare=None):
        width, height = self.size
        self.context = await self.browser.new_context(ignore_https_errors=True, viewport={"width": width, "height": height},
                                                      color_scheme=self.scheme, has_touch=True, is_mobile=True)
        self.page = await self.context.new_page()
        self.page.on("console", lambda m: self.said.append(m.text))
        self.page.on("pageerror", lambda e: self.said.append(str(e)))
        self.page.on("request", lambda r: self.calls.append(r.url))
        self.page.on("websocket", self.listen)
        self.page.set_default_timeout(10_000)
        if prepare:
            await prepare(self.page)
        await self.page.goto(link)
        return self

    def listen(self, line):
        """The words that go and come on its sockets."""
        self.calls.append(line.url)
        line.on("framesent", lambda text: self.sent.append(json.loads(text)))
        line.on("framereceived", lambda text: self.told.append(json.loads(text)))

    async def shown(self, text, seconds=8):
        await self.page.get_by_text(text).locator("visible=true").first.wait_for(timeout=seconds * 1000)

    async def says(self, text, seconds=8):
        """The one place that speaks says this."""
        try:
            await self.page.locator("#said").filter(has_text=text).wait_for(timeout=seconds * 1000)
        except Exception as error:
            said = await self.page.locator("#said").text_content()
            raise AssertionError(f"not said in {seconds} s: {text!r}; it says {said!r}") from error

    async def so(self, what, test, seconds=8):
        """This comes to be true in the page. (Its policy lets nobody wait in it: it is asked again and again.)"""
        end = asyncio.get_running_loop().time() + seconds
        while not await self.page.evaluate(test):
            assert asyncio.get_running_loop().time() < end, f"{what}: not in {seconds} s"
            await asyncio.sleep(0.1)

    async def press(self, name, nth=0):
        await self.page.get_by_role("button", name=name).nth(nth).click()

    async def look(self, name, whole=False, baseline=False):
        wide = await self.page.evaluate("document.documentElement.scrollWidth > document.documentElement.clientWidth")
        assert not wide, f"{name}: the page is wider than the phone"
        # Everything to press is big enough for a thumb.
        small = await self.page.evaluate("[...document.querySelectorAll('button, input')].filter(it => it.offsetParent && it.offsetHeight < 44).map(it => it.textContent)")
        assert not small, f"{name}: too small to press: {small}"
        if not baseline:
            wrapped = await self.page.evaluate("""[...document.querySelectorAll('#timeline span')].filter(it =>
                it.offsetParent && it.offsetHeight > parseFloat(getComputedStyle(it).lineHeight) + 1).map(it => it.textContent)""")
            assert not wrapped, f"{name}: playback times split across lines: {wrapped}"
        over = await self.page.evaluate("""[...document.querySelectorAll('li, #song')].filter(it => it.offsetParent && [...it.querySelectorAll('button, .words')]
            .some(one => one.offsetParent && (one.getBoundingClientRect().right > it.getBoundingClientRect().right + 1 ||
                one.getBoundingClientRect().width < (one.matches('.options') ? 48 : 60)))).map(it => it.textContent)""")
        assert not over, f"{name}: a row that does not fit: {over}"
        if whole:
            await self.page.evaluate("scrollTo(0, 0)")
        if self.shots:
            await self.page.screenshot(path=f"{self.shots}/{name}-{self.size[0]}x{self.size[1]}-{self.scheme}.png", full_page=whole)

    async def join(self, name):
        await self.page.get_by_label("Your name").fill(name)
        await self.press("Join")

    async def find(self, text):
        await self.page.get_by_role("searchbox").fill(text)

    async def hide(self, hidden):
        """As the browser says it when another app is put in front. (A browser with no screen hides nothing.)"""
        await self.page.evaluate("""hidden => {
            Object.defineProperty(document, 'hidden', { value: hidden, configurable: true });
            document.dispatchEvent(new Event('visibilitychange')); }""", hidden)


# A guest-side fixture only. No host protocol, server, DNS lookup or account. Serve this tree's
# whole page, with its two policy digests, and hold back every change until the walk answers it.
SOCKET = """
window.standIn = {
  sent: [], lines: [],
  tell(message) { this.line.onmessage({data: JSON.stringify(message)}); }
};
window.WebSocket = class {
  constructor(url) {
    standIn.lines.push(url);
    standIn.line = this;
    this.readyState = 0;
    queueMicrotask(() => { this.readyState = 1; this.onopen(); });
  }
  send(frame) {
    const word = JSON.parse(frame);
    if (!word.beat) standIn.sent.push(word);
    else if (!standIn.hold) queueMicrotask(() => standIn.tell({beat: {}}));
  }
  close() { this.readyState = 3; }
};
"""


async def stall(phone, before, with_add=False):
    """Compare document positions and, after a search, Add under a finger in the viewport."""
    page = phone.page
    selectors = ["#find", "#picks .withdraw:not([hidden])", "#here"]
    if with_add:
        selectors.append('#found button[aria-label="Add Thistle Wharf"]')
        add = page.locator(selectors[-1])
        await add.evaluate("it => it.scrollIntoView({block: 'center'})")

    async def sample(stalled=False):
        positions = await page.evaluate("""selectors => Object.fromEntries(selectors.map(selector =>
            [selector, document.querySelector(selector).getBoundingClientRect().top + scrollY]))""", selectors)
        if with_add:
            box = await add.bounding_box()
            assert box and 0 <= box["y"] <= phone.size[1] - box["height"], box
            assert await add.is_disabled() == stalled
            positions["Add in viewport"] = box["y"]
        return positions

    await page.evaluate("standIn.hold = true")
    live = await sample()
    await phone.says("Reconnecting…", 6)
    stalled = await sample(stalled=True)
    picture = "36-stalled-add" if with_add else "34-before-stall" if before else "35-stalled"
    await phone.look(picture, whole=not with_add, baseline=bool(before))
    if not before:
        for selector in ["#pause", "#skip", "#seek", "#back", "#shuffle", "#repeat", "#picks .options", "#clear"]:
            control = page.locator(selector).first
            assert await control.is_visible() and await control.is_disabled(), selector
    await page.evaluate("() => { standIn.hold = false; standIn.tell({beat: {}}); }")
    await phone.shown("Now playing")
    back = await sample()
    print(f"      {before or 'current'} {phone.size} {phone.scheme} y in px, live {live}, stalled {stalled}, back {back}")
    if not before:
        assert live == stalled == back, (live, stalled, back)
        assert await page.locator("#skip").is_enabled()


async def scripted(phone, before=None):
    root = Path(__file__).resolve().parents[2]

    def source(file):
        path = f"server/src/jam/{file}"
        if before:
            return subprocess.check_output(["git", "show", f"{before}:{path}"], cwd=root, text=True, timeout=10)
        return (root / path).read_text()

    door, html = source("door.rs"), source("page.html")
    script, style = [re.search(f'const {name}: &str = "(.*?)"', door)[1] for name in ("SCRIPT", "STYLE")]
    policy = (f"default-src 'none'; script-src '{script}'; style-src '{style}'; connect-src wss://jam.invalid; "
              "base-uri 'none'; form-action 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'; trusted-types 'none'")
    link = "https://jam.invalid/jam/" + fresh(24)

    async def intercept(route):
        if route.request.url != link:
            await route.abort()
            return
        await route.fulfill(body=html, content_type="text/html; charset=utf-8", headers={"Content-Security-Policy": policy})

    async def prepare(page):
        await page.route("**/*", intercept)
        await page.add_init_script(script=SOCKET)

    await phone.open(link, prepare)
    page = phone.page
    run, song, handle = fresh(), fresh(), fresh()
    now = dict(song=song, title="Glasswing", artist=ARTIST, duration_ms=200000, position_ms=31000, ago_ms=300,
               sounding=True, by=2, name="Bram")
    people = [dict(participant=1, name="Ottoline"), dict(participant=2, name="Bram")]

    def item(title, by=None):
        return dict(entry=fresh(), title=title, artist=ARTIST, by=by, name=people[by - 1]["name"] if by else None)

    queue = [item("Glimmer Fen"), item("Larkspur Quay", 2), item("Driftglass", 1), item(LONG)]
    view = dict(run=run, generation=1, n=0, revision=210, open=True, search=True, steer=True, state="playing",
                here=2, people=people, now=now, queue=queue, more=0, later=[], shuffle=False, repeat="off")
    sent, number = 0, 14

    async def tell(**message):
        await page.evaluate("word => standIn.tell(word)", message)

    async def publish(**changes):
        view.update(changes, n=view["n"] + 1, revision=view["revision"] + 1)
        await tell(view=view)

    async def receive(kind):
        nonlocal sent
        await phone.so(f"guest sends {kind}", f"standIn.sent.length > {sent}")
        word = await page.evaluate("i => standIn.sent[i]", sent)
        sent += 1
        assert list(word) == [kind], word
        return word[kind]

    async def change(kind, fields, outcome):
        nonlocal number
        got = await receive(kind)
        expected = dict(n=number, run=run, generation=1, **fields)
        assert got == expected, (got, expected)
        await tell(result=dict(n=number, outcome=outcome))
        number += 1

    async def steer(action, fields, outcome="done"):
        await change("steer", dict(revision=view["revision"], do={action: fields}), outcome)

    async def menu(row):
        await row.locator(".options").click()
        await row.locator(".choices").wait_for()
        await row.evaluate("it => it.scrollIntoView({block: 'center'})")

    await phone.join("Ottoline")
    assert await receive("join") == dict(name="Ottoline", terms=1)
    await tell(welcome=dict(participant=1, name="Ottoline", proof=fresh(32), run=run, generation=1, next=number,
                            next_search=1, picks_max=5, terms=1))
    await publish()
    await tell(cover=dict(song=song, pixels=colours()))
    if before:
        await stall(phone, before)
        await phone.context.close()
        return
    await phone.look("22-steer")
    await phone.look("23-one-queue", whole=True)
    await phone.so("48px transport", "['back','pause','skip'].every(id => document.getElementById(id).offsetHeight >= 48)")
    await phone.press("Pause")
    await phone.shown("Pausing…")
    await steer("pause", dict(song=song))
    assert await page.locator("#pause").is_visible()
    now["sounding"] = False
    await publish()
    await phone.shown("Paused")
    await phone.press("Play")
    await steer("play", dict(song=song))
    now["sounding"] = True
    await publish()
    await phone.so("seek advances", "Number(document.getElementById('seek').value) > 31700")

    # Real touch input, with two moves while the finger is down. Only the release sends a seek.
    bar = page.locator("#seek")
    bounds = await bar.bounding_box()
    session = await phone.context.new_cdp_session(page)
    for event, fraction in [("touchStart", .16), ("touchMove", .30), ("touchMove", .55)]:
        point = dict(x=bounds["x"] + bounds["width"] * fraction, y=bounds["y"] + bounds["height"] / 2)
        await session.send("Input.dispatchTouchEvent", dict(type=event, touchPoints=[point]))
    await phone.look("24-seeking")
    assert await page.evaluate("standIn.sent.length") == sent
    aim = int(await bar.input_value())
    assert 90000 < aim < 130000, aim
    await session.send("Input.dispatchTouchEvent", dict(type="touchEnd", touchPoints=[]))
    await session.detach()
    await steer("seek", dict(song=song, to_ms=aim))
    seek_number = number - 1
    assert int(await bar.input_value()) < aim, "seek became final before its view"
    now["position_ms"] = aim
    await publish()
    assert int(await bar.input_value()) >= aim
    await stall(phone, before)
    for control, action, fields, update in [("Shuffle off", "shuffle", dict(on=True), dict(shuffle=True)),
                                            ("Repeat off", "repeat", dict(mode="all"), dict(repeat="all"))]:
        await phone.press(control)
        await steer(action, fields)
        await publish(**update)
    await phone.press("Back")
    await steer("back", dict(song=song), "already")
    await phone.says("Somebody else was first.")
    await phone.press("Skip")
    await steer("skip", dict(song=song), "already")
    await phone.says("Already skipped.")
    await phone.look("25-collision")

    rows = page.locator("#picks li")
    await menu(rows.nth(1))
    await phone.look("26-menu")
    await page.evaluate("document.documentElement.style.fontSize = '200%'")
    await rows.nth(1).evaluate("it => it.scrollIntoView({block: 'center'})")
    await phone.look("27-menu-larger")
    await phone.look("27-larger-text", whole=True)
    await page.evaluate("document.documentElement.style.fontSize = ''")
    await phone.press("Move down")
    await steer("move", dict(entry=queue[1]["entry"], after=queue[2]["entry"]), "moved")
    assert "Larkspur" in await rows.nth(1).inner_text()
    queue[1], queue[2] = queue[2], queue[1]
    await publish()
    await menu(rows.nth(2))
    await phone.press("Move up")
    await steer("move", dict(entry=queue[2]["entry"], after=queue[0]["entry"]), "moved")
    queue[1], queue[2] = queue[2], queue[1]
    await publish()
    await menu(rows.nth(1))
    await phone.press("Play next")
    await steer("move", dict(entry=queue[1]["entry"], after=None), "moved")
    queue.insert(0, queue.pop(1))
    await publish()
    await menu(rows.first)
    await phone.press("Play now")
    await steer("jump", dict(entry=queue[0]["entry"]), "gone")
    await phone.says("That song isn't in the queue any more.")
    queue.pop(0)
    await publish()
    await menu(rows.first)
    await phone.press("Remove")
    await steer("remove", dict(entry=queue[0]["entry"]), "removed")
    queue.pop(0)
    await publish()

    await phone.find("Thistle")
    search = await receive("search")
    assert search["text"] == "Thistle"
    await tell(matches=dict(n=search["n"], found=[dict(handle=handle, title="Thistle Wharf", artist=ARTIST)]))
    await phone.look("28-search-next", whole=True)
    await stall(phone, before, with_add=True)
    await phone.press("Play next Thistle Wharf")
    await change("add", dict(handle=handle, next=True), "added")
    queue.insert(0, item("Thistle Wharf", 1))
    await publish()
    await phone.find("")
    await menu(rows.first)
    await publish(steer=False)
    assert not await page.locator(".choices:visible, .options:visible, #transport:visible, #clear:visible").count()
    await phone.shown("The host is choosing what plays. You can still add songs.")
    await phone.look("29-host-chooses", whole=True)
    await publish(state="radio", now=None, steer=True)
    await phone.shown("A station is playing: there is no queue to change.")
    await phone.look("30-station", whole=True)
    for control in ["Pause", "Play"]:
        await phone.press(control)
        await steer(control.lower(), dict(song=None))
        await publish()

    later = [item("Meadowglass", 1), item("Cinder Lace", 2)]
    await publish(state="playing", now=now, queue=queue + [item(f"Whistle Bay {n}") for n in range(4, 101)], more=37, later=later)
    assert await rows.count() == 100
    await phone.shown("and 37 more after these")
    tail = page.locator("#later li").first
    await menu(tail)
    assert not await tail.get_by_text("Move up").count()
    await phone.look("31-later")
    await phone.press("Take back Meadowglass")
    await change("withdraw", dict(pick=later[0]["entry"]), "withdrawn")
    await publish(later=later[1:])
    await phone.press("Clear queue")
    await phone.shown("Clear the whole queue? Songs from everyone go.")
    await phone.look("32-clear")
    await phone.press("Cancel")
    await phone.press("Clear queue")
    await page.get_by_role("button", name="Clear", exact=True).click()
    await steer("clear", {}, "cleared")
    assert await rows.count() == 100
    await publish(queue=[item("Bracken Bell", 2)], more=0, later=[])
    await phone.says("Queue cleared.")
    await phone.look("33-cleared", whole=True)
    assert await page.evaluate("standIn.sent.length") == sent
    seeks = await page.evaluate("standIn.sent.filter(word => word.steer?.do.seek).length")
    assert seeks == 1, seeks
    print(f"      touchStart and two touchMove sent nothing. After touchEnd, {seeks} seek n={seek_number} to_ms={aim}")
    assert await page.evaluate("standIn.lines") == [link.replace("https:", "wss:") + "/live"]
    assert phone.calls == [link], phone.calls
    assert not phone.said, phone.said
    await phone.context.close()


async def scripted_walk(play, asked):
    browser = await play.chromium.launch(executable_path=asked.chromium, args=["--no-sandbox"])
    try:
        for size in SIZES.values():
            for scheme in SIZES:
                if asked.before:
                    previous = Phone(browser, scheme, asked.shots, [], [])
                    previous.size = size
                    await asyncio.wait_for(scripted(previous, asked.before), timeout=40)
                phone = Phone(browser, scheme, asked.shots, [], [])
                phone.size = size
                await asyncio.wait_for(scripted(phone), timeout=120)
                print(f"PASS  scripted guest socket, {size[0]}x{size[1]} {scheme}")
    finally:
        await browser.close()


async def walk(phone, rig, account, beside):
    host = Host(rig.front, account)
    await host.open()
    await host.start(silent=True)
    await phone.open(host.link)
    page = phone.page
    # ----- Before joining: nothing of the Jam, and nobody told.
    await phone.shown("pick songs for it")
    assert not any(url.startswith("wss") for url in phone.calls if host.link.rsplit("/", 1)[1] in url), "a socket before Join"
    # The history line is in the page, word for word, and not shown: this Jam keeps none (the host gave no notice).
    assert host.record is None
    assert await page.locator("#kept").count() == 1 and not await page.locator("#kept").is_visible()
    assert await page.locator("#kept").text_content() == "Names and picks are kept in a history."
    assert await page.locator("input[type=checkbox]").count() == 0
    await phone.look("01-door")
    await page.get_by_label("Your name").fill("A name that is far too long for anybody")
    await phone.shown("That name is too long")
    await phone.look("02-name-too-long")
    for name in ("Y o u", "Host"):
        await phone.join(name)
        await phone.says("Pick another")
    await phone.look("03-name-refused")
    await phone.join("Ottoline")
    await phone.says("You're in as Ottoline")
    await phone.shown("Waiting for the first song")
    await phone.look("04-waiting")
    # All it keeps is the way back, for the browser, under the link: the proof, the name and when.
    kept = await page.evaluate("[Object.keys(localStorage), localStorage.getItem('jam ' + location.pathname), sessionStorage.length]")
    # (A failure says how many and which fields, never what is in them: the proof is a way in.)
    shape = (len(kept[0]), all(key.startswith("jam /jam/") for key in kept[0]), kept[2])
    assert shape == (1, True, 0), f"kept: {shape[0]} entries, all under a link: {shape[1]}, {shape[2]} for the tab alone"
    fields = sorted(json.loads(kept[1])) if kept[1] else []
    assert fields == ["at", "name", "proof"] and json.loads(kept[1])["name"] == "Ottoline", f"kept fields: {fields}"
    assert await phone.context.cookies() == []

    # ----- Finding, adding, taking back.
    await phone.find("quill")
    await page.locator("#found li").first.wait_for()
    assert await page.locator("#found li").count() == len(TITLES)
    await phone.look("05-found")
    await phone.press(f"Add {TITLES[0]}")
    await phone.says(f"Added: {TITLES[0]}")
    await page.locator("#picks li").first.wait_for()
    await phone.look("06-added", whole=True)
    await phone.press(f"Take back {TITLES[0]}")
    await phone.says(f"Taken back: {TITLES[0]}")
    for title in TITLES[:2]:
        await phone.press(f"Add {title}")
        await phone.says(f"Added: {title}", 30)
    # The host fills the rest of this guest's five, and somebody of the same name comes.
    other = await Guest(rig.front, host.link).join("Ottoline")
    host.picks += [{"pick": fresh(), "by": 1, "title": title, "artist": ARTIST} for title in TITLES[2:5]]
    host.picks += [{"pick": fresh(), "by": other.me, "title": title, "artist": artist}
                   for title, artist in ((LONG, "The Extraordinarily Long Winded Ensemble of Upper Marrow Lane"), (RIGHT_TO_LEFT, "להקה"), (MARKUP, "Band"))]
    await host.take_seat()
    await host.play()
    host.now["by"] = other.me
    await host.publish()
    await host.say("cover", run=host.run, song=host.now["song"], pixels=colours())
    await phone.shown("the most at once")
    await phone.so("the picture painted", "document.getElementById('cover').getContext('2d').getImageData(0, 0, 1, 1).data[3] === 255")
    await phone.look("07-playing")
    await phone.look("08-playing-whole", whole=True)
    assert await page.locator("b, img").count() == 0, "markup from a title"
    # The number that tells the two apart is there, whole, however narrow.
    number = page.locator("#people").get_by_text("(2)")
    assert await number.is_visible() and await number.evaluate("it => it.scrollWidth <= it.clientWidth || it.offsetWidth >= it.scrollWidth")
    # ----- Two whose names would read as the page's own words: what is the page's is a mark.
    posing = [await Guest(rig.front, host.link).join(name) for name in ("Ottoline · you", "Someone who left")]
    picks, now = host.picks, dict(host.now)
    host.picks = [picks[0], *({"pick": fresh(), "by": guest.me, "title": title, "artist": ARTIST} for guest, title in zip(posing, TITLES[4:]))]
    host.now["by"] = posing[1].me
    await host.publish()
    await phone.so("theirs shown", "document.querySelectorAll('#picks li').length === 3")
    marks = await page.evaluate("[...document.querySelectorAll('.me, .gone, .host')].filter(it => it.offsetParent).map(it => it.closest('section').id + ':' + it.textContent)")
    assert sorted(marks) == [":Host", ":You", ":You"], marks
    await phone.look("17-names-that-pose", whole=True)
    host.picks, host.now = picks, now
    await host.publish()
    for guest in posing:
        guest.close()
    # ----- On its side, and with the text at twice its size.
    width, height = phone.size
    await page.set_viewport_size({"width": height, "height": width})
    await phone.look("09-on-its-side")
    await page.set_viewport_size({"width": width, "height": height})
    await page.evaluate("document.documentElement.style.fontSize = '200%'")
    await phone.look("10-twice-the-size", whole=True)
    await page.evaluate("document.documentElement.style.fontSize = ''")

    # ----- The host's player too busy to search, for a while and then for good.
    host.deaf = 2
    await phone.find("copperwren")
    await phone.shown("Still searching", 10)
    await phone.look("11-still-searching")
    await phone.so("found after all", "document.getElementById('note').textContent === ''", 20)
    host.now["sounding"] = False
    await host.publish()
    await phone.shown("Paused")

    # ----- Away and back: the line lost, the page hidden, the page loaded again.
    same = [who["participant"] for who in other.view["people"]]
    await phone.context.set_offline(True)
    await phone.says("Reconnecting…")
    await phone.shown("Was playing")
    await phone.look("12-reconnecting")
    await phone.context.set_offline(False)
    await phone.says("Connected again", 20)
    await phone.hide(True)
    await until("its place held, and nobody there", lambda: [who["participant"] for who in other.view["people"]] == [other.me], 45)
    await phone.hide(False)
    await phone.says("Connected again", 10)
    await page.reload()
    await phone.says("You're in as Ottoline.", 10)
    assert await page.locator("#picks .withdraw:visible").count() == 5, "its songs are still its own"
    await until("the same guest", lambda: [who["participant"] for who in other.view["people"]] == same)

    # ----- The link opened again in a new tab of the same browser (J5b fix round 1), as a tap on it in a message does:
    # the same guest with nothing asked, its songs its own; the old tab stands aside and asks for nothing; a tap
    # there takes the place back, and the new tab stands aside in its turn. The place is never passed back by itself.
    second = await phone.context.new_page()
    second.on("console", lambda m: phone.said.append(m.text))
    second.on("pageerror", lambda e: phone.said.append(str(e)))
    second.on("request", lambda r: phone.calls.append(r.url))
    await second.goto(host.link)
    await second.locator("#said").filter(has_text="You're in as Ottoline.").wait_for(timeout=10_000)
    assert not await second.get_by_label("Your name").is_visible(), "a name was asked"
    assert await second.locator("#picks .withdraw:visible").count() == 5, "its songs are its own in the new tab"
    await until("the same guest in the new tab", lambda: [who["participant"] for who in other.view["people"]] == same)
    await phone.says("This Jam is open in another tab. Tap to use this one.", 10)
    assert await page.get_by_role("button", name="Use this tab").is_visible()
    await phone.look("20-standing-aside")
    if phone.shots:
        await second.screenshot(path=f"{phone.shots}/20-the-new-tab-{phone.size[0]}x{phone.size[1]}-{phone.scheme}.png")
    sockets = len([url for url in phone.calls if url.startswith("wss")])
    await asyncio.sleep(20)
    assert len([url for url in phone.calls if url.startswith("wss")]) == sockets, "a tab opened a line by itself"
    await phone.press("Use this tab")
    await phone.says("You're in as Ottoline.", 10)
    await second.locator("#said").filter(has_text="This Jam is open in another tab.").wait_for(timeout=10_000)
    await until("the same guest back in the first tab", lambda: [who["participant"] for who in other.view["people"]] == same)
    assert await page.locator("#picks .withdraw:visible").count() == 5, "its songs are its own again"
    if phone.shots:
        await second.screenshot(path=f"{phone.shots}/21-the-new-tab-aside-{phone.size[0]}x{phone.size[1]}-{phone.scheme}.png")
    sockets = len([url for url in phone.calls if url.startswith("wss")])
    await asyncio.sleep(20)
    assert len([url for url in phone.calls if url.startswith("wss")]) == sockets, "the place was passed back by itself"
    assert await second.locator("#said").text_content() == "This Jam is open in another tab. Tap to use this one."
    await until("still the first tab's", lambda: [who["participant"] for who in other.view["people"]] == same)
    await second.close()

    # ----- Removed, and in again by the same link; and then the link replaced.
    await host.ask("remove", "done", run=host.run, participant=1)
    await phone.says("The host removed you")
    await phone.look("13-removed")
    await phone.join("Ottoline")
    await phone.says("You're in as Ottoline (3)")
    assert await page.locator("#picks .withdraw:visible").count() == 0, "another's songs are not its own"
    if beside:
        # ----- In a pocket for longer than the two minutes there once were: still itself (J5b).
        same = [who["participant"] for who in other.view["people"]]
        mine = next(who for who in same if who != other.me)
        await phone.hide(True)
        await until("its place held, and nobody there", lambda: [who["participant"] for who in other.view["people"]] == [other.me], 45)
        await asyncio.sleep(120 + 5)
        await phone.hide(False)
        await phone.says("Connected again", 10)
        await until("the same guest", lambda: [who["participant"] for who in other.view["people"]] == same)
        await phone.look("18-back-after-155s")
        # ----- Removed while it was away: it does not come back by itself, and is told so.
        await phone.hide(True)
        await until("away again", lambda: [who["participant"] for who in other.view["people"]] == [other.me], 45)
        await host.ask("remove", "done", run=host.run, participant=mine)
        await phone.hide(False)
        await phone.says("Your place in this Jam was let go while you were away", 10)
        assert await page.get_by_label("Your name").input_value() == "Ottoline"
        assert [who["participant"] for who in other.view["people"]] == [other.me], "it did not come back by itself"
        await phone.look("18-place-gone")
        await phone.press("Join")
        await phone.says("You're in as Ottoline")
        # ----- Leave, on a line that is dead and that nobody has said is.
        lines = len(phone.calls)
        sh("docker", "pause", rig.name("front"))
        try:
            began = time.monotonic()
            await phone.says("Reconnecting…", 7)
            quiet = time.monotonic() - began
            await phone.look("19-gone-quiet")
            await phone.press("Leave")
            await phone.says("You left the Jam.", 1)
            assert await page.evaluate("localStorage.length + sessionStorage.length") == 0
        finally:
            sh("docker", "unpause", rig.name("front"))
        print(f"      a line gone quiet is said to be after {quiet:.1f} s")
        await asyncio.sleep(15)
        await phone.says("You left the Jam.", 1)
        assert len(phone.calls) == lines, phone.calls[lines:]
        await phone.join("Ottoline")
        await phone.says("You're in as Ottoline")
        replaced = await host.ask("replace", "replaced", run=host.run, generation=host.generation)
        await phone.says("This link no longer works.")
        await phone.look("14-link-replaced")
        await page.reload()
        await phone.shown("This link no longer works")
        await phone.look("15-dead-link")
        await page.goto(replaced["link"])
        await phone.join("Ottoline")
        await phone.says("You're in as")
    await phone.press("Leave")
    await phone.says("You left the Jam.")
    await phone.join("Ottoline")
    await phone.says("You're in as")
    await host.ask("end", "done", run=host.run, record=None, last=None)
    await phone.says("The Jam has ended.")
    await phone.look("16-ended")
    assert await page.evaluate("localStorage.length + sessionStorage.length") == 0
    host.close()
    other.close()
    await phone.context.close()


async def main():
    from playwright.async_api import async_playwright
    words = argparse.ArgumentParser(description=__doc__)
    words.add_argument("--chromium", required=True)
    words.add_argument("--port", type=int, default=8313)
    words.add_argument("--image", default="")
    words.add_argument("--shots", default="")
    words.add_argument("--crossed", action="store_true", help="the other pairing: 412x915 light and 360x640 dark")
    words.add_argument("--scripted", action="store_true", help="stand-in guest socket only, all sizes and schemes, no servers")
    words.add_argument("--before", help="also measure the stall at an earlier git commit (hex id, with --scripted)")
    asked = words.parse_args()
    if asked.before and (not asked.scripted or not re.fullmatch(r"[0-9a-f]{8,40}", asked.before)):
        words.error("--before needs a commit id and --scripted")
    if asked.scripted:
        async with async_playwright() as play:
            await scripted_walk(play, asked)
        return 0
    if asked.crossed:
        SIZES.update(light=(412, 915), dark=(360, 640))
    rig = Rig(os.environ.get("NEXUS_SLICE", "jam"), asked.port, asked.image)
    said, calls = [], []
    try:
        rig.up()
        await ready(rig)
        _, accounts = await rig.accounts(2)
        async with async_playwright() as play:
            browser = await play.chromium.launch(executable_path=asked.chromium, args=[
                f"--host-resolver-rules=MAP {rig.front.host} 127.0.0.1, EXCLUDE localhost", "--no-sandbox"])
            for number, scheme in enumerate(SIZES):
                await walk(Phone(browser, scheme, asked.shots, said, calls), rig, accounts[number], number == 0)
            await browser.close()
        here = {rig.front.origin, rig.front.origin.replace("https", "wss")}
        assert {url.split("/jam/")[0] for url in calls} == here, sorted(set(calls))
        strange = [line for line in said if "WebSocket connection" not in line and "ERR_" not in line and "404" not in line]
        assert not strange, strange
        print("PASS  the page in a browser, at both sizes: joined, found, added, took back, met its limits, was lost and found again as the same "
              "guest, removed, sent away and ended; no markup from names or titles, nothing kept but the way back, nothing asked of anyone else, "
              "no complaint of the browser's")
        return 0
    finally:
        rig.down()


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
