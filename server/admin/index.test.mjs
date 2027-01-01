import assert from "node:assert/strict";
import { createHash, webcrypto } from "node:crypto";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";

const html = readFileSync(new URL("./index.html", import.meta.url), "utf8");
const route = readFileSync(new URL("../src/admin.rs", import.meta.url), "utf8");
const script = html.match(/<script>([\s\S]*?)<\/script>/)[1];
const style = html.match(/<style>([\s\S]*?)<\/style>/)[1];

function memoryStorage(initial = {}) {
  const items = new Map(Object.entries(initial));
  return {
    items,
    getItem: key => items.has(key) ? items.get(key) : null,
    setItem: (key, value) => { items.set(key, String(value)); },
    removeItem: key => { items.delete(key); },
  };
}

function loadPage(fetch, { origin = "https://owner.example.test:8443", sessionStorage, localStorage, apps } = {}) {
  const elements = new Map();
  const windowEvents = new Map();
  const documentEvents = new Map();
  const timers = [];
  const copied = [];
  const fields = {
    signin: ["email", "password"], "grant-form": ["grant-password"],
    "create-form": ["create-email", "create-name", "create-aurral-user", "create-music-user", "create-music-password"],
    "aurral-form": ["aurral-user", "aurral-password"], "address-form": ["new-address"],
    "setup-form": ["setup-code", "setup-name", "setup-email", "setup-password", "setup-confirm"], "music-login-form": ["music-user", "music-password"],
  };
  const node = (tag, id) => ({
    tag, id, value: "", disabled: false, hidden: ["admin", "resume-view"].includes(id), open: false,
    events: new Map(), childNodes: [],
    get children() { return this.childNodes.filter(child => typeof child !== "string"); },
    get textContent() { return this.childNodes.map(child => typeof child === "string" ? child : child.textContent).join(""); },
    set textContent(text) { this.childNodes = [text]; },
    append(...children) { this.childNodes.push(...children); },
    replaceChildren(...children) { this.childNodes = children; },
    addEventListener(name, handler) { this.events.set(name, handler); },
    remove() {
      for (const parent of elements.values()) {
        parent.childNodes = parent.childNodes.filter(child => child !== this);
      }
    },
    reset() {
      for (const key of fields[id] ?? []) {
        if (elements.has(key)) elements.get(key).value = "";
      }
    },
    focus() { context.document.activeElement = this; },
    showModal() { this.open = true; this.opener = context.document.activeElement; },
    close() {
      this.open = false;
      /* As a browser does: focus goes back to what had it when the dialog opened. */
      if (this.opener) context.document.activeElement = this.opener;
    },
    set innerHTML(_) { assert.fail("Untrusted text reached innerHTML"); },
    set outerHTML(_) { assert.fail("Untrusted text reached outerHTML"); },
    insertAdjacentHTML() { assert.fail("Untrusted text reached insertAdjacentHTML"); },
    setAttribute() { assert.fail("Untrusted text reached setAttribute"); },
  });
  const from = id => {
    if (!elements.has(id)) elements.set(id, node(null, id));
    return elements.get(id);
  };
  let currentTime = Date.now();
  const context = {
    document: {
      hidden: false,
      addEventListener(name, handler) { documentEvents.set(name, handler); },
      write() { assert.fail("Untrusted text reached document.write"); },
      writeln() { assert.fail("Untrusted text reached document.writeln"); },
      getElementById: from,
      createElement(tag) {
        assert.ok(["li", "details", "summary", "div", "button", "span", "p", "option", "strong", "meter", "bdi", "section", "h3", "ul"].includes(tag), tag);
        return node(tag);
      },
    },
    window: {
      location: { origin, hash: "" },
      addEventListener(name, handler) { windowEvents.set(name, handler); },
      sessionStorage,
      localStorage,
    },
    navigator: { clipboard: { async writeText(text) { copied.push(text); } } },
    crypto: webcrypto,
    setTimeout(fn, delay) { timers.push({ fn, delay, active: true }); return timers.length; },
    clearTimeout(id) {
      if (timers[id - 1]) timers[id - 1].active = false;
    },
    TextDecoder,
    TextEncoder,
    URL,
    Date: class extends Date { static now() { return currentTime; } },
    AbortController,
    fetch,
  };
  const instrumentation = "globalThis.forTest = { parseReply, typedCode, hasDraft: () => draft !== null, control: key => controls.get(key) };";
  from("delete-aurral").checked = false;
  /* What a server with NEXUS_ADMIN_ORIGIN writes into the page: the apps' address. */
  from("apps-address").content = apps ?? "";
  from("listening-days").value = "30";
  from("listening-top").value = "artists";
  runInNewContext(script.replace(/\}\)\(\);\s*$/, instrumentation + "})();"), context);
  const findButton = (node, label) => {
    if (node.tag === "button" && node.textContent === label) return node;
    for (const child of node.children) {
      const found = findButton(child, label);
      if (found) return found;
    }
  };
  const findSwitch = (node, name) => {
    if (node.tag === "button" && node.role === "switch" && name.test(node.ariaLabel)) return node;
    for (const child of node.children) {
      const found = findSwitch(child, name);
      if (found) return found;
    }
  };
  return {
    from,
    /* A switch inside `container`, by its accessible name. */
    switchIn(container, name) { return findSwitch(from(container), name); },
    /* Press the switch, which must stand at `checked` before. */
    flip(container, name, checked) {
      const control = findSwitch(from(container), name);
      assert.ok(control, String(name));
      assert.equal(control.ariaChecked, String(checked), "the switch shows the saved setting");
      return control.events.get("click")();
    },
    containsInDom(text) {
      return Array.from(elements.values()).some(element => element.textContent.includes(text) || element.value.includes(text));
    },
    windowEvents,
    documentEvents,
    copied,
    context,
    focusOn(node) {
      node.focus();
      documentEvents.get("focusin")({ target: node });
    },
    window: context.window,
    go(area) {
      context.window.location.hash = "#" + area;
      windowEvents.get("hashchange")();
    },
    setHidden(hidden) {
      context.document.hidden = hidden;
      documentEvents.get("visibilitychange")();
    },
    fireIdleTimer() {
      const timer = timers.find(timer => timer.active && timer.delay === 30_000);
      assert.ok(timer, "idle check scheduled");
      timer.active = false;
      timer.fn();
    },
    pendingTimers() { return timers.filter(timer => timer.active).map(timer => timer.delay); },
    fire(delay) {
      const timer = timers.find(timer => timer.active && timer.delay === delay);
      assert.ok(timer, "a timer of " + delay + " ms");
      timer.active = false;
      return timer.fn();
    },
    button(container, label) { return findButton(from(container), label); },
    advance(ms) { currentTime += ms; },
    submit(id, values = {}) {
      for (const [field, value] of Object.entries(values)) from(field).value = value;
      return from(id).events.get("submit")({ preventDefault() {} });
    },
    click(id) { return from(id).events.get("click")(); },
    input(id, value) {
      from(id).value = value;
      return from(id).events.get("input")();
    },
    change(id, value) {
      from(id).value = value;
      return from(id).events.get("change")();
    },
    press(container, label) {
      const button = findButton(from(container), label);
      assert.ok(button, label);
      return button.events.get("click")();
    },
    ...context.forTest,
    async signIn(email, password) {
      from("email").value = email;
      from("password").value = password;
      await from("signin").events.get("submit")({ preventDefault() {} });
    },
  };
}

test("CSP grants match exactly the inline script and stylesheet", () => {
  for (const [type, content] of [["script", script], ["style", style]]) {
    const digest = createHash("sha256").update(content).digest("base64");
    assert.ok(route.includes(type + "-src 'sha256-" + digest + "'"));
  }
  assert.doesNotMatch(html, /\son[a-z]+\s*=/i);
  assert.doesNotMatch(html, /\/\//);
  assert.match(route, /require-trusted-types-for 'script'; trusted-types 'none'/);
  assert.doesNotMatch(script, /\b(?:innerHTML|outerHTML|insertAdjacentHTML|setAttribute|write|writeln|eval|Function)\s*(?:[=(]|\()/);
});

test("submit uses the page sign-in marker and explains a wrong password", async () => {
  const page = loadPage(async (path, options) => {
    assert.equal(path, "/nexus/api/signin");
    assert.equal(options.credentials, "same-origin");
    assert.equal(options.redirect, "error");
    assert.equal(options.cache, "no-store");
    assert.equal(options.headers["Content-Type"], "application/json");
    assert.equal(options.headers["X-Nexus-Admin"], "1");
    assert.equal(options.headers.Authorization, undefined);
    const body = JSON.parse(options.body);
    assert.match(body.device_secret, /^[0-9a-f]{64}$/);
    assert.deepEqual(body.credential, { password: {
      email: "sample@example.test", password: "example admin password",
    } });
    return new Response(JSON.stringify({ refused: { not_allowed: "wrong_login" } }), { status: 403 });
  });
  await page.signIn("sample@example.test", "example admin password");
  assert.match(page.from("status").textContent, /^That email or password is not right/);
  assert.equal(page.from("password").value, "");
  /* A2: as in the apps, a refused sign-in keeps the email (it is no secret), so only the password is typed again. */
  assert.equal(page.from("email").value, "sample@example.test");
  assert.equal(page.context.document.activeElement, page.from("password"));
  assert.equal(page.from("admin").hidden, true);
  page.windowEvents.get("pagehide")();
  assert.equal(page.from("email").value, "", "leaving the page still clears it");
});

test("sign-in identity is rendered literally and cleared on sign-out", async () => {
  const email = "<script>example()</script>@example.test";
  const token = "14".repeat(32);
  const response = '{"done":{"result":{"person":{"id":7,"email":' +
    JSON.stringify(email) + ',"admin":true},"session_id":17,"session":"' + token +
    '","music":"none_set_yet","restore":18446744073709551615},' +
    '"receipt":{"stamp":{"account":7,"restore":18446744073709551615}}}}';
  const page = loadPage(async (path, options) => {
    if (path === "/nexus/api/signin") return new Response(response, { status: 200 });
    if (path !== "/nexus/api/signout") return new Response(null, { status: 503 });
    assert.equal(options.headers.Authorization, "Bearer " + token);
    assert.match(options.body, /"restore":18446744073709551615/);
    assert.equal(JSON.parse(options.body).revoke, null);
    return new Response('{"done":{"result":{}}}', { status: 200 });
  });
  await page.signIn(email, "example admin password");
  assert.equal(page.from("admin").hidden, false);
  assert.equal(page.from("identity").textContent, email);
  await page.from("signout").events.get("click")();
  assert.equal(page.from("identity").textContent, "");
  assert.equal(page.from("admin").hidden, true);
  assert.equal(page.from("status").textContent, "Signed out.");
});

test("whole JSON rejects duplicate keys, too much nesting and invalid Unicode", () => {
  const page = loadPage(() => assert.fail("No fetch expected"));
  assert.throws(() => page.parseReply('{"a": 1,"\\u0061":2}'));
  assert.throws(() => page.parseReply("[".repeat(17) + "0" + "]".repeat(17)));
  assert.throws(() => page.parseReply('{"ignored":"\\ud800"}'));
  assert.throws(() => page.parseReply('{"incomplete":'));
  assert.equal(page.parseReply('{"value":18446744073709551615}').value, 18446744073709551615n);
});

test("authorized reads render text and paginate losslessly", async () => {
  const token = "39".repeat(32);
  const injected = "<script>sample()</script>";
  const requests = [];
  const done = result => new Response(JSON.stringify({ done: result }));
  const page = loadPage(async (path, options) => {
    if (path === "/nexus/api/signin") {
      assert.equal(options.headers["X-Nexus-Admin"], "1");
      return done({
        result: { person: { id: 1, email: "owner@example.test", admin: true }, session: token, session_id: 17,
          music: "none_set_yet", restore: 2 },
        receipt: { stamp: { account: 1, restore: 2 } },
      });
    }
    requests.push([path, options]);
    if (path === "/nexus/api/admin/accounts") {
      const after = JSON.parse(options.body).after;
      return after === null ?
        new Response('{"done":{"rows":[{"id":18446744073709551614,"email":"one@example.test",' +
          '"name":' + JSON.stringify(injected) + ',"admin":false,"enabled":true,"requests_enabled":true,"music":"none_set"}],"more":true}}') :
        new Response('{"done":{"rows":[{"id":18446744073709551615,"email":"two@example.test",' +
          '"name":"Two","admin":false,"enabled":true,"requests_enabled":false,"music":"type_again"}],"more":false}}');
    }
    if (path === "/nexus/api/admin/devices") {
      return new Response('{"done":{"rows":[{"account":18446744073709551614,"device":4,"name":' + JSON.stringify(injected) +
        ',"kind":"phone","app_version":"1.2.3","last_seen_ms":0,"session":null,"page":false}],"more":false}}');
    }
    if (path === "/nexus/api/admin/music-server") return done({ internal: injected, public: injected });
    if (path === "/nexus/api/admin/diagnostics-default") return done({ enabled: true });
    if (path === "/nexus/api/admin/check-music-server") return done({ target: "server", reach: "music_server" });
    throw new Error("Unexpected request " + path);
  });

  await page.signIn("owner@example.test", "example admin password");
  await new Promise(setImmediate);
  assert.equal(requests.length, 6);
  assert.equal(requests.find(([path]) => path === "/nexus/api/admin/check-music-server")[1].headers["X-Nexus-Passive"], "1");
  for (const [, options] of requests) {
    assert.equal(options.headers.Authorization, "Bearer " + token);
    assert.deepEqual(JSON.parse(options.body).head, { speaks: [2, 2], restore: 2 });
  }
  assert.ok(page.from("accounts-list").children[0].textContent.includes(injected));
  assert.equal(page.from("accounts-list").children[0].textContent.split(injected).length, 3, "the name and the device");
  assert.equal(page.from("music-internal").textContent, injected);
  assert.equal(page.from("music-public").textContent, injected);
  assert.equal(page.from("diagnostics-status").textContent, "On. A new device sends reports unless its owner switches them off in the app.");
  assert.equal(page.from("diagnostics-toggle").ariaChecked, "true");
  assert.equal(page.from("requests-list").children.length, 1);
  assert.equal(page.from("accounts-more").hidden, false);
  await page.click("requests-more");
  assert.match(requests.at(-1)[1].body, /"after":18446744073709551614/);
  assert.equal(page.from("accounts-list").children.length, 2);
  assert.equal(page.from("requests-list").children.length, 2);
  assert.equal(page.from("accounts-more").hidden, true);
  page.windowEvents.get("pagehide")();
  assert.equal(page.from("admin").hidden, true);
  assert.equal(page.from("accounts-list").children.length, 0);
  assert.equal(page.from("music-internal").textContent, "");
});

const testAddress = "https:" + "/" + "/music.example.test";
const internalAddress = "http:" + "/" + "/music-inside.test:4533";
const encodedToken = "39".repeat(32);
const adminPassword = "only an example administrator password";
const typedMusicPassword = "not a real music password";
const code = "01AB234CDE56";
const settle = () => new Promise(setImmediate);

function adminStandIn() {
  const calls = [];
  let pendingGrant = null;
  let grantCount = 0;
  let nextRefusal;
  let nextCode = code;
  let enabled = true;
  let canRequest = true;
  let isAdmin = false;
  let hasAccount = true;
  let publicAddress = testAddress;
  let diagnostics = true;
  let hasSession = true;
  let aurralName = null;
  let music = "set";
  let aurralFailure = null;
  let aurralJobs = [];
  const id = "18446744073709551615";
  const answer = (result, status = 200) => new Response(JSON.stringify(result), { status });
  const done = result => answer({ done: result });
  const parse = raw => JSON.parse(raw.replace(/:\s*(\d{16,})(?=[,}])/g, ':"$1"'));
  const fetch = async (path, options) => {
    if (path === "/nexus/api/signin") {
      assert.equal(options.headers["X-Nexus-Admin"], "1");
      return done({
        result: { person: { id: 1, email: "owner@example.test", admin: true }, session: encodedToken, session_id: 17,
          music: "none_set_yet", restore: 2 },
        receipt: { stamp: { account: 1, restore: 2 } },
      });
    }
    if (path === "/nexus/api/signout") return done({ result: {} });
    assert.equal(options.headers.Authorization, "Bearer " + encodedToken);
    assert.equal(options.headers["X-Nexus-Admin"], "1");
    assert.equal(options.credentials, "same-origin");
    assert.equal(options.cache, "no-store");
    const data = parse(options.body);
    assert.deepEqual(data.head, { speaks: [2, 2], restore: 2 });
    if (path === "/nexus/api/admin/accounts") {
      const row = JSON.stringify({
        name: "Pat <script>sample()</script>", email: "pat@example.test", enabled,
        admin: isAdmin, requests_enabled: canRequest, music,
      });
      return new Response('{"done":{"rows":' + (hasAccount ? '[{"id":' + id + ',' + row.slice(1) + ']' : "[]") + ',"more":false}}');
    }
    if (path === "/nexus/api/admin/devices") {
      return new Response('{"done":{"rows":[{"account":' + id +
        ',"device":19,"name":"Pat’s phone","kind":"phone","app_version":"1.2.3","last_seen_ms":0,"page":false,"session":' +
        (hasSession ? "23" : "null") + '}],"more":false}}');
    }
    if (path === "/nexus/api/admin/music-server") return done({ internal: internalAddress, public: publicAddress });
    if (path === "/nexus/api/admin/music-admin") return done({ name: aurralName, pending: aurralJobs, available: Boolean(aurralName) });
    if (path === "/nexus/api/admin/diagnostics-default") return done({ enabled: diagnostics });
    if (path === "/nexus/api/admin/grant") {
      calls.push({ phase: "grant", request_id: data.change.request_id, action: data.change.action });
      if (nextRefusal) {
        const refusal = nextRefusal;
        nextRefusal = undefined;
        return answer({ refused: { not_allowed: refusal } }, 403);
      }
      if (data.password !== adminPassword) return answer({ refused: { not_allowed: "wrong_password" } }, 403);
      const secret = (++grantCount).toString(16).padStart(64, "0");
      pendingGrant = { secret, ...data.change };
      return done({ grant: secret });
    }
    if (path === "/nexus/api/admin/asks") {
      assert.deepEqual(data.call, { sources: {} });
      return done({ sources: { lossy: true, youtube: false } });
    }
    let action = path.split("/").at(-1).replaceAll("-", "_");
    if (action === "change_music_admin") action = "music";
    const target = {
      create_account: () => data.change.email,
      delete_account: () => data.change.account,
      delete_removed_history: () => data.change.listener,
      reset_password: () => data.change.account,
      set_music_login: () => data.change.account,
      set_music_server: () => data.change.public,
    }[action]?.() ?? data.change;
    assert.ok(pendingGrant, "Each mutation must have its own grant");
    assert.equal(data.grant, pendingGrant.secret);
    assert.equal(data.request_id, pendingGrant.request_id);
    assert.deepEqual(pendingGrant.action, { [action]: target });
    pendingGrant = null;
    calls.push({ phase: "change", action, payload: data.change });
    if (action === "set_account_enabled") enabled = data.change.enabled;
    if (action === "set_requests_enabled") canRequest = data.change.enabled;
    if (action === "set_admin") isAdmin = data.change.admin;
    if (action === "set_music_server") publicAddress = data.change.public;
    if (action === "set_diagnostics_default") diagnostics = data.change.enabled;
    if (action === "force_out") hasSession = false;
    if (action === "delete_account") hasAccount = false;
    if (action === "set_music_login" && data.change.password !== typedMusicPassword) {
      return answer({ refused: { not_allowed: "music_login_refused" } }, 403);
    }
    if (action === "music") {
      const change = data.change;
      const problem = aurralFailure;
      aurralFailure = null;
      if (!problem && change.save) aurralName = change.save.name;
      if (Object.hasOwn(change, "forget")) aurralName = null;
      if (change.abandon) {
        aurralJobs = aurralJobs.map(job => ({ ...job, waiting: false, problem: "abandoned" }));
        return done({ music: "abandoned" });
      }
      if (!problem && (change.add || change.create)) music = "managed";
      if (!problem && change.remove) hasAccount = false;
      if (change.add) return done({ account: 4, code: { issued: nextCode }, music: problem });
      return done({ music: problem });
    }
    if (action === "create_account" || action === "reset_password") {
      const result = { code: nextCode === null ? "already_shown" : { issued: nextCode } };
      if (action === "create_account") result.account = 4;
      return done(result);
    }
    return done({});
  };
  return { fetch, calls, id, refuseNext(reason) { nextRefusal = reason; }, code(value) { nextCode = value; },
    setAurral(name) { aurralName = name; },
    setMusic(state) { music = state; },
    failAurral(reason) { aurralFailure = reason; },
    aurralJobs(rows) { aurralJobs = rows; },
  };
}

test("all changes show a confirmation and spend one grant on the exact wire target", async () => {
  const mock = adminStandIn();
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", "example sign-in password");
  await settle();
  const confirm = async (password) => {
    assert.equal(page.from("grant").open, true);
    const saved = page.submit("grant-form", { "grant-password": password ?? adminPassword });
    assert.equal(page.from("grant-password").value, "");
    await saved;
    await settle();
  };

  page.submit("create-form", { "create-name": "<script>sample()</script>", "create-email": "NEW@EXAMPLE.TEST " });
  assert.match(page.from("grant-summary").textContent, /new@example\.test/);
  await confirm(adminPassword);
  assert.equal(page.from("code-value").textContent, code);
  assert.equal(page.from("code-person").textContent, "Code for <script>sample()</script> (new@example.test)");
  assert.equal(page.from("code-origin").textContent, "https://owner.example.test:8443");
  assert.equal(page.from("new-code").open, true);
  page.click("code-done");
  assert.equal(page.from("code-value").textContent, "");
  assert.equal(page.from("code-person").textContent, "");
  assert.equal(page.from("code-origin").textContent, "");
  assert.equal(page.from("new-code").open, false);
  assert.equal(page.from("create-name").value, "");

  page.press("accounts-list", "Switch account off");
  await confirm();
  page.press("accounts-list", "Switch account on");
  await confirm();
  page.flip("requests-list", /request music$/, true);
  assert.equal(page.from("grant-summary").textContent, "Stop Pat <script>sample()</script> (pat@example.test) requesting music. Requests disappears from their apps.");
  await confirm();
  page.flip("requests-list", /request music$/, false);
  assert.equal(page.from("grant-summary").textContent, "Let Pat <script>sample()</script> (pat@example.test) request music. Requests appears in their apps.");
  await confirm();
  page.flip("accounts-list", /is an administrator$/, false);
  await confirm();
  page.flip("accounts-list", /is an administrator$/, true);
  await confirm();
  mock.code("01AB234CDE57");
  page.press("accounts-list", "Reset password");
  await confirm();
  assert.equal(page.from("code-value").textContent, "01AB234CDE57");
  assert.equal(page.from("code-person").textContent, "Code for Pat <script>sample()</script> (pat@example.test)");
  assert.equal(page.from("code-origin").textContent, "https://owner.example.test:8443");
  page.click("code-done");

  page.press("accounts-list", "Sign this device out");
  assert.match(page.from("grant-note").textContent, /Downloaded music stays/);
  await confirm();
  page.press("accounts-list", "Update their Aurral sign-in");
  page.submit("music-login-form", { "music-user": "Pat", "music-password": typedMusicPassword });
  assert.equal(page.from("music-password").value, "");
  assert.equal(page.from("music-user").value, "");
  assert.equal(page.from("grant-summary").textContent.includes(typedMusicPassword), false);
  await confirm();
  assert.equal(page.from("change-status").textContent, "Their Aurral sign-in works and is saved.");

  page.submit("address-form", { "new-address": "https:miswritten.example.test" });
  assert.equal(page.from("grant").open, false);
  assert.match(page.from("address-error").textContent, /full address, starting with https/);
  const address = testAddress + "/library";
  page.submit("address-form", { "new-address": address });
  assert.ok(page.from("grant-summary").textContent.includes(internalAddress));
  assert.ok(page.from("grant-summary").textContent.includes(address));
  await confirm();
  assert.equal(page.from("music-public").textContent, address);

  page.click("diagnostics-toggle");
  await confirm();

  page.press("accounts-list", "Remove account");
  assert.match(page.from("grant-summary").textContent, /delete their history in the app before you remove them/);
  await confirm();
  assert.equal(page.from("accounts-list").children.length, 0);

  const grants = mock.calls.filter(call => call.phase === "grant");
  const changes = mock.calls.filter(call => call.phase === "change");
  assert.equal(grants.length, changes.length);
  assert.equal(new Set(grants.map(grant => grant.request_id)).size, grants.length);
  assert.deepEqual([...new Set(changes.map(change => change.action))].sort(), [
    "create_account", "delete_account", "force_out", "reset_password", "set_account_enabled", "set_admin",
    "set_diagnostics_default", "set_music_login", "set_music_server", "set_requests_enabled",
  ]);
  assert.deepEqual(changes.find(call => call.action === "force_out").payload, { account: mock.id, device: 19, session: 23 });
  assert.deepEqual(changes.find(call => call.action === "set_music_server").payload, { public: address });
  assert.ok(!JSON.stringify(grants).includes(typedMusicPassword));
});

test("refusals give a next step, cancel does not spend, and expired password asks again", async () => {
  const mock = adminStandIn();
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", "example sign-in password");
  await settle();
  page.click("diagnostics-toggle");
  page.click("grant-cancel");
  assert.equal(mock.calls.length, 0);

  page.click("diagnostics-toggle");
  await page.submit("grant-form", { "grant-password": "wrong" });
  assert.match(page.from("grant-error").textContent, /^That isn’t your Nexus password\./);
  assert.equal(mock.calls.filter(call => call.phase === "change").length, 0);
  page.click("grant-cancel");

  mock.refuseNext("grant_required");
  page.click("diagnostics-toggle");
  await page.submit("grant-form", { "grant-password": adminPassword });
  assert.match(page.from("change-status").textContent, /^Your confirmation has expired\./);
  assert.equal(mock.calls.filter(call => call.phase === "change").length, 0);

  page.click("diagnostics-toggle");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  page.press("accounts-list", "Reset password");
  const asked = mock.calls.length;
  await page.submit("grant-form");
  assert.equal(page.from("grant").open, true, "the password is asked for every change");
  assert.match(page.from("grant-error").textContent, /Type your Nexus password/);
  assert.equal(mock.calls.length, asked);
  mock.code(null);
  await page.submit("grant-form", { "grant-password": adminPassword });
  assert.equal(page.from("code-value").textContent, "");
  assert.match(page.from("change-status").textContent, /already shown/);
  await settle();
  page.press("accounts-list", "Update their Aurral sign-in");
  page.submit("music-login-form", { "music-user": "Pat", "music-password": "wrong music password" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  assert.match(page.from("music-login-error").textContent, /Aurral didn’t accept that user name and password/);
  page.click("music-login-cancel");
  mock.code(code);
  page.submit("create-form", { "create-name": "Example", "create-email": "one@example.test" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  assert.equal(page.from("code-value").textContent, code);
  page.windowEvents.get("pagehide")();
  assert.equal(page.from("code-value").textContent, "");
  assert.equal(page.from("new-code").open, false);
  assert.equal(page.from("music-password").value, "");
  assert.equal(page.from("grant-password").value, "");
  assert.equal(page.from("change-status").textContent, "");
});

test("setup normalizes a grouped code, clears its secret fields, and requires normal sign-in", async () => {
  const page = loadPage(async (path, options) => {
    assert.equal(path, "/nexus/api/set-up");
    assert.equal(options.headers.Authorization, undefined);
    assert.deepEqual(JSON.parse(options.body), {
      code: "01A1ABC23456", email: "owner@example.test", name: "Owner <b>example</b>",
      password: "example setup password for tests",
    });
    return new Response(JSON.stringify({ done: { result: { admin: true } } }));
  });
  assert.equal(page.typedCode(" oia-l abc 234-56 "), "01A1ABC23456");
  for (const code of ["oia\u00a0l-abc23456", "01A1ABC2345U", "01A1ABC2345ſ", "01A1ABC2345", "01A1ABC234567"]) {
    assert.equal(page.typedCode(code), null);
  }
  const request = page.submit("setup-form", {
    "setup-code": "oia-l abc 234-56", "setup-email": "OWNER@example.test",
    "setup-name": "Owner <b>example</b>", "setup-password": "example setup password for tests",
    "setup-confirm": "example setup password for tests",
  });
  assert.equal(page.from("setup-code").value, "");
  assert.equal(page.from("setup-password").value, "");
  assert.equal(page.from("setup-confirm").value, "");
  await request;
  assert.equal(page.from("admin").hidden, true);
  assert.equal(page.from("email").value, "owner@example.test");
  assert.match(page.from("status").textContent, /Sign in with the password/);
});

test("device report text uses its stamped page and clears as soon as the dialog closes", async () => {
  const mock = adminStandIn();
  const report = "<script>sample()</script> Test report";
  const cursors = [];
  const page = loadPage(async (path, options) => {
    if (path !== "/nexus/api/admin/diagnostics") return mock.fetch(path, options);
    const after = JSON.parse(options.body).after;
    cursors.push(after);
    const result = {
      reports: [{ id: after === null ? 5 : 4, account: 2, device: 19, received_ms: 1000, text: report }],
      next: after === null ? 5 : null,
    };
    return new Response(JSON.stringify({ done: { result, receipt: { stamp: { account: 1, restore: 2 } } } }));
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.click("reports-open");
  await settle();
  assert.equal(page.from("report-text").textContent, report);
  assert.equal(page.from("reports-more").hidden, false);
  await page.click("reports-more");
  assert.deepEqual(cursors, [null, 5]);
  assert.equal(page.from("reports-more").hidden, true);
  page.click("reports-close");
  assert.equal(page.from("report-text").textContent, "");
});

test("authentication fields have explicit autocomplete purposes", () => {
  const inputs = [...html.matchAll(/<input\b[^>]*>/g)].map(([input]) => input);
  assert.ok(inputs.every(input => input.includes('autocomplete="')));
  for (const [id, purpose] of Object.entries({
    email: "username", password: "current-password", "setup-code": "one-time-code",
    "music-user": "off", "music-password": "new-password",
  })) {
    assert.ok(inputs.find(input => input.includes('id="' + id + '"')).includes('autocomplete="' + purpose + '"'));
  }
});

test("elapsed inactivity clears the tab, including an open code", async () => {
  const mock = adminStandIn();
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.press("accounts-list", "Reset password");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("code-value").textContent, code);
  page.setHidden(true);
  assert.equal(page.from("admin").hidden, true);
  page.setHidden(false);
  assert.equal(page.from("admin").hidden, false);

  page.advance(30 * 60 * 1000);
  page.fireIdleTimer();
  for (const id of ["identity", "code-value", "code-person", "code-origin", "music-internal", "music-public"]) {
    assert.equal(page.from(id).textContent, "");
  }
  assert.equal(page.from("accounts-list").children.length, 0);
  assert.equal(page.from("new-code").open, false);
  assert.equal(page.from("grant-password").value, "");
  assert.equal(page.from("admin").hidden, true);
  assert.equal(page.from("signin").hidden, false);
  assert.match(page.from("status").textContent, /^Your session has ended/);
});

test("the page checks elapsed time on wake or an action even if no timer ran", async () => {
  for (const wake of [
    page => page.setHidden(false),
    page => page.windowEvents.get("focus")(),
    page => page.windowEvents.get("pageshow")(),
    page => {
      let stopped = false;
      page.documentEvents.get("click")({
        preventDefault() {},
        stopImmediatePropagation() { stopped = true; },
      });
      assert.equal(stopped, true);
    },
  ]) {
    const page = loadPage(adminStandIn().fetch);
    await page.signIn("owner@example.test", adminPassword);
    await settle();
    page.advance(30 * 60 * 1000 + 1);
    wake(page);
    assert.equal(page.from("identity").textContent, "");
    assert.equal(page.from("admin").hidden, true);
    assert.match(page.from("status").textContent, /Sign in again/);
  }
});

test("the own row hides lockout controls and the current tab stays signed in", async () => {
  const mock = adminStandIn();
  const account = { id: 1, email: "owner@example.test", name: "Owner",
    enabled: true, admin: true, requests_enabled: true, music: "none_set" };
  const browser = { account: 1, device: 4, name: "Admin page", kind: "pc",
    app_version: "0.1.0", last_seen_ms: 1000, session: 17, page: true };
  const page = loadPage(async (path, options) => {
    if (path === "/nexus/api/admin/accounts") {
      return new Response(JSON.stringify({ done: { rows: [account], more: false } }));
    }
    if (path === "/nexus/api/admin/devices") {
      const rows = mock.calls.some(call => call.phase === "change") ? [browser] :
        [browser, { ...browser, device: 5, session: 18 }];
      return new Response(JSON.stringify({ done: { rows, more: false } }));
    }
    return mock.fetch(path, options);
  });
  await page.signIn(account.email, adminPassword);
  await settle();
  const [own] = page.from("accounts-list").children;
  assert.match(own.textContent, /the account you’re signed in with/);
  for (const control of ["Switch account off", "Remove account", "Remove administrator access"]) {
    assert.equal(page.button("accounts-list", control), undefined);
  }
  assert.equal(page.switchIn("accounts-list", /is an administrator$/), undefined);
  assert.ok(page.button("accounts-list", "Use my Aurral account"));
  assert.ok(page.button("you-music", "Use my Aurral account"));
  assert.match(own.textContent, /You can sign in to the apps, but nothing plays until you have one/, "said to you, not about a third person");
  /* The row, opened: its settings, of which the third is Devices, with the list under its words. */
  const [current, other] = own.children[0].children[1].children[0].children[2].children[2].children;
  assert.match(current.textContent, /^Admin pageThis tab\. Last used /);
  assert.match(other.textContent, /^Admin pageSigned in\. Last used /);
  page.press("accounts-list", "Sign this admin page out");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.deepEqual(mock.calls.find(call => call.phase === "change").payload,
    { account: 1, device: 5, session: 18 });
  assert.equal(page.button("accounts-list", "Sign this admin page out"), undefined);
  assert.equal(page.from("identity").textContent, account.email);
});

test("a session refused before the request is read clears the page", async () => {
  const mock = adminStandIn();
  const page = loadPage((path, options) => path === "/nexus/api/admin/diagnostics"
    ? new Response(null, { status: 401 }) : mock.fetch(path, options));
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.click("reports-open");
  await settle();
  assert.equal(page.from("identity").textContent, "");
  assert.equal(page.from("reports").open, false);
  assert.match(page.from("status").textContent, /Sign in again/);
});

test("the code instructions match the app fields and preserve the lifetime", () => {
  const instructions = html.match(/<p id="code-instructions">([^<]+)<\/p>/)[1];
  assert.match(instructions, /I have a one-time code/);
  assert.match(instructions, /Nexus server address and this code/);
  assert.match(instructions, /8 characters long, twice/);
  assert.doesNotMatch(instructions, /email/);
  assert.match(html, /works once and expires in 7 days/);
});

test("requests says it needs the admin sign-in, and stops saying it once one is saved", async () => {
  const mock = adminStandIn();
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(page.from("requests-availability").textContent,
    "Requests need the Aurral admin sign-in, which you can add under Aurral. Until then nobody can ask for music.");
  assert.equal(page.switchIn("requests-list", /request music$/).ariaChecked, "true", "who may ask is kept all the same");
  mock.setAurral("music-admin");
  const ready = loadPage(mock.fetch);
  await ready.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(ready.from("requests-availability").textContent, "");
});

test("a stale Requests grant re-reads the winner's switch value", async () => {
  const mock = adminStandIn();
  let reads = 0;
  const page = loadPage(async (path, options) => {
    if (path === "/nexus/api/admin/accounts") {
      reads++;
      const response = await mock.fetch(path, options);
      const body = await response.text();
      return new Response(reads === 1 ? body : body.replace('"requests_enabled":true', '"requests_enabled":false'));
    }
    if (path === "/nexus/api/admin/set-requests-enabled") {
      return new Response('{"refused":{"not_allowed":"grant_required"}}', { status: 403 });
    }
    return mock.fetch(path, options);
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.flip("requests-list", /request music$/, true);
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(reads, 2);
  assert.match(page.from("requests-list").textContent, /Requests is hidden in their apps/);
  assert.equal(page.switchIn("requests-list", /request music$/).ariaChecked, "false", "the switch shows what was saved, not what was asked");
  assert.match(page.from("change-status").textContent, /may have changed in another tab/);
});

const listeningTime = 1788883200000;
const examplePlay = {
  id: 8, account: 7, name: "Jamie <script>example()</script>", at_ms: listeningTime - 1000,
  title: "Night Walk <b>Live</b>", artist: "The Lanterns", album: "Porch Light",
};
const listeningOverview = (starts = 11, days = 30) => ({
  start_ms: listeningTime - days * 86400000, end_ms: listeningTime, starts,
  artists: starts ? [{ artist: examplePlay.artist, starts }] : [],
  albums: starts ? [{ artist: examplePlay.artist, album: examplePlay.album, starts }] : [],
  songs: starts ? [{ title: examplePlay.title, artist: examplePlay.artist, album: examplePlay.album, starts }] : [],
  people: { rows: starts ? [{ account: 7, name: examplePlay.name, starts }] : [], next: null },
  recent: { rows: starts ? [examplePlay] : [], next: starts ? "recent_abc" : null },
});
const doneListening = data => new Response(JSON.stringify({ done: data }));
const textOf = node => node.textContent;

const albumAsked = {
  account: 7, name: "Jamie <b>Chen</b>",
  row: { row: 31, what: { album: { album_id: "a7f1c1a0-0000-4000-8000-000000000001", title: "Porch Light <script>example()</script>", artist: "The Lanterns" } },
    picture: null, asked_ms: listeningTime, state: "part", why: "not_found", here: 3, of: 12, percent: null, may_take_back: true, may_try_again: true },
};
const songAsked = (row, state, more = {}) => ({
  account: 8, name: "Robin",
  row: { row, what: { song: { title: "Night Walk", artist: "The Lanterns", album: "Porch Light" } }, picture: null, asked_ms: listeningTime,
    state, why: null, here: 0, of: 1, percent: null, may_take_back: false, may_try_again: false, ...more },
});
async function requestsPage(answer) {
  const mock = adminStandIn();
  const calls = [];
  const page = loadPage((path, options) => {
    if (path !== "/nexus/api/admin/asks") return mock.fetch(path, options);
    assert.equal(options.headers["X-Nexus-Admin"], "1");
    assert.equal(options.headers.Authorization, "Bearer " + encodedToken);
    assert.equal(options.credentials, "same-origin");
    calls.push(options.body);
    return answer(calls.length, JSON.parse(options.body).call);
  });
  await page.signIn("owner@example.test", adminPassword);
  assert.equal(calls.length, 0, "nothing is read before the list is opened");
  const details = page.from("request-history");
  details.open = true;
  details.events.get("toggle")();
  await settle();
  return { page, calls, details, list: page.from("request-history-list") };
}
const doneAsks = data => new Response(JSON.stringify({ done: data }));

test("what has been asked for shows who, how it stands and goes on from the last row", async () => {
  const { page, calls, details, list } = await requestsPage(count => count === 1 ?
    new Response(JSON.stringify({ done: { list: { rows: [{ ...albumAsked, row: { ...albumAsked.row, row: "BIG" } }, songAsked(30, "here")], more: true } } })
      .replace('"BIG"', "18446744073709551614")) :
    doneAsks({ list: { rows: [songAsked(4, "waiting", { why: "unreachable" })], more: false } }));
  assert.deepEqual(JSON.parse(calls[0]), { head: { speaks: [2, 2], restore: 2 }, call: { list: { before: null, which: "all" } } });
  assert.match(textOf(list.children[0]), /Porch Light <script>example\(\)<\/script> by The Lanterns/);
  assert.match(textOf(list.children[0]), /Album, asked for by Jamie <b>Chen<\/b> on/);
  assert.match(textOf(list.children[0]), /Partly here\. 3 of 12 songs are here\. Aurral may look again later\./);
  assert.match(textOf(list.children[1]), /Song, asked for by Robin on .*In the library\.$/);
  assert.equal(list.children[1].children.length, 1, "a finished one has nothing to press");
  await page.click("request-history-more");
  assert.match(calls[1], /"before":30/);
  assert.match(textOf(list.children[2]), /Looking for it\. Aurral hasn’t answered yet\./);
  assert.ok(page.from("request-history-more").hidden);
  page.windowEvents.get("pagehide")();
  assert.equal(list.children.length, 0);
  assert.equal(details.open, false);
});

test("a download that broke off says so, and that the server tries it again only while it does", async () => {
  const { list } = await requestsPage(() => doneAsks({ list: { rows: [
    songAsked(5, "asked", { why: "interrupted", may_take_back: true }), songAsked(4, "failed", { why: "interrupted", may_try_again: true })], more: false } }));
  assert.match(textOf(list.children[0]), /Asked for\. The download didn’t come through\. This server tries it again by itself\./);
  assert.match(textOf(list.children[1]), /Couldn’t get it\. The download didn’t come through\.(?! This server)/);
});

test("a request being tried again shows its try number and next try time", async () => {
  const retryAt = listeningTime + 120_000;
  const when = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" }).format(retryAt);
  const { list } = await requestsPage(() => doneAsks({ list: { rows: [
    { ...songAsked(9, "asked", { why: "interrupted", may_take_back: true }), retry: { number: 1, of: 3, next_ms: retryAt } },
    { ...songAsked(8, "coming", { may_take_back: true }), retry: { number: 2, of: 3 } },
    { ...songAsked(7, "asked", { why: "interrupted", may_take_back: true }), retry: { next_ms: retryAt } },
    { ...songAsked(6, "asked", { may_take_back: true }), retry: { number: 1, of: 3, next_ms: retryAt } },
  ], more: false } }));
  assert.ok(textOf(list.children[0]).includes("Asked for. The download didn’t come through. This server tries it again by itself. Next try (1 of 3) at " + when + "."));
  assert.ok(textOf(list.children[1]).includes("Downloading. Trying again (2 of 3)."));
  assert.ok(textOf(list.children[2]).includes("Asked for. The download didn’t come through. This server tries it again by itself. Next try at " + when + "."));
  assert.ok(textOf(list.children[3]).includes("Asked for. Next try (1 of 3) at " + when + "."));

  const bad = await requestsPage(() => doneAsks({ list: { rows: [
    { ...songAsked(5, "asked", { may_take_back: true }), retry: { number: 4, of: 3 } },
  ], more: false } }));
  assert.equal(bad.page.from("request-history-status").textContent, "Couldn’t load requests. Select Try again.");
});

test("the request history labels when its snapshot was read and refreshes from the top on demand", async () => {
  const { page, calls, details, list } = await requestsPage((count, call) => {
    if (call.list.before === 10) return doneAsks({ list: { rows: [songAsked(9, "here")], more: false } });
    if (count === 1) return doneAsks({ list: { rows: [songAsked(10, "waiting", { may_take_back: true })], more: true } });
    return doneAsks({ list: { rows: [songAsked(11, "asked", { may_take_back: true })], more: false } });
  });
  const firstRead = page.from("request-history-read").textContent;
  assert.match(firstRead, /^Read at .+\.$/);
  page.advance(120_000);
  await page.click("request-history-more");
  await settle();
  assert.equal(list.children.length, 2);
  assert.equal(page.from("request-history-read").textContent, firstRead, "older rows keep the snapshot time");
  page.click("request-history-refresh");
  await settle();
  assert.deepEqual(JSON.parse(calls.at(-1)).call, { list: { before: null, which: "all" } });
  assert.equal(list.children.length, 1, "refresh reloads from the top");
  assert.notEqual(page.from("request-history-read").textContent, firstRead);
  details.open = false;
  details.events.get("toggle")();
  assert.equal(page.from("request-history-read").textContent, "");
});

test("cancelling or finishing a request removes it from the unfinished list", async () => {
  const held = [{ held: "job-1", found_ms: 55, title: "Night Walk", doubts: ["longer"] }];
  const { page, list } = await requestsPage((count, call) => {
    if (call.list) {
      return doneAsks({ list: { rows: call.list.which === "open" ? [
        songAsked(12, "waiting", { may_take_back: true }),
        songAsked(11, "check", { why: "needs_review", may_take_back: true, held }),
      ] : [], more: false } });
    }
    if (call.take_back) return doneAsks({ row: songAsked(12, "taken_back", { may_try_again: true }) });
    return doneAsks({ row: songAsked(11, "here") });
  });
  page.from("request-history-open").checked = true;
  page.from("request-history-open").events.get("change")();
  await settle();
  assert.equal(list.children.length, 2);
  page.press("request-history-list", "Cancel it");
  await settle();
  assert.equal(list.children.length, 1);
  assert.doesNotMatch(textOf(list), /Cancelled\./);
  page.press("request-history-list", "Keep it");
  await settle();
  assert.equal(list.children.length, 0);
  assert.equal(page.from("request-history-status").textContent, "Nothing is being looked for now.");
});

test("a not_allowed request points to this server’s permission before Aurral", async () => {
  const { list } = await requestsPage(() => doneAsks({ list: { rows: [
    songAsked(5, "failed", { why: "not_allowed" }),
  ], more: false } }));
  assert.ok(textOf(list.children[0]).includes(
    "Couldn’t get it. Requests weren’t allowed. Check this person’s permission here first, then their Aurral account."));
});

test("a request is cancelled or tried again where it stands", async () => {
  const { page, calls, list } = await requestsPage((count, call) => call.list ?
    doneAsks({ list: { rows: count === 1 ? [albumAsked] : [], more: false } }) :
    call.again ? doneAsks({ row: { ...albumAsked, row: { ...albumAsked.row, state: "waiting", why: null, may_try_again: false } } }) :
      doneAsks({ not: count === 3 ? "unreachable" : "no_such_row" }));
  page.press("request-history-list", "Try again");
  await settle();
  assert.deepEqual(JSON.parse(calls[1]).call, { again: 31 });
  assert.match(textOf(list), /Looking for it\. 3 of 12 songs are here\./);
  page.press("request-history-list", "Cancel it");
  await settle();
  assert.deepEqual(JSON.parse(calls[2]).call, { take_back: 31 });
  assert.match(page.from("request-history-error").textContent, /Aurral didn’t answer\. Reload the list/);
  assert.equal(list.children.length, 1);
  page.press("request-history-list", "Cancel it");
  await settle();
  await settle();
  assert.match(page.from("request-history-error").textContent, /no longer kept here/);
  assert.equal(list.children.length, 0, "the list is read again");
});

test("a failed Cancel still reports its error if Refresh was pressed before the answer", async () => {
  const firstCancel = deferred();
  const secondCancel = deferred();
  let cancels = 0;
  const { page, list } = await requestsPage(async (count, call) => {
    if (call.list) return doneAsks({ list: { rows: [songAsked(10, "waiting", { may_take_back: true })], more: false } });
    if (call.take_back) {
      cancels++;
      if (cancels === 1) {
        await firstCancel.promise;
        return doneAsks({ not: "unreachable" });
      }
      await secondCancel.promise;
      throw new Error("network down");
    }
    return doneAsks({ row: songAsked(10, "waiting") });
  });

  // Server refusal after Refresh.
  page.press("request-history-list", "Cancel it");
  page.click("request-history-refresh");
  await settle();
  assert.equal(page.from("request-history-error").textContent, "");
  firstCancel.release();
  await settle();
  assert.match(page.from("request-history-error").textContent, /Aurral didn’t answer\. Reload the list/);
  assert.equal(list.children.length, 1);

  // Network/transport failure after Refresh.
  page.press("request-history-list", "Cancel it");
  page.click("request-history-refresh");
  await settle();
  assert.equal(page.from("request-history-error").textContent, "");
  secondCancel.release();
  await settle();
  assert.match(page.from("request-history-error").textContent, /Couldn’t confirm that\. Reload the list/);
  assert.equal(list.children.length, 1);
});

test("a stale Cancel answered not_now or no_such_row after Refresh reads the list again", async () => {
  for (const [refusal, words] of [["not_now", /has moved on/], ["no_such_row", /no longer kept here/]]) {
    const cancel = deferred();
    let lists = 0;
    let rows = [songAsked(10, "waiting", { may_take_back: true })];
    const { page, list } = await requestsPage(async (count, call) => {
      if (call.list) {
        lists++;
        return doneAsks({ list: { rows, more: false } });
      }
      if (call.take_back) {
        await cancel.promise;
        rows = [];
        return doneAsks({ not: refusal });
      }
      return doneAsks({ row: songAsked(10, "waiting") });
    });

    assert.equal(lists, 1);
    page.press("request-history-list", "Cancel it");
    page.click("request-history-refresh");
    await settle();
    assert.equal(lists, 2, refusal + ": Refresh read the list before Cancel answered");
    assert.equal(list.children.length, 1);

    cancel.release();
    await settle();
    await settle();
    assert.match(page.from("request-history-error").textContent, words, refusal);
    assert.equal(lists, 3, refusal + ": the list is read again");
    assert.equal(list.children.length, 0, refusal + ": the moved-on row is gone");
  }
});

test("a file Aurral isn’t sure of is kept or let go, and nothing else is pressed meanwhile", async () => {
  const held = [{ held: "job-1", found_ms: 77, title: "Night <b>Walk</b>", doubts: ["longer", "title"] }, { held: "job-2", found_ms: 78, title: "Lamp", doubts: ["cannot_tell"] }];
  const row = { ...albumAsked, row: { ...albumAsked.row, state: "check", why: "needs_review", held } };
  let answerNow;
  const { page, calls, list } = await requestsPage((count, call) => call.list ? doneAsks({ list: { rows: [row], more: false } }) :
    call.keep ? new Promise(answer => { answerNow = () => answer(doneAsks({ row: { ...row, row: { ...row.row, held: held.slice(1) } } })); }) :
      doneAsks({ row: { ...row, row: { ...row.row, state: "coming", why: null, held: undefined } } }));
  assert.match(textOf(list), /A file was found for Night <b>Walk<\/b>, but it’s longer than the song, and its title isn’t quite the same\./);
  assert.match(textOf(list), /A file was found for Lamp, but it can’t be told what it is\./);
  const [, actions, held1] = list.children[0].children;
  const first = held1.children[1].children;
  assert.deepEqual([...first].map(button => button.ariaLabel), ["Keep it: Night <b>Walk</b>", "Find another: Night <b>Walk</b>"]);
  page.press("request-history-list", "Keep it");
  await settle();
  assert.deepEqual(JSON.parse(calls[1]).call, { keep: { row: 31, held: "job-1", found_ms: 77 } });
  assert.ok([...first, ...actions.children].every(button => button.disabled) && actions.children.length === 2);
  answerNow();
  await settle();
  assert.doesNotMatch(textOf(list), /Night <b>Walk/);
  page.press("request-history-list", "Find another");
  await settle();
  assert.deepEqual(JSON.parse(calls[2]).call, { another: { row: 31, held: "job-2", found_ms: 78 } });
  assert.match(textOf(list), /Downloading\./);
  assert.doesNotMatch(textOf(list), /A file was found/);
});

test("the Aurral area says what Aurral takes, only when it can be asked", async () => {
  const asked = [];
  let answer = () => doneAsks({ sources: { lossy: false, youtube: true } });
  const opened = async name => {
    const mock = adminStandIn();
    const page = loadPage((path, options) => {
      if (path === "/nexus/api/admin/music-admin") return doneAsks({ name, pending: [], available: Boolean(name) });
      if (path !== "/nexus/api/admin/asks") return mock.fetch(path, options);
      asked.push([JSON.parse(options.body).call, options.headers["X-Nexus-Passive"]]);
      return answer();
    });
    await page.signIn("owner@example.test", adminPassword);
    await settle();
    page.go("aurral");
    await settle();
    return page;
  };
  assert.deepEqual([(await opened(null)).from("aurral-sources").textContent, asked.length], ["", 0]);
  const page = await opened("keeper");
  assert.deepEqual(asked.at(-1), [{ sources: {} }, "1"]);
  assert.equal(page.from("aurral-sources").textContent, "Aurral is set to take FLAC only. YouTube is on. You can change both on Aurral’s own page.");
  answer = () => doneAsks({ not: "unreachable" });
  page.go("accounts");
  page.go("aurral");
  await settle();
  assert.equal(page.from("aurral-sources").textContent, "Couldn’t read what Aurral is set to take.");
});

test("only what isn’t finished can be asked for, and a list that can’t be read is asked for again", async () => {
  const { page, calls } = await requestsPage(count => count === 1 ? new Response("{}", { status: 500 }) : doneAsks({ list: { rows: [], more: false } }));
  assert.equal(page.from("request-history-more").textContent, "Try again");
  await page.click("request-history-more");
  assert.equal(page.from("request-history-status").textContent, "No music requests yet.");
  page.from("request-history-open").checked = true;
  page.from("request-history-open").events.get("change")();
  await settle();
  assert.deepEqual(JSON.parse(calls.at(-1)).call, { list: { before: null, which: "open" } });
  assert.equal(page.from("request-history-status").textContent, "Nothing is being looked for now.");
});

test("listening reads one period at a time and pages older plays and people", async () => {
  const mock = adminStandIn();
  const calls = [];
  const page = loadPage((path, options) => {
    if (path !== "/nexus/api/admin/listening") return mock.fetch(path, options);
    assert.equal(options.headers["X-Nexus-Admin"], "1");
    assert.equal(options.headers.Authorization, "Bearer " + encodedToken);
    const body = JSON.parse(options.body);
    calls.push(body);
    if (body.page?.recent) {
      return doneListening({ rows: [{ ...examplePlay, id: 3, title: "Older play", at_ms: listeningTime - 3000 }], next: null });
    }
    if (body.page?.people) {
      return doneListening({ rows: [{ account: 9, name: "Lee", starts: 2 }], next: null });
    }
    const overview = listeningOverview(body.days === 7 ? 0 : 11, body.days);
    if (body.account === null && overview.starts) overview.people.next = "people_abc";
    return doneListening(overview);
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(calls.length, 0);
  page.go("listening");
  await settle();
  assert.deepEqual(calls.at(-1), { head: { speaks: [2, 2], restore: 2 }, account: null, days: 30, page: null });
  assert.equal(page.from("listening-total").textContent, "11 songs started");
  assert.match(textOf(page.from("listening-ranked")), /The Lanterns/);
  assert.ok(page.from("listening-ranked").children.every(item =>
    item.children.some(meter => meter.tag === "meter" && meter.value >= 0 && meter.value <= 100)));
  page.change("listening-top", "albums");
  assert.match(textOf(page.from("listening-ranked")), /Porch Light/);
  page.change("listening-top", "songs");
  assert.match(textOf(page.from("listening-ranked")), /Night Walk <b>Live<\/b>/);
  assert.match(textOf(page.from("listening-recent")), /Jamie <script>example\(\)<\/script>/);
  await page.click("listening-recent-more");
  assert.deepEqual(calls.at(-1).page, { recent: "recent_abc" });
  assert.equal(page.from("listening-recent").children.length, 2);
  assert.ok(page.from("listening-recent-more").hidden);
  await page.click("listening-people-more");
  assert.deepEqual(calls.at(-1).page, { people: "people_abc" });
  assert.match(textOf(page.from("listening-people")), /Lee/);
  page.press("listening-people", examplePlay.name);
  await settle();
  assert.equal(calls.at(-1).account, 7);
  assert.ok(page.from("listening-people-panel").hidden);
  await page.change("listening-days", "7");
  assert.deepEqual(calls.at(-1), { head: { speaks: [2, 2], restore: 2 }, account: 7, days: 7, page: null });
  assert.match(textOf(page.from("listening-ranked")), /No music to rank/);
  page.windowEvents.get("pagehide")();
  assert.ok(page.from("listening-panel").hidden);
  assert.equal(page.from("listening-person").children.length, 1);
  assert.equal(page.from("listening-total").textContent, "");
  assert.equal(page.from("listening-recent").children.length, 0);
});

test("recent plays isolate direction in the title, album, listener and time", async () => {
  const mock = adminStandIn();
  const reply = listeningOverview();
  reply.recent.rows[0] = {
    ...examplePlay, title: "Night Walk\u202e\u2028ending", album: "Porch\u2029Light",
  };
  const page = loadPage((path, options) => path === "/nexus/api/admin/listening" ?
    doneListening(reply) : mock.fetch(path, options));
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("listening");
  await settle();
  const [line, detail] = page.from("listening-recent").children[0].children;
  const title = line.children[0].children[0];
  assert.equal(title.tag, "bdi");
  assert.equal(title.textContent, "Night Walk\u202e ending");
  assert.deepEqual(detail.children.map(node => node.tag), ["bdi", "bdi", "bdi"]);
  assert.equal(detail.children[1].textContent, "Porch Light");
  assert.match(detail.children[2].textContent, /\d/);
  /* Who played it stands opposite the song, isolated like the rest. */
  const who = line.children[1];
  assert.equal(who.className, "listening-who");
  assert.equal(who.children[0].tag, "bdi");
  assert.equal(who.textContent, examplePlay.name);
});

test("removed accounts have distinct labels and a password-bound delete outside the period filter", async () => {
  const standIn = adminStandIn();
  let removed = [1, 2];
  let reading = false;
  const page = loadPage(async (path, options) => {
    if (path === "/nexus/api/admin/listening") {
      assert.equal(reading, false, "the server gives Listening one reader at a time");
      reading = true;
      try {
        await new Promise(resolve => setImmediate(resolve));
        const request = JSON.parse(options.body);
        if (request.page && Object.hasOwn(request.page, "removed")) {
          assert.equal(request.account, null);
          return doneListening({ rows: removed, next: null });
        }
        return doneListening(listeningOverview(0, request.days));
      } finally {
        reading = false;
      }
    }
    const result = await standIn.fetch(path, options);
    if (path === "/nexus/api/admin/delete-removed-history" && result.ok) {
      const { change } = JSON.parse(options.body);
      removed = removed.filter(id => id !== change.listener);
    }
    return result;
  });
  await page.signIn("owner@example.test", adminPassword);
  page.go("listening");
  await settle();
  const details = page.from("listening-removed");
  details.open = true;
  details.events.get("toggle")();
  await settle();
  assert.match(textOf(page.from("listening-removed-list")), /A removed account \(1\).*A removed account \(2\)/);
  const first = page.from("listening-removed-list").children[0];
  const button = first.children[1].children[0];
  page.focusOn(button);
  button.events.get("click")();
  assert.match(page.from("grant-summary").textContent, /A removed account \(1\)/);
  assert.equal(page.from("grant-commit").className, "danger-solid");
  await page.submit("grant-form", { "grant-password": "incorrect" });
  assert.match(page.from("grant-error").textContent, /password/i);
  assert.deepEqual(removed, [1, 2]);
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.deepEqual(removed, [2]);
  assert.deepEqual(standIn.calls.at(-1), { phase: "change", action: "delete_removed_history", payload: { listener: 1 } });
  assert.doesNotMatch(textOf(page.from("listening-removed-list")), /A removed account \(1\)/);
  assert.match(textOf(page.from("listening-removed-list")), /A removed account \(2\)/);
  assert.equal(page.context.document.activeElement, page.from("listening-removed-summary"));
});

test("listening refuses out-of-order rankings before drawing meters", async () => {
  const mock = adminStandIn();
  const reply = listeningOverview();
  reply.artists = [{ artist: "First", starts: 1 }, { artist: "Second", starts: 2 }];
  const page = loadPage((path, options) => path === "/nexus/api/admin/listening" ?
    doneListening(reply) : mock.fetch(path, options));
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("listening");
  await settle();
  assert.ok(page.from("listening-results").hidden);
  assert.equal(page.from("listening-ranked").children.length, 0);
  assert.match(page.from("listening-status").textContent, /Couldn’t load listening/);
});

test("changing the listening period drops a late reply for the old period", async () => {
  const mock = adminStandIn();
  let resolveOld;
  const page = loadPage((path, options) => {
    if (path !== "/nexus/api/admin/listening") return mock.fetch(path, options);
    return JSON.parse(options.body).days === 30
      ? new Promise(resolve => { resolveOld = resolve; })
      : doneListening(listeningOverview(0, 7));
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("listening");
  await settle();
  await page.change("listening-days", "7");
  resolveOld(doneListening(listeningOverview()));
  await settle();
  assert.equal(page.from("listening-total").textContent, "0 songs started");
  assert.equal(page.from("listening-recent").children.length, 0);
});

test("busy listening reads wait for a manual retry and preserve already loaded plays", async () => {
  const mock = adminStandIn();
  const busy = () => new Response('{"refused":{"busy":{"retry_after_seconds":null}}}', { status: 429 });
  let calls = 0;
  const page = loadPage((path, options) => {
    if (path !== "/nexus/api/admin/listening") return mock.fetch(path, options);
    calls++;
    if (calls === 1 || calls === 3) return busy();
    if (calls === 2) return doneListening(listeningOverview());
    return doneListening({ rows: [{ ...examplePlay, title: "Older play", at_ms: listeningTime - 2000 }], next: null });
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("listening");
  await settle();
  assert.equal(calls, 1);
  assert.match(page.from("listening-status").textContent, /Try again in a moment/);
  assert.equal(page.from("listening-retry").hidden, false);
  assert.deepEqual(page.pendingTimers(), [30_000]);
  await page.click("listening-retry");
  assert.equal(calls, 2);
  assert.equal(page.from("listening-total").textContent, "11 songs started");
  await page.click("listening-recent-more");
  await settle();
  assert.equal(calls, 3);
  assert.match(page.from("listening-recent-status").textContent, /Try again in a moment/);
  assert.equal(page.from("listening-recent").children.length, 1);
  assert.deepEqual(page.pendingTimers().sort(), [20_000, 30_000], "only the live refresh, which waits while older plays are open");
  await page.click("listening-recent-more");
  assert.equal(calls, 4);
  assert.equal(page.from("listening-recent").children.length, 2);
  assert.ok(page.from("listening-recent-more").hidden);
});

test("listening explains sampled totals and a closed paging limit", async () => {
  const mock = adminStandIn();
  let calls = 0;
  const page = loadPage((path, options) => {
    if (path !== "/nexus/api/admin/listening") return mock.fetch(path, options);
    calls++;
    const request = JSON.parse(options.body);
    if (request.page) {
      return doneListening({ rows: [], next: null, limit: "continuation_work" });
    }
    if (request.days === 7) return doneListening({ ...listeningOverview(0, 7), limit: null });
    return doneListening({ ...listeningOverview(), limit: "newest_starts" });
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("listening");
  await settle();
  assert.equal(page.from("listening-total").textContent, "11 songs started");
  const notice = page.from("listening-limit").textContent;
  assert.match(notice, /Totals cover only the newest plays/);
  await page.click("listening-recent-more");
  await settle();
  assert.equal(calls, 2);
  assert.equal(page.from("listening-limit").textContent, notice);
  assert.match(page.from("listening-recent-status").textContent, /Choose a shorter period or one person/);
  assert.match(textOf(page.from("listening-recent")), /Night Walk/);
  assert.ok(page.from("listening-recent-more").hidden);
  assert.ok(page.from("listening-retry").hidden);
  assert.deepEqual(page.pendingTimers().sort(), [20_000, 30_000]);
  await page.change("listening-days", "7");
  assert.equal(page.from("listening-limit").textContent, "");
  assert.equal(page.from("listening-recent-status").textContent, "No recent plays in this period.");
});


test("administrator setup reports refusal, saves the name and forgets without showing its password", async () => {
  const mock = adminStandIn();
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(page.from("create-music-make").disabled, true);
  assert.equal(page.from("create-music-later").checked, true);
  const typeLogin = () => page.submit("aurral-form", {
    "aurral-user": "music-administrator", "aurral-password": typedMusicPassword,
  });
  mock.failAurral("admin_required");
  typeLogin();
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.match(page.from("change-status").textContent, /works but is not an Aurral admin/);
  assert.match(page.from("aurral-error").textContent, /works but is not an Aurral admin/, "said by the form too");
  assert.equal(page.from("aurral-form").hidden, false);
  assert.equal(page.containsInDom(typedMusicPassword), false);
  typeLogin();
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("aurral-status").textContent, "Added, as Aurral user music-administrator");
  assert.equal(page.from("aurral-form").hidden, true);
  assert.equal(page.from("aurral-error").textContent, "");
  assert.equal(page.from("create-music-make").disabled, false);
  assert.equal(page.from("create-music-make").checked, true, "the way that needs no typing is chosen once it can be");
  page.click("aurral-forget");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.match(page.from("aurral-status").textContent, /^Not added$/);
  assert.equal(page.from("create-music-make").disabled, true);
});

test("combined add suggests the email username, accepts an edit and shows failure with the Nexus code", async () => {
  const mock = adminStandIn();
  mock.setAurral("music-administrator");
  mock.setMusic("none_set");
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(page.from("create-music-make").checked, true);
  page.input("create-email", "test.person@example.test");
  assert.equal(page.from("create-aurral-user").value, "test.person");
  page.input("create-aurral-user", "preferred");
  page.input("create-email", "test-alias@example.test");
  assert.equal(page.from("create-aurral-user").value, "preferred");
  mock.failAurral("name_taken");
  page.submit("create-form", { "create-name": "Sample Listener" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("code-value").textContent, code);
  assert.match(page.from("code-result").textContent, /already exists/);
  assert.equal(mock.calls.at(-1).payload.add.username, "preferred");
  page.click("code-done");
  page.press("accounts-list", "Make them an Aurral account");
  assert.equal(page.from("music-password").disabled, true);
  assert.equal(page.from("music-user").value, "pat");
  page.submit("music-login-form", { "music-user": "another" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.match(page.from("accounts-list").textContent, /This server made their Aurral account and keeps its password/);
  assert.ok(page.button("accounts-list", "Give them a new Aurral password"));
});

test("delete checkbox is limited to managed accounts and the choice changes the grant", async () => {
  const instance = async managed => {
    const mock = adminStandIn();
    mock.setMusic(managed ? "managed" : "set");
    const page = loadPage(mock.fetch);
    await page.signIn("owner@example.test", adminPassword);
    await settle();
    page.press("accounts-list", "Remove account");
    return { mock, page };
  };
  const unchecked = await instance(true);
  assert.equal(unchecked.page.from("delete-aurral-field").hidden, false);
  assert.equal(unchecked.page.from("delete-aurral").checked, false);
  await unchecked.page.submit("grant-form", { "grant-password": adminPassword });
  assert.equal(unchecked.mock.calls.at(-1).action, "delete_account");
  const checked = await instance(true);
  checked.page.from("delete-aurral").checked = true;
  await checked.page.submit("grant-form", { "grant-password": adminPassword });
  assert.deepEqual(checked.mock.calls.at(-1).payload, { remove: checked.mock.id });
  const typed = await instance(false);
  assert.equal(typed.page.from("delete-aurral-field").hidden, true);
  assert.match(typed.page.from("accounts-list").textContent, /with their own account, typed here/);
  assert.match(html, /Their playlists, favourites and play history in Aurral are deleted with it/);
});


test("waiting cutoff is visible and password confirmation is required to abandon the exact change", async () => {
  const mock = adminStandIn();
  mock.setMusic("managed_unavailable");
  mock.aurralJobs([{
    account: 44, name: "retained-listener", waiting: true, cutoff: true, retained: false, trying_minutes: 62, problem: null,
  }]);
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.match(page.from("aurral-jobs").textContent, /retained-listener.*devices can still play.*retries automatically.*Waiting for 62 minutes/);
  page.press("aurral-jobs", "Abandon this Aurral change");
  assert.match(page.from("grant-summary").textContent, /retained-listener.*nobody may hold its password/);
  await page.submit("grant-form");
  assert.equal(mock.calls.length, 0);
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.deepEqual(mock.calls.at(-1).payload, { abandon: 44 });
  assert.match(page.from("aurral-jobs").textContent, /Set a password or delete the user/);
  assert.equal(page.button("aurral-jobs", "Abandon this Aurral change"), undefined);
});

test("a cutoff at the previous address warns about device access and can be abandoned", async () => {
  const mock = adminStandIn();
  mock.aurralJobs([{
    account: 44, name: "listener", waiting: true, cutoff: true, retained: false,
    trying_minutes: 1, problem: "address_changed",
  }]);
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  const list = page.from("aurral-jobs").textContent;
  assert.match(list, /listener.*devices can still play.*Waiting for 1 minute.*changed after this was started/);
  assert.doesNotMatch(list, /retries automatically/);
  assert.ok(page.button("aurral-jobs", "Abandon this Aurral change"));
});

test("a continued add reports still finishing with its Nexus code and without a failure", async () => {
  const mock = adminStandIn();
  mock.setAurral("music-administrator");
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  mock.failAurral("still_finishing");
  page.submit("create-form", { "create-name": "Sample Listener", "create-email": "sample@example.test" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("code-value").textContent, code);
  assert.match(page.from("code-result").textContent, /still finishing/);
  assert.doesNotMatch(page.from("code-result").textContent, /failed|could not/i);
});

test("unchecked removal reports the retained username and how to keep using it", async () => {
  const mock = adminStandIn();
  mock.setMusic("managed");
  mock.aurralJobs([{ account: 44, name: "nav-user", waiting: false, cutoff: true, retained: true, trying_minutes: 0, problem: null }]);
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.press("accounts-list", "Remove account");
  assert.match(page.from("grant-note").textContent, /gives it a new password so their devices stop playing/);
  assert.match(page.from("aurral-jobs").textContent, /nav-user stays in Aurral.*Nobody has its password now.*Set one/);
});


test("every password box has show and hide, and leaving the page hides them again", async () => {
  const secretInputs = [...html.matchAll(/<input\b[^>]*type="password"[^>]*>/g)].map(([input]) => input.match(/id="([^"]+)"/)[1]);
  assert.deepEqual(secretInputs.sort(), ["aurral-password", "create-music-password", "grant-password", "music-password",
    "password", "setup-confirm", "setup-password"]);
  for (const id of secretInputs) {
    /* The eye, as in the apps: its two pictures, and the words a screen reader hears for what a press will do. */
    assert.match(html, new RegExp('<button id="' + id + '-reveal" class="reveal" type="button" aria-controls="' + id +
      '" aria-pressed="false"><svg class="eye"[^>]*aria-hidden="true">.*?<svg class="eye-off"[^>]*aria-hidden="true">.*?<span class="sr" id="' +
      id + '-reveal-words">Show password</span></button>'));
  }
  const page = loadPage(adminStandIn().fetch);
  for (const id of secretInputs) {
    page.click(id + "-reveal");
    assert.equal(page.from(id).type, "text", id);
    assert.equal(page.from(id + "-reveal-words").textContent, "Hide password");
    assert.equal(page.from(id + "-reveal").ariaPressed, "true");
    page.click(id + "-reveal");
    assert.equal(page.from(id).type, "password", id);
    assert.equal(page.from(id + "-reveal-words").textContent, "Show password");
  }
  page.click("password-reveal");
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(page.from("password").type, "password", "a sign-in hides what was shown");
  page.click("grant-password-reveal");
  page.windowEvents.get("pagehide")();
  for (const id of secretInputs) assert.equal(page.from(id).type, "password", id);
});

test("set-up says as you type whether the password is long enough and the two match", async () => {
  let calls = 0;
  const page = loadPage(async () => { calls++; return new Response("{}"); });
  page.input("setup-password", "short");
  assert.equal(page.from("setup-password-check").textContent, "At least 8 characters: 3 more to go.");
  page.input("setup-password", "long enough now");
  assert.equal(page.from("setup-password-check").textContent, "Long enough.");
  assert.equal(page.from("setup-match").textContent, "");
  page.input("setup-confirm", "long enough");
  assert.equal(page.from("setup-match").textContent, "The passwords don’t match yet.");
  assert.equal(page.from("setup-match").className, "match bad");
  assert.equal(page.from("setup-confirm").ariaInvalid, "true");
  page.input("setup-confirm", "long enough now");
  assert.equal(page.from("setup-match").textContent, "The passwords match.");
  assert.equal(page.from("setup-match").className, "match good");
  page.input("setup-confirm", "long enough nov");
  await page.submit("setup-form", { "setup-code": "01AB-234C-DE56", "setup-name": "Owner", "setup-email": "owner@example.test" });
  assert.equal(calls, 0);
  assert.match(page.from("setup-password-error").textContent, /don’t match/);
  assert.match(page.from("setup-error").textContent, /code and passwords were cleared/);
  for (const id of ["setup-password", "setup-confirm", "setup-code"]) assert.equal(page.from(id).value, "");
  await page.submit("setup-form", { "setup-code": "x", "setup-name": "", "setup-email": "no at sign",
    "setup-password": "12345678", "setup-confirm": "12345678" });
  assert.match(page.from("setup-code-error").textContent, /12-character set-up code/);
  assert.match(page.from("setup-name-error").textContent, /Type your name/);
  assert.match(page.from("setup-email-error").textContent, /needs an @/);
  assert.equal(page.from("setup-password-error").textContent, "");
  assert.equal(calls, 0);
});

test("a refused set-up code is said by the code box, with a toast", async () => {
  const page = loadPage(async () => new Response('{"refused":{"not_allowed":"wrong_login"}}', { status: 403 }));
  await page.submit("setup-form", { "setup-code": "01AB-234C-DE56", "setup-name": "Owner", "setup-email": "owner@example.test",
    "setup-password": "a long enough password", "setup-confirm": "a long enough password" });
  assert.match(page.from("setup-code-error").textContent, /isn’t right or has expired/);
  assert.match(page.from("change-status").textContent, /Set-up didn’t go through/);
  assert.equal(page.from("toast").className, "toast failed");
  assert.equal(page.from("toast").hidden, false);
});

test("errors stay by what caused them and raise a toast; successes raise one that fades", async () => {
  const mock = adminStandIn();
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.click("diagnostics-toggle");
  await page.submit("grant-form", { "grant-password": "not my password" });
  assert.equal(page.from("grant").open, true, "the dialog stays for another try");
  assert.equal(page.from("grant-error").textContent, "That isn’t your Nexus password. Type it again.");
  assert.equal(page.from("change-status").textContent, "", "said in the dialog: a toast over a dialog could not be closed");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("grant").open, false);
  assert.equal(page.from("change-status").textContent, "Diagnostics default saved.");
  assert.equal(page.from("toast").className, "toast");
  assert.ok(page.pendingTimers().includes(7000), "a success fades");
  page.fire(7000);
  assert.equal(page.from("toast").hidden, true);
  assert.equal(page.from("change-status").textContent, "");

  page.press("accounts-list", "Update their Aurral sign-in");
  assert.match(page.from("music-login-explain").textContent, /They are not their Nexus email and password/);
  page.submit("music-login-form", { "music-user": "pat-aurral", "music-password": "pat's Nexus password" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("music-login").open, true, "the Aurral sign-in comes back with what went wrong");
  assert.match(page.from("music-login-error").textContent, /not their Nexus email and password/);
  assert.equal(page.from("music-user").value, "pat-aurral");
  assert.equal(page.from("music-password").value, "");
  assert.equal(page.from("change-status").textContent, "");
  page.click("music-login-cancel");
  assert.match(page.from("accounts-list").children[0].textContent, /Aurral didn’t accept/, "cancelled: the words stay on the person's row");

  mock.refuseNext("denied");
  page.flip("accounts-list", /is an administrator$/, false);
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  const row = page.from("accounts-list").children[0];
  assert.match(row.textContent, /You don’t have permission for this change/, "said on the person's row");
  assert.equal(row.children[0].open, true, "and the row is opened to show it");
});

test("destructive confirmations are marked as such", async () => {
  const page = loadPage(adminStandIn().fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  for (const [label, className] of [["Remove account", "danger-solid"], ["Switch account off", "danger-solid"],
    ["Sign this device out", "danger-solid"], ["Reset password", ""]]) {
    page.press("accounts-list", label);
    assert.equal(page.from("grant-commit").className, className, label);
    page.click("grant-cancel");
  }
  page.flip("accounts-list", /is an administrator$/, false);
  assert.equal(page.from("grant-commit").className, "", "giving administrator access is not marked as destructive");
  page.click("grant-cancel");
});

test("the set-up guide does each step where it stands, ticks itself off, and can be hidden and reopened", async () => {
  const localStorage = memoryStorage();
  const mock = adminStandIn();
  const owner = { id: 1, email: "owner@example.test", name: "Owner", enabled: true, admin: true, requests_enabled: true };
  const fetch = async (path, options) => {
    if (path !== "/nexus/api/admin/accounts") return mock.fetch(path, options);
    /* The owner's own row before the stand-in's (whose id is too large to pass through JSON.parse). */
    const others = await (await mock.fetch(path, options)).text();
    const set = mock.calls.some(call => call.phase === "change" && call.action === "set_music_login");
    assert.ok(others.includes('"rows":[{'));
    return new Response(others.replace('"rows":[', '"rows":[' + JSON.stringify({ ...owner, music: set ? "set" : "none_set" }) + ","));
  };
  const page = loadPage(fetch, { localStorage });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(page.from("area-guide").hidden, false, "set-up unfinished: the guide comes first");
  assert.equal(page.from("area-accounts").hidden, true);
  const standing = () => ["address", "admin", "own", "people"].map(step => page.from("step-" + step).className);
  assert.deepEqual(standing(), ["done", "current", "later", "done"]);
  assert.deepEqual(["address", "admin", "own", "people"].map(step => page.from("step-" + step + "-sr").textContent),
    [" (done)", " (the step to do next)", "", " (done)"], "said in words too, not only by a tick and a ring");
  assert.match(page.from("step-address-done").textContent, new RegExp("^" + testAddress.replaceAll(".", "\\.")));
  assert.equal(page.from("nav-guide").hidden, false);
  assert.equal(page.from("nav-guide-count").textContent, "1 step to do");
  assert.equal(page.from("nav-guide").ariaCurrent, "page");
  assert.equal(page.from("step-admin-go").className, "primary", "the step to do next is the one that stands out");

  /* Hidden, and reopened from the rail. */
  page.click("guide-hide");
  assert.equal(localStorage.getItem("nexus-admin-guide"), "hidden");
  assert.equal(page.from("nav-guide").hidden, true);
  assert.equal(page.from("guide-link").hidden, false);
  assert.equal(page.from("area-accounts").hidden, false);
  page.click("guide-link");
  assert.equal(localStorage.getItem("nexus-admin-guide"), null);
  assert.equal(page.from("nav-guide").hidden, false);
  assert.equal(page.from("guide-link").hidden, true, "one way to the guide at a time");
  page.go("guide");

  /* The optional step can be skipped, and taken up after all: its form opens in the step itself. */
  page.click("step-admin-skip");
  assert.equal(localStorage.getItem("nexus-admin-guide-skipped"), "admin");
  assert.deepEqual(standing(), ["done", "later", "current", "done"]);
  assert.match(page.from("step-admin-done").textContent, /^Skipped\. You’ll type each person’s Aurral user name and password/);
  assert.equal(page.from("step-admin-skip").hidden, true);
  assert.equal(page.from("step-admin-go").textContent, "Add it after all");
  page.click("step-admin-go");
  assert.equal(page.from("aurral-form").hidden, false);
  assert.ok(page.from("step-admin-home").children.includes(page.from("aurral-form")), "the form is in the step, not in another area");
  assert.equal(page.from("step-admin-actions").hidden, true);
  assert.equal(page.from("area-guide").hidden, false);
  page.submit("aurral-form", { "aurral-user": "music-administrator", "aurral-password": typedMusicPassword });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("aurral-form").hidden, true);
  assert.equal(page.from("step-admin-actions").hidden, false);
  assert.equal(page.context.document.activeElement, page.from("step-admin-go"), "focus comes back to the step");
  assert.match(page.from("step-admin-done").textContent, /^Added, as Aurral user music-administrator\.$/);
  assert.deepEqual(standing(), ["done", "done", "current", "done"]);
  assert.equal(page.from("step-own-make").hidden, false, "with the admin sign-in, this server can make the account too");

  /* The same form, asked for from the Aurral area, opens there instead. */
  page.go("aurral");
  page.click("aurral-open");
  assert.ok(page.from("aurral-home").children.includes(page.from("aurral-form")));
  assert.equal(page.from("aurral-open").hidden, true);
  page.click("aurral-cancel");
  assert.equal(page.from("aurral-open").hidden, false);
  assert.equal(page.context.document.activeElement, page.from("aurral-open"));
  page.go("guide");

  /* The owner's own Aurral sign-in: his slip of 29 Nov is caught as it is typed, and answered in his own terms. */
  page.click("step-own-existing");
  assert.equal(page.from("music-login").open, true);
  assert.equal(page.from("music-login-title").textContent, "Use my Aurral account");
  assert.match(page.from("music-login-explain").textContent, /They are not your Nexus email and password/);
  page.input("music-user", "owner@example.test");
  assert.equal(page.from("music-user-hint").hidden, false);
  assert.match(page.from("music-user-hint").textContent, /^That looks like an email address\. Aurral usually wants a user name/);
  page.input("music-user", "owner-music");
  assert.equal(page.from("music-user-hint").hidden, true);
  page.submit("music-login-form", { "music-user": "owner@example.test", "music-password": "wrong music password" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("music-login").open, true, "refused: the dialog is back, with the name kept");
  assert.equal(page.from("music-user").value, "owner@example.test");
  for (const place of ["music-login-error", "step-own-error"]) {
    assert.match(page.from(place).textContent, /Use your Aurral details, not your Nexus email and password/, place);
  }
  assert.equal(page.from("change-status").textContent, "", "in the dialog and by the step, not in a toast over the dialog");
  assert.deepEqual(standing(), ["done", "done", "current", "done"]);
  page.submit("music-login-form", { "music-user": "owner-music", "music-password": typedMusicPassword });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("change-status").textContent, "Your Aurral sign-in works and is saved.");
  assert.equal(page.from("step-own-error").textContent, "");
  assert.deepEqual(standing(), ["done", "done", "done", "done"]);
  assert.equal(page.from("step-own-existing").hidden, true);
  assert.equal(page.from("step-own-done").textContent, "Ready to listen");
  assert.equal(page.from("guide-title").textContent, "Your server is ready");
  assert.equal(page.from("nav-guide").hidden, true);
  assert.equal(page.from("step-people-add").textContent, "Add another person");
  assert.equal(page.from("guide-finish").hidden, false);
  page.click("guide-finish");
  assert.equal(page.from("area-accounts").hidden, false);
  assert.equal(localStorage.getItem("nexus-admin-guide"), "hidden");

  /* A later visit, even in a browser that never hid the guide, lands on Accounts: set-up is finished. */
  const later = loadPage(fetch, { localStorage: memoryStorage() });
  await later.signIn("owner@example.test", adminPassword);
  assert.equal(later.from("landing").hidden, false, "until the first reads are in, no area is shown");
  assert.equal(later.from("nav-accounts").ariaCurrent, undefined, "and no area is marked as the current one");
  await settle();
  assert.equal(later.from("landing").hidden, true);
  assert.equal(later.from("area-accounts").hidden, false);
  assert.notEqual(later.from("area-guide").hidden, false);
});

test("the address this server uses and the address the apps use are each checked and said plainly", async () => {
  const mock = adminStandIn();
  const asked = [];
  const answers = { server: ["music_server", "unreachable"], apps: ["unreachable", "not_music_server", "music_server"] };
  const page = loadPage(async (path, options) => {
    if (path !== "/nexus/api/admin/check-music-server") return mock.fetch(path, options);
    const { target, head } = JSON.parse(options.body);
    assert.deepEqual(head, { speaks: [2, 2], restore: 2 });
    asked.push(target);
    assert.deepEqual(Object.keys(JSON.parse(options.body)).sort(), ["head", "target"], "the page never names an address");
    return new Response(JSON.stringify({ done: { target, reach: answers[target].shift() } }));
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.deepEqual(asked, ["server"], "the server's own address is checked once, as the page starts");
  assert.doesNotMatch(page.from("attention").textContent, /can’t reach Aurral/, "Aurral answers: nothing about it needs the owner");
  page.go("aurral");
  await settle();
  assert.match(page.from("check-server-result").textContent, /^Answers as a music server/);
  assert.equal(page.from("change-status").textContent, "", "a check nobody asked for raises no toast");
  page.go("accounts");
  page.go("aurral");
  await settle();
  assert.deepEqual(asked, ["server"]);
  await page.click("check-server");
  assert.match(page.from("check-server-result").textContent, /^This server couldn’t reach it.*Check that Aurral is running/);
  assert.equal(page.from("toast").className, "toast failed");
  /* What stops everyone listening is also said at the top of Accounts, with the way to it. */
  assert.equal(page.from("attention").hidden, false);
  assert.match(page.from("attention").textContent, /^This server can’t reach AurralUntil it can, it can’t make, check or cut off anyone’s Aurral account\./, "the worst first");
  assert.equal(page.from("attention").children[0].className, "bad");
  page.go("accounts");
  page.press("attention", "Open Aurral");
  assert.equal(page.from("area-aurral").hidden, false);
  await page.click("check-apps");
  assert.match(page.from("check-apps-result").textContent, /couldn’t reach it.*No streamed plays arrived in the last 24 hours/);
  assert.equal(page.from("check-apps-result").children[0].className, "state warn");
  assert.equal(page.from("toast").className, "toast waiting");
  await page.click("check-apps");
  assert.match(page.from("check-apps-result").textContent, /^Something answers, but not a music server/);
  page.click("address-open");
  assert.equal(page.from("address-form").hidden, false);
  assert.equal(page.from("new-address").value, testAddress);
  const address = testAddress + "/music";
  page.submit("address-form", { "new-address": address });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.deepEqual(asked, ["server", "server", "apps", "apps", "apps"], "saving checks the new address once");
  assert.match(page.from("check-apps-result").textContent, /^Answers as a music server/);
  assert.equal(page.from("address-form").hidden, true);
  assert.equal(page.from("music-public").textContent, address);
});

test("a new account with an existing Aurral account is checked under the same confirmation", async () => {
  const mock = adminStandIn();
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.click("add-open");
  assert.equal(page.from("add-account").open, true);
  assert.equal(page.from("create-music-make").disabled, true, "making one needs the Aurral admin sign-in");
  assert.match(page.from("create-make-note").textContent, /Needs the Aurral admin sign-in/);
  page.from("create-music-type").checked = true;
  page.from("create-music-type").events.get("change")();
  assert.equal(page.from("create-type-more").hidden, false);
  page.submit("create-form", { "create-name": "Robin", "create-email": "robin@example.test", "create-music-user": "", "create-music-password": "" });
  assert.match(page.from("create-error").textContent, /Type their Aurral user name and password/);
  assert.equal(page.from("grant").open, false);
  page.submit("create-form", { "create-name": "Robin", "create-email": "robin@example.test",
    "create-music-user": "robin", "create-music-password": typedMusicPassword });
  assert.equal(page.from("create-music-password").value, "");
  assert.equal(page.from("add-account").open, false);
  assert.match(page.from("grant-summary").textContent, /check their Aurral user name and password/);
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  const actions = mock.calls.map(call => call.phase + ":" + (call.action ?? Object.keys(call.action ?? {})[0]));
  assert.deepEqual(mock.calls.map(call => call.phase), ["grant", "change", "grant", "change"]);
  assert.deepEqual(mock.calls[3], { phase: "change", action: "set_music_login",
    payload: { account: 4, name: "robin", password: typedMusicPassword } });
  assert.ok(actions);
  assert.match(page.from("code-result").textContent, /^Account added\. Their Aurral sign-in works and is saved\./);
  assert.equal(page.from("code-value").textContent, code);
  assert.equal(page.containsInDom(typedMusicPassword), false);
  page.click("code-done");

  page.click("add-open");
  page.from("create-music-type").checked = true;
  page.from("create-music-type").events.get("change")();
  page.submit("create-form", { "create-name": "Robin", "create-email": "robin2@example.test",
    "create-music-user": "robin", "create-music-password": "their Nexus password by mistake" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.match(page.from("code-result").textContent, /Their Aurral sign-in wasn’t saved: Aurral didn’t accept.*Set it from their row/);
  assert.equal(page.from("code-value").textContent, code, "the code is still shown once");
  assert.equal(page.from("change-status").textContent, "", "said with the code, not in a toast over it");
  assert.match(page.from("add-error").textContent, /Their Aurral sign-in wasn’t saved/, "and kept beside Add an account");
});

test("a refresh keeps this tab signed in until it is idle or signed out", async () => {
  const sessionStorage = memoryStorage();
  const mock = adminStandIn();
  const first = loadPage(mock.fetch, { sessionStorage });
  await first.signIn("owner@example.test", adminPassword);
  await settle();
  first.windowEvents.get("pagehide")();
  assert.equal(first.from("admin").hidden, true, "nothing is left on screen");
  const kept = JSON.parse(sessionStorage.getItem("nexus-admin-session"));
  assert.deepEqual(Object.keys(kept).sort(), ["account", "bearer", "email", "id", "lastUse", "restore"]);
  assert.equal(kept.bearer, encodedToken);
  assert.ok(!JSON.stringify(kept).includes(adminPassword));

  const again = loadPage(mock.fetch, { sessionStorage });
  await settle();
  assert.equal(again.from("admin").hidden, false, "the refreshed page is signed in");
  assert.equal(again.from("identity").textContent, "owner@example.test");
  assert.ok(again.from("accounts-list").children.length);
  await again.from("signout").events.get("click")();
  assert.equal(sessionStorage.getItem("nexus-admin-session"), null);
  assert.equal(loadPage(mock.fetch, { sessionStorage }).from("admin").hidden, true);

  sessionStorage.setItem("nexus-admin-session", JSON.stringify({ ...kept, lastUse: Date.now() - 30 * 60 * 1000 - 1 }));
  const idle = loadPage(mock.fetch, { sessionStorage });
  assert.equal(idle.from("admin").hidden, true);
  assert.match(idle.from("status").textContent, /Your session has ended/);
  assert.equal(sessionStorage.getItem("nexus-admin-session"), null);
  sessionStorage.setItem("nexus-admin-session", '{"bearer":"not hex"}');
  assert.equal(loadPage(mock.fetch, { sessionStorage }).from("admin").hidden, true);
  assert.equal(sessionStorage.getItem("nexus-admin-session"), null);
});

test("Listening updates by itself while it is open, and holds still while older plays are open", async () => {
  const mock = adminStandIn();
  const calls = [];
  let starts = 11;
  const page = loadPage((path, options) => {
    if (path !== "/nexus/api/admin/listening") return mock.fetch(path, options);
    const body = JSON.parse(options.body);
    calls.push(body);
    if (body.page?.recent) return doneListening({ rows: [{ ...examplePlay, id: 3, at_ms: listeningTime - 3000 }], next: null });
    return doneListening(listeningOverview(starts));
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("listening");
  await settle();
  assert.equal(calls.length, 1);
  starts = 12;
  await page.fire(20_000);
  await settle();
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1], calls[0]);
  assert.equal(page.from("listening-total").textContent, "12 songs started");
  assert.equal(page.from("listening-status").textContent, "");
  page.go("accounts");
  await page.fire(20_000);
  assert.equal(calls.length, 2, "not while another area is open");
  page.go("listening");
  await page.click("listening-recent-more");
  await page.fire(20_000);
  await settle();
  assert.equal(calls.length, 3, "only the older plays were read");
  assert.equal(page.from("listening-recent").children.length, 2);
});

test("a waiting Aurral change that settles is said in a toast, not dropped quietly", async () => {
  const mock = adminStandIn();
  mock.setMusic("managed");
  mock.aurralJobs([{ account: 44, name: "pat", waiting: true, cutoff: true, retained: false, trying_minutes: 3, problem: "unreachable" }]);
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(page.from("nav-aurral-count").textContent, "1 change waiting");
  assert.match(page.from("aurral-jobs").textContent, /^Aurral user pat is waiting.*Waiting for 3 minutes/);
  mock.aurralJobs([{ account: 44, name: "pat", waiting: false, cutoff: true, retained: false, trying_minutes: 0, problem: null }]);
  await page.fire(2500);
  await settle();
  assert.match(page.from("change-status").textContent, /^Aurral user pat: the old Aurral sign-in has been cut off\./);
  assert.equal(page.from("nav-aurral-count").textContent, "");
});

/* The review of cbdfd88 (A1, last round): one test per finding, driving the script. */

function deferred() {
  let release;
  const promise = new Promise(resolve => { release = resolve; });
  return { promise, release };
}

test("1. a reload shows nothing until the server confirms, keeps the last real use, and the idle end reaches the server", async () => {
  const mock = adminStandIn();
  const sessionStorage = memoryStorage();
  const first = loadPage(mock.fetch, { sessionStorage });
  await first.signIn("owner@example.test", adminPassword);
  await settle();
  first.windowEvents.get("pagehide")();
  const kept = JSON.parse(sessionStorage.getItem("nexus-admin-session"));
  sessionStorage.setItem("nexus-admin-session", JSON.stringify({ ...kept, lastUse: Date.now() - 29 * 60 * 1000 }));

  const gate = deferred();
  const seen = [];
  const page = loadPage(async (path, options) => {
    seen.push({ path, passive: options.headers["X-Nexus-Passive"] });
    if (path === "/nexus/api/admin/diagnostics-default" && seen.filter(call => call.path === path).length === 1) await gate.promise;
    return mock.fetch(path, options);
  }, { sessionStorage });
  assert.equal(page.from("admin").hidden, true, "nothing of the signed-in page before the server answers");
  assert.equal(page.from("identity").textContent, "", "not even the saved email");
  assert.equal(page.from("resume-view").hidden, false);
  assert.equal(page.from("signin-view").hidden, true);
  gate.release();
  await settle();
  await settle();
  assert.equal(page.from("admin").hidden, false);
  assert.equal(page.from("resume-view").hidden, true);
  assert.equal(page.from("identity").textContent, "owner@example.test");
  const reads = seen.filter(call => call.path.startsWith("/nexus/api/admin/"));
  assert.ok(reads.length >= 6);
  assert.ok(reads.every(call => call.passive === "1"), "a reload's reads are passive: " + JSON.stringify(reads));
  assert.ok(Date.now() - JSON.parse(sessionStorage.getItem("nexus-admin-session")).lastUse >= 29 * 60 * 1000,
    "the reload did not count as use");

  page.advance(60 * 1000 + 1);
  page.fireIdleTimer();
  assert.equal(page.from("admin").hidden, true, "30 minutes after the last real use, not after the reload");
  assert.equal(sessionStorage.getItem("nexus-admin-session"), null);
  assert.ok(seen.some(call => call.path === "/nexus/api/signout"), "the session is ended on the server too");

  const ended = [];
  sessionStorage.setItem("nexus-admin-session", JSON.stringify({ ...kept, lastUse: Date.now() - 31 * 60 * 1000 }));
  const late = loadPage(async (path, options) => { ended.push(path); return mock.fetch(path, options); }, { sessionStorage });
  await settle();
  assert.equal(late.from("admin").hidden, true);
  assert.equal(late.from("resume-view").hidden, true, "past the time: straight to sign-in, nothing shown");
  assert.match(late.from("status").textContent, /Your session has ended/);
  assert.deepEqual(ended, ["/nexus/api/signout"]);
});

test("2. Listening's re-ask is marked passive and is not counted as use", async () => {
  const mock = adminStandIn();
  const sessionStorage = memoryStorage();
  const marks = [];
  const page = loadPage((path, options) => {
    if (path !== "/nexus/api/admin/listening") return mock.fetch(path, options);
    marks.push(options.headers["X-Nexus-Passive"]);
    return doneListening(listeningOverview());
  }, { sessionStorage });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("listening");
  await settle();
  const before = JSON.parse(sessionStorage.getItem("nexus-admin-session")).lastUse;
  page.advance(5 * 60 * 1000);
  await page.fire(20_000);
  await settle();
  assert.deepEqual(marks, [undefined, "1"], "the area's first read is asked for; the re-ask is not");
  assert.equal(JSON.parse(sessionStorage.getItem("nexus-admin-session")).lastUse, before);
});

test("3. the Nexus password confirms one change and is not kept for the next", async () => {
  const mock = adminStandIn();
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.click("diagnostics-toggle");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  const grants = () => mock.calls.filter(call => call.phase === "grant").length;
  assert.equal(grants(), 1);
  page.click("diagnostics-toggle");
  await page.submit("grant-form");
  assert.equal(grants(), 1, "nothing is asked without the password typed again");
  assert.match(page.from("grant-error").textContent, /Type your Nexus password/);
  assert.equal(page.containsInDom(adminPassword), false);
});

test("4. a check's verdict shows only beside the address it was made for", async () => {
  const mock = adminStandIn();
  const first = deferred();
  const asked = [];
  const page = loadPage(async (path, options) => {
    if (path !== "/nexus/api/admin/check-music-server") return mock.fetch(path, options);
    const { target } = JSON.parse(options.body);
    asked.push(target);
    if (target === "apps" && asked.filter(each => each === "apps").length === 1) {
      await first.promise;
      return new Response(JSON.stringify({ done: { target, reach: "music_server" } }));
    }
    return new Response(JSON.stringify({ done: { target, reach: target === "apps" ? "unreachable" : "music_server" } }));
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("aurral");
  await settle();
  const running = page.click("check-apps");
  page.click("address-open");
  page.submit("address-form", { "new-address": testAddress + "/elsewhere" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.match(page.from("check-apps-result").textContent, /^Checking/, "the old check is still out; nothing is said yet");
  first.release();
  await running;
  await settle();
  await settle();
  assert.deepEqual(asked.filter(each => each === "apps"), ["apps", "apps"], "a fresh check once the old one let go");
  assert.match(page.from("check-apps-result").textContent, /^This server couldn’t reach it/);
  assert.doesNotMatch(page.from("check-apps-result").textContent, /Answers as a music server/, "the old verdict was dropped");
  assert.equal(page.from("music-public").textContent, testAddress + "/elsewhere");
});

test("5. failures stay beside their action: the Requests switch, removing the admin sign-in, copying the code", async () => {
  const mock = adminStandIn();
  mock.setAurral("music-administrator");
  let refuse = null;
  const page = loadPage(async (path, options) => {
    if (refuse && path === refuse.path) return new Response(JSON.stringify({ refused: { not_allowed: refuse.reason } }), { status: 403 });
    return mock.fetch(path, options);
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  refuse = { path: "/nexus/api/admin/set-requests-enabled", reason: "conflict" };
  page.flip("requests-list", /request music$/, true);
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  await settle();
  assert.match(page.from("requests-list").textContent, /may have changed in another tab/, "still said after the list was drawn again");
  page.click("toast-close");
  assert.match(page.from("requests-list").textContent, /may have changed in another tab/, "closing the toast keeps it");
  refuse = null;
  page.flip("requests-list", /request music$/, true);
  assert.doesNotMatch(page.from("requests-list").textContent, /may have changed/, "trying again clears it");
  page.click("grant-cancel");

  refuse = { path: "/nexus/api/admin/change-music-admin", reason: "denied" };
  page.click("aurral-forget");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("aurral-error").textContent, "", "not inside the admin sign-in form");
  assert.match(page.from("aurral-forget-error").textContent, /You don’t have permission/, "beside Remove, not in the hidden form");
  refuse = null;

  page.press("accounts-list", "Reset password");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  page.context.navigator.clipboard.writeText = async () => { throw new Error("denied"); };
  await page.click("code-copy");
  assert.match(page.from("code-copy-error").textContent, /didn’t allow copying/);
  page.click("code-done");
  assert.equal(page.from("code-copy-error").textContent, "");
});

test("6. focus comes back to the same control after a row is drawn again, a list refreshes or a form closes", async () => {
  const mock = adminStandIn();
  mock.setMusic("managed");
  mock.aurralJobs([{ account: 44, name: "pat", waiting: true, cutoff: false, retained: false, trying_minutes: 0, problem: null }]);
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  const before = page.switchIn("accounts-list", /is an administrator$/);
  page.focusOn(before);
  page.flip("accounts-list", /is an administrator$/, false);
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  await settle();
  const after = page.switchIn("accounts-list", /is an administrator$/);
  assert.notEqual(after, before, "the row was drawn again");
  assert.equal(after.ariaChecked, "true");
  assert.equal(page.context.document.activeElement, after, "focus is on the same control in the new row");

  const resume = page.button("aurral-jobs", "Resume Aurral change");
  page.focusOn(resume);
  await page.fire(2500);
  await settle();
  assert.equal(page.button("aurral-jobs", "Resume Aurral change"), resume, "an unchanged list is not drawn again");
  assert.equal(page.context.document.activeElement, resume);

  page.click("aurral-open");
  page.focusOn(page.from("aurral-cancel"));
  page.click("aurral-cancel");
  assert.equal(page.context.document.activeElement, page.from("aurral-open"), "a closed form gives focus back to its opener");
});

test("7. Listening says when its updates are paused for older plays, and one press goes back to live", async () => {
  const mock = adminStandIn();
  const calls = [];
  const page = loadPage((path, options) => {
    if (path !== "/nexus/api/admin/listening") return mock.fetch(path, options);
    const body = JSON.parse(options.body);
    calls.push(body.page);
    if (body.page?.recent) return new Response('{"refused":{"busy":{"retry_after_seconds":null}}}', { status: 429 });
    return doneListening(listeningOverview());
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("listening");
  await settle();
  assert.equal(page.from("listening-live").textContent, "Updates by itself every 20 seconds.");
  assert.equal(page.from("listening-resume").hidden, true);
  await page.click("listening-recent-more");
  await settle();
  assert.match(page.from("listening-live").textContent, /paused while older plays/, "even when the older plays could not be read");
  assert.equal(page.from("listening-resume").hidden, false);
  await page.fire(20_000);
  assert.equal(calls.length, 2, "no re-ask while paused");
  await page.click("listening-resume");
  await settle();
  assert.equal(calls.length, 3);
  assert.equal(calls.at(-1), null);
  assert.equal(page.from("listening-live").textContent, "Updates by itself every 20 seconds.");
  assert.ok(page.pendingTimers().includes(20_000));
});

test("8. resetting your own password keeps the code until dismissed; another reset refreshes their devices", async () => {
  const mock = adminStandIn();
  const own = { id: 1, email: "owner@example.test", name: "Owner", enabled: true, admin: true, requests_enabled: true, music: "set" };
  let ended = false;
  const reads = [];
  const page = loadPage(async (path, options) => {
    reads.push(path);
    if (ended && path.startsWith("/nexus/api/admin/")) return new Response('{"refused":{"not_signed_in":"session_ended"}}', { status: 401 });
    if (path === "/nexus/api/admin/accounts") return new Response(JSON.stringify({ done: { rows: [own], more: false } }));
    if (path === "/nexus/api/admin/reset-password") {
      ended = true;
      return mock.fetch(path, options);
    }
    return mock.fetch(path, options);
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.press("accounts-list", "Reset password");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  await settle();
  assert.equal(page.from("code-value").textContent, code, "the code is still there after the session ended");
  assert.equal(page.from("new-code").open, true);
  assert.equal(reads.at(-1), "/nexus/api/admin/reset-password", "nothing more was asked with the ended session");
  page.click("code-done");
  assert.equal(page.from("admin").hidden, true);
  assert.match(page.from("status").textContent, /Your password was reset/);

  const other = adminStandIn();
  const devices = [];
  const second = loadPage((path, options) => {
    if (path === "/nexus/api/admin/devices") devices.push(path);
    return other.fetch(path, options);
  });
  await second.signIn("owner@example.test", adminPassword);
  await settle();
  const before = devices.length;
  second.press("accounts-list", "Reset password");
  await second.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(devices.length, before + 1, "their ended sessions are read again");
});

test("9. a field's edge stands out from every surface it sits on, and the phone toast is short", () => {
  const token = name => style.match(new RegExp("--" + name + ":\\s*(#[0-9a-f]{6})"))[1];
  const luminance = hex => {
    const [r, g, b] = [1, 3, 5].map(i => parseInt(hex.slice(i, i + 2), 16) / 255)
      .map(c => c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const ratio = (a, b) => {
    const [high, low] = [luminance(a), luminance(b)].sort((x, y) => y - x);
    return (high + 0.05) / (low + 0.05);
  };
  const edge = token("field-line");
  for (const surface of ["ink", "panel", "raised", "overlay"]) {
    assert.ok(ratio(edge, token(surface)) >= 3, surface + " " + ratio(edge, token(surface)).toFixed(2));
  }
  assert.match(style, /input, select \{[^}]*border: 1px solid var\(--field-line\)/);
  assert.match(style, /@media \(max-width: 40rem\) \{\s*\/\*[^*]*\*\/\s*\.toast \{[^}]*\}\s*\.toast p \{[^}]*line-clamp: 2/);
});

test("10. the setup guide can be reopened from Your account, which a phone always shows", async () => {
  const localStorage = memoryStorage({ "nexus-admin-guide": "hidden" });
  const page = loadPage(adminStandIn().fetch, { localStorage });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.match(html, /<section id="area-you"[\s\S]*<a class="button quiet" id="you-guide" href="#guide">Open the setup guide<\/a>[\s\S]*<\/section>/);
  assert.equal(page.from("nav-guide").hidden, true);
  page.click("you-guide");
  assert.equal(localStorage.getItem("nexus-admin-guide"), null);
  assert.equal(page.from("nav-guide").hidden, false);
});

/* A2: the page a Fable engineer took over from A1. One test per thing a person does differently, driving the script. */

test("A2: too many wrong passwords at sign-in is said as that, by the box, with the wait counting down", async () => {
  const mock = adminStandIn();
  let busy = { retry_after_seconds: 3, too_many_tries: true };
  let asked = 0;
  const page = loadPage((path, options) => {
    if (path !== "/nexus/api/signin" || !busy) return mock.fetch(path, options);
    asked++;
    return Promise.resolve(new Response(JSON.stringify({ refused: { busy } }), { status: 429 }));
  });
  await page.signIn("owner@example.test", "a wrong guess");
  const marked = "Too many password attempts. Try again in 3 seconds.";
  assert.equal(page.from("signin-wait").textContent, marked);
  assert.equal(page.from("announce").textContent, marked, "said once to a screen reader");
  assert.equal(page.from("status").textContent, "");
  assert.equal(page.from("submit").disabled, true);
  assert.equal(page.from("submit").textContent, "Try again in 3 s");
  assert.equal(page.from("email").value, "owner@example.test", "the email stays: only the password is typed again");
  assert.equal(page.from("password").value, "");
  await page.signIn("owner@example.test", adminPassword);
  assert.equal(asked, 1, "nothing is asked of the server during the wait");
  page.advance(1000);
  page.fire(1000);
  assert.equal(page.from("signin-wait").textContent, "Too many password attempts. Try again in 2 seconds.");
  assert.equal(page.from("submit").textContent, "Try again in 2 s");
  assert.equal(page.from("announce").textContent, marked, "the counting is for the eye; it is not read out each second");
  page.advance(1000);
  page.fire(1000);
  assert.equal(page.from("signin-wait").textContent, "Too many password attempts. Try again in 1 second.");
  page.advance(1000);
  page.fire(1000);
  assert.equal(page.from("signin-wait").textContent, "");
  assert.equal(page.from("submit").disabled, false);
  assert.equal(page.from("submit").textContent, "Sign in");
  assert.equal(page.from("status").textContent, "You can try your password again now.");
  assert.equal(page.context.document.activeElement, page.from("password"));

  /* An older server, or one that really is busy, names a wait without the mark: said as busy, counted the same. */
  busy = { retry_after_seconds: 2 };
  await page.signIn("owner@example.test", "another guess");
  assert.equal(page.from("signin-wait").textContent, "The Nexus server is busy. Try again in 2 seconds.");
  assert.equal(page.from("submit").disabled, true);
  page.windowEvents.get("pagehide")();
  assert.equal(page.from("signin-wait").textContent, "", "leaving the page ends the count");
  assert.equal(page.from("submit").textContent, "Sign in");
  assert.ok(!page.pendingTimers().includes(1000));

  busy = { retry_after_seconds: null };
  await page.signIn("owner@example.test", "another guess");
  assert.equal(page.from("status").textContent, "The Nexus server is busy. Wait a moment and try again.");
  assert.equal(page.from("status").className, "error");
  assert.equal(page.from("submit").disabled, false);

  busy = null;
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(page.from("admin").hidden, false);
});

test("A2: too many wrong Nexus passwords in a confirmation keeps the change and counts the wait in the dialog", async () => {
  const mock = adminStandIn();
  let busy = { retry_after_seconds: 4, too_many_tries: true };
  let asked = 0;
  const page = loadPage((path, options) => {
    if (path !== "/nexus/api/admin/grant" || !busy) return mock.fetch(path, options);
    asked++;
    return Promise.resolve(new Response(JSON.stringify({ refused: { busy } }), { status: 429 }));
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.click("diagnostics-toggle");
  await page.submit("grant-form", { "grant-password": "a wrong guess" });
  assert.equal(page.from("grant").open, true, "the change is kept: nothing has to be done again");
  assert.equal(page.hasDraft(), true);
  assert.equal(page.from("grant-wait").textContent, "Too many password attempts. Try again in 4 seconds.");
  assert.equal(page.from("announce").textContent, "Too many password attempts. Try again in 4 seconds.");
  assert.equal(page.from("grant-error").textContent, "");
  assert.equal(page.from("grant-commit").disabled, true);
  assert.equal(page.from("grant-commit").textContent, "Try again in 4 s");
  assert.equal(page.from("grant-cancel").disabled, false, "the wait can be walked away from");
  assert.equal(page.from("change-status").textContent, "", "no toast for a wait: it is said in the dialog");
  assert.equal(page.from("grant-password").value, "");
  await page.submit("grant-form", { "grant-password": adminPassword });
  assert.equal(asked, 1, "nothing is asked of the server during the wait");
  page.advance(1000);
  page.fire(1000);
  assert.equal(page.from("grant-wait").textContent, "Too many password attempts. Try again in 3 seconds.");
  page.advance(3000);
  page.fire(1000);
  assert.equal(page.from("grant-wait").textContent, "");
  assert.equal(page.from("grant-commit").disabled, false);
  assert.equal(page.from("grant-commit").textContent, "Stop sending by default", "the button says the change again");
  assert.equal(page.context.document.activeElement, page.from("grant-password"));
  busy = null;
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("grant").open, false);
  assert.equal(mock.calls.filter(call => call.phase === "change").length, 1);
  assert.equal(page.from("diagnostics-toggle").ariaChecked, "false", "the switch shows what was saved");

  /* Cancel during a wait ends the count with the dialog. */
  busy = { retry_after_seconds: 30 };
  page.click("diagnostics-toggle");
  await page.submit("grant-form", { "grant-password": "a wrong guess" });
  assert.equal(page.from("grant-wait").textContent, "The Nexus server is busy. Try again in 30 seconds.", "no mark: said as busy");
  page.click("grant-cancel");
  assert.equal(page.from("grant").open, false);
  assert.equal(page.from("grant-wait").textContent, "");
  assert.equal(page.hasDraft(), false);
  assert.ok(!page.pendingTimers().includes(1000));
});

test("A2: a person's row says at a glance whether they can listen, and the rail counts who can't", async () => {
  const mock = adminStandIn();
  const row = (id, name, more) => ({ id, name, email: name.toLowerCase() + "@example.test", admin: false, enabled: true,
    requests_enabled: true, music: "set", ...more });
  const device = (account, device, session, more) => ({ account, device, name: "Pixel", kind: "phone", app_version: "0.8.0",
    last_seen_ms: 1788883200000, session, page: false, ...more });
  let devicesAsked;
  const devices = new Promise(resolve => { devicesAsked = resolve; });
  const page = loadPage(async (path, options) => {
    if (path === "/nexus/api/admin/accounts") {
      return new Response(JSON.stringify({ done: { rows: [row(1, "Owner", { admin: true, email: "owner@example.test" }),
        row(2, "Ready", { music: "managed" }), row(3, "Waiting", { music: "none_set", requests_enabled: false }),
        row(4, "Gone", { enabled: false }), row(5, "Stale", { music: "managed_unavailable" })], more: false } }));
    }
    if (path === "/nexus/api/admin/devices") {
      await devices;
      return new Response(JSON.stringify({ done: { rows: [device(1, 1, 17, { page: true, name: "Nexus admin browser" }),
        device(2, 2, 21), device(2, 3, null), device(2, 4, 22, { kind: "pc", name: "Desk" })], more: false } }));
    }
    return mock.fetch(path, options);
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  const [owner, ready, waiting, gone, stale] = page.from("accounts-list").children.map(item => item.children[0]);
  const summary = person => person.children[0];
  const standing = person => summary(person).children[2];
  assert.equal(standing(ready).textContent, "Ready to listen", "before the devices are in, nothing is claimed about them");
  devicesAsked();
  await settle();
  assert.equal(standing(ready).children[0].className, "state good");
  assert.equal(standing(ready).textContent, "Ready to listen2 devices signed in", "a signed-out device is not counted");
  assert.equal(standing(owner).textContent, "Ready to listenNot signed in on a device yet", "this page is not an app");
  assert.equal(summary(owner).children[0].textContent, "O");
  assert.equal(standing(waiting).textContent, "Can’t play music yetNo Aurral sign-in");
  assert.equal(standing(waiting).children[0].className, "state warn");
  assert.equal(standing(gone).textContent, "Switched offCan’t sign in");
  assert.equal(gone.className, "person off");
  assert.equal(standing(stale).textContent, "Aurral sign-in stopped working");
  assert.equal(page.from("nav-accounts-count").textContent, "2 people can’t play music yet", "switched-off people are not counted");

  /* Open, a person is the apps' settings rows: what each thing is, how it stands, and its one control. */
  const rows = waiting.children[1].children[0].children;
  assert.deepEqual(rows.map(each => each.children[0].children[0].textContent),
    ["Aurral sign-in", "Password", "Devices", "Requests", "Administrator", "Stop their access", "Remove them"]);
  assert.match(rows[0].textContent, /No Aurral sign-in yet\. They can sign in to the apps, but nothing plays until they have one\./);
  assert.match(rows[1].textContent, /Forgotten\? Reset it: they’re signed out everywhere, and you get a new one-time code to pass on\./);
  assert.match(rows[2].textContent, /Lost a phone\? Sign it out here\.Not signed in on any device\./);
  assert.match(rows[3].textContent, /^RequestsOff\. Requests is hidden in their apps\./);
  const requests = page.control("account:3:requests");
  assert.equal(requests.role, "switch");
  assert.equal(requests.ariaChecked, "false");
  assert.equal(requests.ariaLabel, "Let Waiting request music");
  assert.equal(page.control("requests:3").ariaChecked, "false", "the same setting, under Requests");
  requests.events.get("click")();
  assert.equal(page.from("grant-title").textContent, "Let them request music");
  assert.equal(page.from("grant-summary").textContent, "Let Waiting (waiting@example.test) request music. Requests appears in their apps.");
  page.click("grant-cancel");
  assert.match(ready.children[1].children[0].children[2].textContent, /PixelPhone, app 0\.8\.0\. Last heard .*Sign this device out.*DeskPC, app 0\.8\.0\./);
});

test("a page opened at another address than the server's says so, at set-up and at sign-in", async () => {
  const page = loadPage(async () => new Response(JSON.stringify({ refused: "malformed" }), { status: 400 }), { origin: "https://other.example.test" });
  const words = /expects its admin page at another address.*NEXUS_PUBLIC_ORIGIN to https:\/\/other\.example\.test and restart/;
  await page.submit("setup-form", {
    "setup-code": "oia-l abc 234-56", "setup-email": "owner@example.test", "setup-name": "Owner",
    "setup-password": "example setup password for tests", "setup-confirm": "example setup password for tests",
  });
  assert.match(page.from("setup-error").textContent, words);
  await page.signIn("owner@example.test", adminPassword);
  assert.match(page.from("status").textContent, words);
  /* Any other trouble keeps its own words. */
  const away = loadPage(async () => new Response("", { status: 502 }));
  await away.signIn("owner@example.test", adminPassword);
  assert.match(away.from("status").textContent, /Check your connection/);
});

test("the page sends its own address's cookies wherever it is, and at an address of its own hands new people the apps' address", async () => {
  /* As the file is, no address is written in it: that is the page of a server without NEXUS_ADMIN_ORIGIN. */
  assert.equal(html.split('<meta id="apps-address" name="nexus-apps-address" content="">').length, 2);
  const apps = "https://nexus.example.test";
  const own = "https://admin.example.test";
  const mock = adminStandIn();
  const signedInAt = async (origin, written) => {
    const sent = new Set();
    const page = loadPage((path, options) => {
      sent.add(options.credentials);
      return mock.fetch(path, options);
    }, { origin, apps: written });
    await page.signIn("owner@example.test", adminPassword);
    await settle();
    return { page, sent };
  };
  const { page, sent } = await signedInAt(own, apps);
  assert.deepEqual([...sent], ["same-origin"], "sign-in and every read");
  page.press("accounts-list", "Reset password");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("new-code").open, true);
  assert.equal(page.from("code-origin").textContent, apps);
  await page.click("code-copy-all");
  assert.match(page.copied.at(-1), /^Nexus Music: your sign-in\nNexus server: https:\/\/nexus\.example\.test\n/);
  assert.equal(page.copied.at(-1).includes(own), false);

  /* The same everywhere else: at the apps' address, which may have a sign-in wall in front of its
     administration alone, and where the page has another address than the one it is open at. */
  for (const [origin, written] of [[apps, undefined], [apps, apps]]) {
    assert.deepEqual([...(await signedInAt(origin, written)).sent], ["same-origin"], origin + ", " + written);
  }
});

test("a call that a sign-in wall turns away is followed nowhere, sent once and said, and the page is still signed in after a reload", async () => {
  const sessionStorage = memoryStorage();
  const mock = adminStandIn();
  let walled = false;
  const turned = [];
  const fetch = async (path, options) => {
    if (!walled) return mock.fetch(path, options);
    /* The wall answers with a redirect to its sign-in: what a browser makes of that with "error". */
    assert.equal(options.redirect, "error");
    turned.push(path);
    throw new TypeError("Failed to fetch");
  };
  const page = loadPage(fetch, { sessionStorage });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.press("accounts-list", "Reset password");
  walled = true;
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.deepEqual(turned, ["/nexus/api/admin/grant"], "no second try, and never the change itself");
  assert.equal(page.containsInDom("Couldn’t confirm your password. Check your connection and try again."), true);
  assert.equal(page.containsInDom(adminPassword), false);
  assert.equal(page.from("new-code").open, false);
  assert.equal(page.from("admin").hidden, false, "the wall's word is not taken for the server's \"signed out\"");

  /* Signed in at the wall again, the page opens where it was. */
  walled = false;
  page.windowEvents.get("pagehide")();
  const again = loadPage(fetch, { sessionStorage });
  await settle();
  assert.equal(again.from("admin").hidden, false);
});

test("opened at the wrong address, the page of a server with an admin address names that setting", async () => {
  const refusing = async () => new Response(JSON.stringify({ refused: "malformed" }), { status: 400 });
  const apps = "https://nexus.example.test";
  const said = async origin => {
    const page = loadPage(refusing, { origin, apps });
    await page.signIn("owner@example.test", adminPassword);
    return page.from("status").textContent;
  };
  assert.match(await said("https://other.example.test"),
    /expects its admin page at another address: open the page there, or set NEXUS_ADMIN_ORIGIN to https:\/\/other\.example\.test and restart the server\.$/);
  /* At the apps' address the setting must not be pointed here: the page is somewhere else on purpose. */
  assert.match(await said(apps),
    /expects its admin page at another address: open the page there\. The address is in the server’s NEXUS_ADMIN_ORIGIN setting\.$/);
});

test("where the admin page has an address of its own, set-up sends the person to the apps' address and back", async () => {
  const apps = "https://nexus.example.test";
  const own = "https://admin.example.test";
  const setUpAt = async (origin, reply, status) => {
    const page = loadPage(async path => {
      assert.equal(path, "/nexus/api/set-up");
      return new Response(JSON.stringify(reply), { status });
    }, { origin, apps });
    await page.submit("setup-form", {
      "setup-code": "01AB-234C-DE56", "setup-email": "owner@example.test", "setup-name": "Owner",
      "setup-password": "example setup password for tests", "setup-confirm": "example setup password for tests",
    });
    return page;
  };
  const refused = { refused: "malformed" };
  for (const origin of [own, "https://other.example.test"]) {
    assert.equal((await setUpAt(origin, refused, 400)).from("setup-error").textContent,
      "Set-up didn’t go through. A new server is set up at the address the apps use, not here. If this one is new, open https://nexus.example.test/nexus/admin/ at home. If it is already set up, go back and sign in.");
  }
  /* At the right address the address is not what is wrong. */
  assert.equal((await setUpAt(apps, refused, 400)).from("setup-error").textContent,
    "Set-up didn’t go through. Check the details and try again.");
  const done = await setUpAt(apps, { done: { result: { admin: true } } }, 200);
  assert.equal(done.from("status").textContent,
    "Your account is ready. Sign in at this server’s admin address, with the password you just chose. The address is in the server’s NEXUS_ADMIN_ORIGIN setting.");
});

test("an Aurral user is made only for a person who never had one", async () => {
  for (const [state, made] of [["none_set", true], ["type_again", false], ["managed_unavailable", false]]) {
    const mock = adminStandIn();
    mock.setMusic(state);
    mock.setAurral("music-administrator");
    const page = loadPage(mock.fetch);
    await page.signIn("owner@example.test", adminPassword);
    await settle();
    assert.equal(!!page.button("accounts-list", "Make them an Aurral account"), made, state);
    assert.ok(page.button("accounts-list", "Use their Aurral account"), state);
  }
});

test("a refused Aurral sign-in and a user that is gone say what to look at", () => {
  assert.match(script, /login_refused: "[^"]*check that Aurral allows signing in with a password\."/);
  assert.match(script, /user_changed: "[^"]*If it’s gone, make one there, then type its sign-in on the person’s row here\."/);
});

test("a sign-in to be typed again offers no new password, and says what to do if nobody knows it", async () => {
  for (const [state, renewed] of [["type_again", false], ["managed_unavailable", true]]) {
    const mock = adminStandIn();
    mock.setMusic(state);
    const page = loadPage(mock.fetch);
    await page.signIn("owner@example.test", adminPassword);
    await settle();
    assert.ok(page.button("accounts-list", "Use their Aurral account"), state);
    assert.equal(!!page.button("accounts-list", "Give them a new Aurral password"), renewed, state);
    assert.equal(/set a new one in Aurral first/.test(page.from("accounts-list").textContent), !renewed, state);
  }
});

test("A2: an email typed where an Aurral user name goes is questioned before anything is sent", async () => {
  const page = loadPage(adminStandIn().fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.click("add-open");
  assert.equal(page.from("create-music-user-hint").hidden, true);
  page.input("create-music-user", "sam@example.test");
  assert.equal(page.from("create-music-user-hint").hidden, false);
  assert.match(page.from("create-music-user-hint").textContent, /^That looks like an email address\./);
  page.click("add-cancel");
  assert.equal(page.from("create-music-user-hint").hidden, true, "a cancelled form forgets it");
  /* Making an account: the suggested name comes from the email, and is not questioned. */
  const aurral = adminStandIn();
  aurral.setMusic("none_set");
  const made = loadPage(aurral.fetch);
  await made.signIn("owner@example.test", adminPassword);
  await settle();
  made.press("accounts-list", "Use their Aurral account");
  made.input("music-user", "pat@example.test");
  assert.equal(made.from("music-user-hint").hidden, false);
  made.click("music-login-cancel");
});

test("A2: one press copies everything the person needs, and it is confirmed inside the code's own dialog", async () => {
  const mock = adminStandIn();
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.submit("create-form", { "create-name": "Example", "create-email": "one@example.test" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("new-code").open, true);
  assert.equal(page.from("change-status").textContent, "", "a toast that only confirmed makes way for the dialog");
  assert.equal(page.from("code-result").textContent, "Account added.", "which says the same itself");
  await page.click("code-copy-all");
  assert.equal(page.copied.at(-1), "Nexus Music: your sign-in\nNexus server: https://owner.example.test:8443\nOne-time code: " + code +
    "\nIn the app, choose “I have a one-time code”, enter the server and the code, then choose a password of your own. " +
    "The code works once and expires in 7 days.");
  assert.equal(page.from("code-copied").textContent, "Message copied. Paste it to them privately.");
  assert.equal(page.from("change-status").textContent, "");
  await page.click("code-copy");
  assert.equal(page.copied.at(-1), code);
  assert.equal(page.from("code-copied").textContent, "Code copied. Paste it to them privately.");
  page.click("code-done");
  assert.equal(page.from("code-copied").textContent, "");
  await page.click("code-copy-all");
  assert.equal(page.copied.length, 2, "a closed code can't be copied");
});

test("A2: a failure's toast goes when the person moves on, and its words stay by what caused it", async () => {
  const mock = adminStandIn();
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("accounts");
  mock.refuseNext("denied");
  page.flip("accounts-list", /is an administrator$/, false);
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("grant").open, false);
  assert.equal(page.from("toast").className, "toast failed");
  assert.equal(page.from("toast").hidden, false, "it stays while the person is still there");
  assert.ok(!page.pendingTimers().includes(7000));
  page.go("listening");
  assert.equal(page.from("toast").hidden, true, "another area: the toast does not follow");
  assert.match(page.from("accounts-list").textContent, /You don’t have permission for this change/, "the words are still on the person's row");
});

/* The review of f29989d (A2, last round): one test per finding, driving the script. */

const ownerRow = { id: 1, email: "owner@example.test", name: "Owner", enabled: true, admin: true, requests_enabled: true };

/* The stand-in's accounts with the owner's own row before them (its ids are too large to pass through JSON.parse). */
function withOwner(mock, music) {
  return async (path, options) => {
    if (path !== "/nexus/api/admin/accounts") return mock.fetch(path, options);
    const others = await (await mock.fetch(path, options)).text();
    return new Response(others.replace('"rows":[', '"rows":[' + JSON.stringify({ ...ownerRow, music: music() }) + ","));
  };
}

test("A2 review 1: the guide says the server is ready only when people can listen, and says what stops them", async () => {
  const mock = adminStandIn();
  mock.setMusic("none_set");
  const answers = [{ reach: "not_music_server" }, { reach: "unreachable", awaiting_devices: true },
    { reach: "unreachable" }, { reach: "unreachable", last_stream_received_ms: listeningTime }];
  const accounts = withOwner(mock, () => "set");
  const fetch = async (path, options) => {
    if (path !== "/nexus/api/admin/check-music-server") return accounts(path, options);
    const { target } = JSON.parse(options.body);
    return new Response(JSON.stringify({ done: { target, ...(target === "apps" ? answers.shift() : { reach: "music_server" }) } }));
  };
  const page = loadPage(fetch, { localStorage: memoryStorage() });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(page.from("area-accounts").hidden, false, "every step was done once, so a visit lands on Accounts");
  page.go("guide");
  const standing = () => ["address", "admin", "own", "people"].map(step => page.from("step-" + step).className);

  /* A listener whose Aurral sign-in was put off: added, but not able to listen. */
  assert.deepEqual(standing(), ["done", "current", "done", "later"]);
  assert.equal(page.from("guide-title").textContent, "Get started", "not 'Your server is ready'");
  assert.match(page.from("guide-lede").textContent, /^Not ready yet: what still stops people listening is marked below/);
  assert.equal(page.from("guide-finish").hidden, true);
  assert.equal(page.from("nav-guide").hidden, false);
  assert.equal(page.from("nav-guide-count").textContent, "1 step to do");
  assert.equal(page.from("step-people-done").textContent, "1 person added. One of them can’t listen yet:");
  const blocked = page.from("step-people-blocked").children;
  assert.equal(blocked.length, 1);
  assert.equal(blocked[0].textContent, "Pat <script>sample()</script> can’t play music yet: no Aurral sign-in.Give them an Aurral sign-in");
  assert.equal(page.button("step-people-blocked", "Give them an Aurral sign-in").ariaLabel, "Give an Aurral sign-in to Pat <script>sample()</script>");
  assert.notEqual(page.from("step-people-add").hidden, true, "adding people, and so their codes, stays available");

  /* An address known not to be a music server unticks its step; one this server can't reach is only unverified. */
  await page.click("check-apps");
  assert.deepEqual(standing(), ["current", "later", "done", "later"]);
  assert.match(page.from("step-address-done").textContent, /Something answers, but not a music serverThe apps can’t play music from this address\. Check it, then change it\.$/);
  assert.equal(page.from("step-address-go").textContent, "Change the address");
  assert.equal(page.from("step-address-go").className, "primary");
  assert.equal(page.from("nav-guide-count").textContent, "2 steps to do");
  await page.click("check-apps");
  assert.equal(page.from("step-address").className, "current");
  assert.equal(page.from("check-apps-result").children[0].className, "state none");
  assert.equal(page.from("toast").className, "toast");
  assert.match(page.from("step-address-done").textContent, /Waiting for an app to use this address.*Sign in again/);
  await page.click("check-apps");
  assert.equal(page.from("step-address").className, "current");
  assert.match(page.from("step-address-done").textContent, /This server couldn’t reach itNo streamed plays arrived in the last 24 hours/);
  page.focusOn(page.from("check-apps"));
  await page.click("check-apps");
  assert.equal(page.context.document.activeElement, page.from("check-apps"));
  assert.equal(page.from("check-apps-result").children[0].className, "state good");
  assert.equal(page.from("step-address").className, "done");
  assert.match(page.from("step-address-done").textContent, /People’s apps are playing music.*Last streamed play received/);

  /* The way to put the person right opens their row. */
  page.press("step-people-blocked", "Give them an Aurral sign-in");
  assert.equal(page.from("area-accounts").hidden, false);
  const pat = page.from("accounts-list").children[1].children[0];
  assert.equal(pat.open, true);
  assert.equal(page.context.document.activeElement, pat.children[0], "focus is on their row");

  /* Once they can listen, and only then, the server is ready. */
  mock.setMusic("set");
  page.flip("accounts-list", /^Let Pat .* request music$/, true);
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  await settle();
  page.go("guide");
  assert.deepEqual(standing(), ["done", "current", "done", "done"]);
  assert.equal(page.from("guide-title").textContent, "Your server is ready");
  assert.equal(page.from("step-people-blocked").children.length, 0);
  assert.equal(page.from("step-people-done").textContent, "1 person added.");
  assert.equal(page.from("guide-finish").hidden, false);
});

test("A2 review 2: an Add-account failure started from the guide is said beside the guide's own button", async () => {
  const mock = adminStandIn();
  const page = loadPage(withOwner(mock, () => "none_set"), { localStorage: memoryStorage() });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(page.from("area-guide").hidden, false);
  page.click("step-people-add");
  assert.equal(page.from("add-account").open, true);
  mock.refuseNext("denied");
  page.submit("create-form", { "create-name": "Robin", "create-email": "robin@example.test" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("add-account").open, true, "the dialog comes back with what went wrong");
  assert.match(page.from("create-error").textContent, /^You don’t have permission for this change/);
  page.click("add-cancel");
  assert.equal(page.from("area-guide").hidden, false);
  assert.match(page.from("step-people-error").textContent, /^You don’t have permission for this change/, "beside the button that was used");
  assert.equal(page.from("add-error").textContent, "", "not under Accounts, where the person never was");
  assert.equal(page.from("change-status").textContent, "");

  /* The same failure started from Accounts is said there, and trying again from the guide clears the guide's. */
  page.go("accounts");
  page.click("add-open");
  mock.refuseNext("denied");
  page.submit("create-form", { "create-name": "Robin", "create-email": "robin@example.test" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  page.click("add-cancel");
  assert.match(page.from("add-error").textContent, /^You don’t have permission for this change/);
  page.go("guide");
  page.click("step-people-add");
  page.submit("create-form", { "create-name": "Robin", "create-email": "robin@example.test" });
  assert.equal(page.from("step-people-error").textContent, "", "trying again clears it");
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("new-code").open, true);
  assert.equal(page.from("step-people-error").textContent, "");
  page.click("code-done");

  /* An email that already has an account here (the server's "conflict") is said as that. */
  mock.refuseNext("conflict");
  page.click("step-people-add");
  page.submit("create-form", { "create-name": "Robin", "create-email": "robin@example.test" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("create-error").textContent, "That email already has an account on this server. Use another email, or find them under Accounts.");
  page.click("add-cancel");
  assert.equal(page.from("step-people-error").textContent, page.from("create-error").textContent || "That email already has an account on this server. Use another email, or find them under Accounts.");
});

test("A2 review 3: nothing is toasted over a dialog; a retry's words are in it, and cancelling leaves no toast", async () => {
  const mock = adminStandIn();
  mock.setMusic("managed");
  mock.aurralJobs([{ account: 44, name: "pat", waiting: true, cutoff: true, retained: false, trying_minutes: 3, problem: "unreachable" }]);
  const page = loadPage(mock.fetch);
  await page.signIn("owner@example.test", adminPassword);
  await settle();

  /* A wrong Nexus password: under its box. */
  page.click("diagnostics-toggle");
  await page.submit("grant-form", { "grant-password": "not my password" });
  assert.equal(page.from("grant").open, true);
  assert.match(page.from("grant-error").textContent, /^That isn’t your Nexus password/);
  assert.equal(page.from("change-status").textContent, "");
  page.click("grant-cancel");
  assert.equal(page.from("change-status").textContent, "");

  /* A refused change that comes back in its dialog: in the dialog, then (cancelled) by its opener. */
  mock.refuseNext("denied");
  page.click("add-open");
  page.submit("create-form", { "create-name": "Robin", "create-email": "robin@example.test" });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(page.from("add-account").open, true);
  assert.match(page.from("create-error").textContent, /^You don’t have permission/);
  assert.equal(page.from("change-status").textContent, "", "no toast whose Close could not be reached");

  /* News from elsewhere while a dialog is open (a waiting change settling) is held, then shown. */
  mock.aurralJobs([{ account: 44, name: "pat", waiting: false, cutoff: true, retained: false, trying_minutes: 0, problem: null }]);
  await page.fire(2500);
  await settle();
  assert.equal(page.from("change-status").textContent, "", "not over the dialog");
  page.click("add-cancel");
  assert.match(page.from("change-status").textContent, /^Aurral user pat: the old Aurral sign-in has been cut off\./, "shown when the dialog has closed");
  assert.match(page.from("add-error").textContent, /^You don’t have permission/, "and the refusal stays by Add an account");
});

test("A2 review 4: finishing a guide step moves focus to what comes next, and a wait ending moves no focus", async () => {
  const mock = adminStandIn();
  const page = loadPage(withOwner(mock, () => mock.calls.some(call => call.phase === "change" && call.action === "set_music_login") ? "set" : "none_set"),
    { localStorage: memoryStorage() });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  assert.equal(page.from("area-guide").hidden, false);
  page.focusOn(page.from("step-own-existing"));
  page.click("step-own-existing");
  page.submit("music-login-form", { "music-user": "owner-music", "music-password": typedMusicPassword });
  await page.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  await settle();
  assert.equal(page.from("step-own-existing").hidden, true, "the step is done: its button has gone");
  const focused = page.context.document.activeElement;
  assert.notEqual(focused.hidden, true, "focus is not left on a control that has gone");
  assert.equal(focused, page.from("guide-finish"), "it is on what comes next");

  /* A back-off in a confirmation: the person tabs to Cancel while waiting, and the wait ending leaves them there. */
  let busy = { retry_after_seconds: 2, too_many_tries: true };
  const held = loadPage((path, options) => path === "/nexus/api/admin/grant" && busy
    ? Promise.resolve(new Response(JSON.stringify({ refused: { busy } }), { status: 429 })) : mock.fetch(path, options));
  await held.signIn("owner@example.test", adminPassword);
  await settle();
  held.click("diagnostics-toggle");
  held.focusOn(held.from("grant-commit"));
  await held.submit("grant-form", { "grant-password": "a wrong guess" });
  assert.equal(held.context.document.activeElement, held.from("grant-password"), "the pressed button went dead: focus goes to the box");
  held.context.document.activeElement = held.from("grant-cancel");
  held.advance(2000);
  held.fire(1000);
  assert.equal(held.from("grant-commit").disabled, false);
  assert.equal(held.context.document.activeElement, held.from("grant-cancel"), "Enter still means Cancel");

  /* The same at sign-in. */
  busy = null;
  const signin = { retry_after_seconds: 1, too_many_tries: true };
  const front = loadPage((path, options) => path === "/nexus/api/signin"
    ? Promise.resolve(new Response(JSON.stringify({ refused: { busy: signin } }), { status: 429 })) : mock.fetch(path, options));
  await front.signIn("owner@example.test", "a wrong guess");
  front.context.document.activeElement = front.from("setup-open");
  front.advance(1000);
  front.fire(1000);
  assert.equal(front.from("submit").disabled, false);
  assert.equal(front.context.document.activeElement, front.from("setup-open"));
});

test("A2 review 5: a waiting cut-off says one true thing about playing, and how long from the start", async () => {
  const mock = adminStandIn();
  const jo = { id: 44, email: "jo@example.test", name: "Jo", enabled: false, admin: false, requests_enabled: true, music: "managed" };
  mock.aurralJobs([{ account: 44, name: "jo", waiting: true, cutoff: true, retained: false, trying_minutes: 0, problem: "unreachable" }]);
  const page = loadPage(async (path, options) => path === "/nexus/api/admin/accounts"
    ? new Response(JSON.stringify({ done: { rows: [{ ...ownerRow, music: "set" }, jo], more: false } })) : mock.fetch(path, options));
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  const words = page.from("aurral-jobs").textContent;
  assert.match(words, /^JoAurral user jo is waiting\. Their devices can still play music from Aurral until the cut-off finishes\. This server retries automatically\. Waiting less than a minute\./,
    "the wait is said from the start, not only after its first whole minute");
  const [server, waiting] = page.from("attention").children;
  assert.equal(server.textContent, "This server can’t reach AurralUntil it can, it can’t make, check or cut off anyone’s Aurral account. " +
    "The apps reach Aurral at their own address, so music may still be playing.Open Aurral");
  assert.equal(waiting.textContent, "An Aurral change hasn’t finishedJo’s devices can still play music from Aurral until the cut-off goes through.See what’s waiting");
  const row = page.from("accounts-list").children[1].children[0];
  assert.equal(row.children[0].children[2].textContent, "Aurral change waitingCan’t sign in, but their devices can still play",
    "signing in to Nexus and playing from Aurral are told apart");
  const everything = page.from("attention").textContent + row.textContent + words;
  assert.doesNotMatch(everything, /Nobody can play|may still (play|be able to play)/, "no advice that contradicts it");
  mock.aurralJobs([{ account: 44, name: "jo", waiting: true, cutoff: true, retained: false, trying_minutes: 1, problem: "unreachable" }]);
  await page.fire(2500);
  await settle();
  assert.match(page.from("aurral-jobs").textContent, /Waiting for 1 minute\./);
});

test("A2 review 6: nothing of the shell before the server confirms the session, and a self-reset code has the screen to itself", async () => {
  const mock = adminStandIn();
  const sessionStorage = memoryStorage();
  const first = loadPage(mock.fetch, { sessionStorage });
  await first.signIn("owner@example.test", adminPassword);
  await settle();
  first.windowEvents.get("pagehide")();
  const gate = deferred();
  let held = true;
  const page = loadPage(async (path, options) => {
    if (path === "/nexus/api/admin/diagnostics-default" && held) {
      held = false;
      await gate.promise;
    }
    return mock.fetch(path, options);
  }, { sessionStorage });
  assert.equal(page.from("admin").hidden, true);
  /* The tab is hidden and shown again while the server's answer is still out. */
  page.setHidden(true);
  page.setHidden(false);
  assert.equal(page.from("admin").hidden, true, "the shell does not appear before the session is confirmed");
  assert.equal(page.from("resume-view").hidden, false);
  gate.release();
  await settle();
  await settle();
  assert.equal(page.from("admin").hidden, false);
  page.setHidden(true);
  assert.equal(page.from("admin").hidden, true);
  page.setHidden(false);
  assert.equal(page.from("admin").hidden, false, "once confirmed, coming back to the tab shows it");

  /* Resetting your own password: the session is over, so the admin page goes, and the code stands alone. */
  let ended = false;
  const own = loadPage(async (path, options) => {
    if (ended && path.startsWith("/nexus/api/admin/")) return new Response('{"refused":{"not_signed_in":"session_ended"}}', { status: 401 });
    if (path === "/nexus/api/admin/accounts") return new Response(JSON.stringify({ done: { rows: [{ ...ownerRow, music: "set" }], more: false } }));
    if (path === "/nexus/api/admin/reset-password") ended = true;
    return mock.fetch(path, options);
  });
  await own.signIn("owner@example.test", adminPassword);
  await settle();
  own.press("accounts-list", "Reset password");
  await own.submit("grant-form", { "grant-password": adminPassword });
  await settle();
  assert.equal(own.from("new-code").open, true);
  assert.equal(own.from("code-value").textContent, code);
  assert.equal(own.from("admin").hidden, true, "nothing of the admin page behind the code");
  assert.equal(own.from("reset-view").hidden, false);
  assert.equal(own.from("signin-view").hidden, true);
  assert.equal(own.from("accounts-list").children.length, 0);
  assert.equal(own.from("identity").textContent, "");
  own.setHidden(true);
  own.setHidden(false);
  assert.equal(own.from("admin").hidden, true);
  own.click("code-done");
  assert.equal(own.from("reset-view").hidden, true);
  assert.equal(own.from("signin-view").hidden, false);
  assert.match(own.from("status").textContent, /^Your password was reset/);
  assert.equal(own.context.document.activeElement, own.from("email"));
});

test("A2 fonts: the apps' two typefaces are subsets inside the hashed stylesheet, and the policy allows fonts from data: and nothing else new", () => {
  /* The whole policy, directive by directive: anything added to it fails here. */
  const policy = route.match(/const CSP: &str = concat!\(([\s\S]*?)\);/)[1]
    .split("\n").map(line => line.trim()).filter(line => line.startsWith('"'))
    .map(line => line.replace(/^"|",?$/g, "")).join("");
  const directives = policy.split(";").map(each => each.trim()).filter(Boolean);
  assert.equal(directives.length, 10, policy);
  assert.equal(directives[0], "default-src 'none'");
  assert.match(directives[1], /^script-src 'sha256-[A-Za-z0-9+/]{43}='$/);
  assert.match(directives[2], /^style-src 'sha256-[A-Za-z0-9+/]{43}='$/);
  assert.deepEqual(directives.slice(3), ["font-src data:", "connect-src 'self'", "base-uri 'none'", "form-action 'none'",
    "frame-ancestors 'none'", "require-trusted-types-for 'script'", "trusted-types 'none'"]);
  assert.equal(policy.match(/data:/g).length, 1, "data: is for fonts alone");
  assert.doesNotMatch(policy, /\*|https?:|blob:|unsafe-|strict-dynamic/);

  /* Three faces, each a WOFF2 subset written into the stylesheet; no font, image or sheet comes from anywhere else. */
  const faces = [...style.matchAll(/@font-face \{ font-family: "([^"]+)"; font-weight: ([0-9 ]+); font-style: normal; font-display: swap; src: url\(data:font\/woff2;base64,([^)]*)\) format\("woff2"\); unicode-range: ([^;]+); \}/g)];
  assert.deepEqual(faces.map(face => face[1] + " " + face[2]), ["Hanken Grotesk 400 500", "Hanken Grotesk 600 700", "Bricolage Grotesque 600 800"]);
  let bytes = 0;
  for (const [, , , payload] of faces) {
    assert.match(payload, /^(?:[A-Za-z0-9+=]|\/(?!\/)|%2F)+$/, "base64, with no two slashes in a row");
    const font = Buffer.from(decodeURIComponent(payload), "base64");
    assert.equal(font.subarray(0, 4).toString("latin1"), "wOF2");
    bytes += font.length;
  }
  assert.ok(bytes > 20_000 && bytes < 45_000, "the fonts' weight stays sensible: " + bytes);
  assert.equal([...html.matchAll(/url\(/g)].length, 3, "the three faces are the page's only url()");
  assert.doesNotMatch(html, /@import|<link\b|<img\b|\ssrc=/i);
  assert.match(style, /font: 400 15px\/1\.5 "Hanken Grotesk", "Segoe UI Variable Text", "Segoe UI", system-ui/, "the system's faces stay, for characters outside the subsets");
  assert.match(style, /--display: "Bricolage Grotesque", "Segoe UI Variable Display", "Segoe UI", system-ui/);
  /* The licence's notices: in the stylesheet, and its text beside the page. */
  assert.match(style, /Copyright 2022 The Bricolage Grotesque Project Authors/);
  assert.match(style, /Copyright 2023 The Hanken Grotesk Project Authors/);
  assert.match(style, /licensed under the SIL Open Font License, Version 1\.1/);
  for (const licence of ["OFL-BricolageGrotesque.txt", "OFL-HankenGrotesk.txt"]) {
    assert.match(readFileSync(new URL("./" + licence, import.meta.url), "utf8"), /SIL OPEN FONT LICENSE Version 1\.1/);
  }
});

test("lyric status is passive, a cancelled rebuild does nothing and a confirmed one is only queued once", async () => {
  const mock = adminStandIn();
  let state = "current";
  let rebuilds = 0;
  let quality = { state: "filling", files: 510, known: 500, waiting: 8 };
  const page = loadPage((path, options) => {
    if (!path.startsWith("/nexus/api/admin/lyrics")) return mock.fetch(path, options);
    assert.equal(options.headers["X-Nexus-Admin"], "1");
    assert.deepEqual(JSON.parse(options.body), { head: { speaks: [2, 2], restore: 2 } });
    if (path.endsWith("-rebuild")) {
      assert.equal(options.headers["X-Nexus-Passive"], undefined);
      rebuilds++;
      state = "queued";
    } else if (state === "current") {
      assert.equal(options.headers["X-Nexus-Passive"], "1");
    }
    return doneListening({ state, last_list: 0, retry_at: 0, bytes: 31100000,
      counts: { total: 500, indexed: 480, missing: 19, skipped: 1, pending: 0 }, quality });
  });
  await page.signIn("owner@example.test", adminPassword);
  await settle();
  page.go("aurral");
  await settle();
  assert.match(page.from("lyrics-status").textContent, /480 of 500/);
  assert.match(page.from("lyrics-status").textContent, /31.1 MB/);
  assert.equal(page.from("quality-status").textContent,
    "Audio quality details: Reading what sound the files hold… Known for 500 of 510 files. 8 waiting.");
  page.click("lyrics-rebuild");
  assert.equal(page.from("lyrics-confirm").hidden, false);
  page.click("lyrics-cancel");
  assert.equal(rebuilds, 0);
  page.click("lyrics-rebuild");
  await page.click("lyrics-go");
  assert.equal(rebuilds, 1);
  assert.equal(page.from("lyrics-rebuild").hidden, true);
  assert.match(page.from("lyrics-status").textContent, /queued/i);
  for (const [problem, message] of [
    ["mismatch", /reader may see fewer songs/i],
    ["damaged", /index is damaged/i],
    ["search_error", /search failed/i],
    ["oversized", /single song/i],
  ]) {
    state = problem;
    await page.click("lyrics-check");
    assert.match(page.from("lyrics-status").textContent, message);
    assert.equal(page.from("lyrics-rebuild").hidden, true);
  }
  assert.match(html, /Everyone signed in can find any song the reader can see/);
  state = "off";
  quality = { state: "off", files: 0, known: 0, waiting: 0 };
  await page.click("lyrics-check");
  assert.match(page.from("lyrics-status").textContent, /off/i);
  assert.equal(page.from("quality-status").textContent,
    "Audio quality details: Off, as no lyric reader is configured. The apps then show no kHz or bit depth, and Apple Lossless looks like any other M4A.");
  assert.equal(page.from("lyrics-rebuild").hidden, true);
  await page.click("signout");
  assert.equal(page.from("lyrics-status").textContent, "");
  assert.equal(page.from("quality-status").textContent, "");
});
