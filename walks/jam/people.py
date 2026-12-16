"""The scripted people of the Jam walk: an app's live line, a host who answers as the app will,
and a guest who says what the page says (and, when asked to, what it never would)."""
import asyncio
import contextlib
import json
import secrets
import time

from wire import Closed

# No word of these may be found in anything the servers write (the walk looks).
TITLES = ["Quillfeather Morning", "Marrowglen", "Tinderhollow Road", "Saltwhistle", "Ninefathom Bells", "Copperwren Reel"]
ARTIST = "The Vellichor Choir"


def fresh(count=16):
    return secrets.token_hex(count)


async def until(what, test, seconds=10):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if (found := test()):
            return found
        await asyncio.sleep(0.01)
    raise AssertionError(f"{what}: not in {seconds} s")


class App:
    """One signed-in device's live line, kept in the judge's seat."""

    def __init__(self, front, who, jam=True):
        self.front, self.who, self.jam = front, who, jam
        self.place = self.places = self.word = None
        self.peers, self.told, self.closed = [], [], False

    async def open(self, seconds=20):
        head = [f"Authorization: Bearer {self.who['session']}", "X-Nexus-Speaks: 1,1", f"X-Nexus-Restore: {self.who['restore']}"]
        head += ["X-Nexus-Host: 1"] * self.jam + ["X-Nexus-Jam: 1"] * self.jam
        end = time.monotonic() + seconds
        while True:
            try:
                self.line = await self.front.socket("/nexus/api/live", head)
                break
            except Exception:  # noqa: BLE001 - an app tries again, whatever it was
                if time.monotonic() > end:
                    raise
                await asyncio.sleep(0.3)
        self.closed = False
        self.reader = asyncio.create_task(self.listen())
        self.beats = asyncio.create_task(self.beat())
        await until("ready", lambda: self.place)
        return self

    async def listen(self):
        try:
            while True:
                (word, value), = (await self.line.read()).items()
                if word in ("ready", "places"):
                    self.places, self.place = value["places"], value.get("place", self.place)
                elif word == "host":
                    self.word = value
                elif word == "peer":
                    self.peers.append((time.perf_counter(), value))
                elif word == "jam":
                    (name, said), = [pair for pair in value.items() if pair[0] != "v"]
                    self.told.append((name, said))
                    await self.heard(name, said)
        except Closed:
            self.closed = True

    async def heard(self, name, said):
        pass

    async def beat(self):
        while not self.closed:
            await asyncio.sleep(25)
            with contextlib.suppress(OSError):
                await self.line.send({"heartbeat": {}})

    async def take_seat(self, seq=1):
        await until("the judge's first word", lambda: self.word)
        act = secrets.randbits(52) + 1
        await self.line.send({"sound": {"seq": seq, "act": act, "sounding": True, "age_ms": 0, "car": False, "deliberate": True,
                                        "holding": False, "leaving": False}})
        await until("the seat", lambda: self.word and self.word["act"] == act)

    def close(self):
        for task in (self.reader, self.beats):
            task.cancel()
        self.line.close()


class Host(App):
    """Answers every search with the six songs and does every change it is sent, as J2's app will."""

    def __init__(self, front, who):
        super().__init__(front, who)
        self.asks, self.picks, self.done, self.handles = 0, [], [], {}
        self.deaf = 0   # searches still to be left without an answer
        self.record = None   # the notice its person was shown, where a history is to be kept
        self.revision, self.run, self.link, self.grant = 0, None, None, None
        self.state, self.now, self.silent, self.mute, self.twice, self.applies, self.searches = "waiting", None, False, False, False, 0, 0

    def clock(self):
        return int(time.monotonic() * 1000)

    def view(self):
        """A J6 view: the requests waiting are its whole queue (with nothing of its own queued), each
        with its guest, as the app sends them; guests do not steer this host."""
        self.revision += 1
        queue = [{"entry": p["pick"], "title": p["title"], "artist": p["artist"], "by": p["by"]} for p in self.picks]
        return {"revision": self.revision, "clock": self.clock(), "library": 1, "search": True, "state": self.state,
                "now": self.now, "picks": self.picks, "queue": queue[:100], "more": max(0, len(queue) - 100),
                "shuffle": False, "repeat": "off", "steer": False}

    async def say(self, word, **said):
        await self.line.send({"jam": {"v": 1, word: said}})

    async def ask(self, word, answer, **said):
        self.asks += 1
        mine = self.asks
        await self.say(word, ask=mine, **said)

        def found():
            return next((pair for pair in self.told if pair[1].get("ask") == mine), None)
        name, got = await until(f"an answer to {word}", found)
        assert name == answer, f"{word}: {name} {got.get('why')}"
        return got

    async def start(self, silent=False):
        """`silent`: with nothing playing anywhere, and no seat taken."""
        if not silent:
            await self.take_seat()
        draft = (await self.ask("prepare", "prepared"))["draft"]
        started = await self.ask("start", "started", draft=draft, view=self.view(), record=self.record)
        self.run, self.grant, self.proof, self.generation = (started[k] for k in ("run", "grant", "proof", "generation"))
        self.link = started["link"]
        self.pulses = asyncio.create_task(self.pulse())
        return self

    async def pulse(self):
        while not self.closed:
            await asyncio.sleep(8)
            if not self.mute:
                with contextlib.suppress(OSError):
                    await self.say("pulse", run=self.run, grant=self.grant, revision=self.revision, clock=self.clock())

    async def publish(self):
        await self.say("publish", run=self.run, grant=self.grant, view=self.view())

    async def play(self, song=None):
        self.state = "playing"
        self.now = {"song": song or fresh(), "title": TITLES[0], "artist": ARTIST, "duration_ms": 200000, "position_ms": 0, "age_ms": 0,
                    "sounding": True, "by": None}
        await self.publish()

    async def heard(self, name, said):
        if name == "show":
            self.grant = said["grant"]
            await self.publish()
        elif name == "search":
            self.searches += 1
            if self.deaf:
                self.deaf -= 1
                return
            found = []
            for title in TITLES:
                handle = fresh()
                self.handles[handle] = title
                found.append({"handle": handle, "title": title, "artist": ARTIST})
            await self.say("matches", run=self.run, query=said["query"], library=1, found=found)
        elif name == "apply":
            self.applies += 1
            await self.apply(said)

    async def apply(self, said):
        (kind, what), = said["change"].items()
        if kind == "add":
            pick = fresh()
            self.picks.append({"pick": pick, "by": said["participant"], "title": self.handles[what["handle"]], "artist": ARTIST})
        else:
            pick = what["pick"]
            self.picks = [p for p in self.picks if p["pick"] != pick]
        self.done.append((said["op"], kind, pick))
        if self.silent:
            self.late = (said["op"], pick)
            return
        answer = dict(run=self.run, op=said["op"], pick=pick, view=self.view())
        for _ in range(1 + self.twice):
            await self.say("applied", **answer)

    def close(self):
        self.pulses.cancel()
        super().close()


class Guest:
    def __init__(self, front, link, headers=()):
        self.front, self.target = front, link[link.index("/jam/"):] + "/live"
        self.headers = list(headers)
        self.n = self.searching = 1
        self.turned_away = 0
        self.view = self.cover = self.welcome = self.over = None
        self.said, self.results, self.found, self.closed = [], {}, {}, False

    async def connect(self, receive=None, origin=None):
        self.line = await self.front.socket(self.target, [f"Origin: {origin or self.front.origin}", *self.headers], receive)
        self.closed, self.over = False, None
        self.reader = asyncio.create_task(self.listen())
        self.beats = asyncio.create_task(self.keep())
        return self

    async def keep(self):
        """The page's heartbeat."""
        while not self.closed:
            await asyncio.sleep(25)
            with contextlib.suppress(OSError, AttributeError):   # (asyncio's own word for a socket just gone)
                await self.beat()

    async def listen(self):
        try:
            while True:
                (word, value), = (await self.line.read()).items()
                if word == "view" and "picks" not in value:
                    # J6: no list of requests of its own. The requests waiting are the entries
                    # shown with whose they are, in the stretch or past it, and a waiting
                    # request's entry is its pick: the scenes read them as before.
                    value["picks"] = [{"pick": entry["entry"], "title": entry["title"], "artist": entry["artist"], "by": entry["by"], "name": entry.get("name")}
                                      for entry in value.get("queue", []) + value.get("later", []) if entry.get("by") is not None]
                self.said.append((time.perf_counter(), word, value))
                if word == "view" and (self.view is None or value["n"] >= self.view["n"] or value["run"] != self.view["run"]):
                    self.view = value
                elif word == "result":
                    self.results.setdefault(value["n"], []).append(value["outcome"])
                elif word == "matches":
                    self.found[value["n"]] = value["found"]
                elif word in ("welcome", "cover", "over"):
                    setattr(self, word, value)
        except Closed:
            self.closed = True

    def last(self, word):
        return next((value for _, name, value in reversed(self.said) if name == word), None)

    async def join(self, name, **kw):
        await self.connect(**kw)
        await self.line.send({"join": {"name": name, "terms": 1}})
        return await self.let_in()

    async def resume(self):
        proof, self.welcome = self.welcome["proof"], None
        await self.connect()
        await self.line.send({"resume": {"proof": proof}})
        return await self.let_in()

    async def come_back(self, seconds=110):
        """As the page does: the same proof again, with longer and longer waits, until it is let
        in. How many times it took."""
        proof, until_, tries = self.welcome["proof"], time.monotonic() + seconds, 0
        while time.monotonic() < until_:
            self.welcome = None
            with contextlib.suppress(Closed, OSError):
                await self.connect()
                await self.line.send({"resume": {"proof": proof}})
                await self.let_in()
                await self.beat()
                return tries
            self.close()
            assert (self.last("no") or {}).get("why") not in ("unavailable", "place_gone"), "its way back is gone"
            await asyncio.sleep(min(2 ** tries, 15))
            tries += 1
        raise AssertionError(f"not let back in after {tries} tries")

    async def let_in(self):
        await until("a welcome", lambda: self.welcome or self.closed)
        if not self.welcome:
            raise Closed((self.last("no") or self.last("over") or {}).get("why"))
        self.n, self.searching = self.welcome["next"], self.welcome["next_search"]
        await until("the first view", lambda: self.view and self.view["run"] == self.welcome["run"])
        return self

    @property
    def me(self):
        return self.welcome["participant"]

    async def search(self, text="saltwhistle"):
        """What the host found. A search is turned away when the whole Jam is at it at once, or
        is not answered in time beside a held key, and then a person tries again."""
        while True:
            n, self.searching = self.searching, self.searching + 1
            await self.line.send({"search": {"n": n, "text": text}})

            def answered():
                no = next((v["why"] for _, word, v in self.said if word == "no" and v["n"] == n), None)
                return (n in self.found and ("found", self.found[n])) or (no and (no, None))
            why, found = await until("matches", answered)
            if why == "found":
                return found
            assert why in ("busy", "search_slow"), why
            self.turned_away += 1
            await asyncio.sleep(5)

    async def change(self, word, **what):
        n, self.n = self.n, self.n + 1
        await self.line.send({word: {"n": n, "run": self.view["run"], "generation": self.view["generation"], **what}})
        return n

    async def outcome(self, n, seconds=9):
        return (await until(f"what became of {n}", lambda: self.results.get(n), seconds))[-1]

    async def add(self, handle):
        return await self.outcome(await self.change("add", handle=handle))

    async def withdraw(self, pick):
        return await self.outcome(await self.change("withdraw", pick=pick))

    async def beat(self):
        await self.line.send({"beat": {}})

    def close(self):
        self.reader.cancel()
        self.beats.cancel()
        self.line.close()


async def gone(guest, seconds=8):
    await until("the socket closed", lambda: guest.closed, seconds)
    return (guest.over or guest.last("no") or {}).get("why")
