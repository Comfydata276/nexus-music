// The guests' page (`server/src/jam/page.html`): its one script, as it is served, in a browser
// made of the little it uses, on a held clock. Run by `scripts/check`, and so by every full
// gate: `node --test server/tests/page.test.mjs`. Nothing is installed for it.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const PAGE = readFileSync(new URL("../src/jam/page.html", import.meta.url), "utf8");
const SCRIPT = PAGE.match(/<script>([\s\S]*)<\/script>/)[1];
const IDS = [...PAGE.matchAll(/ id="([a-z]+)"/g)].map(found => found[1]);
const PATH = "/jam/" + "0a".repeat(24);

class Element {
  constructor(tag, hidden = false) { Object.assign(this, { tag, hidden, disabled: false, value: "", children: [] }); }
  set textContent(text) { this.children = [String(text)]; }
  get textContent() { return this.children.map(child => typeof child === "string" ? child : child.textContent).join(""); }
  replaceChildren(...children) { this.children = children; }
  append(...children) { this.children.push(...children); }
}

class Browser {
  constructor() {
    this.now = 1_000_000;
    this.timers = new Map();
    this.sockets = [];
    this.next = 1;
    this.at = Object.fromEntries(IDS.map(id => [id, new Element(id, id === "jam")]));
    const browser = this;
    class Socket {
      constructor(address) {
        Object.assign(this, { address, readyState: 0, said: [], closes: 0 });
        browser.sockets.push(this);
      }
      send(text) {
        if (this.readyState === 0) throw new Error("InvalidStateError");
        if (this.readyState === 1) this.said.push(JSON.parse(text));
      }
      close() { this.closes += 1; if (this.readyState < 2) this.readyState = 2; }
    }
    const timer = (act, ms, again) => {
      const id = this.next++;
      this.timers.set(id, { act, at: this.now + ms, again: again ? ms : null });
      return id;
    };
    vm.runInNewContext(SCRIPT, {
      document: { getElementById: id => this.at[id], createElement: tag => new Element(tag) },
      location: { host: "jams.example.org", pathname: PATH },
      WebSocket: Socket, JSON, Math, Object,
      Date: { now: () => this.now },
      setTimeout: (act, ms) => timer(act, ms, false), clearTimeout: id => this.timers.delete(id),
      setInterval: (act, ms) => timer(act, ms, true), clearInterval: id => this.timers.delete(id),
    });
  }

  get line() { return this.sockets.at(-1); }
  get said() { return this.at.said.textContent; }
  get inside() { return this.at.jam.hidden === false && this.at.door.hidden === true; }

  pass(ms) {
    const until = this.now + ms;
    for (;;) {
      const [id, timer] = [...this.timers].sort(([, a], [, b]) => a.at - b.at)[0] ?? [];
      if (!timer || timer.at > until) break;
      this.now = timer.at;
      if (timer.again) timer.at += timer.again; else this.timers.delete(id);
      timer.act();
    }
    this.now = until;
  }

  press(name = "Sam") {
    this.at.name.value = name;
    this.at.door.onsubmit({ preventDefault() {} });
  }
  opened(line = this.line) { line.readyState = 1; line.onopen(); }
  told(message, line = this.line) { line.onmessage({ data: JSON.stringify(message) }); }
  closed(line = this.line) { line.readyState = 3; line.onclose(); }

  welcomed(proof = "p1", name = "Sam") {
    this.opened();
    this.told({ welcome: { participant: 1, name, proof, run: "r", generation: 1, next: 1, next_search: 1, picks_max: 5, terms: 1 } });
  }
  joined() {
    this.press();
    this.welcomed();
    return this;
  }
}

const no = why => ({ no: { why, n: null } });
const view = (n, more = {}) => ({ view: { run: "r", generation: 1, n, state: "waiting", open: true, search: true, here: 1, now: null, picks: [], ...more } });

test("a name joins, and everyone's name for it is shown", () => {
  const browser = new Browser();
  browser.press("Sam");
  assert.equal(browser.line.address, "wss://jams.example.org" + PATH + "/live");
  browser.welcomed("p1", "Sam (2)");
  assert.deepEqual(browser.line.said[0], { join: { name: "Sam", terms: 1 } });
  assert.ok(browser.inside);
  assert.match(browser.said, /Sam \(2\)/);
});

test("one press of Join is one socket, and refused it can be pressed again", () => {
  const browser = new Browser();
  browser.press();
  browser.press();
  assert.equal(browser.sockets.length, 1);
  browser.opened();
  browser.told(no("name"));
  assert.equal(browser.said, "Pick another name.");
  browser.press("Ann");
  assert.equal(browser.sockets.length, 2);
  browser.closed();
  assert.equal(browser.said, "The connection was lost. Join again.");
  assert.equal(browser.at.door.hidden, false);
  browser.press("Ann");
  assert.equal(browser.sockets.length, 3);
});

// The server gave its opening to another before its name had come: nothing was joined, so it is
// asked again, and nobody is told of a loss there was not.
test("an opening that gave way is tried again, and then may be pressed again", () => {
  const browser = new Browser();
  const gaveWay = () => {
    browser.opened();
    browser.told({ over: { why: "too_slow" } });
    browser.closed();
  };
  browser.press("Ann");
  for (const [tries, wait] of [[1, 2_000], [2, 4_000], [3, 8_000]]) {
    gaveWay();
    assert.equal(browser.said, "Joining…");
    assert.equal(browser.at.join.disabled, true);
    browser.pass(wait - 1);
    assert.equal(browser.sockets.length, tries);
    browser.pass(1);
    assert.equal(browser.sockets.length, tries + 1);
  }
  gaveWay();
  assert.equal(browser.said, "Too many people are joining. Try again in a minute.");
  assert.equal(browser.at.join.disabled, false);
  browser.pass(60_000);
  assert.equal(browser.sockets.length, 4);
  // Pressed again it has its tries again, and what it says is as it was.
  browser.press("Ann");
  gaveWay();
  browser.pass(2_000);
  browser.opened();
  assert.deepEqual(browser.line.said, [{ join: { name: "Ann", terms: 1 } }]);
  // A connection lost with no such word may have been a joining: it is not made twice.
  browser.closed();
  assert.equal(browser.said, "The connection was lost. Join again.");
  browser.pass(60_000);
  assert.equal(browser.sockets.length, 6);
});

test("a lost connection comes back as the same guest, and says at once that it has", () => {
  const browser = new Browser().joined();
  browser.closed();
  assert.ok(browser.inside, "what was there stays there");
  browser.pass(2_000);
  browser.welcomed("p2");
  assert.deepEqual(browser.line.said, [{ resume: { proof: "p1" } }, { beat: {} }]);
  browser.closed();
  browser.pass(2_000);
  browser.opened();
  assert.deepEqual(browser.line.said, [{ resume: { proof: "p2" } }]);
});

test("busy on the way back is tried again with the same proof and the same waits", () => {
  const tries = refuse => {
    const browser = new Browser().joined();
    browser.closed();
    const at = [];
    for (let seen = 1; browser.inside && at.length < 50;) {
      browser.pass(250);
      if (browser.sockets.length === seen) continue;
      seen += 1;
      at.push(browser.now);
      if (refuse) {
        browser.opened();
        assert.deepEqual(browser.line.said, [{ resume: { proof: "p1" } }]);
        browser.told(no("busy"));
        assert.ok(browser.inside, "its place is still held");
      }
      browser.closed();
    }
    return { at, browser };
  };
  const [busy, lost] = [tries(true), tries(false)];
  assert.deepEqual(busy.at, lost.at);
  // For as long as its place is held, and then it is asked to join again.
  assert.ok(busy.at.at(-1) - 1_000_000 >= 120_000 && busy.at.length < 15, String(busy.at));
  assert.equal(busy.browser.said, "The connection was lost. Join again.");
  busy.browser.press();
  busy.browser.opened();
  assert.ok(busy.browser.line.said[0].join);
});

test("busy on the way in is for the person to try again", () => {
  const browser = new Browser();
  browser.press();
  browser.opened();
  browser.told(no("busy"));
  browser.closed();
  browser.pass(60_000);
  assert.equal(browser.sockets.length, 1);
  assert.equal(browser.at.door.hidden, false);
  assert.match(browser.said, /Try again in a minute/);
});

test("a place that was given up offers to join, and a link that is nobody's does not", () => {
  const browser = new Browser().joined();
  browser.closed();
  browser.pass(2_000);
  browser.opened();
  browser.told(no("unavailable"));
  browser.closed();
  assert.equal(browser.at.door.hidden, false);
  assert.equal(browser.said, "You were away too long. Join again.");
  browser.press();
  browser.opened();
  assert.ok(browser.line.said[0].join, "as somebody new");
  browser.told(no("unavailable"));
  assert.equal(browser.said, "This Jam isn't open. Ask for a new link.");
});

test("the end is the end", () => {
  for (const [why, words] of [["ended", /ended/], ["removed", /removed you/], ["link_replaced", /replaced/], ["left", /left/], ["replaced", /somewhere else/]]) {
    const browser = new Browser().joined();
    browser.told({ over: { why } });
    browser.closed();
    browser.pass(200_000);
    assert.equal(browser.sockets.length, 1, why);
    assert.match(browser.said, words);
    assert.equal(browser.at.door.hidden, false);
  }
  // Any other is a connection lost.
  const browser = new Browser().joined();
  browser.told({ over: { why: "silent" } });
  browser.closed();
  browser.pass(2_000);
  assert.equal(browser.sockets.length, 2);
});

test("Leave works whatever the connection is doing", () => {
  const open = new Browser().joined();
  open.at.leave.onclick();
  assert.deepEqual(open.line.said.at(-1), { leave: {} });
  // Its goodbye lost with the line, it has still left.
  open.closed();
  open.pass(200_000);
  assert.equal(open.sockets.length, 1);
  assert.match(open.said, /You left/);

  for (const opening of [false, true]) {
    const browser = new Browser().joined();
    browser.closed();
    if (opening) browser.pass(2_000);
    const before = browser.sockets.length;
    browser.at.leave.onclick();
    assert.match(browser.said, /You left/);
    assert.equal(browser.at.door.hidden, false);
    if (opening) browser.closed();
    browser.pass(200_000);
    assert.equal(browser.sockets.length, before, "and does not come back by itself");
  }
});

test("it beats, and lets go of a line it has not heard from for a minute", () => {
  const browser = new Browser().joined();
  browser.line.said.length = 0;
  browser.pass(25_000);
  assert.deepEqual(browser.line.said, [{ beat: {} }]);
  browser.told({ beat: {} });
  browser.pass(50_000);
  assert.equal(browser.line.closes, 0);
  browser.pass(25_000);
  assert.equal(browser.line.closes, 1);
});

test("titles and names are text, each with its own direction", () => {
  const browser = new Browser().joined();
  const [title, artist, name] = ["<b>שיר</b>", "Band & Co", "Ann"];
  browser.told(view(2, {
    state: "playing",
    now: { song: "s", title, artist, duration_ms: 1, position_ms: 0, ago_ms: 0, sounding: true, by: 1, name },
    picks: [{ pick: "a", by: 1, name: null, title: "One", artist: "Two" }],
  }));
  const apart = element => element.children.filter(child => child.tag === "bdi").map(child => child.textContent);
  assert.deepEqual(apart(browser.at.now), [title, artist, name]);
  assert.deepEqual(apart(browser.at.picks.children[0]), ["One", "Two"]);
  assert.equal(browser.at.now.textContent, `${title} – ${artist}, picked by ${name}`);
  // An older state, come late, changes nothing.
  browser.told(view(1));
  assert.match(browser.at.now.textContent, /Band/);
  browser.told(view(3, { state: "host_away" }));
  assert.equal(browser.at.now.textContent, "The host is away.");
  assert.equal(browser.at.picks.children.length, 0);
});
