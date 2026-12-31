// The guests' page (`server/src/jam/page.html`): its one script, as it is served, in a browser
// made of the little it uses, on a held clock. Run by `scripts/check`, and so by every full
// gate: `node --test server/tests/page.test.mjs`. Nothing is installed for it.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const PAGE = readFileSync(new URL("../src/jam/page.html", import.meta.url), "utf8");
// What the server puts before that line where `NEXUS_JAMS_APP` is on (`door.rs`, `page`).
const OPEN = readFileSync(new URL("../src/jam/open.html", import.meta.url), "utf8");
const OPEN_SCRIPT = OPEN.match(/<script>([\s\S]*)<\/script>/)[1];
const SCRIPT = PAGE.match(/<script>([\s\S]*)<\/script>/)[1];
const IDS = [...PAGE.matchAll(/ id="([a-z]+)"/g)].map(found => found[1]);
const PATH = "/jam/" + "0a".repeat(24);
// Where a browser keeps the way back for one link: in its own storage, seen by each of its tabs.
const SHELF = "jam " + PATH;
// How long the longest Jam can last, and its last five minutes: nothing kept is older.
const HELD = 43_500_000;
const MOVED = "This Jam is open in another tab. Tap to use this one.";
const GAP = 300;
// Where the page's searches begin, so that none has a change's number.
const FIRST = 1e9;

class Element {
  constructor(tag, browser, id = "") {
    Object.assign(this, { tag, browser, id, hidden: false, disabled: false, value: "", className: "", children: [], attributes: {}, focused: 0 });
  }
  // HTMLElement.title reflects a string attribute, even on list items.
  set title(value) { this.setAttribute("title", value); }
  get title() { return this.attributes.title ?? ""; }
  set textContent(text) { this.children = [String(text)]; }
  get textContent() { return this.children.map(child => typeof child === "string" ? child : child.textContent).join(""); }
  replaceChildren(...children) { this.children = children; }
  append(...children) { this.children.push(...children); }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  focus() { this.focused += 1; this.browser.active = this; }
  contains(other) { return other === this || this.children.some(child => child instanceof Element && child.contains(other)); }
  get isConnected() { return Object.values(this.browser.at).some(element => element.contains(this)); }
  getContext() {
    const painted = this.painted ??= { dots: null };
    return {
      clearRect() { painted.dots = null; },
      createImageData: (width, height) => ({ data: new Uint8ClampedArray(width * height * 4) }),
      putImageData(picture) { painted.dots = picture.data; },
    };
  }
  /** Every element in it, itself first. */
  *all() { yield this; for (const child of this.children) if (child instanceof Element) yield* child.all(); }
  named(tag) { return [...this.all()].filter(element => element.tag === tag); }
}

class Browser {
  /**
   * `kept`: what this browser holds for every tab, and `session` what this tab holds alone, before
   * the page was loaded. `refuses`: `true` for a browser that keeps nothing, `"local"` for one that
   * keeps things for a tab alone. `luck`: what chance gives. `opens`: whether the server offers the
   * app, `agent` what the browser says of itself, and `hash` what stands after the address.
   */
  constructor({ kept = {}, session = {}, path = PATH, luck = 0.5, refuses = false, opens = false, agent = "", hash = "" } = {}) {
    this.now = 1_000_000;
    this.timers = new Map();
    this.sockets = [];
    this.next = 1;
    this.luck = luck;
    this.heard = {};
    this.kept = kept;
    this.session = session;
    this.active = null;
    this.at = Object.fromEntries(IDS.map(id => [id, new Element(id, this, id)]));
    if (opens) for (const [, tag, id] of OPEN.matchAll(/<(\w+) id="([a-z]+)"[^>]* hidden>/g)) this.at[id] = Object.assign(new Element(tag, this, id), { hidden: true });
    this.at.jam.hidden = this.at.again.hidden = this.at.kept.hidden = true;
    const browser = this;
    class Socket {
      constructor(address) {
        Object.assign(this, { address, readyState: 0, said: [], times: [], answers: 0, closes: 0 });
        browser.sockets.push(this);
      }
      send(text) {
        if (this.readyState === 0) throw new Error("InvalidStateError");
        if (this.readyState === 1) { this.said.push(JSON.parse(text)); this.times.push(browser.now); }
      }
      close() { this.closes += 1; if (this.readyState < 2) this.readyState = 2; }
    }
    const timer = (act, ms, again) => {
      const id = this.next++;
      this.timers.set(id, { act, at: this.now + ms, again: again ? ms : null });
      return id;
    };
    const listen = (name, act) => { (this.heard[name] ??= []).push(act); };
    const storage = (held, refused) => {
      const refuse = () => { if (refused) throw new Error("SecurityError"); };
      return {
        get length() { refuse(); return Object.keys(held).length; },
        key: n => { refuse(); return Object.keys(held)[n] ?? null; },
        getItem: name => { refuse(); return held[name] ?? null; },
        setItem: (name, value) => { refuse(); held[name] = String(value); },
        removeItem: name => { refuse(); delete held[name]; },
      };
    };
    this.document = {
      hidden: false, getElementById: id => this.at[id], createElement: tag => new Element(tag, this), addEventListener: listen,
      get activeElement() { return browser.active; },
    };
    this.location = { host: "jams.example.org", pathname: path, hash };
    const world = vm.createContext({
      document: this.document, addEventListener: listen,
      location: this.location, navigator: { userAgent: agent },
      localStorage: storage(kept, refuses !== false), sessionStorage: storage(session, refuses === true),
      WebSocket: Socket, TextEncoder, atob, JSON, Object,
      Math: Object.assign(Object.create(Math), { random: () => this.luck }),
      Date: { now: () => this.now },
      setTimeout: (act, ms) => timer(act, ms, false), clearTimeout: id => this.timers.delete(id),
      setInterval: (act, ms) => timer(act, ms, true), clearInterval: id => this.timers.delete(id),
    });
    if (opens) vm.runInContext(OPEN_SCRIPT, world);
    vm.runInContext(SCRIPT, world);
  }

  get line() { return this.sockets.at(-1); }
  get said() { return this.at.said.textContent; }
  get inside() { return this.at.jam.hidden === false && this.at.door.hidden === true; }
  get atDoor() { return this.at.jam.hidden === true && this.at.door.hidden === false && this.at.join.disabled === false; }
  get over() { return this.at.jam.hidden === true && this.at.door.hidden === true && this.at.moved?.hidden !== false; }
  /** Standing aside for another tab of this browser: one button, and nothing else to press. */
  get aside() { return this.at.jam.hidden === true && this.at.door.hidden === true && this.at.moved?.hidden === false && this.said === MOVED; }
  /** What this browser keeps for the link, read. */
  get shelf() { return this.kept[SHELF] === undefined ? null : JSON.parse(this.kept[SHELF]); }
  /** What was said of one kind, on every line there has been. */
  all(word) { return this.sockets.flatMap(socket => socket.said).filter(said => said[word]).map(said => said[word]); }

  pass(ms) {
    const until = this.now + ms;
    for (let turns = 0; ; turns++) {
      assert.ok(turns < 100_000, "timer loop did not settle");
      const [id, timer] = [...this.timers].sort(([, a], [, b]) => a.at - b.at)[0] ?? [];
      if (!timer || timer.at > until) break;
      this.now = Math.max(this.now, timer.at);
      if (timer.again) timer.at = this.now + timer.again; else this.timers.delete(id);
      timer.act();
    }
    this.now = until;
  }
  /** Time goes by for everybody else: the phone sleeps, and no timer of the page's runs. */
  sleep(ms) { this.now += ms; }
  event(name, about = {}) { for (const act of this.heard[name] ?? []) act(about); }
  hide(hidden = true) { this.document.hidden = hidden; this.event("visibilitychange"); }
  /** Time passes until the page opens a line, within `ms`, or the test fails rather than waits. */
  nextLine(ms = 30_000, step = 50) {
    const [seen, until] = [this.sockets.length, this.now + ms];
    while (this.sockets.length === seen) {
      assert.ok(this.now < until, `no new line within ${ms} ms`);
      this.pass(step);
    }
    return this.line;
  }

  press(name = "Sam") {
    this.at.name.value = name;
    this.at.door.onsubmit({ preventDefault() {} });
  }
  opened(line = this.line) { line.readyState = 1; line.onopen(); }
  told(message, line = this.line) { line.onmessage({ data: JSON.stringify(message) }); }
  closed(line = this.line) { line.readyState = 3; line.onclose(); }

  welcomed(proof = "p1", name = "Sam", more = {}) {
    if (this.line.readyState === 0) this.opened();
    this.told({ welcome: { participant: 1, name, proof, run: "r", generation: 1, next: 1, next_search: 1, picks_max: 5, terms: 1, ...more } });
  }
  joined() {
    this.press();
    this.welcomed();
    this.told(view(1));
    this.pass(GAP);
    return this;
  }
  /** As a server that answers: each sign of life at once, and whatever `answer` gives. */
  answered(ms, answer = () => null) {
    const until = this.now + ms;
    while (this.now < until) {
      const line = this.line;
      while (line.answers < line.said.length) {
        assert.ok(line.answers < 100_000, "reply loop did not settle");
        const said = line.said[line.answers++];
        for (const back of [said.beat ? { beat: {} } : answer(said)].flat()) if (back) this.told(back, line);
      }
      this.pass(100);
    }
    return this;
  }

  type(text) { this.at.find.value = text; this.at.find.oninput(); }
  enter(text) { this.at.find.value = text; this.at.search.onsubmit({ preventDefault() {} }); }
  /** The rows of a list, each as its button's words, or null, and all its text. */
  rows(id) { return this.at[id].children.map(row => [row.named("button").find(it => !it.hidden)?.textContent ?? null, row.textContent]); }
  tap(id, row) { this.at[id].children[row].named("button")[0].onclick(); }
  found(titles, n = this.all("search").at(-1).n) {
    this.told({ matches: { n, found: titles.map(title => ({ handle: "h-" + title, title, artist: "Band" })) } });
  }
  searched(...titles) {
    this.enter("band");
    this.pass(GAP);
    this.found(titles);
    return this;
  }
}

const no = why => ({ no: { why, n: null } });
const view = (n, more = {}) => ({ view: { run: "r", generation: 1, n, state: "waiting", open: true, search: true, here: 1, people: [{ participant: 1, name: "Sam" }], now: null, revision: n + 10, queue: [], more: 0, later: [], steer: false, shuffle: false, repeat: "off", ...more } });
const pick = (title, by = 1, name = by === 1 ? "Sam" : "Ann") => ({ entry: "p-" + title, by, name, title, artist: "Band" });
const playing = (more = {}) => ({ song: "s", title: "Tune", artist: "Band", duration_ms: 200_000, position_ms: 10_000, ago_ms: 0, sounding: true, by: null, name: null, ...more });
const result = (n, outcome) => ({ result: { n, outcome } });

// ----- Coming in ---------------------------------------------------------------------------

test("a name joins, is sent only then, and everyone's name for it is shown", () => {
  const browser = new Browser();
  assert.ok(browser.atDoor);
  browser.at.name.value = "Sam";
  browser.at.name.oninput();
  browser.pass(60_000);
  assert.equal(browser.sockets.length, 0, "nothing is opened or said before Join");
  browser.press("Sam");
  assert.equal(browser.line.address, "wss://jams.example.org" + PATH + "/live");
  browser.welcomed("p1", "Sam (2)");
  assert.deepEqual(browser.line.said[0], { join: { name: "Sam", terms: 1 } });
  assert.ok(browser.inside);
  assert.equal(browser.said, "You're in as Sam (2).");
});

// No box to tick and no second screen: the one form has a name and a button.
test("joining is a name and one button", () => {
  const form = PAGE.match(/<form id="door"[\s\S]*?<\/form>/)[0];
  assert.equal(form.match(/<input/g).length, 1);
  assert.equal(form.match(/<button/g).length, 1);
  assert.match(form, /<button id="join" class="main">Join<\/button>/);
  assert.doesNotMatch(PAGE, /checkbox|agree/i);
  // The line of a Jam that is recorded is there to be shown, and is not.
  assert.match(form, /<p id="kept" class="soft" hidden>Names and picks are kept in a history\.<\/p>/);
});

test("a name that is too long is refused in words, and never cut", () => {
  for (const [name, fits] of [["a".repeat(24), true], ["a".repeat(25), false], ["🎵".repeat(24), true], ["🎵".repeat(25), false], ["e\u0301".repeat(13), false], ["  ", false], [" " + "a".repeat(24) + " ", true]]) {
    const browser = new Browser();
    browser.at.name.value = name;
    browser.at.name.oninput();
    const long = name.trim() && !fits;
    assert.equal(browser.at.rule.className === "wrong", Boolean(long), name);
    browser.press(name);
    assert.equal(browser.sockets.length, fits ? 1 : 0, name);
    if (!fits) assert.equal(browser.said, long ? "That name is too long. Use 24 characters or fewer." : "Type a name first.");
  }
});

test("one press of Join is one socket, and refused it can be pressed again", () => {
  const browser = new Browser();
  browser.press();
  browser.press();
  assert.equal(browser.sockets.length, 1);
  browser.opened();
  browser.told(no("name"));
  assert.equal(browser.said, "That name can't be used here. Pick another.");
  assert.equal(browser.at.name.value, "Sam", "what was typed is still there");
  browser.press("Ann");
  assert.equal(browser.sockets.length, 2);
  browser.opened();
  browser.closed();
  assert.equal(browser.said, "The connection was lost. Join again.");
  assert.ok(browser.atDoor);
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
  assert.ok(browser.atDoor);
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

test("a line that opens and says nothing is not waited for", () => {
  const browser = new Browser();
  browser.press();
  browser.pass(15_000);
  assert.equal(browser.said, "The connection was lost. Join again.");
  assert.ok(browser.atDoor);
  assert.equal(browser.line.closes, 1);
});

test("refused at the door: what can be tried again, and what can not", () => {
  for (const [why, words, over] of [
    ["full", /full/, false], ["busy", /Try again in a minute/, false], ["terms", /out of date/, false],
    ["unavailable", /^This link no longer works\. Ask the host for a new one\.$/, true],
  ]) {
    const browser = new Browser();
    browser.press();
    browser.opened();
    browser.told(no(why));
    browser.closed();
    browser.pass(60_000);
    assert.equal(browser.sockets.length, 1, why);
    assert.match(browser.said, words);
    assert.equal(over ? browser.over : browser.atDoor, true, why);
  }
});

// ----- The way back ------------------------------------------------------------------------

// Supply the same line, clock and storage scenarios with each host permission.
function bothModes(name, run) {
  for (const steer of [false, true]) {
    class Phone extends Browser {
      told(message, line) {
        super.told(message.view ? { view: { ...message.view, steer } } : message, line);
        if (message.view && this.inside) assert.equal(this.at.transport.hidden, !steer);
      }
    }
    test(name + (steer ? " (steering on)" : " (steering off)"), () => run(Phone));
  }
}

bothModes("a lost connection comes back as the same guest, and says at once that it has", Browser => {
  const browser = new Browser().joined();
  browser.told(view(2, { state: "playing", now: playing() }));
  browser.closed();
  assert.ok(browser.inside, "what was there stays there");
  assert.equal(browser.said, "Reconnecting…");
  assert.equal(browser.at.heard.textContent, "Was playing");
  assert.equal(browser.at.jam.className, "away");
  browser.pass(2_000);
  browser.welcomed("p2");
  browser.pass(GAP);
  assert.deepEqual(browser.line.said, [{ resume: { proof: "p1" } }, { beat: {} }]);
  assert.equal(browser.said, "Connected again.");
  assert.equal(browser.at.heard.textContent, "Now playing");
  browser.closed();
  browser.pass(2_000);
  browser.opened();
  assert.deepEqual(browser.line.said, [{ resume: { proof: "p2" } }]);
});

bothModes("busy on the way back is tried again with the same proof and the same waits", Browser => {
  const tries = refuse => {
    const browser = new Browser().joined();
    browser.closed();
    const at = [], until = browser.now + 13 * 3_600_000;
    for (let seen = 1; browser.inside && at.length < 10_000;) {
      // A way back that never comes fails here, not by running for ever.
      assert.ok(browser.now < until, `still inside after 13 hours, with ${at.length} tries`);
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
  // For as long as a Jam can last, a few times a minute at most, and then it is asked to join again.
  const last = busy.at.at(-1) - 1_000_000, slowest = Math.max(...busy.at.slice(1).map((at, i) => at - busy.at[i]));
  assert.ok(last >= 12 * 3_600_000 && last < 12 * 3_600_000 + 10 * 60_000, String(last));
  assert.ok(slowest <= 15 * 1.25 * 1_000 + 250 && busy.at.length > 2_000, String([slowest, busy.at.length]));
  // And never more often than it says: none within three quarters of a second of the last, no more
  // than six in any minute once the first waits are past, and so no more than one in 11.25 s.
  const gaps = busy.at.slice(1).map((at, i) => at - busy.at[i]);
  assert.ok(Math.min(...gaps) >= 750, String(Math.min(...gaps)));
  assert.ok(Math.min(...gaps.slice(4)) >= 15 * 0.75 * 1_000 - 250, String(Math.min(...gaps.slice(4))));
  assert.ok(busy.at.filter(at => at - busy.at[0] < 60_000).length <= 8, "at most eight in the first minute");
  for (const end of busy.at.filter(at => at - busy.at[0] >= 120_000)) {
    assert.ok(busy.at.filter(at => at > end - 60_000 && at <= end).length <= 6, String(end));
  }
  assert.ok(busy.at.length <= 12 * 3_600_000 / 11_250 + 10, String(busy.at.length));
  assert.equal(busy.browser.said, "The connection was lost. Join again.");
  busy.browser.press();
  busy.browser.opened();
  assert.ok(busy.browser.line.said[0].join);
});

bothModes("no two pages come back at the same moment", Browser => {
  const first = luck => {
    const browser = new Browser({ luck }).joined();
    browser.closed();
    const was = browser.now;
    browser.nextLine(2_000, 10);
    return browser.now - was;
  };
  const waits = [0, 0.5, 0.99].map(first);
  assert.ok(waits[0] < waits[1] && waits[1] < waits[2] && waits[0] >= 700, String(waits));
});

bothModes("a place that was given up offers to join, and a link that is nobody's does not", Browser => {
  const back = why => {
    const browser = new Browser().joined();
    browser.closed();
    browser.pass(2_000);
    browser.opened();
    browser.told(no(why));
    browser.closed();
    browser.pass(200_000);
    assert.equal(browser.sockets.length, 2, why);
    assert.equal(SHELF in browser.kept, why === "place_gone", why);
    return browser;
  };
  const gone = back("place_gone");
  assert.ok(gone.atDoor);
  assert.equal(gone.said, "Your place in this Jam was let go while you were away. Join again.");
  gone.press();
  gone.opened();
  assert.ok(gone.line.said[0].join, "as somebody new");
  const dead = back("unavailable");
  assert.ok(dead.over);
  assert.equal(dead.said, "The Jam has ended, or its link was replaced.");
});

bothModes("loaded again it is the same guest, with nothing asked", Browser => {
  const kept = {};
  const before = new Browser({ kept }).joined();
  // All that is kept: which link (in the name it is kept under), the proof, the name that was
  // typed, and when, so that none outlasts a Jam. Nothing of the Jam.
  assert.deepEqual(Object.keys(kept), [SHELF]);
  assert.deepEqual(before.shelf, { proof: "p1", name: "Sam", at: 1_000_000 });
  assert.deepEqual(before.session, {}, "it is the browser's, not the tab's");
  const browser = new Browser({ kept });
  assert.equal(browser.at.door.hidden, true);
  assert.equal(browser.said, "Reconnecting…");
  browser.pass(1_000);
  browser.welcomed("p2", "Sam");
  assert.deepEqual(browser.line.said[0], { resume: { proof: "p1" } });
  assert.ok(browser.inside);
  assert.equal(browser.shelf.proof, "p2");
  browser.told(view(2, { state: "playing", now: playing() }));
  // Another Jam's link is not answered with this one's proof, and takes nothing.
  const other = new Browser({ kept, path: "/jam/" + "1b".repeat(24) });
  other.pass(10_000);
  assert.ok(other.atDoor);
  assert.equal(other.sockets.length, 0);
  assert.deepEqual(Object.keys(kept), [SHELF]);
  // What cannot be read is as nothing, and a browser that keeps nothing still lets one join.
  for (const strange of ["{", "null", "7", '{"proof":5,"name":"Sam","at":1000000}', '{"proof":"p1","name":"Sam"}', '{"proof":"p1","name":7,"at":1000000}']) {
    const tab = new Browser({ kept: { [SHELF]: strange } });
    assert.ok(tab.atDoor && tab.sockets.length === 0, strange);
    assert.deepEqual(tab.kept, {}, `${strange}: and it is taken away`);
  }
  const refuses = new Browser({ refuses: true }).joined();
  refuses.closed();
  refuses.pass(2_000);
  refuses.opened();
  assert.deepEqual(refuses.line.said, [{ resume: { proof: "p1" } }]);
});

// A phone whose place was let go while it was away: back in with one press, as somebody new.
bothModes("one whose place is gone finds the last name in the field, loaded again or not", Browser => {
  const kept = {};
  const browser = new Browser({ kept });
  browser.press("  Sam ");
  assert.deepEqual(kept, {}, "nothing is kept before it is in");
  browser.welcomed("p1", "Sam (2)");
  const is = proof => assert.deepEqual({ ...JSON.parse(kept[SHELF]), at: 0 }, { proof, name: "Sam", at: 0 });
  is("p1");
  // The phone threw the page away, and it is looked at an hour later.
  const back = new Browser({ kept });
  back.pass(1_000);
  back.opened();
  back.told(no("place_gone"));
  assert.ok(back.atDoor);
  assert.equal(back.said, "Your place in this Jam was let go while you were away. Join again.");
  assert.equal(back.at.name.value, "Sam");
  is(null);
  // Thrown away once more at the door: the name is there still, and nothing is asked of the server.
  const door = new Browser({ kept });
  door.pass(60_000);
  assert.ok(door.atDoor && door.sockets.length === 0);
  assert.equal(door.at.name.value, "Sam");
  assert.equal(new Browser({ kept, path: "/jam/" + "1b".repeat(24) }).at.name.value, "", "by another link there is none");
  door.at.door.onsubmit({ preventDefault() {} });
  door.opened();
  assert.deepEqual(door.line.said, [{ join: { name: "Sam", terms: 1 } }]);
  door.welcomed("p9");
  is("p9");
  door.at.leave.onclick();
  assert.deepEqual(kept, {});
  assert.equal(door.at.name.value, "", "who leaves leaves no name");
  // What was kept in another shape is as nothing.
  assert.equal(new Browser({ kept: { [SHELF]: JSON.stringify({ proof: null, name: 7, at: 1_000_000 }) } }).at.name.value, "");
});

bothModes("out of sight it lets go of the line after a little, and in sight again it has its place back", Browser => {
  const browser = new Browser().joined();
  browser.hide();
  browser.answered(20_000);
  assert.equal(browser.line.closes, 0, "a glance elsewhere costs nothing");
  browser.hide(false);
  browser.answered(60_000);
  assert.equal(browser.sockets.length, 1);
  browser.hide();
  browser.answered(31_000);
  assert.equal(browser.sockets[0].closes, 1);
  browser.pass(60_000);
  assert.equal(browser.sockets.length, 1, "and asks for nothing while nobody looks");
  browser.hide(false);
  assert.equal(browser.said, "Reconnecting…");
  browser.pass(1_000);
  browser.welcomed("p2");
  assert.deepEqual(browser.line.said[0], { resume: { proof: "p1" } });
  assert.ok(browser.inside);
});

// A phone in a pocket is the most ordinary of guests: its place is held while the Jam lasts.
bothModes("a phone in a pocket for an hour comes back as the same guest, however many tries it takes", Browser => {
  const browser = new Browser().joined();
  browser.hide();
  browser.answered(31_000);
  browser.pass(3_600_000);
  browser.hide(false);
  // The network is slow to wake, and the first tries are lost.
  for (let lost = 0; lost < 6; lost++) {
    browser.nextLine(20_000, 250);
    browser.closed();
    assert.equal(browser.said, "Reconnecting…", String(lost));
    assert.ok(!browser.atDoor);
  }
  browser.nextLine(20_000, 250);
  browser.welcomed("p2");
  assert.deepEqual(browser.line.said[0], { resume: { proof: "p1" } });
  assert.ok(browser.inside);
});

bothModes("woken from sleep it asks whether its line is still there, and does not wait to be told", Browser => {
  // The line was cut while nothing of the page ran, and nobody said so.
  const browser = new Browser().joined();
  browser.told(view(2, { state: "playing", now: playing() }));
  browser.hide();
  browser.sleep(90_000);
  browser.hide(false);
  browser.pass(GAP);
  assert.deepEqual(browser.line.said.at(-1), { beat: {} });
  browser.pass(5_000);
  assert.equal(browser.said, "Reconnecting…");
  assert.equal(browser.at.heard.textContent, "Was playing");
  browser.pass(10_000);
  assert.ok(browser.sockets.length > 1);
  browser.opened();
  assert.deepEqual(browser.line.said[0], { resume: { proof: "p1" } });
  // The end was seen while it slept: it comes back as soon as it is looked at.
  const told = new Browser().joined();
  told.hide();
  told.closed();
  told.sleep(600_000);
  told.hide(false);
  told.pass(1_000);
  assert.equal(told.sockets.length, 2);
  assert.ok(told.inside, "its place is the server's to give up, not the clock's");
});

bothModes("with no network it says so at once, and comes back with it", Browser => {
  const browser = new Browser().joined();
  browser.event("offline");
  assert.equal(browser.said, "Reconnecting…");
  assert.equal(browser.at.jam.className, "away");
  browser.pass(8_000);
  browser.closed();
  const before = browser.sockets.length;
  browser.event("online");
  browser.pass(1_000);
  assert.equal(browser.sockets.length, before + 1);
});

bothModes("it asks every two seconds, and shows nothing as live for long that is not", Browser => {
  const browser = new Browser().joined();
  browser.told(view(2, { state: "playing", now: playing() }));
  browser.answered(60_000);
  assert.ok(browser.all("beat").length >= 25);
  assert.equal(browser.sockets.length, 1);
  assert.ok(Math.abs(browser.at.gone.value - 70_000) <= 1_000);
  // Nothing more is heard.
  browser.pass(10_000);
  assert.equal(browser.said, "Reconnecting…");
  assert.equal(browser.at.heard.textContent, "Was playing");
  const stood = browser.at.gone.value;
  browser.pass(1_500);
  assert.equal(browser.at.gone.value, stood, "and it is not drawn on");
  // It was only slow.
  browser.told({ beat: {} });
  assert.equal(browser.at.heard.textContent, "Now playing");
  assert.equal(browser.said, "");
  assert.equal(browser.sockets.length, 1);
  browser.pass(25_000);
  assert.ok(browser.sockets.length > 1, "or it was not");
});

bothModes("a line gone quiet is said to be within about four seconds, and one that is cut is tried again after one", Browser => {
  for (const phase of [0, 300, 700, 1_100, 1_900]) {
    const browser = new Browser().joined();
    browser.answered(10_000 + phase);
    const quiet = browser.now;
    while (browser.said !== "Reconnecting…" && browser.now - quiet <= 5_000) browser.pass(50);
    assert.ok(browser.now - quiet <= 4_600, `${phase}: ${browser.now - quiet}`);
    browser.nextLine(15_000);
    assert.ok(browser.now - quiet <= 14_000 && browser.now - quiet >= 9_000, `${phase}: ${browser.now - quiet}`);
  }
  // An answer that takes a second and a half is no loss.
  const slow = new Browser().joined();
  for (let n = 0; n < 40; n++) {
    const asked = slow.all("beat").length;
    for (const until = slow.now + 3_000; slow.all("beat").length === asked;) {
      assert.ok(slow.now < until, "a beat every two seconds");
      slow.pass(50);
    }
    slow.pass(1_500);
    assert.notEqual(slow.said, "Reconnecting…");
    slow.told({ beat: {} });
  }
  const cut = new Browser().joined();
  cut.closed();
  cut.pass(999);
  assert.equal(cut.sockets.length, 1);
  cut.pass(1);
  assert.equal(cut.sockets.length, 2);
});

// A glance at a hidden tab, or a network that comes and goes while it is hidden, never makes a
// hidden page a guest who is here.
bothModes("looked at and away again before its way back is taken, it asks for nothing until it is looked at", Browser => {
  const check = (drop) => {
    const browser = new Browser().joined();
    if (drop) {
      // The network drops in sight, and the phone goes in a pocket while the page waits to try again.
      browser.closed();
      browser.hide();
    } else {
      browser.hide();
      browser.answered(31_000);
      assert.equal(browser.sockets[0].closes, 1);
      // A look, and away again at once: the way back was due within the second.
      browser.hide(false);
      browser.hide();
    }
    const beats = browser.all("beat").length;
    browser.pass(10 * 60_000);
    assert.equal(browser.sockets.length, 1, `${drop}: no line opened while hidden`);
    assert.equal(browser.all("beat").length, beats, `${drop}: and nothing said`);
    assert.ok(!browser.atDoor, "its place is still its own");
    browser.hide(false);
    const line = browser.nextLine(2_000);
    browser.welcomed("p2");
    assert.deepEqual(line.said[0], { resume: { proof: "p1" } }, "one return, as the same guest");
    browser.answered(60_000);
    assert.equal(browser.sockets.length, 2);
    assert.equal(browser.all("resume").length, 1);
    assert.ok(browser.inside);
  };
  check(false);
  check(true);
});

bothModes("the network coming and going while it is hidden does not keep it here", Browser => {
  for (const events of [["online"], ["offline", "online"], ["online", "online", "online"]]) {
    const browser = new Browser().joined();
    browser.hide();
    browser.answered(10_000);
    for (const name of events) {
      browser.event(name);
      browser.answered(1_000);
    }
    // The server answers every beat: only being out of sight lets it go.
    browser.answered(19_500);
    assert.equal(browser.sockets[0].closes, 1, `${events}: let go half a minute after it was hidden`);
    browser.answered(10 * 60_000);
    assert.equal(browser.sockets.length, 1, `${events}: and nothing opened while hidden`);
    browser.hide(false);
    browser.nextLine(2_000);
    assert.deepEqual(browser.line.said, []);
    browser.welcomed("p2");
    assert.deepEqual(browser.line.said[0], { resume: { proof: "p1" } });
  }
});

// Hidden while its line opens: nothing is said on it. A welcome that comes while hidden is to
// a frame sent in sight: its proof is kept and the line let go at once, with no beat and no change
// said again; seen, it comes back once, as the same guest, with that proof.
bothModes("a line that opens while it is hidden says nothing, and a welcome heard hidden is let go at once", Browser => {
  // Unlocked, the line starts to open, and it is locked again before it has.
  const opening = new Browser().joined();
  opening.closed();
  const line = opening.nextLine(2_000);
  opening.hide();
  opening.opened(line);
  assert.deepEqual(line.said, [], "no resume from a hidden page");
  assert.equal(line.closes, 1);
  opening.pass(10 * 60_000);
  assert.equal(opening.sockets.length, 2, "and nothing opened while hidden");
  assert.ok(!opening.atDoor && !opening.aside, "its place is still its own");
  opening.hide(false);
  opening.nextLine(2_000);
  opening.welcomed("p2");
  assert.deepEqual(opening.all("resume"), [{ proof: "p1" }], "one return, as the same guest");
  assert.ok(opening.inside);
  assert.equal(opening.said, "Connected again.");

  // The resume went out in sight, and the answer comes after the phone was put away: with a song
  // being added that the welcome would have asked after.
  const browser = new Browser().joined().searched("One");
  browser.tap("found", 0);
  browser.pass(GAP);
  assert.equal(browser.all("add").length, 1);
  browser.closed();
  browser.nextLine(2_000);
  browser.opened();
  assert.deepEqual(browser.line.said, [{ resume: { proof: "p1" } }]);
  browser.hide();
  browser.welcomed("p2", "Sam", { next: 1 });
  assert.equal(browser.line.closes, 1, "let go at once, not after the half minute");
  assert.deepEqual(browser.line.said, [{ resume: { proof: "p1" } }], "no beat, no change said again");
  assert.equal(browser.shelf.proof, "p2", "its new proof is kept");
  browser.pass(10 * 60_000);
  assert.equal(browser.sockets.length, 2, "and nothing opened while hidden");
  browser.hide(false);
  browser.nextLine(2_000);
  browser.welcomed("p3", "Sam", { next: 1 });
  assert.deepEqual(browser.all("resume"), [{ proof: "p1" }, { proof: "p2" }], "back once, with the proof it was given");
  browser.pass(2 * GAP);
  assert.equal(browser.line.said.filter(said => said.add).length, 1, "and the song is asked for once more, now");
  assert.ok(browser.inside);
  assert.equal(browser.shelf.proof, "p3");
});

// The first Join on a slow line: the server gave its opening to another, and the phone was put
// away while it waited to try again. Nothing is opened until it is looked at.
bothModes("a first Join that never went out waits to be seen, and joins once when it is", Browser => {
  const slow = () => {
    const browser = new Browser();
    browser.press("Ann");
    browser.opened();
    browser.told({ over: { why: "too_slow" } });
    browser.closed();
    return browser;
  };
  // Put away while it waits to try again.
  const waits = slow();
  waits.hide();
  waits.pass(10 * 60_000);
  assert.equal(waits.sockets.length, 1, "no line opened while hidden");
  assert.equal(waits.said, "Joining…");
  waits.hide(false);
  assert.equal(waits.sockets.length, 2, "at once when it is seen");
  waits.opened();
  assert.deepEqual(waits.line.said, [{ join: { name: "Ann", terms: 1 } }]);
  waits.welcomed("p1", "Ann");
  assert.ok(waits.inside);
  // Seen again before its wait is over: it waits for the rest of it, as before.
  const glance = slow();
  glance.hide();
  glance.pass(500);
  glance.hide(false);
  assert.equal(glance.sockets.length, 1);
  glance.pass(1_500);
  assert.equal(glance.sockets.length, 2);
  // Its line was opening when it was put away: the Join is not sent from the pocket.
  const opening = slow();
  opening.pass(2_000);
  opening.hide();
  opening.opened();
  assert.deepEqual(opening.line.said, []);
  assert.equal(opening.line.closes, 1);
  opening.pass(10 * 60_000);
  assert.equal(opening.sockets.length, 2);
  opening.hide(false);
  opening.opened();
  assert.deepEqual(opening.line.said, [{ join: { name: "Ann", terms: 1 } }]);
  assert.equal(opening.all("join").length, 2, "one Join a try, and none from the pocket");
  // The Join went out in sight, and its welcome comes hidden: kept, let go, and back once as Ann.
  const answered = new Browser();
  answered.press("Ann");
  answered.opened();
  answered.hide();
  answered.welcomed("p1", "Ann");
  assert.equal(answered.line.closes, 1);
  assert.deepEqual(answered.line.said, [{ join: { name: "Ann", terms: 1 } }], "no beat");
  assert.equal(answered.shelf.proof, "p1");
  answered.pass(10 * 60_000);
  assert.equal(answered.sockets.length, 1);
  answered.hide(false);
  answered.nextLine(2_000);
  answered.welcomed("p2", "Ann");
  assert.deepEqual(answered.line.said[0], { resume: { proof: "p1" } }, "the same guest, not a second one");
  assert.equal(answered.all("join").length, 1);
  assert.equal(answered.said, "You're in as Ann.");
  // Another tab of this browser joined while it was put away: it stands aside, and opens nothing.
  const kept = {};
  const aside = new Browser({ kept });
  aside.press("Ann");
  aside.opened();
  aside.told({ over: { why: "too_slow" } });
  aside.closed();
  aside.hide();
  new Browser({ kept }).joined();
  aside.pass(60_000);
  aside.hide(false);
  assert.equal(aside.sockets.length, 1);
  assert.ok(aside.aside);
});

// ----- One browser, many tabs ----------------------------------------------------------------

// On a phone the way back is to tap the link in the message again, and that opens a new tab.
bothModes("the link opened again in another tab is the same guest, and the tab it was in stands aside", Browser => {
  const kept = {};
  const first = new Browser({ kept }).joined();
  first.told(view(2, { queue: [pick("Quill")] }));
  const second = new Browser({ kept });
  assert.equal(second.at.door.hidden, true, "no name is asked");
  second.nextLine(2_000);
  second.welcomed("p2");
  assert.deepEqual(second.line.said[0], { resume: { proof: "p1" } });
  second.told(view(3, { queue: [pick("Quill")] }));
  assert.ok(second.inside);
  assert.deepEqual(second.rows("picks").map(([button]) => button), ["Take back"], "its songs are its own");
  assert.equal(second.shelf.proof, "p2");
  // The server lets the first line go.
  first.told({ over: { why: "replaced" } });
  assert.ok(first.aside);
  assert.match(PAGE, /<div id="moved" hidden>\n<button id="take" type="button" class="main">Use this tab<\/button>\n<\/div>/);
  assert.equal(first.active, first.at.take, "the one thing to press has the keyboard");
  // Nothing brings it back by itself: not the clock, nor being looked at, nor the network.
  first.closed(first.sockets[0]);
  for (const name of ["online", "offline", "online"]) first.event(name);
  first.hide();
  first.hide(false);
  first.event("pageshow", { persisted: true });
  first.pass(3_600_000);
  assert.equal(first.sockets.length, 1);
  assert.ok(first.aside);
  assert.equal(first.shelf.proof, "p2", "and what is kept is the other tab's still");
  // A tap takes the place, with what the other tab was last given.
  first.at.take.onclick();
  assert.equal(first.sockets.length, 2, "at the tap");
  first.welcomed("p3");
  assert.deepEqual(first.line.said[0], { resume: { proof: "p2" } });
  assert.ok(first.inside);
  assert.equal(first.shelf.proof, "p3");
  second.told({ over: { why: "replaced" } });
  assert.ok(second.aside);
  second.pass(3_600_000);
  assert.equal(second.sockets.length, 1, "and the place is not passed back");
  assert.equal(first.sockets.length, 2);
});

// Loading a tab again, or coming back to one the browser had thrown away, is choosing that tab
// (lead, 16 Dec): it takes the place with what is kept, without the tap, as a new tab would.
bothModes("a tab that stood aside and is loaded again takes the place without the tap", Browser => {
  const kept = {};
  const first = new Browser({ kept }).joined();
  const second = new Browser({ kept });
  second.nextLine(2_000);
  second.welcomed("p2");
  first.told({ over: { why: "replaced" } });
  assert.ok(first.aside);
  // The first tab is loaded again: a new document, with the browser's storage and nothing else.
  const reloaded = new Browser({ kept });
  assert.ok(!reloaded.aside && !reloaded.atDoor);
  reloaded.nextLine(2_000);
  reloaded.welcomed("p3");
  assert.deepEqual(reloaded.line.said[0], { resume: { proof: "p2" } }, "the same guest, with the newest proof");
  assert.ok(reloaded.inside);
  second.told({ over: { why: "replaced" } });
  assert.ok(second.aside);
});

bothModes("a tab whose line was down while another took the place does not take it back", Browser => {
  // It finds out before it tries again.
  const kept = {};
  const first = new Browser({ kept }).joined();
  first.closed();
  const second = new Browser({ kept });
  second.nextLine(2_000);
  second.welcomed("p2");
  first.pass(3_600_000);
  assert.equal(first.sockets.length, 1);
  assert.ok(first.aside);
  // Or it tried first, and the server no longer knew what it had.
  const shelf = {};
  const slow = new Browser({ kept: shelf }).joined();
  slow.closed();
  slow.nextLine(2_000);
  const quick = new Browser({ kept: shelf });
  quick.nextLine(2_000);
  quick.welcomed("p2");
  slow.opened();
  slow.told(no("place_gone"));
  assert.ok(slow.aside);
  assert.equal(slow.shelf.proof, "p2", "it takes nothing of the other tab's away");
  slow.pass(3_600_000);
  assert.equal(slow.sockets.length, 2);
});

bothModes("Join pressed in a tab opened before another joined is the same guest", Browser => {
  const kept = {};
  const early = new Browser({ kept });
  assert.ok(early.atDoor);
  new Browser({ kept }).joined();
  early.press("Sam");
  early.opened();
  assert.deepEqual(early.line.said, [{ resume: { proof: "p1" } }]);
});

bothModes("what this browser keeps goes when the Jam is over for it, and is never older than a Jam", Browser => {
  for (const why of ["ended", "link_replaced", "removed", "left"]) {
    const kept = {};
    const browser = new Browser({ kept }).joined();
    browser.told({ over: { why } });
    assert.deepEqual(kept, {}, why);
  }
  for (const why of ["unavailable"]) {
    const kept = {};
    const browser = new Browser({ kept }).joined();
    browser.closed();
    browser.nextLine(2_000);
    browser.opened();
    browser.told(no(why));
    assert.deepEqual(kept, {}, why);
  }
  // A removed guest's other tab, tapped, finds nothing kept, and is told what the server says.
  const kept = {};
  const first = new Browser({ kept }).joined();
  const second = new Browser({ kept });
  second.nextLine(2_000);
  second.welcomed("p2");
  first.told({ over: { why: "replaced" } });
  second.told({ over: { why: "removed" } });
  assert.deepEqual(kept, {});
  first.at.take.onclick();
  assert.equal(first.sockets.length, 2, "at the tap");
  first.opened();
  first.told(no("place_gone"));
  assert.ok(first.atDoor);
  assert.equal(first.shelf.proof, null);
  // On load: older than the longest Jam is gone, whatever link it was for; what is younger stays.
  const other = "jam /jam/" + "1b".repeat(24), third = "jam /jam/" + "2c".repeat(24);
  const old = { [SHELF]: JSON.stringify({ proof: "p1", name: "Sam", at: 1_000_000 - HELD - 1 }),
    [other]: JSON.stringify({ proof: "q1", name: "Ann", at: 1_000_000 - HELD - 1 }),
    [third]: JSON.stringify({ proof: "r1", name: "Bo", at: 1_000_000 - HELD + 60_000 }), "nexus-admin-guide": "hidden" };
  const late = new Browser({ kept: old });
  late.pass(10_000);
  assert.ok(late.atDoor && late.sockets.length === 0);
  assert.equal(late.at.name.value, "");
  assert.deepEqual(Object.keys(old).sort(), [third, "nexus-admin-guide"].sort(), "and nothing of anybody else's is touched");
  const young = new Browser({ kept: { [SHELF]: JSON.stringify({ proof: "p1", name: "Sam", at: 1_000_000 - HELD + 60_000 }) } });
  young.nextLine(2_000);
  young.opened();
  assert.deepEqual(young.line.said, [{ resume: { proof: "p1" } }]);
});

bothModes("a browser that keeps nothing for all its tabs keeps the way back in the tab, and says so before Join", Browser => {
  const GUIDE = "Already joined? Go back to the tab you joined in to keep your name and songs.";
  assert.equal(new Browser().at.tab.hidden, true, "a browser that keeps it needs no warning");
  for (const refuses of ["local", true]) {
    const session = {};
    const browser = new Browser({ session, refuses });
    assert.equal(browser.at.tab.hidden, false, String(refuses));
    assert.ok(PAGE.includes(`<p id="tab" class="soft" hidden>${GUIDE}</p>`));
    browser.joined();
    assert.deepEqual(Object.keys(session), refuses === "local" ? [SHELF] : []);
    // Loaded again in the same tab it is the same guest, if the tab could keep it.
    const again = new Browser({ session, refuses });
    assert.equal(again.atDoor, refuses === true, String(refuses));
    // A new tab is somebody new.
    assert.ok(new Browser({ refuses }).atDoor);
    // Let go for another line, it says so as before, at the door.
    browser.told({ over: { why: "replaced" } });
    assert.ok(browser.atDoor);
    assert.equal(browser.said, "You're in this Jam in another tab.");
  }
});

// ----- The end -----------------------------------------------------------------------------

test("the end is the end", () => {
  for (const [why, words, over] of [
    ["ended", "The Jam has ended.", true], ["link_replaced", "This link no longer works.", true],
    ["removed", "The host removed you from the Jam.", false], ["left", "You left the Jam.", false],
  ]) {
    const browser = new Browser().joined();
    browser.told({ over: { why } });
    browser.closed();
    browser.hide();
    browser.hide(false);
    browser.pass(200_000);
    assert.equal(browser.sockets.length, 1, why);
    assert.equal(browser.said, words);
    assert.equal(over ? browser.over : browser.atDoor, true, why);
    assert.deepEqual(browser.kept, {}, "nothing is kept of it");
    assert.equal(browser.at.picks.children.length + browser.at.people.children.length, 0);
    if (over) continue;
    // By the same link, as somebody new.
    browser.press();
    browser.opened();
    assert.ok(browser.line.said[0].join, why);
  }
  // Any other is a connection lost.
  const browser = new Browser().joined();
  browser.told({ over: { why: "silent" } });
  browser.closed();
  browser.pass(2_000);
  assert.equal(browser.sockets.length, 2);
});

bothModes("Leave works whatever the connection is doing", Browser => {
  const open = new Browser().joined();
  open.at.leave.onclick();
  open.pass(GAP);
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
    assert.ok(browser.atDoor);
    if (opening) browser.closed(browser.sockets.at(-1));
    browser.pass(200_000);
    assert.equal(browser.sockets.length, before, "and does not come back by itself");
  }
});

bothModes("Leave is leaving, on a line that is dead and nobody has said so, and whatever is loaded again", Browser => {
  // Nothing has been heard for a while, and to the browser the line is open still.
  for (const quiet of [0, 1_000, 5_000, 9_000]) {
    const kept = {};
    const browser = new Browser({ kept }).joined();
    browser.pass(quiet);
    assert.equal(browser.sockets.length, 1);
    browser.at.leave.onclick();
    assert.deepEqual(kept, {}, "at the press");
    assert.match(browser.said, /You left/);
    assert.ok(browser.atDoor);
    // Loaded again at once it is at the door.
    const again = new Browser({ kept });
    again.pass(10_000);
    assert.ok(again.atDoor && again.sockets.length === 0);
    // Nothing brings it back: not the clock, nor the network, nor being looked at, nor the old line.
    browser.told({ beat: {} }, browser.sockets[0]);
    browser.told({ over: { why: "silent" } }, browser.sockets[0]);
    browser.event("online");
    browser.hide();
    browser.hide(false);
    browser.pass(200_000);
    assert.equal(browser.sockets.length, 1, String(quiet));
    assert.ok(browser.atDoor);
    // Its goodbye went, if the line took it, and the line is let go.
    assert.deepEqual(browser.sockets[0].said.at(-1), { leave: {} });
    assert.equal(browser.sockets[0].closes, 1);
    browser.press("Ann");
    browser.opened();
    assert.deepEqual(browser.line.said, [{ join: { name: "Ann", terms: 1 } }]);
  }
});

// ----- Finding -----------------------------------------------------------------------------

test("a search goes after a pause in the typing, or at once when it is asked for", () => {
  const browser = new Browser().joined();
  for (const text of ["c", "co", "cop"]) {
    browser.type(text);
    browser.pass(200);
  }
  assert.equal(browser.all("search").length, 0);
  browser.pass(600);
  assert.deepEqual(browser.all("search"), [{ n: FIRST, text: "cop" }]);
  browser.found(["Copper One", "Copper Two"]);
  assert.deepEqual(browser.rows("found"), [["Add", "Copper OneBandAdd"], ["Add", "Copper TwoBandAdd"]]);
  browser.enter("glass");
  browser.pass(GAP);
  assert.deepEqual(browser.all("search")[1], { n: FIRST + 1, text: "glass" });
  // Pressed again while it waits it is not sent twice, and the field was never locked.
  browser.enter("glass");
  browser.pass(GAP);
  assert.equal(browser.all("search").length, 2);
  assert.equal(browser.at.find.disabled, false);
  // An answer to one before it is nobody's.
  browser.found(["Copper Three"], FIRST);
  assert.match(browser.at.found.textContent, /Copper One/);
  browser.found([], FIRST + 1);
  assert.equal(browser.at.note.textContent, "No song like that here.");
  // The field emptied, the results go.
  browser.type("");
  assert.equal(browser.at.found.children.length, 0);
  assert.equal(browser.at.note.textContent, "");
  // More than a search may be is said, and not sent.
  browser.enter("é".repeat(97));
  browser.pass(5_000);
  assert.equal(browser.at.note.textContent, "Search for at most 64 characters.");
  assert.equal(browser.all("search").length, 2);
});

test("a search turned away is made again by itself, with longer waits, and then is the person's", () => {
  for (const why of ["search_slow", "busy", null]) {
    const browser = new Browser().joined();
    browser.enter("copper");
    const at = [];
    browser.answered(90_000, said => {
      if (!said.search) return null;
      at.push(browser.now);
      return why && { no: { why, n: said.search.n } };
    });
    assert.equal(at.length, 6, why);
    const waits = at.slice(1).map((time, n) => time - at[n]);
    const unheard = why ? 0 : 5_000;
    [2_000, 4_000, 8_000, 8_000, 8_000].forEach((wait, n) => assert.ok(Math.abs(waits[n] - wait - unheard) <= 1_500, `${why}: ${waits}`));
    assert.equal(browser.at.note.textContent, "The host's player is too busy to search just now.");
    assert.equal(browser.at.again.hidden, false);
    // The button gives it its tries again, and an answer ends it.
    browser.at.again.onclick();
    browser.pass(GAP);
    assert.equal(browser.all("search").length, 7);
    browser.found(["Copper One"]);
    assert.equal(browser.at.again.hidden, true);
    assert.equal(browser.at.note.textContent, "");
    browser.answered(60_000);
    assert.equal(browser.all("search").length, 7);
  }
});

bothModes("while the line is away a search uses up none of its tries, and nobody is called busy", Browser => {
  // Quiet for a while, and then it was only slow.
  const browser = new Browser().joined();
  browser.enter("copper");
  browser.pass(GAP);
  for (let n = 0; n < 8; n++) {
    browser.pass(9_000);
    assert.equal(browser.said, "Reconnecting…");
    assert.doesNotMatch(browser.at.note.textContent, /too busy/);
    browser.told({ beat: {} });
  }
  assert.ok(browser.all("search").length <= 2, String(browser.all("search").length));
  assert.equal(browser.at.again.hidden, true);
  // One typed meanwhile goes when the line is back, by itself.
  const typed = new Browser().joined();
  typed.pass(5_000);
  assert.equal(typed.said, "Reconnecting…");
  typed.enter("glass");
  typed.pass(1_000);
  assert.equal(typed.all("search").length, 0);
  typed.told({ beat: {} });
  typed.pass(GAP);
  assert.deepEqual(typed.all("search").map(search => search.text), ["glass"]);
});

test("a newer search takes the place of one that waits", () => {
  const browser = new Browser().joined();
  browser.enter("copper");
  browser.pass(GAP);
  browser.told({ no: { why: "search_slow", n: FIRST } });
  browser.type("glass");
  browser.answered(20_000, said => said.search && { matches: { n: said.search.n, found: [] } });
  assert.deepEqual(browser.all("search").map(search => search.text), ["copper", "glass"]);
});

test("never more searches than the server takes in a minute, nor frames in a second", () => {
  const browser = new Browser().joined();
  let word = 0;
  const times = [];
  for (let n = 0; n < 60; n++) {
    browser.enter("song " + word++);
    browser.answered(1_000, said => {
      if (!said.search) return null;
      times.push(browser.now);
      return { matches: { n: said.search.n, found: [] } };
    });
  }
  assert.equal(times.length, 12, "and then it waits");
  assert.match(browser.at.note.textContent, /a lot of searches/);
  browser.answered(15_000, said => said.search && { matches: { n: said.search.n, found: [] } });
  const asked = browser.all("search");
  assert.equal(asked.at(-1).text, "song 59", "the newest goes, when one may");
  for (const line of browser.sockets) {
    line.times.forEach((time, n) => assert.ok(n < 4 || time - line.times[n - 4] >= 1_000, "five in a second"));
  }
  const quick = new Browser().joined();
  for (let n = 0; n < 8; n++) {
    quick.enter("song " + n);
    quick.pass(50);
  }
  quick.answered(3_500);
  assert.equal(quick.all("search").length, 8);
  const { times: sent } = quick.line;
  sent.forEach((time, n) => assert.ok(n < 4 || time - sent[n - 4] >= 1_000, String(sent)));
  // One refused before the host heard of it uses nothing up.
  const busy = new Browser().joined();
  for (let n = 0; n < 14; n++) {
    busy.enter("song " + n);
    busy.pass(2 * GAP);
    busy.told({ no: { why: "busy", n: busy.all("search").at(-1).n } });
  }
  assert.equal(busy.all("search").length, 14);
});

bothModes("a search that the connection was lost with is made again on the next one", Browser => {
  const browser = new Browser().joined();
  browser.enter("copper");
  browser.pass(GAP);
  browser.closed();
  browser.pass(2_000);
  browser.welcomed("p2", "Sam", { next_search: FIRST + 1 });
  browser.pass(2 * GAP);
  assert.deepEqual(browser.line.said.at(-1), { search: { n: FIRST + 1, text: "copper" } });
  browser.found(["Copper One"]);
  browser.closed();
  browser.pass(2_000);
  browser.welcomed("p3", "Sam", { next_search: FIRST + 2 });
  browser.pass(2_000);
  assert.equal(browser.line.said.filter(said => said.search).length, 0, "one that was answered is not");
  assert.equal(browser.rows("found").length, 1);
});

// ----- Changes -----------------------------------------------------------------------------

test("a song is added when the host's player says so, and not before", () => {
  const browser = new Browser().joined().searched("One", "Two");
  browser.tap("found", 0);
  browser.tap("found", 0);
  browser.pass(GAP);
  assert.deepEqual(browser.all("add"), [{ n: 1, run: "r", generation: 1, handle: "h-One", next: false }]);
  browser.told({ pending: { n: 1 } });
  browser.told(view(2, { queue: [pick("One")] }));
  assert.equal(browser.rows("found")[0][0], "Adding…");
  assert.doesNotMatch(browser.said, /Added/);
  browser.told(result(1, "added"));
  assert.equal(browser.rows("found")[0][0], "Added");
  assert.equal(browser.said, "Added: One");
  // Two pressed one after the other go one after the other.
  browser.searched("Three", "Four");
  browser.tap("found", 0);
  browser.tap("found", 1);
  browser.pass(3 * GAP);
  assert.equal(browser.all("add").length, 2);
  browser.told(result(2, "added"));
  browser.pass(3 * GAP);
  assert.deepEqual(browser.all("add")[2], { n: 3, run: "r", generation: 1, handle: "h-Four", next: false });
});

test("a song taken back, or played, can be added again", () => {
  const browser = new Browser().joined().searched("One", "Two");
  for (const [n, title] of [[1, "One"], [2, "Two"]]) {
    browser.tap("found", n - 1);
    browser.pass(GAP);
    browser.told(view(n + 1, { queue: ["One", "Two"].slice(0, n).map(title => pick(title)) }));
    browser.told(result(n, "added"));
    assert.equal(browser.rows("found")[n - 1][0], "Added", title);
  }
  browser.told(view(4, { queue: [pick("Two")] }));
  assert.deepEqual(browser.rows("found").map(([act]) => act), ["Add", "Added"]);
});

test("a change nobody was asked to make is asked for again, and one that may have been made is not", () => {
  // The host put on an album in that moment, or was busy: nothing was done.
  for (const outcome of ["changed", "busy", "too_fast"]) {
    const browser = new Browser().joined().searched("One");
    browser.tap("found", 0);
    browser.pass(GAP);
    browser.told(result(1, outcome));
    assert.equal(browser.rows("found")[0][0], "Adding…", outcome);
    browser.answered(outcome === "too_fast" ? 6_500 : 2_500);
    assert.equal(browser.all("add").at(-1).n, 2, outcome);
    browser.told(result(2, "added"));
    assert.equal(browser.rows("found")[0][0], "Added");
    // And a few times at most.
    const never = new Browser().joined().searched("One");
    never.tap("found", 0);
    never.answered(90_000, said => said.add && result(said.add.n, outcome));
    assert.equal(never.all("add").length, 6, outcome);
    assert.equal(never.rows("found")[0][0], "Add", "it can be pressed again");
  }
  const browser = new Browser().joined().searched("One");
  browser.tap("found", 0);
  browser.pass(GAP);
  browser.told(result(1, "unknown"));
  assert.match(browser.said, /didn't say whether/);
  browser.answered(60_000);
  assert.equal(browser.all("add").length, 1);
  assert.deepEqual(browser.all("read"), [{ n: null }], "and the list is read again");
  // What it turned out to be comes later, once.
  browser.told(result(1, "added"));
  assert.equal(browser.said, "Added: One");
  assert.equal(browser.rows("found")[0][0], "Added");
});

test("a song that is not there any more is said to be, and the list is read again", () => {
  const browser = new Browser().joined().searched("One");
  browser.tap("found", 0);
  browser.pass(GAP);
  browser.told(result(1, "unavailable"));
  browser.pass(2 * GAP);
  assert.match(browser.said, /can't be played just now, so it wasn't added/);
  assert.deepEqual(browser.all("read"), [{ n: null }]);
  assert.equal(browser.rows("found")[0][0], "Add");
});

test("results too old to add from are fetched again", () => {
  const browser = new Browser().joined().searched("One");
  browser.tap("found", 0);
  browser.pass(GAP);
  browser.told(result(1, "search_again"));
  browser.pass(2 * GAP);
  assert.deepEqual(browser.all("search").map(search => search.text), ["band", "band"]);
  assert.match(browser.said, /tap the song once more/);
});

test("a song already waiting is not said to be in the list, which may not show it", () => {
  // The song may be past the first stretch of the queue.
  const browser = new Browser().joined().searched("One");
  browser.tap("found", 0);
  browser.pass(GAP);
  browser.told(result(1, "already_waiting"));
  assert.doesNotMatch(browser.said, /in the list/);
  assert.match(browser.said, /already waiting to play/);
});

test("every answer to a change has its words", () => {
  for (const outcome of ["already_waiting", "playing", "full", "five_waiting", "gone", "not_yours", "host_away", "unavailable", "search_again", "unknown"]) {
    const browser = new Browser().joined().searched("One");
    browser.tap("found", 0);
    browser.pass(GAP);
    browser.told(result(1, outcome));
    assert.ok(browser.said.length > 20, outcome);
    assert.doesNotMatch(browser.said, /_|Added:/);
    browser.tap("found", 0);
    browser.pass(4 * GAP);
    assert.equal(browser.all("add").length, 2, `${outcome}: and the next can go`);
  }
});

bothModes("a change lost with the connection is neither made twice nor forgotten", Browser => {
  // The server never had it: the number it waits for next is still that one.
  const unheard = new Browser().joined().searched("One");
  unheard.tap("found", 0);
  unheard.pass(GAP);
  unheard.closed();
  unheard.pass(2_000);
  unheard.welcomed("p2", "Sam", { next: 1 });
  unheard.pass(3 * GAP);
  assert.deepEqual(unheard.line.said.at(-1), { add: { n: 1, run: "r", generation: 1, handle: "h-One", next: false } });
  // It had it: it is asked what became of it.
  const heard = new Browser().joined().searched("One");
  heard.tap("found", 0);
  heard.pass(GAP);
  heard.closed();
  heard.pass(2_000);
  heard.welcomed("p2", "Sam", { next: 2 });
  heard.pass(3 * GAP);
  assert.deepEqual(heard.line.said.at(-1), { read: { n: 1 } });
  assert.equal(heard.line.said.filter(said => said.add).length, 0);
  heard.told(result(1, "added"));
  assert.equal(heard.rows("found")[0][0], "Added");
  // And if that is no longer known, it says so and goes on.
  const old = new Browser().joined().searched("One");
  old.tap("found", 0);
  old.pass(GAP);
  old.closed();
  old.pass(2_000);
  old.welcomed("p2", "Sam", { next: 2 });
  old.pass(3 * GAP);
  old.told({ no: { why: "read_again", n: 1 } });
  assert.match(old.said, /didn't say whether/);
});

bothModes("asked too soon what became of a change, it asks again, and the next change goes", Browser => {
  const browser = new Browser().joined().searched("One", "Two");
  browser.tap("found", 0);
  browser.pass(GAP);
  browser.closed();
  browser.pass(2_000);
  browser.welcomed("p2", "Sam", { next: 2 });
  browser.pass(3 * GAP);
  assert.deepEqual(browser.line.said.at(-1), { read: { n: 1 } });
  browser.told({ no: { why: "too_fast", n: 1 } });
  browser.pass(3_000);
  assert.deepEqual(browser.all("read"), [{ n: 1 }, { n: 1 }]);
  browser.told(result(1, "added"));
  assert.equal(browser.rows("found")[0][0], "Added");
  browser.tap("found", 1);
  browser.pass(GAP);
  assert.equal(browser.all("add").at(-1).n, 2);
  // Never told, it says in the end that it does not know, and goes on.
  const never = new Browser().joined().searched("One", "Two");
  never.tap("found", 0);
  never.pass(GAP);
  never.closed();
  never.pass(2_000);
  never.welcomed("p2", "Sam", { next: 2 });
  never.answered(90_000, said => said.read && { no: { why: "too_fast", n: said.read.n } });
  assert.ok(never.all("read").length <= 14, String(never.all("read").length));
  never.tap("found", 1);
  never.pass(GAP);
  assert.equal(never.all("add").at(-1).handle, "h-Two");
});

bothModes("numbers that are not the server's are put right by coming back once", Browser => {
  const browser = new Browser().joined().searched("One");
  browser.tap("found", 0);
  browser.pass(GAP);
  // It has lost count: what it waits for next is before the number this one had.
  browser.told(result(1, "busy"));
  browser.pass(2_500);
  assert.equal(browser.all("add").at(-1).n, 2);
  browser.told({ no: { why: "out_of_order", n: 2 } });
  browser.pass(2_000);
  browser.welcomed("p2", "Sam", { next: 1 });
  browser.answered(30_000, said => said.add ? result(said.add.n, "added") : said.read && { no: { why: "out_of_order", n: said.read.n } });
  assert.equal(browser.sockets.length, 2);
  assert.deepEqual(browser.all("add").map(add => add.n), [1, 2, 1]);
  assert.equal(browser.rows("found")[0][0], "Added");
});

test("what is said of a search is not taken for a change, nor of a change for a search", () => {
  // The second of each is on its way: numbered alike they would have the same number.
  const both = () => {
    const browser = new Browser().joined().searched("One", "Two");
    browser.tap("found", 0);
    browser.pass(GAP);
    browser.told(result(1, "added"));
    browser.tap("found", 1);
    browser.enter("glass");
    browser.pass(3 * GAP);
    return [browser, browser.all("add").at(-1).n, browser.all("search").at(-1).n];
  };
  for (const why of ["read_again", "too_fast", "busy", "search_slow", "text", "search_unavailable"]) {
    const [browser, change, search] = both();
    browser.told({ no: { why, n: search } });
    assert.equal(browser.rows("found")[1][0], "Adding…", why);
    browser.told(result(change, "added"));
    assert.equal(browser.rows("found")[1][0], "Added", why);
  }
  const [browser, change] = both();
  const before = browser.at.note.textContent;
  browser.told({ no: { why: "too_fast", n: change } });
  assert.equal(browser.at.note.textContent, before, "the search goes on as it was");
  browser.found(["Glass"]);
  assert.match(browser.at.found.textContent, /Glass/);
});

// Whatever it is told, and whenever: no faster than its own waits, and nothing left standing.
test("no answer makes it ask faster than it says it does", () => {
  const WHY = readFileSync(new URL("../../core/src/nexus/jam/guest.rs", import.meta.url), "utf8").match(/\n {4}Why \{([\s\S]*?)\n {4}\}/)[1];
  const words = [...WHY.matchAll(/=> "(\w+)"/g)].map(([, why]) => why);
  assert.ok(words.length >= 12 && words.includes("place_gone") && words.includes("out_of_order"), String(words));
  const word = said => Object.keys(said)[0];
  for (const why of words) {
    for (const stage of ["join", "resume", "in", "search", "change", "both"]) {
      const browser = new Browser();
      if (stage === "join") browser.press();
      else {
        browser.joined().searched("One", "Two");
        if (stage === "resume") browser.closed();
        if (stage === "search" || stage === "both") browser.enter("glass");
        if (stage === "change" || stage === "both") { browser.tap("found", 0); browser.tap("found", 1); }
      }
      const before = browser.sockets.length, began = browser.now, seen = new Set(browser.sockets.flatMap(line => line.said));
      const asked = [];
      // Every line opens; every frame that is not a sign of life is answered with that word.
      for (const until = began + 60_000; browser.now < until;) {
        const line = browser.line;
        if (line.readyState === 0) browser.opened(line);
        while (line.answers < line.said.length && line === browser.line) {
          assert.ok(line.answers < 100_000, "refusal loop did not settle");
          const said = line.said[line.answers++];
          if (seen.has(said)) continue;
          asked.push([browser.now, word(said)]);
          if (said.beat) browser.told({ beat: {} }, line);
          else if (said.resume && stage !== "resume") browser.welcomed("p" + browser.sockets.length, "Sam", { next: 3, next_search: FIRST + 3 });
          else browser.told({ no: { why, n: Object.values(said)[0].n ?? null } }, line);
        }
        if (stage === "in" && browser.now - began < 100) browser.told({ no: { why, n: null } }, line);
        if (line.readyState === 2) browser.closed(line);
        browser.pass(100);
      }
      const at = `${why} at ${stage}: ${JSON.stringify(asked.map(([time, what]) => [time - began, what]))}`;
      // One, two, four, eight and then fifteen seconds apart.
      assert.ok(browser.sockets.length - before <= 7, at);
      const times = what => asked.filter(([, said]) => said === what).length;
      assert.ok(times("search") <= 12 && times("read") <= 12 && times("add") <= 12 && times("beat") <= 40, at);
      for (const line of browser.sockets) line.times.forEach((time, n) => assert.ok(n < 4 || time - line.times[n - 4] >= 1_000, at));
    }
  }
  // And a server that lets it in and then cuts it off, each time.
  const browser = new Browser().joined();
  const at = [];
  for (const until = browser.now + 60_000; browser.now < until; browser.pass(100)) {
    if (browser.line.readyState > 1) continue;
    if (browser.line.readyState === 0) browser.welcomed("p");
    at.push(browser.now);
    browser.closed();
  }
  assert.ok(at.length <= 7, String(at));
});

test("one's own songs can be taken back, and nobody else's", () => {
  const browser = new Browser().joined();
  browser.told(view(2, { queue: [pick("One", 2), pick("Two", 1), pick("Three", 2, "Sam (2)")] }));
  assert.deepEqual(browser.rows("picks").map(([act]) => act), [null, "Take back", null]);
  browser.tap("picks", 1);
  browser.tap("picks", 1);
  browser.pass(GAP);
  assert.deepEqual(browser.all("withdraw"), [{ n: 1, run: "r", generation: 1, pick: "p-Two" }]);
  assert.equal(browser.rows("picks")[1][0], "Taking back…");
  browser.told(view(3, { queue: [pick("One", 2), pick("Three", 2)] }));
  browser.told(result(1, "withdrawn"));
  assert.equal(browser.said, "Taken back: Two");
  assert.equal(browser.rows("picks").length, 2);
});

test("limits are said before they are met", () => {
  const browser = new Browser().joined().searched("Six");
  assert.equal(browser.at.room.textContent, "You can have 5 songs waiting at once.");
  const picks = ["a", "b", "c", "d"].map(title => pick(title));
  browser.told(view(2, { queue: picks }));
  assert.equal(browser.at.room.textContent, "4 of your 5 songs waiting.");
  browser.told(view(3, { queue: [...picks, pick("e")] }));
  assert.match(browser.at.room.textContent, /^You have 5 songs waiting, the most at once\. Take one back/);
  const add = browser.at.found.children[0].named("button")[0];
  assert.equal(add.attributes["aria-disabled"], "true");
  add.onclick();
  browser.pass(1_000);
  assert.equal(browser.all("add").length, 0);
  assert.match(browser.said, /the most at once/);
  // The whole list nearly full, and then full, with none of one's own.
  const others = many => ({ queue: Array.from({ length: many }, (_, n) => pick("x" + n, 2)) });
  browser.told(view(4, others(34)));
  assert.equal(browser.at.room.textContent, "You can have 5 songs waiting at once.");
  browser.told(view(5, others(35)));
  assert.equal(browser.at.room.textContent, "You can have 5 songs waiting at once. The list is nearly full: 35 of 40 songs.");
  browser.told(view(6, { queue: [...others(36).queue, pick("a")] }));
  assert.equal(browser.at.room.textContent, "1 of your 5 songs waiting. The list is nearly full: 37 of 40 songs.");
  browser.told(view(7, others(40)));
  assert.match(browser.at.room.textContent, /^The list is full: 40 songs are waiting/);
  // One on its way counts as one waiting.
  browser.told(view(8, { queue: picks }));
  browser.tap("found", 0);
  assert.match(browser.at.room.textContent, /the most at once/);
  // In the list already, and the answer not here yet, it is one song and not two.
  const three = new Browser().joined().searched("d");
  three.told(view(2, { queue: picks.slice(0, 3) }));
  three.tap("found", 0);
  three.pass(GAP);
  three.told(view(3, { queue: picks }));
  assert.equal(three.at.room.textContent, "4 of your 5 songs waiting.");
});

// ----- What is shown -----------------------------------------------------------------------

test("titles and names are text, each with its own direction", () => {
  const browser = new Browser().joined();
  const [title, artist, name] = ["<b>שיר</b>", "Band & Co", "<img src=x> (2)"];
  browser.told(view(2, { state: "playing", now: playing({ title, artist, by: 2, name }), queue: [pick(title, 2, name)], people: [{ participant: 2, name }] }));
  const apart = element => element.named("bdi").map(child => child.textContent);
  assert.deepEqual(apart(browser.at.told), [title, artist, "<img src=x>", " (2)"]);
  assert.deepEqual(apart(browser.at.picks), [title, "Band", "<img src=x>", " (2)"]);
  assert.deepEqual(apart(browser.at.people), ["<img src=x>", " (2)"]);
  const made = new Set([...Object.values(browser.at)].flatMap(element => [...element.all()].map(one => one.tag)));
  assert.ok(!made.has("b") && !made.has("img"));
  assert.doesNotMatch(SCRIPT, /innerHTML|outerHTML|insertAdjacent|document\.write|DOMParser|eval\(|Function\(|srcdoc/);
  // An older state, come late, changes nothing.
  browser.told(view(1, { state: "radio" }));
  assert.ok(browser.at.state.hidden && browser.at.picks.children.length === 1);
});

// The server lets none through; the page would show none if it did.
test("nothing in a name or a title turns the words round it", () => {
  const browser = new Browser().joined();
  const turned = "Sam\u202egnos\u2066x\u200f\u061c\u2028\u0007\n";
  browser.told(view(2, { state: "playing", now: playing({ title: turned, artist: turned, by: 2, name: turned }), queue: [pick(turned, 1, turned)], people: [{ participant: 2, name: turned }] }));
  browser.enter("x");
  browser.pass(GAP);
  browser.found([turned]);
  browser.tap("found", 0);
  browser.pass(GAP);
  browser.told(result(1, "added"));
  const shown = Object.values(browser.at).flatMap(element => [...element.all()]).flatMap(element => [element.textContent, ...Object.values(element.attributes)]);
  assert.ok(shown.some(text => text.includes("Samgnosx")));
  for (const text of shown) assert.doesNotMatch(text, /[\u0000-\u001f\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/);
});

test("the number that tells two of one name apart is never cut off", () => {
  const browser = new Browser().joined();
  const name = "A very long name in (2)";
  browser.told(view(2, { people: [{ participant: 1, name: "Sam" }, { participant: 2, name }] }));
  const [, sam, other] = browser.at.people.children.map(row => row.named("bdi"));
  assert.deepEqual(other.map(part => [part.className, part.textContent]), [["cut", "A very long name in"], ["", " (2)"]]);
  assert.equal(sam.length, 1);
  // Of one's own it says that they are.
  browser.told(view(3, { queue: [pick("One", 1), pick("Two", 2, name), pick("Three", 3, null)] }));
  const by = browser.at.picks.children.map(row => row.by.textContent);
  assert.deepEqual(by, ["Picked by You", "Picked by guest A very long name in (2)", "Picked by Someone who left"]);
  assert.match(browser.at.people.children[1].textContent, /^You Sam$/);
});

// Three names that would read as the page's own words. (The server refuses the first.)
test("no name a guest can take reads as the page's own marks", () => {
  const marks = element => [...element.all()].filter(one => /^(me|gone|host)$/.test(one.className)).map(one => [one.className, one.textContent]);
  const browser = new Browser().joined();
  const names = ["you", "Sam · you", "somebody who left"];
  const people = [{ participant: 1, name: "Sam" }, ...names.map((name, n) => ({ participant: n + 2, name }))];
  const picks = [pick("Mine", 1), ...names.map((name, n) => pick("Theirs " + n, n + 2, name)), pick("Left", 9, null)];
  browser.told(view(2, { people, queue: picks }));
  assert.deepEqual(browser.at.people.children.map(marks), [[["host", "Host"]], [["me", "You"]], [], [], []]);
  assert.deepEqual(browser.at.picks.children.map(marks), [[["me", "You"]], [], [], [], [["gone", "Someone who left"]]]);
  names.forEach((name, n) => {
    browser.told(view(n + 3, { state: "playing", now: playing({ by: n + 2, name }) }));
    assert.deepEqual(marks(browser.at.told), [], name);
  });
  browser.told(view(9, { state: "playing", now: playing({ by: 1, name: "Sam" }) }));
  assert.deepEqual(marks(browser.at.told), [["me", "You"]]);
  browser.told(view(10, { state: "playing", now: playing({ by: 9, name: null }) }));
  assert.deepEqual(marks(browser.at.told), [["gone", "Someone who left"]]);
  // To one who hears the page every guest's name has a word before it that none of the marks has.
  browser.told(view(11, { people, queue: picks }));
  assert.deepEqual(browser.at.people.children.map(row => row.textContent), ["Host plays the music", "You Sam", "guest you", "guest Sam · you", "guest somebody who left"]);
  assert.deepEqual(browser.at.picks.children.map(row => row.by.textContent), ["Picked by You", "Picked by guest you", "Picked by guest Sam · you", "Picked by guest somebody who left", "Picked by Someone who left"]);
});

test("who hosts is marked by a place no guest has", () => {
  const browser = new Browser().joined();
  browser.told(view(2, { people: [{ participant: 1, name: "Sam" }, { participant: 2, name: "The Host" }] }));
  const marks = browser.at.people.children.map(row => [...row.all()].filter(element => element.className === "host").length);
  assert.deepEqual(marks, [1, 0, 0]);
});

test("each state has its words, and silence says what is waited for", () => {
  const browser = new Browser().joined();
  assert.equal(browser.at.state.textContent, "Waiting for the first song");
  for (const [n, state] of [[2, "changing"], [3, "radio"], [4, "host_away"]].entries()) {
    browser.told(view(n + 2, { state: state[1] }));
    assert.ok(browser.at.state.textContent.length > 10 && !browser.at.state.hidden && browser.at.song.hidden, state[1]);
  }
  browser.told(view(9, { state: "playing", now: playing({ sounding: false }) }));
  assert.ok(browser.at.state.hidden && !browser.at.song.hidden);
  assert.equal(browser.at.heard.textContent, "Paused");
  browser.answered(5_000);
  assert.equal(browser.at.gone.value, 10_000, "paused it stands still");
});

test("the picture is painted for its own song, and for no other", () => {
  const browser = new Browser().joined();
  const pixels = Buffer.alloc(64 * 64 * 3, Buffer.from([10, 20, 30])).toString("base64");
  browser.told(view(2, { state: "playing", now: playing() }));
  browser.told({ cover: { song: "s", pixels } });
  assert.deepEqual([...browser.at.cover.painted.dots.slice(0, 8)], [10, 20, 30, 255, 10, 20, 30, 255]);
  browser.told(view(3, { state: "playing", now: playing({ song: "t" }) }));
  assert.equal(browser.at.cover.painted.dots, null);
  browser.told({ cover: { song: "t", pixels: pixels.slice(4) } });
  assert.equal(browser.at.cover.painted.dots, null, "one of another size is not painted");
});

test("a name put in what is said has its own direction, and is sent as it is seen", () => {
  const browser = new Browser();
  browser.press("  Sam  ");
  browser.opened();
  assert.deepEqual(browser.line.said[0], { join: { name: "Sam", terms: 1 } });
  const name = "שיר (2)";
  browser.welcomed("p1", name);
  browser.told(view(1));
  browser.pass(GAP);
  assert.deepEqual(browser.at.said.named("bdi").map(child => child.textContent), [name]);
  assert.equal(browser.said, `You're in as ${name}.`);
  browser.searched(name);
  browser.tap("found", 0);
  browser.pass(GAP);
  browser.told(result(1, "added"));
  assert.deepEqual(browser.at.said.named("bdi").map(child => child.textContent), [name]);
  assert.equal(browser.said, `Added: ${name}`);
});

test("a picture that cannot be read takes nothing else with it", () => {
  const browser = new Browser().joined();
  browser.told(view(2, { state: "playing", now: playing() }));
  browser.told({ cover: { song: "s", pixels: "%%%" } });
  browser.told(view(3, { state: "playing", now: playing(), queue: [pick("One", 2)] }));
  assert.equal(browser.rows("picks").length, 1);
  assert.equal(browser.at.cover.painted.dots, null);
});

// A state comes at any moment, and must not take the button from under a finger or the keyboard.
test("a new state leaves the keyboard where it was", () => {
  const browser = new Browser().joined();
  browser.told(view(2, { queue: [pick("One", 2), pick("Two", 1)] }));
  const back = browser.at.picks.children[1].named("button")[0];
  back.focus();
  browser.told(view(3, { queue: [pick("Two", 1), pick("Three", 2)] }));
  assert.equal(browser.at.picks.children[0].named("button")[0], back, "the same button");
  assert.equal(browser.active, back);
  // Its row gone, the keyboard is at the list, and not lost.
  browser.told(view(4, { queue: [pick("Three", 2)] }));
  assert.equal(browser.active, browser.at.asked);
  // New results in the place of the one it was on: it is at theirs.
  browser.searched("Four", "Five");
  browser.at.found.children[1].named("button")[0].focus();
  browser.searched("Six");
  assert.equal(browser.active, browser.at.finding);
  for (const id of ["asked", "finding"]) assert.match(PAGE, new RegExp(`<h2 id="${id}" tabindex="-1">`));
});


// ----- One queue, shared controls --------------------------------------------------------------

const HOST_CHOOSES = "The host is choosing what plays. You can still add songs.";
const STATION = "A station is playing: there is no queue to change.";
const hostSong = title => pick(title, null, null);
const order = [hostSong("Bright"), pick("Cloud", 2), pick("Dawn"), hostSong("Echo")];
const shared = (n, extra = {}) => view(n, { steer: true, state: "playing", now: playing(), queue: order, ...extra });
function steering(extra = {}) {
  const b = new Browser().joined();
  b.told(shared(2, extra));
  return b;
}
function control(b, id) {
  assert.ok(b.at[id], "missing " + id);
  assert.ok(!b.at[id].hidden && !b.at[id].disabled, id + " unavailable");
  return b.at[id];
}
function press(b, id) { control(b, id).onclick(); }
function action(row, label) {
  const it = row?.named("button").find(it => it.textContent === label && !it.hidden);
  assert.ok(it, "missing " + label);
  return it;
}
function menu(b, index, list = "picks") {
  const row = b.at[list]?.children[index];
  action(row, "⋯").onclick();
  assert.equal(action(row, "⋯").attributes["aria-expanded"], "true");
  return row;
}
function sent(b, ...actions) {
  b.pass(3 * GAP);
  assert.deepEqual(b.all("steer"), actions.map((doWhat, i) => ({ n: i + 1, run: "r", generation: 1, revision: 12, do: doWhat })));
}
function clearQueue(b) { press(b, "clear"); press(b, "confirm"); }

test("one queue shows the first hundred and later requests, counting only guest songs", () => {
  const queue = Array.from({ length: 100 }, (_, i) => hostSong("Wren " + i));
  queue.splice(3, 2, pick("Snow", 2), pick("Glow"));
  const later = ["A", "B", "C", "D"].map(title => pick(title));
  const b = steering({ queue, more: 37, later }).searched("Frost");
  assert.equal(b.at.picks.children.length, 100);
  assert.equal(b.at.picks.children[0].by.textContent, "");
  assert.match(b.at.picks.children[3].by.textContent, /Picked by guest Ann/);
  assert.equal(b.at.more.textContent, "and 37 more after these");
  assert.equal(b.at.more.named("button").length, 0);
  assert.doesNotMatch(PAGE, /Show more|Requests in order/i);
  assert.equal(b.at.later.children.length, 4);
  assert.match(b.at.room.textContent, /most at once/);
  action(b.at.found.children[0], "Play next").onclick();
  action(b.at.later.children[2], "Take back").onclick();
  b.pass(2 * GAP);
  assert.deepEqual(b.all("add"), []);
  assert.deepEqual(b.all("withdraw"), [{ n: 1, run: "r", generation: 1, pick: "p-C" }]);
  b.told(shared(3, { queue, later: [], more: 0 }));
  assert.equal(b.at.more.textContent, "");
  assert.equal(b.at.later.children.length, 0);
  assert.equal(b.at.room.textContent, "1 of your 5 songs waiting.");
});

test("a later request whose picker is no longer named keeps the Someone who left mark", () => {
  const b = steering({ more: 9, later: [pick("Haze", 17, "Nell")] });
  const row = b.at.later.children[0];
  assert.equal(row.by.textContent, "Picked by guest Nell");
  b.told(shared(3, { more: 9, later: [pick("Haze", 17, null)] }));
  assert.equal(b.at.later.children[0], row);
  assert.equal(row.by.textContent, "Picked by Someone who left");
  assert.ok([...row.by.all()].some(it => it.className === "gone"));
  assert.ok(row.act.hidden);
  assert.doesNotMatch(row.textContent, /null|Nell/);
});

test("steering off keeps Add and Take back in both stretches, and no other controls", () => {
  const b = steering({ steer: false, more: 8, later: [pick("After")] }).searched("Fir");
  assert.equal(b.at.policy?.textContent, HOST_CHOOSES);
  assert.ok(b.at.transport.hidden && b.at.clear.hidden && b.at.seek.hidden);
  for (const id of ["picks", "later", "found"]) {
    const shown = b.at[id].named("button").filter(it => !it.hidden).map(it => it.textContent);
    assert.deepEqual(shown, [id === "found" ? "Add" : "Take back"]);
  }
  b.tap("found", 0);
  b.pass(GAP);
  assert.equal(b.all("add")[0].next, false);
  b.told(result(1, "added"));
  action(b.at.later.children[0], "Take back").onclick();
  b.pass(GAP);
  assert.equal(b.all("withdraw")[0].pick, "p-After");
});

test("Play next from search, steer and Take back share the welcome count and the pressed view", () => {
  const b = new Browser();
  b.press();
  b.welcomed("p", "Sam", { next: 14 });
  b.told(shared(9, { run: "fresh", generation: 3, revision: 211 }));
  b.pass(GAP);
  b.searched("Aster");
  action(b.at.found.children[0], "Play next").onclick();
  b.tap("found", 0);
  press(b, "skip");
  action(b.at.picks.children[2], "Take back").onclick();
  b.pass(3 * GAP);
  assert.deepEqual(b.all("add"), [{ n: 14, run: "fresh", generation: 3, handle: "h-Aster", next: true }]);
  assert.deepEqual(b.all("steer"), []);
  b.told(shared(10, { now: playing({ song: "t" }), queue: [pick("Aster"), ...order] }));
  b.told(result(14, "added"));
  b.pass(2 * GAP);
  assert.deepEqual(b.all("steer"), [{ n: 15, run: "fresh", generation: 3, revision: 211, do: { skip: { song: "s" } } }]);
  b.told(result(15, "already"));
  b.pass(2 * GAP);
  assert.deepEqual(b.all("withdraw"), [{ n: 16, run: "fresh", generation: 3, pick: "p-Dawn" }]);
});

test("transport names the song, and only a view changes what is playing", () => {
  for (const [id, sounding, outcome] of [["play", false, "done"], ["pause", true, "done"], ["back", true, "done"], ["skip", true, "skipped"]]) {
    const b = steering({ now: playing({ sounding }) });
    press(b, id);
    sent(b, { [id]: { song: "s" } });
    b.told(result(1, outcome));
    assert.equal(b.at.heard.textContent, sounding ? "Now playing" : "Paused");
    assert.match(b.at.told.textContent, /Tune/);
    b.told(shared(3, { now: playing({ title: "Rain", sounding: !sounding }) }));
    assert.match(b.at.told.textContent, /Rain/);
    assert.equal(b.at.pause.hidden, sounding);
    assert.equal(b.at.play.hidden, !sounding);
  }
  const silent = steering({ state: "waiting", now: null, queue: [] });
  press(silent, "play");
  sent(silent, { play: { song: null } });
  assert.ok(silent.at.back.hidden && silent.at.skip.hidden && silent.at.seek.hidden);
});

// ----- A song on its way ----------------------------------------------------------------------

// The host says a song is silent until its player has it. After one that played that is no pause,
// for so long at most. The same rule as the app's guest, `core/src/nexus/jam/joined/tests/changes.rs`.
const LOADS = 3_000;
const onItsWay = (n, song, extra = {}) => shared(n, { now: playing({ song, title: song, position_ms: 0, sounding: false }), ...extra });
const shows = b => {
  assert.ok(b.at.play.hidden !== b.at.pause.hidden, "one button of the two");
  assert.equal(b.at.heard.textContent, b.at.play.hidden ? "Now playing" : "Paused");
  return b.at.heard.textContent;
};

test("a song on its way after one that played is not paused", () => {
  const b = steering();
  b.told(onItsWay(3, "Rain"));
  assert.equal(shows(b), "Now playing");
  b.answered(1_000);
  assert.equal(shows(b), "Now playing");
  assert.equal(b.at.seek.value, 0, "and nothing of it has been heard");
  b.told(shared(4, { now: playing({ song: "Rain", position_ms: 200 }) }));
  b.answered(20_000);
  assert.equal(shows(b), "Now playing");
  b.told(shared(5, { now: playing({ song: "Rain", position_ms: 20_300, sounding: false }) }));
  assert.equal(shows(b), "Paused", "a pause is one at once");
  // What is pressed while it is on its way is what the button shows.
  const c = steering();
  c.told(onItsWay(3, "Rain"));
  press(c, "pause");
  c.pass(GAP);
  assert.deepEqual(c.all("steer").at(-1).do, { pause: { song: "Rain" } });
});

test("a guest who may not steer is not told Paused between two songs either", () => {
  const b = steering({ steer: false });
  b.told(onItsWay(3, "Rain", { steer: false }));
  assert.equal(b.at.heard.textContent, "Now playing");
  assert.ok(b.at.transport.hidden);
  b.answered(LOADS);
  assert.equal(b.at.heard.textContent, "Paused");
});

test("skipped past or begun again a song is on its way too", () => {
  const b = steering();
  b.told(onItsWay(3, "Rain"));
  b.answered(LOADS - 500);
  b.told(onItsWay(4, "Hail"));
  b.answered(LOADS - 500);
  assert.equal(shows(b), "Now playing", "each has its own time");
  // The same song over again keeps its number.
  b.told(shared(5, { now: playing({ song: "Hail" }) }));
  b.told(onItsWay(6, "Hail"));
  assert.equal(shows(b), "Now playing");
  b.answered(LOADS);
  assert.equal(shows(b), "Paused");
});

// The host's own song, paused part way before a request was played, goes on from there: it is said at
// 0, then where it was left, and is silent until its player has it.
test("a song that goes on from where it was left is on its way too", () => {
  const from = (n, position_ms, sounding = false) => shared(n, { now: playing({ song: "Rain", position_ms, sounding }) });
  for (const left of [900, 15_120]) {
    const b = steering();
    b.told(from(3, 0));
    b.answered(100);
    b.told(from(4, left));
    assert.equal(shows(b), "Now playing", `put at ${left}`);
    b.answered(1_000);
    b.told(from(5, left));
    assert.equal(shows(b), "Now playing", "said once more, as another request comes in");
    b.answered(LOADS - 1_200);
    assert.equal(shows(b), "Now playing");
    b.answered(200);
    assert.equal(shows(b), "Paused", "and neither gives it longer");
  }
  // A pause is one at once: after it was heard, and where only its place says that it was.
  for (const heard of [true, false]) {
    const b = steering();
    b.told(from(3, 15_120));
    if (heard) b.told(from(4, 15_120, true));
    b.answered(1_000);
    b.told(from(5, 16_300)); // (its views came nearer to each other than they were said)
    assert.equal(shows(b), "Paused", `heard: ${heard}`);
  }
  // So is this guest's own, as soon as it is answered.
  const c = steering();
  c.told(from(3, 0));
  c.told(from(4, 15_120));
  press(c, "pause");
  c.pass(GAP);
  assert.equal(shows(c), "Now playing");
  c.told(result(1, "done"));
  assert.equal(shows(c), "Paused", "pressed");
  c.told(from(5, 15_120));
  assert.equal(shows(c), "Paused", "and it stays so");
});

test("a song that never comes is silent after a little", () => {
  const b = steering();
  b.told(onItsWay(3, "Rain"));
  b.answered(LOADS - 100);
  assert.equal(shows(b), "Now playing");
  b.answered(200);
  assert.equal(shows(b), "Paused");
  // The host says the same again: it does not begin anew.
  b.told(onItsWay(4, "Rain"));
  assert.equal(shows(b), "Paused");
  // Nor in the middle of it: that ends nothing, and gives it no longer.
  const c = steering();
  c.told(onItsWay(3, "Rain"));
  c.answered(LOADS - 1_000);
  c.told(onItsWay(4, "Rain"));
  assert.equal(shows(c), "Now playing");
  c.answered(1_100);
  assert.equal(shows(c), "Paused");
  // Stopped further on in it, it is not on its way any more.
  const d = steering();
  d.told(onItsWay(3, "Rain"));
  d.told(shared(4, { now: playing({ song: "Rain", position_ms: 400, sounding: false }) }));
  assert.equal(shows(d), "Paused");
});

// Back at its first song, or at its only one, stopped: no more than the few seconds of a song on
// its way, however often it is said; and pressed, at once.
test("at the end of the host's queue it is stopped after a little", () => {
  for (const first of ["Rain", "s"]) {
    const b = steering();
    for (let n = 3; n < 8; n++) {
      b.told(onItsWay(n, first, { queue: [] }));
      assert.equal(shows(b), "Now playing", `${first}, ${n}`);
      b.answered(500);
    }
    b.answered(600);
    assert.equal(shows(b), "Paused", first);
    assert.equal(b.at.seek.value, 0);
    b.told(onItsWay(8, first, { queue: [] }));
    assert.equal(shows(b), "Paused", `${first}: said once more`);
    // Pressed before that: a pause that is there already.
    const c = steering();
    c.told(onItsWay(3, first, { queue: [] }));
    press(c, "pause");
    c.pass(GAP);
    c.told(result(1, "done"));
    assert.equal(shows(c), "Paused", `${first}: pressed`);
  }
});

test("a pause long over has no say in the next song", () => {
  const b = steering();
  press(b, "pause");
  b.pass(GAP);
  b.told(result(1, "done"));
  b.told(shared(3, { now: playing({ sounding: false }) }));
  // The host goes on by itself.
  b.told(shared(4));
  b.told(onItsWay(5, "Rain"));
  assert.equal(shows(b), "Now playing");
});

test("a song that comes silent where nothing played is paused", () => {
  // The host was paused.
  let b = steering({ now: playing({ sounding: false }) });
  b.told(onItsWay(3, "Rain"));
  assert.equal(shows(b), "Paused");
  // A guest had it paused, and no view said so yet.
  b = steering();
  press(b, "pause");
  b.pass(GAP);
  b.told(result(1, "done"));
  b.told(onItsWay(3, "Rain"));
  assert.equal(shows(b), "Paused");
  // Paused by a guest while it is on its way: at once.
  b = steering();
  b.told(onItsWay(3, "Rain"));
  press(b, "pause");
  b.pass(GAP);
  assert.equal(shows(b), "Now playing");
  b.told(result(1, "done"));
  assert.equal(shows(b), "Paused");
  // One that was refused paused nothing.
  b = steering();
  b.told(onItsWay(3, "Rain"));
  press(b, "pause");
  b.pass(GAP);
  b.told(result(1, "ended"));
  assert.equal(shows(b), "Now playing");
  // What came while the line was gone may have been anything.
  b = steering();
  b.closed();
  b.nextLine();
  b.welcomed("p2");
  b.told(onItsWay(1, "Rain"));
  assert.equal(shows(b), "Paused");
  // Nothing plays, or something else does: there is nothing on its way.
  for (const state of ["waiting", "host_away", "changing", "radio"]) {
    b = steering();
    b.told(shared(3, { state, now: null }));
    b.told(onItsWay(4, "Rain"));
    assert.equal(shows(b), "Paused", state);
  }
});

test("nothing of a song on its way is left for the next Jam", () => {
  const b = steering();
  b.told(onItsWay(3, "Rain"));
  b.at.leave.onclick();
  b.press();
  b.welcomed("p2");
  b.told(shared(1, { now: playing({ sounding: false }) }));
  assert.equal(shows(b), "Paused");
  // Nor of a Pause.
  const c = steering();
  press(c, "pause");
  c.pass(GAP);
  c.told(result(1, "done"));
  c.at.leave.onclick();
  c.press();
  c.welcomed("p2");
  c.told(shared(1));
  c.told(onItsWay(2, "Rain"));
  assert.equal(shows(c), "Now playing");
});

test("a silent start shows just the waiting requests and starts the first or the one chosen", () => {
  const queue = [pick("Cloud", 2), pick("Dawn")];
  for (const index of [0, 1]) {
    const b = steering({ state: "waiting", now: null, queue });
    assert.ok(b.at.song.hidden);
    assert.equal(b.at.picks.children.length, 2);
    assert.match(b.at.picks.children[0].by.textContent, /Picked by guest Ann/);
    assert.equal(action(b.at.picks.children[1], "Take back").attributes["aria-disabled"], "false");
    const { entry, by, name, title } = queue[index];
    if (index) action(menu(b, index), "Play now").onclick();
    else press(b, "play");
    sent(b, index ? { jump: { entry } } : { play: { song: null } });
    b.told(result(1, "done"));
    assert.ok(b.at.song.hidden);
    b.told(shared(3, { now: playing({ song: entry, by, name, title }), queue: [queue[1 - index]] }));
    assert.ok(b.at.told.textContent.includes(title));
    assert.equal(b.at.picks.children.length, 1);
    press(b, "pause");
    b.pass(GAP);
    assert.deepEqual(b.all("steer")[1], { n: 2, run: "r", generation: 1, revision: 13, do: { pause: { song: entry } } });
  }
});

for (const kind of ["play", "jump"]) {
  const queue = [pick("Dawn"), pick("Cloud", 2)];
  const waiting = { state: "waiting", now: null, queue };
  function begin(delay = 4_900) {
    const b = steering(waiting);
    if (kind === "play") press(b, "play");
    else action(menu(b, 1), "Play now").onclick();
    b.answered(delay);
    assert.equal(b.at.working.textContent, "Playing…");
    assert.ok(b.at.song.hidden);
    assert.equal(b.at.picks.children.length, 2);
    return b;
  }

  test(kind + " refused changed before unknown retries the same waiting request", () => {
    const b = begin();
    b.told(shared(3, waiting));
    b.told(result(1, "changed"));
    assert.equal(b.at.working.textContent, "Playing…");
    b.answered(3_000);
    const [first, second] = b.all("steer");
    assert.deepEqual(second, { ...first, n: 2, revision: 13 });
    assert.ok(b.at.song.hidden);
  });

  for (const why of ["changed", "busy"]) test(kind + " that gets only " + (why === "busy" ? "quick busy" : why) + " stops after six attempts", () => {
    const b = begin(why === "busy" ? 400 : 4_900);
    for (let n = 1; n <= 6; n++) {
      assert.equal(b.all("steer").length, n);
      b.told(shared(2 + n, waiting));
      b.told(result(n, why));
      if (n < 6) {
        assert.equal(b.at.working.textContent, "Playing…");
        if (why === "changed") b.answered(11_000);
        else {
          const limit = b.now + 11_000;
          while (b.all("steer").length === n && b.now < limit) b.answered(100);
        }
      }
    }
    assert.equal(b.at.working.textContent, "");
    assert.equal(b.said, "That didn't go through. Try again.");
    assert.ok(b.at.song.hidden);
    b.answered(12_000);
    assert.equal(b.all("steer").length, 6);
  });

  for (const [first, next] of [[4_900, 4_900], [4_000, 100], [400, 4_000]]) {
    test(kind + " busy after " + first + " and " + next + " ms ends the wait within 15 seconds", () => {
      const b = begin(first);
      const pressed = b.now - first;
      b.luck = 1; // Longest first retry delay.
      b.told(result(1, "busy"));
      assert.equal(b.at.working.textContent, "Playing…");
      b.told(shared(3, waiting));
      b.answered(2_500 + next);
      const [one, two] = b.all("steer");
      assert.deepEqual(two, { ...one, n: 2, revision: 13 });
      b.told(result(2, "busy")); // A refusal need not carry a view.
      b.answered(15_000 - (b.now - pressed));
      assert.equal(b.at.working.textContent, "");
      assert.equal(b.said, "That didn't go through. Try again.");
      assert.ok(b.at.song.hidden);
      b.answered(40_000);
      assert.equal(b.all("steer").length, 2);
      assert.equal(b.all("read").length, 0);
    });
  }

  test(kind + " after one slow busy can still succeed on its retry", () => {
    const b = begin();
    b.told(result(1, "busy"));
    b.answered(3_000);
    assert.equal(b.all("steer").length, 2);
    b.told(result(2, "done"));
    assert.equal(b.at.working.textContent, "");
    assert.ok(b.at.song.hidden);
    const row = queue[kind === "play" ? 0 : 1];
    b.told(shared(3, { now: playing({ song: row.entry, title: row.title }), queue: [] }));
    assert.ok(b.at.told.textContent.includes(row.title));
    b.answered(20_000);
    assert.equal(b.all("steer").length, 2);
  });

  for (const outcome of ["changed", "busy", "done"]) {
    test(kind + " unknown, then " + outcome + " without another press, settles without a retry", () => {
      const b = begin();
      b.told(result(1, "unknown"));
      assert.equal(b.at.working.textContent, "");
      assert.match(b.said, /didn't say whether that was done/);
      b.answered(1_000);
      assert.deepEqual(b.all("read"), [{ n: null }]);
      const row = queue[kind === "play" ? 0 : 1];
      b.told(shared(3, outcome !== "done" ? waiting : {
        now: playing({ song: row.entry, title: row.title }), queue: queue.filter(it => it !== row)
      }));
      b.told(result(1, outcome));
      assert.equal(b.said, {
        changed: "The queue changed. Have another look.",
        busy: "The host's player is busy, and nothing was changed. Try again in a moment.",
        done: ""
      }[outcome]);
      assert.equal(b.at.song.hidden, outcome !== "done");
      if (outcome === "done") assert.ok(b.at.told.textContent.includes(row.title));
      b.answered(12_000);
      assert.equal(b.all("steer").length, 1);
    });
  }
}

for (const why of ["busy", "changed", "too_fast"]) {
  for (const order of ["before", "after"]) {
    test("waiting Play cannot retry when the first request changes " + order + " " + why, () => {
      const queue = [pick("Dawn"), pick("Cloud", 2)];
      const b = steering({ state: "waiting", now: null, queue });
      press(b, "play");
      b.pass(GAP);
      if (order === "after") b.told(result(1, why));
      b.told(shared(3, { state: "waiting", now: null, queue: [queue[1], queue[0]] }));
      if (order === "before") b.told(result(1, why));
      b.answered(7_000);
      assert.equal(b.all("steer").length, 1);
      assert.equal(b.at.working.textContent, "");
      assert.equal(b.said, "The queue changed. Have another look.");
      press(b, "play");
      b.pass(GAP);
      assert.deepEqual(b.all("steer")[1], { ...b.all("steer")[0], n: 2, revision: 13 });
    });
  }
}

test("waiting Play with no request or a station must not retry onto a new request", () => {
  for (const state of ["waiting", "radio"]) {
    const b = steering({ state, now: null, queue: [] });
    press(b, "play");
    b.pass(GAP);
    b.told(result(1, "busy"));
    b.told(shared(3, { state: "waiting", now: null, queue: [pick("Cloud")] }));
    b.answered(7_000);
    assert.equal(b.all("steer").length, 1);
    assert.equal(b.at.working.textContent, "");
  }
});

test("an unsent waiting Play cannot switch to a station or follow a new first request", () => {
  for (const state of ["waiting", "radio"]) {
    const b = steering({ state: "waiting", now: null, queue: [pick("Dawn")] });
    press(b, "play");
    b.told(shared(3, { state, now: null, queue: [pick("Cloud")] }));
    b.answered(3_000);
    assert.equal(b.all("steer").length, 0);
    assert.equal(b.at.working.textContent, "");
  }
});

test("a waiting Play with the same first entry, or Jump to one that moved, can retry", () => {
  const queue = [pick("Dawn"), pick("Cloud", 2)];
  for (const jump of [false, true]) {
    const b = steering({ state: "waiting", now: null, queue });
    if (jump) action(menu(b, 1), "Play now").onclick();
    else press(b, "play");
    b.pass(GAP);
    b.told(result(1, "busy"));
    b.told(shared(3, { state: "waiting", now: null, queue: jump ? [queue[1], queue[0]] : queue.slice(0, 1) }));
    b.answered(3_000);
    assert.deepEqual(b.all("steer")[1], { ...b.all("steer")[0], n: 2, revision: 13 });
  }
});

for (const first of ["view", "result"]) {
  test("Remove behind a starting Play follows the same request once after changed, " + first + " first", () => {
    const [song, next] = [pick("Dawn"), pick("Cloud", 2)];
    const b = steering({ state: "waiting", now: null, queue: [song, next] });
    action(menu(b, 1), "Remove").onclick();
    b.answered(650);
    const changing = shared(3, { state: "changing", open: false, now: null, queue: [next] });
    if (first === "view") b.told(changing);
    b.told(result(1, "changed"));
    if (first === "result") b.told(changing);
    assert.equal(b.at.working.textContent, "Removing…");
    b.told(shared(4, { now: playing({ song: song.entry }), queue: [next] }));
    b.answered(3_000);
    assert.deepEqual(b.all("steer").map(s => [s.n, s.revision, s.do]), [
      [1, 12, { remove: { entry: next.entry } }],
      [2, 14, { remove: { entry: next.entry } }]
    ]);
    assert.equal(b.at.picks.children.length, 1);
    b.told(shared(5, { queue: [] }));
    b.told(result(2, "removed"));
    b.answered(10_000);
    assert.equal(b.at.picks.children.length, 0);
    assert.equal(b.at.working.textContent, "");
    assert.equal(b.all("steer").length, 2);
  });
}

test("a Remove which times out in the server queue stays pending through busy until it succeeds", () => {
  const b = steering({ state: "waiting", now: null, queue: [pick("Dawn")] });
  action(menu(b, 0), "Remove").onclick();
  b.answered(5_000);
  b.told(shared(3, { queue: [pick("Dawn")] }));
  b.told(result(1, "busy"));
  assert.equal(b.at.working.textContent, "Removing…");
  assert.equal(b.at.picks.children.length, 1);
  b.answered(3_000);
  assert.deepEqual(b.all("steer")[1], { ...b.all("steer")[0], n: 2, revision: 13 });
  b.told(shared(4, { queue: [] }));
  b.told(result(2, "removed"));
  assert.equal(b.at.working.textContent, "");
  assert.equal(b.at.picks.children.length, 0);
});

for (const id of ["shuffle", "repeat"]) {
  test(id + " is disabled while waiting, without disabling Play or the queue", () => {
    const b = steering({ state: "waiting", now: null, queue: [pick("Dawn")] });
    assert.ok(b.at[id].disabled);
    b.at[id].onclick();
    sent(b);
    control(b, "play");
    control(b, "clear");
    assert.ok(!action(menu(b, 0), "Play now").disabled);
    b.told(shared(3));
    press(b, id);
    b.pass(2 * GAP);
    assert.equal(b.all("steer")[0].n, 1);
    assert.equal(b.all("steer")[0].revision, 13);
  });

  test(id + " refused as the player returns to waiting leaves no retry or false setting", () => {
    for (const answerFirst of [false, true]) {
      const b = steering();
      press(b, id);
      b.pass(GAP);
      if (answerFirst) b.told(result(1, "changed"));
      b.told(shared(3, { state: "waiting", now: null, queue: [] }));
      if (!answerFirst) b.told(result(1, "changed"));
      assert.equal(b.at.working.textContent, "");
      assert.equal(b.said, "The queue changed. Have another look.");
      assert.equal(b.at[id].attributes["aria-pressed"], "false");
      assert.ok(b.at[id].disabled);
      b.told(shared(4));
      b.answered(32_000);
      assert.equal(b.all("steer").length, 1);
      assert.ok(!b.at[id].disabled);
    }
  });
}

test("returning to waiting drops both unsent settings without spending a number", () => {
  const b = steering();
  press(b, "shuffle");
  press(b, "repeat");
  b.told(shared(3, { state: "waiting", now: null, queue: [pick("Dawn")] }));
  press(b, "play");
  b.pass(3 * GAP);
  assert.deepEqual(b.all("steer"), [{ n: 1, run: "r", generation: 1, revision: 13, do: { play: { song: null } } }]);
});

test("a stopped request whose move keeps returning changed stays put and ends with a failure", () => {
  const queue = [pick("Dawn"), pick("Cloud", 2)];
  const b = steering({ state: "waiting", now: null, queue });
  const row = menu(b, 1);
  action(row, "Move up").onclick();
  b.answered(32_000, frame => {
    if (!frame.steer) return;
    assert.deepEqual(frame.steer.do, { move: { entry: "p-Cloud", after: null } });
    assert.equal(b.at.working.textContent, "Moving…");
    assert.equal(b.at.picks.children[1], row);
    assert.ok(row.menu.hidden);
    return [result(frame.steer.n, "changed"), shared(2 + frame.steer.n, { state: "waiting", now: null, queue })];
  });
  assert.deepEqual(b.all("steer").map(it => it.n), [1, 2, 3, 4, 5, 6]);
  assert.equal(b.at.working.textContent, "");
  assert.equal(b.said, "That didn't go through. Try again.");
  assert.equal(b.at.picks.children[1], row);
  assert.ok(!action(menu(b, 1), "Move up").disabled);
});

test("a seek past a revised end goes with the original revision and follows the PC's clamped view", () => {
  const b = steering();
  const seek = control(b, "seek");
  seek.onpointerdown();
  seek.value = "180000";
  seek.oninput();
  b.told(shared(3, { now: playing({ duration_ms: 150_000 }) }));
  seek.onchange();
  sent(b, { seek: { song: "s", to_ms: 180_000 } });
  b.told(result(1, "done"));
  b.told(shared(4, { now: playing({ duration_ms: 150_000, position_ms: 150_000, sounding: false }) }));
  assert.equal(+seek.value, 150_000);
  assert.equal(+seek.max, 150_000);
  assert.equal(b.at.working.textContent, "");
});

test("seek advances only while sounding and commits once on release, without moving playback", () => {
  const b = steering({ now: playing({ ago_ms: 300 }) });
  const seek = control(b, "seek");
  assert.match(PAGE, /<input id="seek" type="range"/);
  assert.equal(+seek.max, 200_000);
  assert.equal(+seek.value, 10_300);
  b.answered(2_000);
  assert.ok(+seek.value > 11_500 && +seek.value <= 12_300);
  seek.onpointerdown();
  for (const v of [60_000, 93_000]) { seek.value = String(v); seek.oninput(); }
  b.answered(1_000);
  assert.equal(+seek.value, 93_000);
  assert.deepEqual(b.all("steer"), []);
  seek.onchange();
  sent(b, { seek: { song: "s", to_ms: 93_000 } });
  assert.ok(+seek.value < 15_000);
  b.told(shared(3, { now: playing({ position_ms: 93_000, sounding: false, ago_ms: 900 }) }));
  b.answered(2_000);
  assert.equal(+seek.value, 93_000);
  b.told(shared(4, { now: playing({ position_ms: 199_999 }) }));
  b.answered(2_000);
  assert.equal(+seek.value, 200_000);
  b.told(shared(5, { now: playing({ duration_ms: 0 }) }));
  assert.ok(seek.hidden);
});

test("a seek cannot cross into the next song, survive cancellation or send an invalid time", () => {
  for (const change of ["song", "cancel", "off", "bad"]) {
    const b = steering();
    const seek = control(b, "seek");
    seek.onpointerdown();
    seek.value = "45000";
    seek.oninput();
    if (change === "song") b.told(shared(3, { now: playing({ song: "t" }) }));
    if (change === "cancel") seek.onpointercancel();
    if (change === "off") b.told(shared(3, { steer: false }));
    if (change === "bad") seek.value = "NaN";
    seek.onchange();
    sent(b);
  }
});

test("shuffle and repeat report the view until the new settings arrive", () => {
  for (const [mode, next] of [["off", "all"], ["all", "one"], ["one", "off"]]) {
    const b = steering({ repeat: mode, shuffle: true });
    press(b, "repeat");
    press(b, "shuffle");
    b.pass(GAP);
    b.told(result(1, "done"));
    sent(b, { repeat: { mode: next } }, { shuffle: { on: false } });
    assert.match(b.at.repeat.textContent, new RegExp(mode, "i"));
    assert.equal(b.at.shuffle.attributes["aria-pressed"], "true");
    b.told(shared(3, { repeat: next }));
    assert.match(b.at.repeat.textContent, new RegExp(next, "i"));
    assert.equal(b.at.shuffle.attributes["aria-pressed"], "false");
  }
});

test("row actions target handles in play order and never move after themselves", () => {
  for (const [index, label, what, outcome] of [
    [1, "Play now", { jump: { entry: "p-Cloud" } }, "done"],
    [2, "Play next", { move: { entry: "p-Dawn", after: null } }, "moved"],
    [1, "Move up", { move: { entry: "p-Cloud", after: null } }, "moved"],
    [3, "Move up", { move: { entry: "p-Echo", after: "p-Cloud" } }, "moved"],
    [1, "Move down", { move: { entry: "p-Cloud", after: "p-Dawn" } }, "moved"],
    [0, "Remove", { remove: { entry: "p-Bright" } }, "removed"],
  ]) {
    const b = steering();
    const row = menu(b, index);
    action(row, label).onclick();
    sent(b, what);
    b.told(result(1, outcome));
    assert.equal(b.at.picks.children[index], row);
    assert.equal(action(row, "⋯").attributes["aria-expanded"], "false");
    b.told(shared(3, { queue: [] }));
    assert.equal(b.at.picks.children.length, 0);
  }
  for (const [index, label] of [[0, "Move up"], [0, "Play next"], [3, "Move down"]]) {
    const b = steering();
    const it = action(menu(b, index), label);
    assert.ok(it.disabled, label);
    it.onclick();
    sent(b);
  }
});

test("a menu follows its handle, cannot act after removal, switch off or connection loss", () => {
  for (const why of ["gone", "off", "lost"]) {
    const b = steering().searched("Plume");
    const next = action(b.at.found.children[0], "Play next");
    const row = menu(b, 1);
    const remove = action(row, "Remove");
    remove.focus();
    b.told(shared(3, { queue: order.slice(1) }));
    assert.equal(b.at.picks.children[0], row);
    assert.ok(action(row, "Move up").disabled);
    if (why === "lost") b.closed();
    else b.told(shared(4, why === "off" ? { steer: false } : { queue: [order[0]] }));
    remove.onclick();
    sent(b);
    if (why === "off") {
      assert.equal(b.at.policy.textContent, HOST_CHOOSES);
      assert.ok(next.isConnected && next.hidden);
      b.told(shared(5));
      assert.equal(action(row, "⋯").attributes["aria-expanded"], "false");
    }
  }
});

test("Clear needs confirmation, uses the confirming revision, and waits for the view", () => {
  const b = steering({ more: 37, later: [pick("Willow")] });
  press(b, "clear");
  assert.match(PAGE, /Clear the whole queue\? Songs from everyone go\./);
  press(b, "cancel");
  sent(b);
  press(b, "clear");
  b.told(shared(3, { queue: [...order, pick("New")] }));
  press(b, "confirm");
  b.pass(3 * GAP);
  assert.deepEqual(b.all("steer"), [{ n: 1, run: "r", generation: 1, revision: 13, do: { clear: {} } }]);
  assert.equal(b.at.picks.children.length, 5);
  b.told(shared(4, { queue: [pick("After")] }));
  b.told(result(1, "cleared"));
  assert.equal(b.said, "Queue cleared.");
  assert.equal(b.at.picks.children.length, 1);
  assert.match(b.at.picks.textContent, /After/);
  press(b, "clear");
  b.told(shared(5, { steer: false }));
  assert.ok(b.at.question.hidden);
  b.at.confirm.onclick();
  b.pass(3 * GAP);
  assert.deepEqual(b.all("steer"), [{ n: 1, run: "r", generation: 1, revision: 13, do: { clear: {} } }]);
});

test("stale songs, a missing entry and refusals have the exact outcome words", () => {
  for (const [id, outcome, words] of [
    ["skip", "already", "Already skipped."],
    ["back", "already", "Somebody else was first."],
    ["pause", "changed", "That song has ended."],
    ["play", "changed", "That song has ended."],
    ["Remove", "gone", "That song isn't in the queue any more."],
    ["Play now", "gone", "That song isn't in the queue any more."],
    ["Move up", "gone", "That song isn't in the queue any more."],
    ["Remove", "playing", "That song has already begun."],
    ["skip", "not_allowed", HOST_CHOOSES],
    ["skip", "radio", STATION],
    ["skip", "host_away", "The host is away. Try again when they're back."],
  ]) {
    const b = steering({ now: playing({ sounding: id !== "play" }) });
    if (/^[A-Z]/.test(id)) action(menu(b, 1), id).onclick();
    else press(b, id);
    b.pass(GAP);
    if (outcome === "changed") b.told(shared(3, { now: playing({ song: "t" }) }));
    b.told(result(1, outcome));
    assert.equal(b.said, words);
    b.answered(60_000);
    assert.equal(b.all("steer").length, 1);
  }
  const b = steering().searched("Fir");
  action(b.at.found.children[0], "Play next").onclick();
  b.pass(GAP);
  b.told(result(1, "not_allowed"));
  assert.equal(b.said, HOST_CHOOSES);
  assert.equal(b.rows("found")[0][0], "Add");
});

const NOT_PLAYED = "That can't be played just now. Nothing was changed.";

test("a Play, a Play now or a Skip that can't be done is not said to be a song that wasn't added", () => {
  const silent = { state: "waiting", now: null, queue: [pick("Dawn"), pick("Cloud", 2)] };
  for (const [id, extra] of [["skip", {}], ["Play now", {}], ["play", { now: playing({ sounding: false }) }], ["play", silent], ["Play now", silent]]) {
    const b = steering(extra);
    if (id === "Play now") action(menu(b, 1), id).onclick();
    else press(b, id);
    b.pass(GAP);
    b.told(result(1, "unavailable"));
    assert.equal(b.said, NOT_PLAYED, id);
    // The list is read again, as after every such answer, and the press is not made again.
    b.pass(2 * GAP);
    assert.deepEqual(b.all("read"), [{ n: null }], id);
    assert.equal(b.said, NOT_PLAYED, id);
    b.answered(60_000);
    assert.equal(b.all("steer").length, 1, id);
  }
  // One that was unknown at first, too.
  const late = steering();
  press(late, "skip");
  late.pass(GAP);
  late.told(result(1, "unknown"));
  late.answered(5_000);
  late.told(result(1, "unavailable"));
  assert.equal(late.said, NOT_PLAYED);
});

test("unknown is read, never resent, and a late answer settles it once even after another action", () => {
  const b = steering();
  clearQueue(b);
  b.pass(GAP);
  b.told(result(1, "unknown"));
  assert.equal(b.said, "The host's player didn't say whether that was done. Look at the list before you try again.");
  b.answered(5_000);
  assert.deepEqual(b.all("read"), [{ n: null }]);
  press(b, "skip");
  b.pass(2 * GAP);
  b.told(result(2, "already"));
  assert.equal(b.said, "Already skipped.");
  b.told(shared(3, { queue: [] }));
  b.told(result(1, "cleared"));
  assert.equal(b.said, "Queue cleared.");
  b.answered(10_000);
  b.told(result(1, "cleared"));
  assert.equal(b.said, "");
  sent(b, { clear: {} }, { skip: { song: "s" } });
});

test("a reconnect repeats only an unheard steer, with its original number and target", () => {
  for (const next of [1, 2]) {
    const b = steering();
    press(b, "skip");
    b.pass(GAP);
    b.closed();
    b.nextLine(2_000);
    b.welcomed("p2", "Sam", { next });
    b.told(shared(4, { now: playing({ song: "t" }) }));
    b.pass(3 * GAP);
    const first = { n: 1, run: "r", generation: 1, revision: 12, do: { skip: { song: "s" } } };
    assert.deepEqual(b.all("steer"), next === 1 ? [first, first] : [first]);
    assert.deepEqual(b.all("read"), next === 1 ? [] : [{ n: 1 }]);
    b.told(result(1, "skipped"));
    press(b, "back");
    b.pass(2 * GAP);
    b.told(result(1, "already"));
    assert.notEqual(b.said, "Already skipped.");
    assert.deepEqual(b.all("steer").at(-1), { n: 2, run: "r", generation: 1, revision: 14, do: { back: { song: "t" } } });
  }
});

test("the phone page matches both digests in the server policy", () => {
  const door = readFileSync(new URL("../src/jam/door.rs", import.meta.url), "utf8");
  const digest = text => "sha256-" + createHash("sha256").update(text).digest("base64");
  assert.deepEqual([digest(SCRIPT), digest(PAGE.match(/<style>([\s\S]*)<\/style>/)[1])],
    ["SCRIPT", "STYLE"].map(name => door.match(new RegExp('const ' + name + ': &str = "(.*?)"'))[1]));
  assert.deepEqual([digest(OPEN_SCRIPT), digest(OPEN.match(/<style>([\s\S]*)<\/style>/)[1])],
    ["OPEN_SCRIPT", "OPEN_STYLE"].map(name => door.match(new RegExp('const ' + name + ': &str = "(.*?)"'))[1]));
});

test("steering revoked while another change is pending cancels unnumbered edits", () => {
  const b = steering().searched("Flume");
  press(b, "pause");
  action(menu(b, 2), "Remove").onclick();
  const next = action(b.at.found.children[0], "Play next");
  next.onclick();
  b.pass(GAP);
  b.told(shared(3, { steer: false }));
  next.onclick();
  b.told(result(1, "not_allowed"));
  b.pass(3 * GAP);
  assert.equal(b.all("steer").length, 1);
  assert.deepEqual(b.all("add"), []);
  b.tap("found", 0);
  b.pass(GAP);
  assert.equal(b.all("add")[0].next, false);
  assert.equal(b.all("add")[0].n, 2);
});

test("an entry keeps its identity through title changes, and ownership follows the latest view", () => {
  const b = steering();
  const row = b.at.picks.children[2];
  const back = action(row, "Take back");
  b.told(shared(3, { queue: [{ ...order[2], title: "Day", by: null, name: null }] }));
  assert.equal(b.at.picks.children[0], row);
  assert.match(row.textContent, /Day/);
  assert.equal(row.by.textContent, "");
  assert.ok(back.hidden);
  back.onclick();
  b.pass(GAP);
  assert.deepEqual(b.all("withdraw"), []);
});

test("later has no adjacent moves and the last visible row cannot move into the gap", () => {
  for (const [label, what] of [["Play now", { jump: { entry: "p-Lark" } }],
    ["Play next", { move: { entry: "p-Lark", after: null } }], ["Remove", { remove: { entry: "p-Lark" } }]]) {
    const b = steering({ more: 37, later: [pick("Lark")] });
    assert.ok(action(menu(b, 3), "Move down").disabled);
    const row = menu(b, 0, "later");
    assert.doesNotMatch(row.textContent, /Move up|Move down/);
    action(row, label).onclick();
    sent(b, what);
  }
});

test("a station has Play and Pause without a song, Add and Take back, and no queue edits", () => {
  const b = steering({ state: "radio", now: null }).searched("Hazel");
  assert.equal(b.at.state.textContent, STATION);
  for (const id of ["back", "skip", "seek", "clear", "shuffle", "repeat"]) assert.ok(b.at[id].hidden, id);
  assert.ok(!b.at.queue.hidden && !b.at.transport.hidden);
  for (const id of ["picks", "found"]) {
    assert.deepEqual(b.at[id].named("button").filter(it => !it.hidden).map(it => it.textContent), [id === "picks" ? "Take back" : "Add"]);
  }
  press(b, "play");
  b.pass(GAP);
  b.told(result(1, "done"));
  press(b, "pause");
  sent(b, { play: { song: null } }, { pause: { song: null } });
  b.told(result(2, "done"));
  b.tap("found", 0);
  b.pass(GAP);
  assert.equal(b.all("add")[0].next, false);
});

test("Play next already on the way can be refused when the host starts a station or switches steering off", () => {
  for (const why of ["radio", "not_allowed"]) {
    const b = steering().searched("Hazel");
    action(b.at.found.children[0], "Play next").onclick();
    b.pass(GAP);
    assert.deepEqual(b.all("add"), [{ n: 1, run: "r", generation: 1, handle: "h-Hazel", next: true }]);
    b.told(shared(3, why === "radio" ? { state: "radio", now: null, queue: [] } : { steer: false }));
    b.told(result(1, why));
    assert.equal(b.said, why === "radio" ? STATION : HOST_CHOOSES);
    b.answered(32_000);
    assert.equal(b.all("add").length, 1);
    b.tap("found", 0);
    b.pass(2 * GAP);
    assert.deepEqual(b.all("add")[1], { n: 2, run: "r", generation: 1, handle: "h-Hazel", next: false });
  }
});

test("colliding steers retry once with fresh numbers and the same target, even when tapped twice", () => {
  for (const why of ["changed", "busy", "too_fast"]) {
    const b = steering();
    press(b, "skip");
    press(b, "skip");
    b.pass(GAP);
    b.told(result(1, why));
    b.told(shared(3, { revision: 98, generation: 2, run: "new" }));
    press(b, "skip");
    b.answered(why === "too_fast" ? 5_900 : 1_900);
    assert.equal(b.all("steer").length, 1);
    b.answered(800);
    assert.deepEqual(b.all("steer")[1], { n: 2, run: "new", generation: 2, revision: 98, do: { skip: { song: "s" } } });
    b.told(result(2, "skipped"));
    b.told(shared(4, { now: playing({ song: "t" }) }));
    b.answered(60_000);
    assert.equal(b.all("steer").length, 2);
  }
});

test("a retry is dropped as soon as the song, either move handle or permission vanishes", () => {
  for (const target of ["song", "entry", "after", "off"]) {
    const b = steering();
    if (target === "song") press(b, "back");
    else action(menu(b, 1), "Move down").onclick();
    b.pass(GAP);
    b.told(result(1, "changed"));
    b.pass(500);
    b.told(shared(3, { steer: target !== "off", now: playing({ song: "t" }),
      queue: order.filter((_, i) => i !== (target === "after" ? 2 : 1)) }));
    assert.equal(b.said, target === "off" ? HOST_CHOOSES : target === "song" ? "That song has ended." : "The queue changed. Have another look.");
    b.told(shared(4));
    b.answered(60_000);
    assert.equal(b.all("steer").length, 1);
  }
});

test("retry follows a handle into later, and settings and repeated collisions have a bound", () => {
  const b = steering();
  action(menu(b, 1), "Remove").onclick();
  b.pass(GAP);
  b.told(result(1, "changed"));
  b.told(shared(3, { queue: [order[0]], more: 5, later: [order[1]] }));
  b.answered(3_000);
  assert.deepEqual(b.all("steer")[1].do, { remove: { entry: "p-Cloud" } });
  for (const id of ["shuffle", "repeat", "pause"]) {
    const never = steering();
    press(never, id);
    never.answered(32_000, said => said.steer && result(said.steer.n, "changed"));
    assert.equal(never.said, "That didn't go through. Try again.");
    never.answered(60_000);
    assert.deepEqual(never.all("steer").map(it => it.n), [1, 2, 3, 4, 5, 6]);
  }
});

test("a refused Clear is never retried and the question must be asked again", () => {
  for (const why of ["changed", "too_fast", "busy"]) {
    const b = steering();
    clearQueue(b);
    b.pass(GAP);
    b.told(result(1, why));
    assert.equal(b.said, {
      changed: "The queue changed. Have another look.",
      too_fast: "The queue can be cleared twice a minute. Try again in a minute.",
      busy: "That didn't go through. Try again.",
    }[why]);
    b.at.confirm.onclick();
    b.answered(60_000);
    sent(b, { clear: {} });
    assert.ok(b.at.question.hidden && !b.at.clear.hidden);
  }
});

test("why a Clear was refused stays to be read when the change pressed after it is done", () => {
  const b = steering();
  clearQueue(b);
  b.pass(GAP);
  press(b, "shuffle");
  b.told(result(1, "too_fast"));
  b.pass(GAP);
  sent(b, { clear: {} }, { shuffle: { on: true } });
  b.told(result(2, "done"));
  assert.equal(b.said, "The queue can be cleared twice a minute. Try again in a minute.");
});

test("a result before the view never announces a cleared queue early", () => {
  const b = steering();
  clearQueue(b);
  b.pass(GAP);
  b.told(result(1, "cleared"));
  assert.notEqual(b.said, "Queue cleared.");
  assert.equal(b.at.picks.children.length, 4);
  b.told(shared(3, { queue: [] }));
  assert.equal(b.said, "Queue cleared.");
});

test("moving the thumb after a new song appears cannot start a seek on that song", () => {
  const b = steering();
  const seek = control(b, "seek");
  seek.onpointerdown();
  seek.value = "80000";
  seek.oninput();
  b.told(shared(3, { now: playing({ song: "t" }) }));
  seek.value = "90000";
  seek.oninput();
  seek.onpointerup();
  seek.onchange();
  sent(b);
});

test("while a retry waits behind a search it still checks both handles before sending", () => {
  const b = steering();
  action(menu(b, 1), "Move down").onclick();
  b.pass(GAP);
  b.told(result(1, "changed"));
  // Put a search in the last slot before the retry falls due.
  b.answered(1_900);
  b.enter("Bell");
  b.pass(120);
  assert.equal(b.all("steer").length, 1);
  b.told(shared(3, { queue: [order[1]] }));
  b.answered(2_000);
  assert.equal(b.all("steer").length, 1);
  assert.equal(b.said, "The queue changed. Have another look.");
});

test("a newer seek replaces a waiting one, including one refused in a collision", () => {
  for (const first of ["pause", "seek"]) {
    const b = steering();
    const seekTo = position => {
      const seek = control(b, "seek");
      seek.value = String(position);
      seek.oninput();
      seek.onchange();
    };
    if (first === "pause") press(b, "pause");
    else seekTo(30_000);
    b.pass(GAP);
    seekTo(45_000);
    seekTo(75_000);
    b.told(result(1, first === "pause" ? "done" : "changed"));
    b.answered(3_000);
    assert.deepEqual(b.all("steer")[1].do, { seek: { song: "s", to_ms: 75_000 } });
    b.told(result(2, "done"));
    b.answered(30_000);
    assert.equal(b.all("steer").length, 2);
  }
});

test("a seek awaiting retry cannot delay or overwrite a newer seek", () => {
  const b = steering();
  const bar = control(b, "seek");
  for (const value of ["60000", "30000"]) {
    bar.value = value;
    bar.oninput();
    bar.onchange();
    b.pass(GAP);
    if (value === "60000") b.told(result(1, "changed"));
  }
  sent(b, { seek: { song: "s", to_ms: 60_000 } }, { seek: { song: "s", to_ms: 30_000 } });
  b.told(shared(3, { now: playing({ song: "u" }) }));
  b.told(result(2, "changed"));
  assert.equal(b.said, "That song has ended.");
  b.answered(30_000);
  assert.equal(b.all("steer").length, 2);
});

// ----- A quiet line, an outstanding steer, and the view on return ----------------------------

test("a missed beat leaves transport, Play next, menus and Clear in place and disabled", () => {
  for (const question of [false, true]) {
    const b = steering({ more: 7, later: [pick("Bent Reed")] }).searched("Glass Hill");
    const row = b.at.picks.children[2];
    if (question) press(b, "clear");
    else menu(b, 2);
    const controls = ["pause", "skip", "back", "seek", "shuffle", "repeat", ...(question ? ["confirm", "cancel"] : ["clear"])]
      .map(id => control(b, id));
    controls.push(action(row, "⋯"), action(b.at.later.children[0], "⋯"), action(b.at.found.children[0], "Play next"));
    if (!question) controls.push(action(row, "Remove"));
    b.pass(4_500);
    assert.equal(b.said, "Reconnecting…");
    assert.ok(!b.at.transport.hidden && !b.at.timeline.hidden, "transport still laid out");
    assert.equal(b.at.question.hidden, !question);
    assert.equal(row.menu.hidden, question);
    for (const it of controls) {
      assert.ok(it.isConnected && !it.hidden, it.id || it.textContent);
      assert.ok(it.disabled || it.attributes["aria-disabled"] === "true", it.id || it.textContent);
      it.onclick?.();
    }
    assert.equal(b.at.question.hidden, !question);
    assert.equal(row.menu.hidden, question);
    assert.ok(b.at.gone.hidden, "no second progress bar on a stall");
    b.told({ beat: {} });
    sent(b);
    assert.deepEqual(b.all("add"), []);
    for (const it of controls) assert.ok(!it.hidden && !it.disabled && it.attributes["aria-disabled"] !== "true");
    if (question) press(b, "confirm");
    else action(row, "Remove").onclick();
    sent(b, question ? { clear: {} } : { remove: { entry: "p-Dawn" } });
  }
});

test("the last view stays laid out but inactive across a lost line until the new view arrives", () => {
  const b = steering({ state: "radio", now: null });
  b.closed();
  for (const id of ["play", "pause"]) assert.ok(!b.at[id].hidden && b.at[id].disabled);
  assert.ok(b.at.seek.hidden && b.at.clear.hidden);
  b.nextLine(2_000);
  b.welcomed("p2");
  assert.ok(!b.at.transport.hidden && b.at.play.disabled);
  b.at.play.onclick();
  b.told(shared(3, { steer: false }));
  assert.ok(b.at.transport.hidden);
  sent(b);
});

test("pending steering words follow the first waiting action until its answer, including retries", () => {
  for (const [id, words] of [["skip", "Skipping…"], ["back", "Going back…"], ["pause", "Pausing…"], ["play", "Playing…"],
    ["Move down", "Moving…"], ["Remove", "Removing…"], ["Play now", "Playing…"], ["Play next", "Moving…"],
    ["clear", "Clearing…"], ["shuffle", "Working…"], ["repeat", "Working…"], ["seek", "Working…"]]) {
    const b = steering({ now: playing({ sounding: id !== "play" }) });
    if (id === "clear") clearQueue(b);
    else if (id === "seek") {
      b.at.seek.value = "20000";
      b.at.seek.oninput();
      b.at.seek.onchange();
    } else if (/^[A-Z]/.test(id)) action(menu(b, 1), id).onclick();
    else press(b, id);
    assert.equal(b.at.working?.textContent, words, id);
    b.pass(GAP);
    if (id === "skip") {
      b.told(result(1, "busy"));
      press(b, "skip");
      press(b, "pause");
      b.answered(12_000);
      assert.equal(b.at.working.textContent, words);
      assert.equal(b.all("steer").length, 2);
      b.told(result(2, "already"));
      assert.equal(b.said, "Already skipped.");
      assert.equal(b.at.working.textContent, "Pausing…");
      b.pass(2 * GAP);
      b.told(result(3, "done"));
    } else b.told(result(1, id === "clear" ? "cleared" : "done"));
    assert.equal(b.at.working.textContent, "");
  }
});

test("a waiting steer stays visible behind an Add and disappears if permission is lost", () => {
  const b = steering().searched("Acre");
  b.tap("found", 0);
  press(b, "skip");
  assert.equal(b.at.working?.textContent, "Skipping…");
  b.told(shared(3, { steer: false }));
  assert.equal(b.at.working.textContent, "");
});

test("unheard Clear is dropped on return, whether numbered, unsent or behind another change", () => {
  for (const when of ["numbered", "unsent", "queued"]) {
    const b = steering();
    if (when === "queued") press(b, "skip");
    clearQueue(b);
    if (when !== "unsent") b.pass(GAP);
    const before = b.all("steer").filter(it => it.do.clear);
    assert.equal(before.length, when === "numbered" ? 1 : 0);
    b.closed();
    b.nextLine(2_000);
    b.welcomed("p2", "Sam", { next: when === "queued" ? 2 : 1 });
    b.told(shared(3));
    b.pass(3 * GAP);
    assert.equal(b.said, "That didn't go through. Try again.");
    assert.deepEqual(b.all("steer").filter(it => it.do.clear), before);
    if (when === "queued") b.told(result(1, "skipped"));
    press(b, "pause");
    b.pass(2 * GAP);
    assert.deepEqual(b.all("steer").at(-1).do, { pause: { song: "s" } });
    assert.equal(b.all("steer").at(-1).n, when === "queued" ? 2 : 1);
  }
});

test("a Clear heard before the line dropped is read back exactly once and never sent again", () => {
  const b = steering();
  clearQueue(b);
  b.pass(GAP);
  b.closed();
  b.nextLine(2_000);
  b.welcomed("p2", "Sam", { next: 2 });
  b.told(shared(3, { queue: [] }));
  b.pass(3 * GAP);
  assert.deepEqual(b.all("read"), [{ n: 1 }]);
  assert.deepEqual(b.all("steer").map(it => it.do), [{ clear: {} }]);
  b.told({ pending: { n: 1 } });
  b.answered(3_000);
  assert.equal(b.at.working?.textContent, "Clearing…");
  assert.equal(b.all("steer").length, 1);
  assert.equal(b.said, "Connected again.");
  b.told(result(1, "cleared"));
  assert.equal(b.said, "Queue cleared.");
  assert.equal(b.at.working.textContent, "");
});

test("a hidden welcome speaks no steering words and waits for a visible return to settle Clear", () => {
  for (const next of [1, 2]) {
    const b = steering();
    clearQueue(b);
    b.pass(GAP);
    b.closed();
    b.nextLine(2_000);
    b.opened();
    b.hide();
    b.welcomed("p2", "Sam", { next });
    assert.equal(b.line.closes, 1);
    assert.deepEqual(b.line.said.map(word => Object.keys(word)), [["resume"]]);
    b.pass(180_000);
    assert.equal(b.sockets.length, 2);
    b.hide(false);
    b.nextLine(2_000);
    b.welcomed("p3", "Sam", { next });
    b.told(shared(3));
    b.pass(4 * GAP);
    assert.equal(b.all("steer").length, 1);
    assert.deepEqual(b.all("read"), next === 2 ? [{ n: 1 }] : []);
    if (next === 1) assert.equal(b.said, "That didn't go through. Try again.");
  }
});

test("missing or non-list queue and later are empty and the next view still works", () => {
  const b = steering().searched("Glade");
  for (const [i, value] of [undefined, null, false, 4, "bad", {}].entries()) {
    b.told(shared(3 + 2 * i, { queue: value, later: [pick("Reed")], more: 8 }));
    assert.equal(b.at.picks.children.length, 0);
    assert.equal(b.at.later.children.length, 1);
    b.told(shared(4 + 2 * i, { later: value }));
    assert.equal(b.at.picks.children.length, 4);
    assert.equal(b.at.later.children.length, 0);
    assert.equal(b.at.room.textContent, "1 of your 5 songs waiting.");
  }
});

test("invalid repeat modes never produce a frame", () => {
  const b = steering();
  for (const [i, repeat] of [undefined, null, "bad", "constructor", "__proto__", ["all"]].entries()) {
    b.told(shared(i + 3, { repeat }));
    b.at.repeat.onclick();
    b.pass(GAP);
    assert.deepEqual(b.all("steer"), []);
  }
  b.told(shared(10));
  press(b, "repeat");
  b.pass(2 * GAP);
  assert.deepEqual(b.all("steer")[0].do, { repeat: { mode: "all" } });
});

test("a view of the same song during a seek leaves the thumb and its original target alone", () => {
  const b = steering();
  const seek = control(b, "seek");
  seek.onpointerdown();
  seek.value = "78000";
  seek.oninput();
  b.told(shared(3, { now: playing({ position_ms: 14500, sounding: false }) }));
  b.answered(1_000);
  assert.equal(+seek.value, 78_000);
  assert.equal(b.at.elapsed.textContent, "1:18");
  seek.onchange();
  sent(b, { seek: { song: "s", to_ms: 78_000 } });
  assert.equal(+seek.value, 14_500);
});

test("only a changed song reports why a drag was cancelled", () => {
  for (const why of ["song", "stall", "browser"]) {
    const b = steering();
    const seek = control(b, "seek");
    const was = b.said;
    seek.onpointerdown();
    seek.value = "76000";
    seek.oninput();
    if (why === "song") b.told(shared(3, { now: playing({ song: "t" }) }));
    if (why === "browser") seek.onpointercancel();
    if (why === "stall") {
      b.pass(4_500);
      assert.equal(b.said, "Reconnecting…");
      b.told({ beat: {} });
    }
    seek.onchange();
    sent(b);
    assert.equal(b.said, why === "song" ? "That song has ended." : why === "stall" ? "" : was);
  }
});

test("row 100 cannot move down into the unshown stretch", () => {
  const queue = Array.from({ length: 100 }, (_, i) => hostSong("Twilight " + i));
  const b = steering({ queue, more: 37, later: [pick("Field")] });
  const last = menu(b, 99);
  const down = action(last, "Move down");
  assert.ok(down.disabled);
  down.onclick();
  sent(b);
  action(last, "Move up").onclick();
  sent(b, { move: { entry: queue[99].entry, after: queue[97].entry } });
});

test("transport and row buttons use manipulation for touch", () => {
  assert.match(PAGE.match(/<style>([\s\S]*)<\/style>/)[1], /#transport button, li button\s*\{\s*touch-action: manipulation;/);
});

test("a Clear above the welcome's next number is also unheard and cannot fire on return", () => {
  const b = steering();
  press(b, "skip");
  b.pass(GAP);
  b.told(result(1, "already"));
  clearQueue(b);
  b.pass(GAP);
  assert.equal(b.all("steer")[1].n, 2);
  b.closed();
  b.nextLine(2_000);
  b.welcomed("p2", "Sam", { next: 1 });
  b.told(shared(3));
  b.answered(12_000);
  assert.deepEqual(b.all("read"), []);
  assert.deepEqual(b.line.said.filter(it => it.steer), []);
  assert.equal(b.at.working.textContent, "");
});

test("an expired Clear answer leaves the new view and the same uncertainty as an expired Add", () => {
  const b = steering();
  clearQueue(b);
  b.pass(GAP);
  b.hide();
  b.closed();
  b.sleep(180_000);
  b.hide(false);
  b.nextLine(2_000);
  b.welcomed("p2", "Sam", { next: 2 });
  b.told(shared(3, { queue: [pick("Hillrose")] }));
  b.pass(3 * GAP);
  assert.deepEqual(b.all("read"), [{ n: 1 }]);
  assert.equal(b.said, "Connected again.");
  b.told({ no: { why: "read_again", n: 1 } });
  assert.equal(b.said, "The host's player didn't say whether that was done. Look at the list before you try again.");
  assert.equal(b.at.working.textContent, "");
  assert.match(b.at.picks.textContent, /Hillrose/);
  b.answered(12_000);
  assert.deepEqual(b.all("steer").map(it => it.do), [{ clear: {} }]);
  assert.deepEqual(b.all("read"), [{ n: 1 }, { n: null }]);
  press(b, "pause");
  b.pass(2 * GAP);
  assert.equal(b.all("steer")[1].n, 2);
});

test("a suspended phone waking on the same socket retires an unsent Clear without a number", () => {
  const b = steering();
  clearQueue(b);
  b.hide();
  b.sleep(180_000);
  b.hide(false);
  b.pass(GAP);
  assert.equal(b.sockets.length, 1);
  assert.deepEqual(b.all("steer"), []);
  assert.equal(b.said, "That didn't go through. Try again.");
  assert.equal(b.at.working.textContent, "");
  press(b, "skip");
  sent(b, { skip: { song: "s" } });
});

test("even a brief hide cancels Clear behind another action and the following steer goes", () => {
  const b = steering();
  press(b, "skip");
  clearQueue(b);
  press(b, "pause");
  b.hide();
  b.hide(false);
  b.pass(GAP);
  b.told(result(1, "skipped"));
  sent(b, { skip: { song: "s" } }, { pause: { song: "s" } });
  assert.equal(b.said, "That didn't go through. Try again.");
});

test("an unsent Clear expires after 30 seconds even without a hide or a reconnection", () => {
  const b = steering();
  clearQueue(b);
  b.sleep(30_001);
  b.pass(0);
  assert.deepEqual(b.all("steer"), []);
  assert.equal(b.said, "That didn't go through. Try again.");
  b.told({ beat: {} });
  clearQueue(b);
  sent(b, { clear: {} });
});

test("an ordinary Clear waits for the frame gap and the 30 second limit is inclusive", () => {
  for (const delay of [GAP, 30_000]) {
    const b = steering();
    clearQueue(b);
    b.pass(GAP - 1);
    assert.deepEqual(b.all("steer"), []);
    b.sleep(delay - GAP + 1);
    b.pass(0);
    assert.deepEqual(b.all("steer"), [{ n: 1, run: "r", generation: 1, revision: 12, do: { clear: {} } }]);
  }
});

test("a stalled menu closes when recovery removes its row and cannot act on the replacement", () => {
  const b = steering();
  const row = menu(b, 1);
  const remove = action(row, "Remove");
  b.pass(4_500);
  assert.equal(b.said, "Reconnecting…");
  assert.ok(!row.menu.hidden && remove.disabled);
  b.told(shared(3, { queue: [order[0], pick("Leaf", 2)] }));
  assert.ok(!row.isConnected && row.menu.hidden);
  assert.equal(action(b.at.picks.children[1], "⋯").attributes["aria-expanded"], "false");
  remove.onclick();
  sent(b);
});

test("an open Clear question uses the revision received on recovery, frozen at confirmation", () => {
  const b = steering();
  press(b, "clear");
  b.pass(4_500);
  assert.ok(!b.at.question.hidden && b.at.confirm.disabled);
  b.told(shared(3, { revision: 67, queue: [...order, pick("Cove")] }));
  assert.ok(!b.at.question.hidden);
  press(b, "confirm");
  b.told(shared(4, { revision: 68 }));
  b.pass(2 * GAP);
  assert.deepEqual(b.all("steer"), [{ n: 1, run: "r", generation: 1, revision: 67, do: { clear: {} } }]);
});

test("reading back a successful earlier steer keeps the retired Clear notice for its ordinary time", () => {
  const b = steering();
  press(b, "skip");
  clearQueue(b);
  b.pass(GAP);
  b.closed();
  b.nextLine(2_000);
  b.welcomed("p2", "Sam", { next: 2 });
  b.told(shared(3));
  b.pass(3 * GAP);
  assert.deepEqual(b.all("read"), [{ n: 1 }]);
  assert.equal(b.said, "That didn't go through. Try again.");
  b.told(result(1, "skipped"));
  b.answered(8_000);
  assert.equal(b.said, "That didn't go through. Try again.");
  b.answered(200);
  assert.equal(b.said, "");
  assert.deepEqual(b.all("steer").map(it => it.do), [{ skip: { song: "s" } }]);
});

// ----- Open in Nexus Music ---------------------------------------------------------------------

const PIXEL = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Mobile Safari/537.36";
const ANDROID = [
  PIXEL,
  "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36",
  "Mozilla/5.0 (Android 15; Mobile; rv:146.0) Gecko/146.0 Firefox/146.0",
  "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/29.0 Chrome/136.0.0.0 Mobile Safari/537.36",
];
const OTHERS = [
  "",
  "Mozilla/5.0 (iPhone; CPU iPhone OS 18_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Mobile/15E148 Safari/604.1",
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36",
  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36",
  // Shown inside another app, which may put an error in the page's place.
  "Mozilla/5.0 (Linux; Android 15; Pixel 7 Build/AP4A.250105.002; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/145.0.0.0 Mobile Safari/537.36",
];
const FALLBACK = "https%3A%2F%2Fjams.example.org%2Fjam%2F" + "0a".repeat(24) + "%23here";

test("an Android browser is offered the app, by an address for it alone, and nobody else is", () => {
  for (const agent of ANDROID) {
    const b = new Browser({ opens: true, agent });
    assert.ok(b.atDoor && !b.at.app.hidden && b.at.noapp.hidden, agent);
    assert.equal(b.at.app.href, "intent://jams.example.org" + PATH + "#Intent;scheme=nexusmusic;package=org.medianexus.music;S.browser_fallback_url=" + FALLBACK + ";end");
  }
  for (const agent of OTHERS) {
    const b = new Browser({ opens: true, agent });
    assert.ok(b.atDoor && b.at.app.hidden && b.at.noapp.hidden, agent);
    assert.equal(b.at.app.href, undefined);
  }
});

test("not switched on, there is nothing of the app in the page", () => {
  assert.doesNotMatch(PAGE, /intent:|nexusmusic|Nexus Music|Android|"app"|"noapp"/);
  const b = new Browser({ agent: PIXEL });
  assert.ok(b.atDoor && b.at.app === undefined);
});

// Where nothing opens the person must not be left wondering: the line is there whichever browser.
test("a press on it says what to do if nothing opens, joins nothing, and Join is as it was", () => {
  const b = new Browser({ opens: true, agent: PIXEL });
  b.at.name.value = "Sam";
  b.at.app.onclick();
  assert.ok(!b.at.noapp.hidden && !b.at.app.hidden);
  b.pass(60_000);
  assert.equal(b.sockets.length, 0);
  assert.deepEqual(b.kept, {});
  assert.ok(b.atDoor);
  b.press("Sam");
  b.welcomed();
  assert.ok(b.inside);
});

test("come back to because nothing opened, the page says so and is otherwise the same", () => {
  const b = new Browser({ opens: true, agent: PIXEL, hash: "#here" });
  assert.ok(b.atDoor && !b.at.app.hidden && !b.at.noapp.hidden);
  b.press("Sam");
  assert.equal(b.line.address, "wss://jams.example.org" + PATH + "/live");
  b.welcomed();
  assert.ok(b.inside);
  assert.deepEqual(Object.keys(b.kept), [SHELF]);
  // For another browser it is an address like any other; and so is any other word there.
  for (const about of [{ agent: OTHERS[1], hash: "#here" }, { agent: PIXEL, hash: "#elsewhere" }]) assert.ok(new Browser({ opens: true, ...about }).at.noapp.hidden);
});

// Chrome loads a page anew, with an empty box, where a press leads to the very address it is at.
test("no press on it leads to the address the page is at, or is on its way to: what was typed stays", () => {
  const at = "https://jams.example.org" + PATH;
  /** Pressed: where the browser goes if nothing opens. The address itself changes a moment later. */
  const pressed = b => {
    b.at.app.onclick();
    assert.match(b.at.app.href, /^intent:\/\/jams\.example\.org\/jam\/(0a){24}#Intent;scheme=nexusmusic;package=org\.medianexus\.music;S\.browser_fallback_url=[^;]+;end$/, "the app is asked for at every press");
    const back = decodeURIComponent(b.at.app.href.match(/browser_fallback_url=([^;]+);/)[1]);
    assert.ok(back.startsWith(at + "#"), "this very page: " + back);
    return back.slice(at.length);
  };
  const fresh = hash => {
    const b = new Browser({ opens: true, agent: PIXEL, hash });
    b.at.name.value = "Sam";
    return b;
  };
  for (const hash of ["", "#here", "#elsewhere"]) {
    // One after another, each arrived before the next.
    const slow = fresh(hash), been = [hash];
    for (let nth = 1; nth <= 6; nth += 1) {
      const to = pressed(slow);
      assert.notEqual(to, slow.location.hash, `${hash}, press ${nth}`);
      slow.location.hash = to;
      been.push(to);
      // Wherever it stands now, a page loaded there says that nothing opened.
      assert.ok(!fresh(to).at.noapp.hidden, to);
    }
    // Two at once, before the first has arrived.
    const quick = fresh(hash), first = pressed(quick), second = pressed(quick);
    assert.ok(first !== hash && second !== hash && first !== second, `${hash}: ${first}, ${second}`);
    // Pressed, back, and pressed again.
    for (const back of been.slice(0, -1)) {
      slow.location.hash = back;
      assert.notEqual(pressed(slow), back, `back at ${back}`);
    }
    assert.equal(slow.at.name.value, "Sam");
    assert.ok(slow.atDoor && slow.sockets.length === 0);
  }
});

// It is part of the door, and goes and comes with it; and not while a Join is on its way, or one
// person might come in twice.
test("the app is offered at the door alone", () => {
  assert.match(PAGE.match(/<form id="door"[\s\S]*?<\/form>/)[0], /<button id="join" class="main">Join<\/button>\n<p id="kept"/);
  assert.equal(PAGE.split('<p id="kept"').length, 2);
  assert.match(OPEN, /#join:disabled ~ #app \{ display: none; \}/);
  const b = new Browser({ opens: true, agent: PIXEL });
  b.press("Sam");
  assert.ok(b.at.join.disabled);
  b.opened();
  b.told(no("name"));
  assert.ok(b.atDoor && !b.at.app.hidden, "refused, it is there again");
});
