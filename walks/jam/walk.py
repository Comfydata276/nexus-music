"""The Jam walk: a throwaway server with Jams on behind the documented proxy, scripted hosts and
guests, and everything a stranger with the address may try.

    walks/jam/run [--port 8313] [--image <backend image>] [--only <case>,…] [--quick] [--keep]

Prints one line a case and writes `report.json` and `report.md`. `--quick` leaves out the Jam
that must end by itself after fifteen quiet minutes. Exit status: 0 all passed, 1 some failed."""
import argparse
import asyncio
import contextlib
import json
import multiprocessing
import os
import secrets
import statistics
import sys
import time
import traceback
from pathlib import Path

from people import ARTIST, TITLES, App, Guest, Host, fresh, gone, until
from servers import SPEAKS, Rig, RigError, ready
from wire import Closed, Front, frame

NAMES = ["Fennimore", "Ottoline", "Barnabus", "Perpetua", "Leopoldina", "Cuthbert", "Wilhelmina", "Thaddeus"]
SEARCH = "saltwhistle"
MARKERS = [*NAMES, *TITLES, ARTIST, SEARCH, "Vellichor", "Quillfeather"]
CASES = []


def case(work):
    CASES.append(work)
    return work


def same(got, wanted, what):
    assert got == wanted, f"{what}: {got!r}, not {wanted!r}"


class Walk:
    def __init__(self, rig, own, accounts, seconds):
        self.rig, self.front, self.own, self.accounts, self.quiet_for = rig, rig.front, own, accounts, seconds
        self.links, self.proofs, self.open, self.figures = [], [], [], {}
        self.free = list(range(len(accounts)))

    async def jam(self, silent=False):
        """A host with a Jam, on an account that has none."""
        index = self.free.pop(0)
        host = Host(self.front, self.accounts[index])
        host.index = index
        await host.open()
        await host.start(silent)
        self.links.append(host.link)
        self.proofs.append(host.proof)
        self.open.append(host)
        return host

    async def end(self, host):
        if host.run and not host.closed:
            await host.ask("end", "done", run=host.run, record=None, last=None)
        self.let_go(host)

    def let_go(self, host):
        host.close()
        self.open.remove(host)
        self.free.append(host.index)

    async def guest(self, host, name=NAMES[0], **kw):
        guest = await Guest(self.front, host.link).join(name, **kw)
        self.proofs.append(guest.welcome["proof"])
        return guest

    async def minute(self, why):
        """Lets every count that is kept for a minute run out, so that no case pays for another's."""
        print(f"      (a minute, {why})", flush=True)
        await asyncio.sleep(61)


# ---- what a stranger can reach -----------------------------------------------------------------
@case
async def the_page(w):
    host = await w.jam()
    path = host.link[len(w.front.origin):]
    status, headers, body = await w.front.ask("GET", path)
    same(status, 200, "the page")
    for name in ("content-security-policy", "cache-control", "referrer-policy", "x-content-type-options", "x-robots-tag", "x-frame-options"):
        assert name in headers, f"no {name}"
    same(headers["cache-control"], ["no-store"], "cache-control")
    assert "connect-src wss://" in headers["content-security-policy"][0]
    assert not any(word.encode() in body for word in (*TITLES, host.run)), "the page tells of the Jam"
    never = await w.front.ask("GET", "/jam/" + "5a" * 24)
    same(never[0], 404, "an unknown link")
    same(host.told and [said for word, said in host.told if word == "people"], [], "the host heard of a page")
    await w.end(host)
    gone_now = await w.front.ask("GET", path)
    for answer in (never, gone_now):
        answer[1].pop("date", None)
    same(gone_now, never, "an ended link and an unknown one")
    return "200 for a Jam's link; an ended link and an unknown one answered alike; nothing of the Jam in it"


@case
async def malformed_paths(w):
    host = await w.jam()
    hexes = host.link.rsplit("/", 1)[1]
    page = f"/jam/{hexes}"
    bad = [page + "/", page + "?", page + "?x=1", page + "#x", "/" + page, "//jam//" + hexes, "/jam/" + hexes.upper(), "/Jam/" + hexes,
           page[:-1], page + "0", "/jam/%" + f"{ord(hexes[0]):02x}" + hexes[1:], "/jam/../jam/" + hexes, "/x/.." + page, "/jam/./" + hexes,
           page + "/live/", page + "/live?x", page + "/LIVE", page + "/live%20", page + "/other", "/jam", "/jam/", page + ";x", page + "\\live",
           page.replace("/jam/", "/jam\\"), page + "/%2e%2e", f"{w.front.origin}{page}/", page + "%00"]
    seen = set()
    for target in bad:
        status, _, body = await w.front.ask("GET", target)
        assert status in (400, 404, 421), f"{target.replace(hexes, '<id>')}: {status}"
        assert TITLES[0].encode() not in body
        seen.add(status)
    for method in ("POST", "PUT", "DELETE", "OPTIONS", "PATCH", "HEAD"):
        status, _, _ = await w.front.ask(method, page, ["Content-Length: 0"] if method != "HEAD" else [])
        same(status, 405, method)
    await w.end(host)
    return f"{len(bad)} spellings refused ({', '.join(map(str, sorted(seen)))}), six methods 405"


@case
async def bulk_bodies(w):
    host = await w.jam()
    page = host.link[len(w.front.origin):]
    before = w.rig.memory()
    got = []
    for method, size in (("GET", 900_000), ("POST", 900_000), ("GET", 1)):
        status, _, _ = await w.front.ask(method, page, [f"Content-Length: {size}"], b"x" * size)
        assert status in (400, 405, 413), f"{method} {size}: {status}"
        got.append(status)
    reader, writer = await w.front.connect()
    writer.write(f"GET {page} HTTP/1.1\r\nHost: {w.front.host}\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\n0\r\n\r\n".encode())
    status = int((await asyncio.wait_for(reader.readline(), 10)).split()[1])
    writer.close()
    assert status in (400, 413), f"chunked: {status}"
    await w.end(host)
    return f"{got} and {status}; the server's memory {w.rig.memory() - before:+} KiB"


@case
async def who_may_open_the_socket(w):
    host = await w.jam()
    target = host.link[len(w.front.origin):] + "/live"

    async def status(*headers):
        try:
            line = await w.front.socket(target, headers)
            line.close()
            return 101
        except Closed as closed:
            return closed.args[0]

    good = f"Origin: {w.front.origin}"
    for origin in ("null", "https://evil.example.net", w.front.origin.replace("https", "http"), w.front.origin + "/", w.front.origin.rsplit(":", 1)[0],
                   w.front.origin.upper(), w.front.origin + ".evil.example.net"):
        same(await status(f"Origin: {origin}"), 403, f"origin {origin}")
    for what, headers in (("no origin", ()), ("two origins", (good, good)), ("an authorization", (good, "Authorization: Bearer x")),
                          ("another protocol", (good, "Sec-WebSocket-Protocol: x"))):
        got = await status(*headers)
        assert got in (400, 403), f"{what}: {got}"
    same(await status(good), 101, "the page's own socket")
    await w.end(host)
    return "seven other origins 403; none, two, an authorization, a protocol refused; the page's own 101"


@case
async def spoofed_visitor_headers(w):
    """The proxy writes these itself, so a visitor's own change nothing: not who is counted, not the scheme."""
    host = await w.jam()
    page = host.link[len(w.front.origin):]
    spoofed = ["X-Nexus-Peer: 127.0.0.1", "X-Nexus-Scheme: http", "X-Forwarded-For: 127.0.0.1", "X-Real-IP: 10.0.0.1", "Forwarded: for=127.0.0.1",
               "CF-Connecting-IP: 10.0.0.1", "True-Client-IP: 10.0.0.1", "X-Forwarded-Proto: http", "Cookie: a=b"]
    for header in spoofed:
        same((await w.front.ask("GET", page, [header]))[0], 200, header)
    guest = Guest(w.front, host.link, spoofed)
    await guest.join(NAMES[0])
    guest.close()
    await w.end(host)
    return f"{len(spoofed)} headers sent, page and join as without them"


@case
async def frames_out_of_form(w):
    await w.minute("for the joins")
    host = await w.jam()
    join = json.dumps({"join": {"name": NAMES[1], "terms": 1}}).encode()
    bad = {"2 KiB and one byte": frame(0x81, b" " * 2049), "1 MiB": frame(0x81, b"x" * 2**20), "binary": frame(0x82, join), "no mask": frame(0x81, join, False),
           "compressed": frame(0xC1, join), "not JSON": frame(0x81, b"{"), "two words": frame(0x81, b'{"beat":{},"leave":{}}'),
           "an account's word": frame(0x81, b'{"heartbeat":{}}'), "deep": frame(0x81, b'{"read":{"n":[[[[[1]]]]]}}'), "not text": frame(0x81, b"\xff\xfe")}
    for what, data in bad.items():
        guest = await w.guest(host, NAMES[1])
        try:
            await guest.line.raw(data)
        except (ConnectionError, OSError):
            pass
        why = await gone(guest)
        assert why in ("unreadable", None), f"{what}: {why}"
        guest.close()
    guest = await w.guest(host, NAMES[1])
    for _ in range(5):
        await guest.beat()
    same(await gone(guest), "too_many", "five frames at once")
    assert not host.closed
    await w.end(host)
    return f"{len(bad)} kinds each close that socket alone, five frames in a second as too_many"


@case
async def slow_sockets(w):
    """Openings that never say who they are, and heads that never end: everyone else goes on."""
    await w.minute("for the joins")
    host = await w.jam()
    held = [await Guest(w.front, host.link).connect() for _ in range(8)]
    began = time.monotonic()
    await asyncio.sleep(1.6)   # (each is safe for a second and a half)
    ninth = await Guest(w.front, host.link).connect()
    same(await gone(held[0], 3), "too_slow", "the oldest opening, for a ninth")
    assert not ninth.closed and not any(guest.closed for guest in held[1:]), "another was closed too"
    heads = []
    for _ in range(30):
        reader, writer = await w.front.connect()
        writer.write(f"GET {host.link[len(w.front.origin):]} HTTP/1.1\r\nHost: {w.front.host}\r\nX-A: ".encode())
        heads.append(writer)
    same((await w.front.ask("GET", "/nexus/api/hello"))[0], 200, "another's call meanwhile")
    for guest in (*held, ninth):
        await gone(guest, 8)
    waited = time.monotonic() - began
    assert 4 < waited < 8, f"openings were closed after {waited:.1f} s"
    guest = await w.guest(host, NAMES[2])
    for each in (*held, ninth, guest):
        each.close()
    for writer in heads:
        writer.close()
    await w.end(host)
    return f"a ninth silent opening took the oldest's place, all closed after {waited:.1f} s, then a guest let in"


@case
async def coming_back_past_silent_openings(w):
    """A guest comes back while somebody holds all eight openings and says nothing, for a minute;
    and another joins whose network brings its name a second and more after its socket."""
    await w.minute("for the joins")
    host = await w.jam()
    guest = await w.guest(host, NAMES[5])
    number, held, waits, late, stop = guest.me, [], [], [], asyncio.Event()

    async def hold():
        while not stop.is_set():
            held[:] = [each for each in held if not each.closed]
            while len(held) < 8:
                held.append(await Guest(w.front, host.link).connect())
            await asyncio.sleep(0.05)

    async def speaks_late(after):
        """How often the page had to ask again before it was let in, as its waits are."""
        for tries in range(4):
            slow = await Guest(w.front, host.link).connect()
            with contextlib.suppress(Closed, OSError):
                await asyncio.sleep(after)
                await slow.line.send({"join": {"name": NAMES[6], "terms": 1}})
                await slow.let_in()
                await slow.line.send({"leave": {}})
                return tries
            slow.close()
            await asyncio.sleep(2 ** (tries + 1))
        raise AssertionError("one whose name comes late was never let in")
    holding = asyncio.create_task(hold())
    try:
        await until("eight openings held", lambda: len(held) == 8)
        for _ in range(12):
            guest.close()
            began = time.monotonic()
            tries = await guest.come_back()
            waits.append(time.monotonic() - began)
            same(guest.me, number, f"who came back, after {tries} tries")
            w.proofs.append(guest.welcome["proof"])
            if len(waits) % 4 == 0:
                late.append(await speaks_late(1.2))
            await asyncio.sleep(4)
    finally:
        stop.set()
        await holding
    for each in (*held, guest):
        each.close()
    await w.end(host)
    return f"twelve times back in its place, the slowest after {max(waits):.1f} s; one 1.2 s late with its name let in after {late} more tries"


@case
async def coming_back_through_a_flood(w):
    """Links that are nobody's, as fast as they are answered, while a guest comes back."""
    await w.minute("for the joins")
    host = await w.jam()
    guest = await w.guest(host, NAMES[6])
    number, answers, waits, stop = guest.me, {}, [], asyncio.Event()

    async def stranger():
        while not stop.is_set():
            status = (await w.front.ask("GET", "/jam/" + secrets.token_hex(24)))[0]
            answers[status] = answers.get(status, 0) + 1
    strangers = [asyncio.create_task(stranger()) for _ in range(6)]
    try:
        await until("the strangers refused", lambda: answers.get(429, 0) > 100, 30)
        for _ in range(6):
            guest.close()
            began = time.monotonic()
            await guest.come_back()
            waits.append(time.monotonic() - began)
            same(guest.me, number, "who came back")
            w.proofs.append(guest.welcome["proof"])
            same((await w.front.ask("GET", host.link[len(w.front.origin):]))[0], 200, "the page, meanwhile")
            await asyncio.sleep(4)
    finally:
        stop.set()
        await asyncio.gather(*strangers)
    assert set(answers) <= {404, 429, 503}, answers
    guest.close()
    await w.end(host)
    return f"six times back, the slowest after {max(waits):.1f} s, beside {answers}"


# ---- a Jam ------------------------------------------------------------------------------------
@case
async def two_guests_one_name(w):
    await w.minute("for the joins")
    host = await w.jam()
    first, second, third = [await w.guest(host, name) for name in (NAMES[3], NAMES[3].lower(), "Hosanna")]
    names = [g.welcome["name"] for g in (first, second, third)]
    assert len({n.lower() for n in names}) == 3, names
    for word in ("Host", "hοst", "ＨＯＳＴ", "h o s t", "H0st"):   # the second has a Greek letter
        try:
            worn = (await w.guest(host, word)).welcome["name"]
            raise AssertionError(f"{word} let in as {worn}")
        except Closed:
            pass
        except AssertionError as error:
            if "let in" in str(error):
                raise
    for each in (first, second, third):
        each.close()
    await w.end(host)
    return f"{NAMES[3]} twice are shown apart; nobody is let in as Host"


@case
async def forty_picks(w):
    await w.minute("for the joins")
    host = await w.jam()
    guests = [await w.guest(host, name) for name in NAMES]

    async def five(guest):
        found = await guest.search(SEARCH)
        for at in range(5):
            if at > 1:
                await asyncio.sleep(6.3)
            for _ in range(5):
                n = await guest.change("add", handle=found[at]["handle"])
                got = await guest.outcome(n)
                if got != "busy":
                    break
                await asyncio.sleep(1.5)
            same(got, "added", f"pick {at + 1}")
    began = time.monotonic()
    await asyncio.gather(*map(five, guests))
    took = time.monotonic() - began
    same(len(host.picks), 40, "songs in the host's queue")
    for guest in guests:
        await until("forty in view", lambda: len(guest.view["picks"]) == 40)
    size = len(json.dumps(guests[0].view))
    # A sixth, and one guest taking back another's.
    await asyncio.sleep(13)
    sixth = await guests[0].add((await guests[0].search())[5]["handle"])
    assert sixth in ("five_waiting", "full"), sixth
    other = next(p["pick"] for p in guests[0].view["picks"] if p["by"] == guests[1].me)
    same(await guests[0].withdraw(other), "not_yours", "taking back another's")
    mine = next(p["pick"] for p in guests[1].view["picks"] if p["by"] == guests[1].me)
    same(await guests[1].withdraw(mine), "withdrawn", "taking back one's own")
    same(len(host.picks), 39, "songs after it")
    applies = host.applies
    same(applies, 41, "changes the host was asked for")
    # While they search, the host puts one out, replaces the link, and ends it.
    load = [asyncio.create_task(search_on(g)) for g in guests[2:]]
    began = time.perf_counter()
    await host.ask("remove", "done", run=host.run, participant=guests[2].me)
    same(await gone(guests[2]), "removed", "the one put out")
    removed = time.perf_counter() - began
    began = time.perf_counter()
    again = await host.ask("replace", "replaced", run=host.run, generation=host.generation)
    w.links.append(again["link"])
    for guest in guests[3:]:
        same(await gone(guest), "link_replaced", "the others")
    replaced = time.perf_counter() - began
    for task in load:
        task.cancel()
    try:
        await guests[4].resume()
        raise AssertionError("an old proof still works")
    except Closed as closed:
        same(closed.args[0], "unavailable", "an old proof")
    for each in guests:
        each.close()
    await w.end(host)
    return (f"40 picks from eight guests in {took:.0f} s, a view of {size} bytes; {sum(g.turned_away for g in guests)} searches told busy and made again; a sixth {sixth}; a forged withdrawal not_yours; "
            f"under searches Remove closed the guest in {removed * 1000:.0f} ms, Replace link closed the other five in {replaced * 1000:.0f} ms")


async def search_on(guest):
    while not guest.closed:
        n, guest.searching = guest.searching, guest.searching + 1
        await guest.line.send({"search": {"n": n, "text": SEARCH}})
        await asyncio.sleep(0.5)


@case
async def rejoining_until_full(w):
    await w.minute("for the joins")
    host = await w.jam()
    inside = []
    for number in range(20):
        guest = await w.guest(host, f"{NAMES[4]} {number}")
        inside.append(guest)
        if number % 2:
            guest.close()
    # Ten are away (J5b): each newcomer takes the place of the one away the longest, and once none
    # is away a newcomer is refused. Nobody connected is let go.
    await w.minute("for the joins")
    newcomers, tries = [], {}
    for _ in range(25):
        try:
            newcomers.append(await w.guest(host, NAMES[5]))
        except Closed as closed:
            tries[closed.args[0]] = tries.get(closed.args[0], 0) + 1
    same(len(newcomers), 10, "newcomers let in, one for each away")
    assert set(tries) <= {"full", "busy"} and tries.get("full"), tries
    assert not any(guest.closed for guest in inside[::2]), "one who was connected was let go"
    try:
        await inside[1].resume()
        raise AssertionError("the one away the longest came back")
    except Closed as closed:
        same(closed.args[0], "place_gone", "the one away the longest")
    await host.ask("remove", "done", run=host.run, participant=inside[0].me)
    await host.ask("replace", "replaced", run=host.run, generation=host.generation)
    await w.end(host)
    for each in inside + newcomers:
        each.close()
    return f"twenty places, held ones counted; ten newcomers took the places of the ten away, then {tries}; the host's Remove, Replace link and End all done in the full Jam"


@case
async def once_and_only_once(w):
    await w.minute("for the joins")
    host = await w.jam()
    guest = await w.guest(host, NAMES[6])
    found = await guest.search()
    said = {"add": {"n": guest.n, "run": guest.view["run"], "generation": guest.view["generation"], "handle": found[0]["handle"]}}
    await guest.line.send(said)
    await guest.line.send(said)
    guest.n += 1
    same(await guest.outcome(1), "added", "a frame sent twice")
    await asyncio.sleep(1.2)
    same((len(host.picks), host.applies), (1, 1), "what the host was asked")
    # The host's own answer twice.
    host.twice = True
    same(await guest.add(found[1]["handle"]), "added", "an answer said twice")
    host.twice = False
    await asyncio.sleep(0.5)
    same(guest.results[2], ["added"], "what the guest heard of it")
    # The answer lost: the song is in the queue, and nobody can say so in time.
    host.silent = True
    await asyncio.sleep(6)
    began = time.monotonic()
    n = await guest.change("add", handle=found[2]["handle"])
    same(await guest.outcome(n), "unknown", "a lost answer")
    waited = time.monotonic() - began
    same((len(host.picks), host.applies), (3, 3), "after a lost answer")
    host.silent = False
    op, pick = host.late
    await host.say("applied", run=host.run, op=op, pick=pick, view=host.view())
    await until("the late word", lambda: guest.results[n] == ["unknown", "added"])
    await asyncio.sleep(1.5)
    same(host.applies, 3, "changes after the late word")
    # A connection lost in the middle: the same number said again on the next one.
    host.silent = True
    await asyncio.sleep(6)
    n = await guest.change("add", handle=found[3]["handle"])
    await until("the host asked", lambda: host.applies == 4)
    guest.close()
    op, pick = host.late
    await host.say("applied", run=host.run, op=op, pick=pick, view=host.view())
    host.silent = False
    me = guest.me
    await guest.resume()
    same(guest.me, me, "who they are")
    await guest.line.send({"read": {"n": n}})
    same(await guest.outcome(n), "added", "asked again on the next connection")
    same((len(host.picks), host.applies), (4, 4), "in all")
    guest.close()
    await w.end(host)
    return f"a doubled frame, a doubled answer, a lost answer (unknown after {waited:.1f} s, then added) and a lost connection: four asked, four in the queue"


@case
async def the_proxy_away(w):
    host = await w.jam()
    guest = await w.guest(host, NAMES[7])
    me, run = guest.me, host.run
    began = time.monotonic()
    w.rig.stop("front", 1)
    await until("both lines lost", lambda: host.closed and guest.closed)
    w.rig.front_up()
    host.close()
    again = Host(w.front, w.accounts[host.index])
    again.index, again.run, again.proof, again.grant = host.index, host.run, host.proof, None
    await again.open()
    back = time.monotonic() - began
    assert back < 9, f"this machine took {back:.1f} s to stop and start the proxy, and the Jam waits ten: run this case again"
    attached = (await again.ask("attach", "attached", run=run, proof=host.proof, view=again.view()))["jam"]
    again.grant = attached["grant"]
    again.pulses = asyncio.create_task(again.pulse())
    w.open.remove(host)
    w.open.append(again)
    await guest.resume()
    same((guest.me, guest.view["run"]), (me, run), "the same guest in the same Jam")
    await until("open again", lambda: guest.view["open"], 5)
    guest.close()
    again.link = host.link
    await w.end(again)
    return f"host and guest back in the same Jam {back:.1f} s after the proxy was stopped"


@case
async def a_host_gone_silent(w):
    host = await w.jam()
    guest = await w.guest(host, NAMES[0])
    await host.play()
    await until("playing", lambda: guest.view["state"] == "playing")
    host.mute = True
    await host.say("pulse", run=host.run, grant=host.grant, revision=host.revision, clock=host.clock())
    began = time.monotonic()
    await until("the host away", lambda: guest.view["state"] == "host_away", 25)
    frozen = time.monotonic() - began
    assert not guest.view["open"]
    await until("the end", lambda: guest.closed, 15)
    ended = time.monotonic() - began
    assert 19 < frozen < 22 and 29 < ended < 32, (frozen, ended)
    same((await w.front.ask("GET", host.link[len(w.front.origin):]))[0], 404, "its link")
    assert not host.closed, "the host's line was closed with the Jam"
    w.let_go(host)
    guest.close()
    return f"shown away after {frozen:.1f} s, ended after {ended:.1f} s, the host's own line left as it was"


@case
async def a_slow_reader(w):
    """A guest whose phone has stopped reading, while the state changes: it alone pays."""
    await w.minute("for the joins")
    host = await w.jam()
    slow = await w.guest(host, NAMES[1], receive=4096)
    quick = await w.guest(host, NAMES[2])
    slow.reader.cancel()
    slow.line.reader._transport.pause_reading()   # noqa: SLF001 - as a phone that sleeps
    host.picks = [{"pick": fresh(), "by": quick.me, "title": f"{TITLES[1]} " + "m" * 100, "artist": "v" * 110} for _ in range(40)]
    before, worst, most = w.rig.memory(), 0.0, 0
    held = w.rig.memory("sock")

    def there():
        people = next((v["people"] for k, v in reversed(host.told) if k == "people"), [])
        return any(p["here"] for p in people if p["participant"] == slow.me)
    await until("both there", there)
    # The proxy keeps a few MiB for it before the server can tell that nobody reads.
    states = 0
    while there():
        states += 1
        assert states <= 1200, f"the one that does not read is still here after {states} states"
        began, last = time.perf_counter(), quick.view["n"]
        await host.publish()
        await until("the new state", lambda: quick.view["n"] > last and len(quick.view["picks"]) == 40, 5)
        worst, most = max(worst, time.perf_counter() - began), max(most, w.rig.memory("sock"))
        await asyncio.sleep(0.1)
    grown = w.rig.memory() - before
    assert grown < 8 * 1024, f"the server grew by {grown} KiB"
    # What the network itself holds for the server is bounded too.
    assert most - held < 2 * 1024, f"the network held {most - held} KiB"
    quick.close()
    slow.close()
    await w.end(host)
    return (f"the one that does not read closed after {states} states of forty picks; the other's slowest {worst * 1000:.0f} ms; "
            f"the server's memory {grown:+} KiB, the network's for it {most - held:+} KiB at most")


# ---- under load ---------------------------------------------------------------------------------
@case
async def eight_jams_sixty_four_guests_and_a_flood(w):
    await w.minute("for the joins")
    quiet = [h for h in w.open]
    w.figures["memory, nothing open but the two measuring lines, KiB"] = w.rig.memory() if not quiet else None
    hosts = quiet + [await w.jam() for _ in range(8 - len(quiet))]
    for host in hosts:
        await host.publish()
    w.figures["memory, eight Jams and no guest, KiB"] = w.rig.memory()
    guests = []
    for number in range(64):
        host = hosts[number % 8]
        guests.append((host, await w.guest(host, f"{NAMES[number % 8]} {number}")))
        if number == 47:
            await w.minute("for the joins past forty-eight")
    try:
        await w.guest(hosts[0], "Sixty-fifth")
        raise AssertionError("a sixty-fifth was let in")
    except Closed as closed:
        assert closed.args[0] in ("full", "busy"), closed.args
    for host in hosts:
        host.picks = [{"pick": fresh(), "by": g.me, "title": f"{title} " + "m" * 90, "artist": ARTIST}
                      for at in range(5) for h, g in guests if h is host for title in [TITLES[at]]]
        await host.publish()
    for host, guest in guests:
        await until("a full state", lambda: len(guest.view["picks"]) == 40)
    w.figures["memory, eight Jams, 64 guests, forty picks each, KiB"] = w.rig.memory()
    began = time.time()
    load = [asyncio.create_task(search_slowly(g)) for _, g in guests]
    await asyncio.sleep(20)
    w.phase("64 guests searching at their limits", began)
    stop = multiprocessing.get_context("spawn").Event()
    tally = multiprocessing.get_context("spawn").Queue()
    flood = multiprocessing.get_context("spawn").Process(target=flood_main, args=(w.front.host, w.front.port, str(w.rig.run.tls / "front.pem"),
                                                                                hosts[0].link, stop, tally))
    began = time.time()
    flood.start()
    most = 0
    for _ in range(45):
        await asyncio.sleep(1)
        most = max(most, w.rig.memory())
    stop.set()
    w.phase("that and the flood", began)
    sent = tally.get(timeout=20)
    flood.join(20)
    w.figures["memory, the most during the flood, KiB"] = most
    for task in load:
        task.cancel()
    lost = [why for h, g in guests if g.closed for why in [(g.over or {}).get("why")]]
    assert not lost, f"guests lost: {lost}"
    assert not any(h.closed for h in hosts), "a host's line was closed"
    for host in hosts:
        if host not in quiet:
            await w.end(host)
    for _, guest in guests:
        guest.close()
    await asyncio.sleep(3)
    w.figures["memory, after they ended, KiB"] = w.rig.memory()
    return f"a 65th turned away; the flood: {sent}; no guest and no host lost"


async def search_slowly(guest):
    """Every search a guest is allowed."""
    while not guest.closed:
        n, guest.searching = guest.searching, guest.searching + 1
        await guest.line.send({"search": {"n": n, "text": SEARCH}})
        await asyncio.sleep(5.5)


def flood_main(host, port, pem, link, stop, tally):
    tally.put(asyncio.run(flood(Front(host, port, pem), link, stop)))


async def flood(front, link, stop):
    """Forty callers at once, each doing the next unkind thing as soon as the last is answered."""
    page, count = link[link.index("/jam/"):], {}

    async def one(kind):
        if kind == 0:
            return "page " + str((await front.ask("GET", page))[0])
        if kind == 1:
            return "unknown " + str((await front.ask("GET", "/jam/" + secrets.token_hex(24)))[0])
        if kind == 2:
            return "path " + str((await front.ask("GET", page + "/../" + fresh(4)))[0])
        if kind == 3:
            return "body " + str((await front.ask("GET", page, ["Content-Length: 60000"], b"x" * 60000))[0])
        guest = Guest(front, link)
        try:
            await guest.connect()
            if kind == 4:
                await guest.line.send({"resume": {"proof": fresh(32)}})
            elif kind == 5:
                await guest.line.raw(frame(0x81, b"x" * 60000))
            elif kind == 6:
                await guest.line.send({"join": {"name": fresh(4), "terms": 1}})
            return f"socket {await gone(guest)}"
        finally:
            if hasattr(guest, "reader"):
                guest.close()

    async def caller(number):
        while not stop.is_set():
            number += 1
            try:
                what = await one(number % 8)
            except Closed as closed:
                what = f"socket {closed.args[0]}"
            except Exception as error:  # noqa: BLE001 - whatever the server does to it is counted
                what = type(error).__name__
            count[what] = count.get(what, 0) + 1

    await asyncio.gather(*(caller(number) for number in range(40)))
    return dict(sorted(count.items(), key=lambda pair: -pair[1]))


# ---- what is left -------------------------------------------------------------------------------
@case
async def a_restart(w):
    await w.minute("for the joins")
    host = await w.jam()
    guest = await w.guest(host, NAMES[2])
    w.rig.stop("backend")
    w.rig.backend_up()
    await ready(w.rig)
    same((await w.front.ask("GET", host.link[len(w.front.origin):]))[0], 404, "the old link")
    await until("the guest's socket lost", lambda: guest.closed)
    try:
        await guest.resume()
        raise AssertionError("an old proof still works")
    except Closed as closed:
        same(closed.args[0], "unavailable", "the old way back")
    again = Host(w.front, w.accounts[host.index])
    again.index = host.index
    await again.open()
    same((await again.ask("read", "mine"))["jam"], None, "the host's Jam")
    again.asks += 1
    await again.say("attach", ask=again.asks, run=host.run, proof=host.proof, view=again.view())
    answer = await until("an answer", lambda: next((v for k, v in again.told if k == "no"), None))
    same(answer["why"], "no_jam", "attaching to it")
    host.close()
    again.pulses = host.pulses
    await again.start()
    w.links.append(again.link)
    w.open.remove(host)
    w.open.append(again)
    await w.end(again)
    guest.close()
    return "every Jam gone with the server: link 404, way back unavailable, attach no_jam; the same host starts another"


async def quiet_jam(w):
    """Started in silence, and nothing played: the host's app speaks all the while."""
    host = await w.jam(silent=True)
    began = time.monotonic()
    while not any(word == "over" for word, _ in host.told):
        await asyncio.sleep(1)
        assert time.monotonic() - began < 16 * 60, "a quiet Jam goes on"
        assert not host.closed, "its line was closed"
    took = time.monotonic() - began
    same(next(said for word, said in host.told if word == "over")["why"], "quiet", "why it ended")
    assert 899 < took < 905, took
    w.let_go(host)
    return f"ended by itself after {took:.0f} s with nobody in it"


async def nothing_written(w):
    """Every word a person typed, every title and every secret, looked for in all the servers wrote."""
    status = await w.rig.post("admin/diagnostics", {"head": {"speaks": SPEAKS, "restore": w.rig.admin["restore"]}, "after": None}, w.rig.signed(w.rig.admin))
    secrets_ = [link.rsplit("/", 1)[1] for link in w.links] + w.proofs
    found, bytes_read = [], 0
    for name, data in [*w.rig.written(), ("diagnostics", json.dumps(status).encode())]:
        bytes_read += len(data)
        lower = data.lower()
        for kind, marks in (("a name, title or search", MARKERS), ("a link or proof", secrets_)):
            found += [f"{kind} in {name}" for mark in marks if mark.lower().encode() in lower]
    assert not found, sorted(set(found))
    return f"none of {len(MARKERS)} words and {len(secrets_)} links and proofs in {bytes_read} bytes of output and data"


# ---- the measuring lines ------------------------------------------------------------------------
def meter_main(host, port, pem, own, path, stop):
    asyncio.run(meter(Front(host, port, pem), own, path, stop))


async def meter(front, own, path, stop):
    """Two devices of one account, as any signed-in app: a message from one to the other four times
    a second, and a call once a second; how long each took, with when."""
    out = open(path, "w", buffering=1)  # noqa: SIM115
    head = {"speaks": SPEAKS, "restore": own[0]["restore"]}
    body = json.dumps({"head": head, "clock": None}).encode()
    lines = [None, None]

    async def call():
        began, at = time.perf_counter(), time.time()
        try:
            status, _, _ = await front.ask("POST", "/nexus/api/queue-read", [f"Authorization: Bearer {own[0]['session']}", "Content-Type: application/json",
                                                                          f"Content-Length: {len(body)}"], body)
        except Exception as error:  # noqa: BLE001
            status = type(error).__name__
        out.write(json.dumps(["call", at, (time.perf_counter() - began) * 1000, status]) + "\n")

    while not stop.is_set():
        for at, line in enumerate(lines):
            if line is None or line.closed:
                try:
                    lines[at] = await App(front, own[at], jam=False).open()
                except Exception:  # noqa: BLE001 - the server is away in two of the cases
                    await asyncio.sleep(0.3)
        one, two = lines
        if one is None or two is None or one.closed or two.closed:
            continue
        calls = asyncio.create_task(call())
        for _ in range(4):
            nonce, at, began = fresh(), time.time(), time.perf_counter()
            two.peers.clear()
            try:
                await one.line.send({"peer": {"to": two.place, "nonce": nonce, "kind": "state", "number": None, "payload": {"walk": 1}}})
                await until("a message", lambda: two.peers or two.closed, 10)
                took = (two.peers[0][0] - began) * 1000 if two.peers else None
            except Exception:  # noqa: BLE001
                took = None
            out.write(json.dumps(["line", at, took, "ok" if took is not None else "lost"]) + "\n")
            await asyncio.sleep(0.25)
        await calls


def spread(rows):
    good = sorted(ms for _, _, ms, status in rows if status in ("ok", 200))
    if len(good) < 2:
        return {"count": len(rows), "lost": len(rows) - len(good)}
    return {"count": len(rows), "lost": len(rows) - len(good), "median_ms": round(statistics.median(good), 2),
            "p95_ms": round(good[int(len(good) * .95) - 1], 2), "worst_ms": round(good[-1], 2)}


async def main():
    words = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    words.add_argument("--port", type=int, default=8313)
    words.add_argument("--image", default="")
    words.add_argument("--only", default="")
    words.add_argument("--quick", action="store_true")
    words.add_argument("--keep", action="store_true")
    asked = words.parse_args()
    rig = Rig(os.environ.get("NEXUS_SLICE", "jam"), asked.port, asked.image)
    out = Path(rig.run.root) / "result"
    out.mkdir(parents=True, exist_ok=True)
    rows, phases, spawn = [], {}, multiprocessing.get_context("spawn")
    stop, meter_process = spawn.Event(), None
    try:
        rig.up()
        hello = await ready(rig)
        print(f"up: {rig.image}, {json.dumps(hello)[:160]}")
        own, accounts = await rig.accounts(8)
        walk = Walk(rig, own, accounts, 900)
        walk.phase = lambda name, began: phases.__setitem__(name, (began, time.time()))
        walk.figures["memory, just started and set up, KiB"] = rig.memory()
        times = out / "times.jsonl"
        meter_process = spawn.Process(target=meter_main, args=(rig.front.host, rig.port, str(rig.run.tls / "front.pem"), own, str(times), stop))
        began = time.time()
        meter_process.start()
        await asyncio.sleep(25)
        walk.phase("before any Jam", began + 3)
        wanted = set(filter(None, asked.only.split(",")))
        quiet = None if asked.quick or wanted and "a_quiet_jam" not in wanted else asyncio.create_task(quiet_jam(walk))
        if quiet:
            await asyncio.sleep(2)

        async def run(work, name=None):
            began, had = time.monotonic(), list(walk.open)
            try:
                said, good = await work, True
            except Exception as error:  # noqa: BLE001 - a case that fails in any way has failed
                where = traceback.extract_tb(error.__traceback__)
                line = next((f.lineno for f in reversed(where) if f.filename.endswith("walk.py")), 0)
                said, good = f"{type(error).__name__}: {error} (walk.py:{line})", False
                for host in [host for host in walk.open if host not in had]:   # (The next case finds none of it.)
                    walk.let_go(host)
            rows.append((name, good, said, time.monotonic() - began))
            print(f"{'PASS' if good else 'FAIL'}  {name}: {said}", flush=True)

        for work in CASES:
            if wanted and work.__name__ not in wanted:
                continue
            # (These two close every line, so the quiet Jam is waited for first.)
            if work.__name__ in ("the_proxy_away", "a_restart") and quiet:
                await run(quiet, "a_quiet_jam")
                quiet = None
            await run(work(walk), work.__name__)
        if quiet:
            await run(quiet, "a_quiet_jam")
        stop.set()
        meter_process.join(15)
        await run(nothing_written(walk), "nothing_written")
        taken = [json.loads(line) for line in times.read_text().splitlines()]
        latency = {name: {kind: spread([r for r in taken if r[0] == kind and a <= r[1] <= b]) for kind in ("line", "call")}
                   for name, (a, b) in phases.items()}
        result = {"image": rig.image, "cases": rows, "latency": latency, "memory": walk.figures}
        (out / "report.json").write_text(json.dumps(result, indent=1))
        print(json.dumps({"latency": latency, "memory": walk.figures}, indent=1))
    except RigError as error:
        print(error, file=sys.stderr)
        return 3
    finally:
        stop.set()
        if meter_process and meter_process.is_alive():
            meter_process.terminate()
        if not asked.keep:
            rig.down()
    return 0 if rows and all(good for _, good, _, _ in rows) else 1


if __name__ == "__main__":
    sys.exit(asyncio.run(main()))
