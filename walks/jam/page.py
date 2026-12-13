"""The guests' page in a real browser: joining, what it shows, the connection lost and found
again, leaving; and that the browser itself complains of nothing (the policy, the digests).

    PYTHONPATH=<playwright> python3 walks/jam/page.py --chromium <binary> [--port 8313] [--image …]"""
import argparse
import asyncio
import os
import sys

from people import ARTIST, TITLES, Host, fresh, until
from servers import Rig, ready


async def main():
    from playwright.async_api import async_playwright
    words = argparse.ArgumentParser(description=__doc__)
    words.add_argument("--chromium", required=True)
    words.add_argument("--port", type=int, default=8313)
    words.add_argument("--image", default="")
    words.add_argument("--shots", default="")
    asked = words.parse_args()
    rig = Rig(os.environ.get("NEXUS_SLICE", "jam"), asked.port, asked.image)
    said = []
    try:
        rig.up()
        await ready(rig)
        _, accounts = await rig.accounts(1)
        host = Host(rig.front, accounts[0])
        await host.open()
        await host.start()
        async with async_playwright() as play:
            browser = await play.chromium.launch(executable_path=asked.chromium, args=[
                f"--host-resolver-rules=MAP {rig.front.host} 127.0.0.1, EXCLUDE localhost", "--no-sandbox"])
            context = await browser.new_context(ignore_https_errors=True, viewport={"width": 360, "height": 640})
            page = await context.new_page()
            page.on("console", lambda m: said.append(m.text))
            page.on("pageerror", lambda e: said.append(str(e)))
            calls = []
            page.on("request", lambda r: calls.append(r.url))

            async def shown(text, seconds=8):
                await page.get_by_text(text).first.wait_for(timeout=seconds * 1000)

            async def shot(name):
                if asked.shots:
                    await page.screenshot(path=f"{asked.shots}/{name}.png")

            await page.goto(host.link)
            await shown("Pick a name to join")
            await shot("1-door")
            await page.get_by_label("Your name").fill("Host")
            await page.get_by_role("button", name="Join").click()
            await shown("Pick another name")
            await page.get_by_label("Your name").fill("<b>Ottoline</b>")
            await page.get_by_role("button", name="Join").click()
            await shown("You're in the Jam as")
            assert await page.locator("b").count() == 0, "a name became markup"
            await shown("Nothing is playing yet")
            host.picks = [{"pick": fresh(), "by": 1, "title": "<img src=x onerror=alert(1)> " + title, "artist": ARTIST} for title in TITLES]
            await host.play()
            await shown(f"{TITLES[0]} – {ARTIST}")
            assert await page.locator("#picks li").count() == len(TITLES) and await page.locator("img").count() == 0
            await shot("2-jam")
            wide = await page.evaluate("document.documentElement.scrollWidth > document.documentElement.clientWidth")
            assert not wide, "the page is wider than the phone"
            # Nothing kept, nothing asked of anyone else.
            assert await page.evaluate("localStorage.length + sessionStorage.length") == 0
            assert await context.cookies() == []
            assert {u.split('/jam/')[0] for u in calls if not u.startswith("data:")} <= {rig.front.origin, rig.front.origin.replace("https", "wss")}, calls
            await context.set_offline(True)
            rig.stop("front", 1)
            await shown("Connecting again", 15)
            rig.front_up()
            await context.set_offline(False)
            host.close()
            again = Host(rig.front, accounts[0])
            await again.open()
            again.run = host.run
            got = (await again.ask("attach", "attached", run=host.run, proof=host.proof, view=again.view()))["jam"]
            again.grant = got["grant"]
            await shown("You're in the Jam as", 30)
            same = [p for word, v in again.told if word == "people" for p in v["people"]] or got["people"]
            assert {p["participant"] for p in same} == {1}, same
            await page.get_by_role("button", name="Leave").click()
            await shown("You left the Jam.")
            await until("the host told", lambda: any(w == "people" and not v["people"] for w, v in again.told))
            await page.reload()
            await shown("Pick a name to join")
            await browser.close()
        known = [line for line in said if "WebSocket connection" in line or "ERR_" in line]
        strange = [line for line in said if line not in known]
        assert not strange, strange
        print("PASS  the page in a browser: joined, shown, lost and found again as the same guest, left; "
              "no markup from names or titles, nothing kept, nothing asked of anyone else, no complaint of the browser's")
        return 0
    finally:
        rig.down()


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
