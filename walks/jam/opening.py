#!/usr/bin/env python3
"""The guests' page as the real server gives it, with "Open in Nexus Music" not spoken of, off and on (`NEXUS_JAMS_APP`),
and what a browser guest is told while the host goes from one song to the next. A scripted host, a real browser, the
walk's own servers. That the press opens the app only an Android phone can show; here, that nothing is left worse.

    PYTHONPATH=<playwright> python3 walks/jam/opening.py --chromium <binary> [--port 8333] [--image …] [--shots <folder>]
    Add --today for an image from before all this: its page must be the one at `--commit`, and must say "Paused" between songs."""
import argparse
import asyncio
import os
import re
import subprocess
import sys
from pathlib import Path

from people import Host, fresh, until
from servers import Rig, ready

ROOT = Path(__file__).resolve().parents[2]
PIXEL = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Mobile Safari/537.36"
IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1"
LINE = "If nothing opens, Nexus Music isn't on this phone or needs an update. You can join here."
done = []


def passed(what):
    done.append(what)
    print("PASS ", what, flush=True)


def tree(file, commit=None):
    path = f"server/src/jam/{file}"
    return subprocess.check_output(["git", "show", f"{commit}:{path}"], cwd=ROOT, text=True) if commit else (ROOT / path).read_text()


def digests(door, *names):
    return " ".join(f"'{re.search(f'const {name}: &str = \"(.*?)\"', door)[1]}'" for name in names)


async def host_of(rig, account):
    host = Host(rig.front, account)
    await host.open()
    return await host.start()


async def served(rig, host, page, policy):
    """The page to the byte, and its policy; and every other header, for one server to be compared with another."""
    status, headers, body = await rig.front.ask("GET", "/jam/" + host.link.rsplit("/", 1)[1])
    said = dict(headers)
    assert status == 200 and body.decode() == page, f"HTTP {status}, {len(body)} bytes where {len(page.encode())} were awaited"
    [given] = said.pop("content-security-policy")
    assert given.startswith(f"default-src 'none'; script-src {policy[0]}; style-src {policy[1]}; connect-src wss://")
    return {name: value for name, value in said.items() if name not in ("content-length", "date")}


async def phone(browser, link, said, agent=PIXEL, size=(360, 640), scheme="light"):
    context = await browser.new_context(ignore_https_errors=True, viewport={"width": size[0], "height": size[1]}, color_scheme=scheme,
                                        user_agent=agent, has_touch=True, is_mobile=True)
    page = await context.new_page()
    page.set_default_timeout(10_000)
    page.on("console", lambda m: said.append(m.text))
    page.on("pageerror", lambda e: said.append(str(e)))
    await page.goto(link)
    return page


async def joins(page, name):
    await page.get_by_label("Your name").fill(name)
    await page.locator("#join").click()
    await page.locator("#jam").wait_for()


async def between_songs(rig, account, browser, said, shots):
    """What stands over the song, each change with its time, while the host does what hosts do. What is wrong, in words."""
    host = await host_of(rig, account)
    page = await phone(browser, host.link, said)
    await joins(page, "Jo")
    one, two, three = fresh(), fresh(), fresh()
    await host.play(one)
    await page.get_by_text("Now playing").wait_for()
    await page.evaluate("""() => { window.began = performance.now(); window.seen = []; const at = document.getElementById("heard"); let was = at.textContent;
        new MutationObserver(() => { if (at.textContent !== was) window.seen.push([Math.round(performance.now() - began), was = at.textContent]); })
            .observe(at, {childList: true, characterData: true, subtree: true}); }""")
    wrong, times = [], {}

    async def step(what, wait, *views):
        await page.evaluate("() => { window.began = performance.now(); window.seen = []; }")
        for after, about in views:
            await asyncio.sleep(after)
            host.now = {**host.now, **about}
            await host.publish()
        await asyncio.sleep(wait)
        times[what] = await page.evaluate("window.seen")
        return times[what]
    silent, sounds = {"sounding": False, "position_ms": 0}, {"sounding": True, "position_ms": 100}
    if await step("a song given at once", 0.5, (0, {"song": two, **silent}), (0.7, sounds)):
        wrong.append("a change of song")
    if await step("a song that takes 2.5 s", 0.5, (0, {"song": three, **silent}), (2.5, sounds)):
        wrong.append("a slow change of song")
    if shots:
        await page.screenshot(path=f"{shots}/next-song.png")
    late = await step("the end of the host's queue", 4, (0, {"song": one, **silent}))
    if [word for _, word in late] != ["Paused"] or not 2_800 <= late[0][0] <= 4_000:
        wrong.append("the end of the queue")
    if shots:
        await page.screenshot(path=f"{shots}/end-of-queue.png")
    again = await step("played again", 0.5, (0, sounds))
    pause = await step("a pause in the middle", 1, (0, {"sounding": False, "position_ms": 5_000}))
    if [word for _, word in again] != ["Now playing"] or [word for _, word in pause] != ["Paused"] or pause[0][0] > 1_000:
        wrong.append("a pause, or its end")
    await page.context.close()
    host.close()
    print("      ms after the host's word:", times, flush=True)
    return wrong


async def offered(rig, account, browser, said, shots):
    host = await host_of(rig, account)
    for size, scheme in (((360, 640), "light"), ((412, 915), "dark")):
        page = await phone(browser, host.link, said, size=size, scheme=scheme)
        code = host.link.rsplit("/", 1)[1]
        place = host.link.removeprefix("https://").removesuffix("/jam/" + code)
        await page.get_by_label("Your name").fill("Sam")
        app = page.get_by_role("link", name="Open in Nexus Music")
        address = await app.get_attribute("href")
        back = f"https://{place}/jam/{code}#here".replace(":", "%3A").replace("/", "%2F").replace("#", "%23")
        assert address == f"intent://{place}/jam/{code}#Intent;scheme=nexusmusic;package=org.medianexus.music;S.browser_fallback_url={back};end"
        assert not await page.get_by_text(LINE).is_visible()
        await app.tap()
        await page.get_by_text(LINE).wait_for()
        await asyncio.sleep(1)
        assert page.url == host.link and await page.get_by_label("Your name").input_value() == "Sam", "the press took the page or the name away"
        if shots:
            await page.screenshot(path=f"{shots}/pressed-{size[0]}.png", full_page=True)
        # (Chromium on a computer now asks whether to open some program, for any address it doesn't know, and
        # lets nothing through to the page till then. A phone's has no such question.)
        await page.context.close()
        # Where Chrome on a phone goes when no app answers.
        page = await phone(browser, host.link + "#here", said, size=size, scheme=scheme)
        app = page.get_by_role("link", name="Open in Nexus Music")
        await page.get_by_text(LINE).wait_for()
        await joins(page, "Sam")
        assert not await app.is_visible() and not await page.get_by_text(LINE).is_visible(), "still offered in the Jam"
        await page.get_by_role("searchbox").fill("saltwhistle")
        await page.locator("#found li").first.wait_for()
        before = len(host.picks)
        await page.locator("#found li button").first.click()
        await until("the song at the host", lambda: len(host.picks) == before + 1)
        # Loaded again, the same guest, and nothing offered.
        await page.reload()
        await page.locator("#jam").wait_for()
        assert not await app.is_visible()
        await page.get_by_role("button", name="Leave").click()
        await app.wait_for()
        await page.context.close()
    other = await phone(browser, host.link, said, agent=IPHONE)
    assert not await other.locator("#app").is_visible() and not await other.locator("#noapp").is_visible()
    await other.context.close()
    host.close()


async def main():
    words = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    words.add_argument("--chromium", required=True)
    words.add_argument("--port", type=int, default=8333)
    words.add_argument("--image", default="")
    words.add_argument("--shots", default="")
    words.add_argument("--today", action="store_true")
    words.add_argument("--commit", help="with --today, where that image's page is")
    asked = words.parse_args()
    if asked.today != bool(asked.commit):
        words.error("--today and --commit go together")
    from playwright.async_api import async_playwright
    rig, said, rest = Rig(os.environ.get("NEXUS_SLICE", "jam"), asked.port, asked.image), [], []
    page, door = tree("page.html", asked.commit), tree("door.rs", asked.commit)
    plain = digests(door, "SCRIPT"), digests(door, "STYLE")
    try:
        rig.up()
        await ready(rig)
        # One for every host: a Jam stays a while after its host has gone.
        accounts = iter((await rig.accounts(5))[1])
        async with async_playwright() as play:
            browser = await play.chromium.launch(executable_path=asked.chromium, args=[
                f"--host-resolver-rules=MAP {rig.front.host} 127.0.0.1, EXCLUDE localhost", "--no-sandbox"])
            for setting in [None] if asked.today else [None, "off", "on"]:
                if setting:
                    rig.stop("backend")
                    rig.offers_app = setting
                    rig.backend_up()
                    await ready(rig)
                host = await host_of(rig, next(accounts))
                if setting == "on":
                    marker = '<p id="kept"'
                    page, plain = page.replace(marker, tree("open.html") + marker, 1), (digests(door, "SCRIPT", "OPEN_SCRIPT"), digests(door, "STYLE", "OPEN_STYLE"))
                rest.append(await served(rig, host, page, plain))
                assert rest[-1] == rest[0], "another header differs"
                host.close()
                passed(f"NEXUS_JAMS_APP {setting or 'not given'}: the page to the byte, its policy, and no other header changed")
                if setting is None:
                    wrong = await between_songs(rig, next(accounts), browser, said, asked.shots)
                    if asked.today:
                        assert {"a change of song", "a slow change of song"} <= set(wrong), f"NOT PROVED: today's page is right already: {wrong}"
                        passed("today's page says Paused between two songs")
                    else:
                        assert not wrong, f"wrong: {wrong}"
                        passed("a browser guest is not told Paused between two songs; at the end of the queue after 3 s; a pause at once")
            if not asked.today:
                await offered(rig, next(accounts), browser, said, asked.shots)
                passed("offered at both sizes; the press takes nothing away; the way in here is as it was; nothing for an iPhone")
            await browser.close()
        strange = [line for line in said if "WebSocket connection" not in line]
        assert not strange, f"the browser complains: {strange[:3]}"
        passed("no complaint of the browser's")
        return 0
    finally:
        rig.down()


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
