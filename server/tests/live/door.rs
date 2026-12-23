//! The part of Jams a stranger can reach (`docs/JAMS.md`): the page and the socket a browser
//! opens, over a real listener. Everything here speaks raw bytes, as a hostile caller may.

use super::jam::{JamHost, applied, now_playing, shown};
use super::*;
use nexus_core::nexus::jam::Upto;
use nexus_core::nexus::jam::app::{self, Cover, EndRun, FromHost, HostView, Matches, Playing, Publish, Pulse, Remove, Replace, Song, Started, ToHost, Why};
use nexus_core::nexus::jam::guest::{self, Add, Closing, FromGuest, Join, Outcome, Read, Resume, State, TakeBack, ToGuest, Welcome};
use nexus_core::nexus::jam::ids::{Handle, Invitation, Pixels, Proof, SongId};
use nexus_core::nexus::jam::limits;
use nexus_core::nexus::jam::text::Typed;

/// What every answer under `/jam/` carries, a refusal too.
const HEADERS: [(&str, &str); 9] = [
    ("cache-control", "no-store"),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("x-robots-tag", "noindex, nofollow, noarchive"),
    ("x-frame-options", "DENY"),
    ("cross-origin-resource-policy", "same-origin"),
    ("cross-origin-opener-policy", "same-origin"),
    ("permissions-policy", "camera=(), microphone=(), geolocation=(), display-capture=(), payment=(), usb=()"),
    ("strict-transport-security", "max-age=31536000"),
];
/// What the gate needs of any request, and no more.
const MARK: &str = "Host: fixture.invalid:8443\r\nX-Nexus-Scheme: https\r\n";
const UPGRADE: &str = "Connection: keep-alive, Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
/// What browsers send besides, whatever the page asks.
const BROWSER: &str = "Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\nUser-Agent: Mozilla/5.0\r\nPragma: no-cache\r\n";

fn unknown() -> Invitation {
    Invitation::from_bytes([0x5a; 24])
}

fn path(id: Invitation) -> String {
    format!("/jam/{}", id.to_hex())
}

fn socket_opening(id: Invitation) -> String {
    format!("GET {}/live HTTP/1.1\r\n{MARK}Origin: {ORIGIN}\r\n{UPGRADE}{BROWSER}\r\n", path(id))
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn one(&self, name: &str) -> Option<&str> {
        let mut found = self.headers.iter().filter(|(have, _)| have == name).map(|(_, value)| value.as_str());
        let first = found.next();
        assert!(found.next().is_none(), "{name} twice");
        first
    }

    #[track_caller]
    fn is_a_jams(&self) {
        for (name, value) in HEADERS {
            assert_eq!(self.one(name), Some(value), "{name}, with {}", self.status);
        }
        let policy = self.one("content-security-policy").expect("a policy");
        for part in ["default-src 'none'", "connect-src wss://fixture.invalid:8443;", "base-uri 'none'", "form-action 'none'", "frame-ancestors 'none'", "require-trusted-types-for 'script'"] {
            assert!(policy.contains(part), "{part}: {policy}");
        }
        assert!(!policy.contains("unsafe") && !policy.contains('*') && !policy.contains("'self'"), "{policy}");
        for name in ["set-cookie", "location", "access-control-allow-origin", "x-nexus-time", "x-nexus-backend", "server"] {
            assert_eq!(self.one(name), None, "{name}");
        }
    }
}

/// Everything the server writes until it closes.
async fn whole(rig: &Rig, request: &[u8]) -> Vec<u8> {
    let mut wire = Wire::connect(rig.at, None).await;
    wire.send(request).await.unwrap();
    let mut bytes = Vec::new();
    timeout(WAIT, wire.0.read_to_end(&mut bytes)).await.expect("an end").unwrap();
    bytes
}

fn parsed(bytes: &[u8]) -> Answer {
    let at = bytes.windows(4).position(|four| four == b"\r\n\r\n").expect("a head");
    let head = std::str::from_utf8(&bytes[..at]).unwrap();
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers = lines.map(|line| line.split_once(": ").map(|(name, value)| (name.to_ascii_lowercase(), value.to_owned())).unwrap()).collect();
    let answer = Answer { status, headers, body: bytes[at + 4..].to_vec() };
    assert_eq!(answer.one("content-length"), Some(answer.body.len().to_string().as_str()));
    answer
}

async fn ask(rig: &Rig, request: &str) -> Answer {
    parsed(&whole(rig, request.as_bytes()).await)
}

async fn get(rig: &Rig, target: &str) -> Answer {
    ask(rig, &format!("GET {target} HTTP/1.1\r\n{MARK}\r\n")).await
}

/// A guest, as its browser is.
pub struct Browser {
    wire: Wire,
    welcome: Option<Welcome>,
    n: u64,
}

impl Browser {
    async fn open(rig: &Rig, id: Invitation) -> Self {
        Self::open_with(rig, &socket_opening(id), None).await
    }

    async fn open_with(rig: &Rig, opening: &str, buffer: Option<usize>) -> Self {
        let mut wire = Wire::connect(rig.at, buffer).await;
        let head = wire.request(opening).await;
        assert_eq!(head.status, 101, "{}", head.text);
        let text = head.text.to_ascii_lowercase();
        assert!(text.contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="));
        for not in ["sec-websocket-extensions", "sec-websocket-protocol", "set-cookie", "x-nexus-"] {
            assert!(!text.contains(not), "{not}");
        }
        assert!(text.contains("cache-control: no-store"));
        Self { wire, welcome: None, n: 0 }
    }

    async fn join(rig: &Rig, run: &Started, name: &str) -> Self {
        let mut browser = Self::open(rig, run.link.invitation()).await;
        browser.enter(name).await.unwrap();
        browser
    }

    async fn enter(&mut self, name: &str) -> Result<(), guest::Why> {
        self.say(&FromGuest::Join(Join { name: Typed::new(name), terms: guest::TERMS })).await;
        self.welcomed().await
    }

    async fn resume(rig: &Rig, run: &Started, proof: Proof) -> Result<Self, guest::Why> {
        let mut browser = Self::open(rig, run.link.invitation()).await;
        browser.say(&FromGuest::Resume(Resume { proof })).await;
        browser.welcomed().await.map(|()| browser)
    }

    async fn welcomed(&mut self) -> Result<(), guest::Why> {
        match self.told().await.expect("an answer") {
            ToGuest::Welcome(welcome) => {
                self.n = welcome.next - 1;
                self.welcome = Some(welcome);
                Ok(())
            }
            ToGuest::No(no) => Err(no.why),
            other => panic!("{other:?}"),
        }
    }

    fn me(&self) -> &Welcome {
        self.welcome.as_ref().unwrap()
    }

    async fn say(&mut self, said: &FromGuest) {
        self.wire.masked(0x81, said.encode().unwrap().bytes()).await.unwrap();
    }

    /// The next frame's first byte and what it holds; none once the server has closed.
    async fn frame(&mut self) -> Option<(u8, Vec<u8>)> {
        timeout(WAIT, async {
            let first = self.wire.0.read_u8().await.ok()?;
            let size = match self.wire.0.read_u8().await.ok()? {
                126 => self.wire.0.read_u16().await.ok()? as usize,
                127 => self.wire.0.read_u64().await.ok()? as usize,
                size => size as usize,
            };
            assert!(size <= limits::GUEST_VIEW_MAX, "{size}");
            let mut bytes = vec![0; size];
            self.wire.0.read_exact(&mut bytes).await.ok()?;
            Some((first, bytes))
        }).await.expect("a frame or the end")
    }

    async fn told(&mut self) -> Option<ToGuest> {
        match self.frame().await? {
            (0x81, text) => Some(ToGuest::read(&text).expect("a form of the document's")),
            (0x88, _) => None,
            other => panic!("{other:?}"),
        }
    }

    async fn until<T>(&mut self, wanted: impl Fn(ToGuest) -> Option<T>) -> T {
        loop {
            if let Some(found) = wanted(self.told().await.expect("still open")) {
                return found;
            }
        }
    }

    async fn view(&mut self, wanted: impl Fn(&guest::View) -> bool) -> guest::View {
        self.until(|told| match told {
            ToGuest::View(view) if wanted(&view) => Some(view),
            _ => None,
        }).await
    }

    async fn result(&mut self, n: u64) -> Outcome {
        self.until(|told| match told {
            ToGuest::Result(result) if result.n == n => Some(result.outcome),
            _ => None,
        }).await
    }

    /// Its last word, after which the socket is closed.
    async fn over(&mut self) -> Closing {
        let why = self.until(|told| match told {
            ToGuest::Over(over) => Some(over.why),
            _ => None,
        }).await;
        assert!(self.told().await.is_none(), "nothing after the last word");
        why
    }

    /// Search, be answered by the host with one song by this number, and hold its handle.
    async fn find(&mut self, host: &mut JamHost, n: u64, number: u8) -> Handle {
        self.say(&FromGuest::Search(guest::Ask { n, text: Typed::new("river") })).await;
        let query = loop {
            if let ToHost::Search(search) = host.told().await {
                break search.query;
            }
        };
        let handle = Handle::from_bytes([number; 16]);
        let found = Upto::new(vec![Song { handle, title: shown("River"), artist: shown("A band") }]);
        let run = host.run();
        host.say(&FromHost::Matches(Matches { run, query, library: 1, found })).await;
        self.until(|told| matches!(told, ToGuest::Matches(matches) if matches.n == n).then_some(())).await;
        handle
    }

    async fn add(&mut self, handle: Handle) -> u64 {
        self.n += 1;
        let (n, run, generation) = (self.n, self.me().run, self.me().generation);
        self.say(&FromGuest::Add(Add { n, run, generation, handle, next: false })).await;
        n
    }

    async fn withdraw(&mut self, pick: SongId) -> u64 {
        self.n += 1;
        let (n, run, generation) = (self.n, self.me().run, self.me().generation);
        self.say(&FromGuest::Withdraw(TakeBack { n, run, generation, pick })).await;
        n
    }
}

async fn apply(host: &mut JamHost) -> app::Apply {
    loop {
        if let ToHost::Apply(apply) = host.told().await {
            return apply;
        }
    }
}

/// Let this long pass at once, with the host heard from as often as it speaks.
async fn pass(host: &mut JamHost, ms: u64) {
    let (run, mut left) = (host.run(), ms);
    while left > 0 {
        let step = left.min(9_000);
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(step)).await;
        tokio::time::resume();
        left -= step;
        let (revision, clock) = (host.view.revision, 20);
        host.say(&FromHost::Pulse(Pulse { run, grant: 1, revision, clock })).await;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

// ----- The page ------------------------------------------------------------------------------

/// What is between the only `<tag>` and its end.
fn inside<'a>(page: &'a str, tag: &str) -> &'a str {
    let (_, rest) = page.split_once(&format!("<{tag}>")).expect("one of it");
    let (inside, rest) = rest.split_once(&format!("</{tag}>")).unwrap();
    assert!(!rest.contains(&format!("<{tag}")));
    inside
}

#[tokio::test]
async fn the_page_is_the_same_for_every_jam_and_takes_no_place() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    let rig = Rig::with_jams("door-page", &[1, 1]).await;
    let (mut one, mut two) = (rig.open_jam(0).await, rig.open_jam(1).await);
    let (first, second) = (one.start().await, two.start().await);
    let (page, other) = (get(&rig, &path(first.link.invitation())).await, get(&rig, &path(second.link.invitation())).await);
    assert_eq!((page.status, page.one("content-type")), (200, Some("text/html; charset=utf-8")));
    page.is_a_jams();
    assert_eq!(page.body, other.body, "it says nothing of which Jam");
    assert!(page.body.len() <= 64 * 1024);
    let text = String::from_utf8(page.body.clone()).unwrap();
    // Its script and its style are the two the policy names, and it loads nothing.
    let policy = page.one("content-security-policy").unwrap();
    for (tag, rule) in [("script", "script-src"), ("style", "style-src")] {
        let hash = STANDARD.encode(Sha256::digest(inside(&text, tag)));
        assert!(policy.contains(&format!("{rule} 'sha256-{hash}';")), "{rule}: the page has {hash}");
    }
    for not in ["http:", "src=", "href=", "url(", "innerHTML", "indexedDB", "document.cookie", "serviceWorker", "eval("] {
        assert!(!text.contains(not), "{not}");
    }
    // What it keeps, it keeps for the browser under the link alone (J5b fix round 1: the link opened
    // again in a new tab is the same guest), and for this tab only if the browser will not.
    assert_eq!(text.matches("localStorage").count(), 1);
    assert!(text.contains("const SHELF = \"jam \" + location.pathname;"));
    // A preview that fetches it is nobody: no place, and the host hears nothing.
    assert_eq!(rig.jams().totals(), (2, 0));
    assert!(matches!(one.ask(FromHost::Read(app::Ask { ask: 7 })).await, ToHost::Mine(mine) if mine.jam.as_ref().unwrap().people.is_empty()));
}

/// "Open in Nexus Music", switched on: one more script and style, both named by the policy, and no
/// other header, answer or line of the page is another. A link that is nobody's is offered nothing.
#[tokio::test]
async fn switched_on_the_page_offers_the_app_and_is_otherwise_the_same() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    use std::collections::HashSet;
    let config = Config::with_jams_and_app(1, revisions, ORIGIN, true).unwrap();
    let (off, on) = (Rig::with_jams("door-app-off", &[1]).await, Rig::with_config("door-app-on", &[1], false, Arc::new(|| NOW), Some(config), DATA_BUDGET_DEFAULT).await);
    let mut pages = Vec::new();
    for rig in [&off, &on] {
        let mut host = rig.open_jam(0).await;
        let started = host.start().await;
        let page = get(rig, &path(started.link.invitation())).await;
        assert_eq!((page.status, page.one("content-type")), (200, Some("text/html; charset=utf-8")));
        page.is_a_jams();
        let gone = get(rig, &path(unknown())).await;
        pages.push((page, gone));
    }
    let [(off, off_gone), (on, on_gone)] = <[_; 2]>::try_from(pages).ok().unwrap();
    assert_eq!((off_gone.status, &off_gone.body), (404, &on_gone.body));
    let (plain, offers) = (String::from_utf8(off.body.clone()).unwrap(), String::from_utf8(on.body.clone()).unwrap());
    assert!(!plain.contains("Open in Nexus Music") && offers.contains("Open in Nexus Music"));
    let (at, more) = (offers.find("<style>\n#app").unwrap(), offers.len() - plain.len());
    assert_eq!(format!("{}{}", &offers[..at], &offers[at + more..]), plain);
    assert!(offers.len() <= 64 * 1024);
    for (tag, rule) in [("script", "script-src"), ("style", "style-src")] {
        let hashes = |text: &str| -> String {
            text.split(&format!("<{tag}>")).skip(1).map(|rest| format!(" 'sha256-{}'", STANDARD.encode(Sha256::digest(rest.split(&format!("</{tag}>")).next().unwrap())))).collect()
        };
        let named = |page: &Answer| -> HashSet<String> {
            let policy = page.one("content-security-policy").unwrap();
            policy.split("; ").find(|part| part.starts_with(rule)).unwrap().split(' ').skip(1).map(str::to_owned).collect()
        };
        for (page, text, many) in [(&off, &plain, 1), (&on, &offers, 2)] {
            let hashes: HashSet<_> = hashes(text).split_whitespace().map(str::to_owned).collect();
            assert_eq!((hashes.len(), named(page)), (many, hashes), "{rule}");
        }
    }
    let rest = |page: &Answer| page.headers.iter().filter(|(name, _)| !["content-security-policy", "content-length"].contains(&name.as_str())).cloned().collect::<Vec<_>>();
    assert_eq!(rest(&off), rest(&on));
}

#[tokio::test]
async fn a_link_unknown_ended_or_replaced_has_one_answer() {
    let rig = Rig::with_jams("door-gone", &[1]).await;
    let never = whole(&rig, format!("GET {} HTTP/1.1\r\n{MARK}\r\n", path(unknown())).as_bytes()).await;
    let answer = parsed(&never);
    assert_eq!(answer.status, 404);
    answer.is_a_jams();
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let run = host.run();
    let ToHost::Replaced(replaced) = host.ask(FromHost::Replace(Replace { ask: 4, run, generation: 1 })).await else { panic!() };
    host.ask(FromHost::End(EndRun { ask: 5, run, record: None, last: None })).await;
    for id in [started.link.invitation(), replaced.link.invitation()] {
        assert_eq!(whole(&rig, format!("GET {} HTTP/1.1\r\n{MARK}\r\n", path(id)).as_bytes()).await, never);
        let mut socket = Browser::open(&rig, id).await;
        assert!(matches!(socket.told().await, Some(ToGuest::No(no)) if no.why == guest::Why::Unavailable && no.n.is_none()));
        assert!(socket.told().await.is_none(), "and it is closed");
    }
    let mut socket = Browser::open(&rig, unknown()).await;
    assert!(matches!(socket.told().await, Some(ToGuest::No(no)) if no.why == guest::Why::Unavailable));
    assert!(socket.told().await.is_none());
}

// ----- What is refused at the gate -----------------------------------------------------------

#[tokio::test]
async fn every_other_spelling_of_the_paths_is_refused() {
    let rig = Rig::with_jams("door-paths", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let id = host.start().await.link.invitation().to_hex();
    let upper = id.to_uppercase();
    let escaped = format!("%{:02x}{}", id.as_bytes()[0], &id[1..]);
    let (short, long) = (&id[1..], format!("{id}0"));
    for target in [
        "/jam/".to_owned(), "/jam/live".into(), "/jam//live".into(),
        format!("/jam/{short}"), format!("/jam/{long}"), format!("/jam/{upper}"), format!("/jam/{escaped}"),
        format!("/jam/{id}/"), format!("/jam/{id}/live/"), format!("/jam/{id}/LIVE"), format!("/jam/{id}/live/live"), format!("/jam/{id}//live"),
        format!("/jam/{id}/live2"), format!("/jam/{id}/page"), format!("/jam/{id}%2flive"), format!("/jam/{id}/%6cive"),
        format!("/jam//{id}"), format!("/jam/./{id}"), format!("/jam/x/../{id}"), format!("/jam/{id}/."), format!("/jam/{id}/.."), format!("/jam/{id}/../live"),
        format!("/jam/{id}?"), format!("/jam/{id}?a=1"), format!("/jam/{id}/live?a=1"), format!("/jam/{id}#x"), format!("/jam/{id}/live#"), format!("/jam/?{id}"),
        format!("/jam/{id};a"), format!("/jam/{id}\\live"), format!("/jam/{id}.html"), format!("/jam/{id}%00"), format!("/jam/{id}%0d%0a"),
        format!("/jam/{}/{}", &id[..24], &id[24..]), format!("/jam/{id}{id}"), format!("/jam/{}", "g".repeat(48)), format!("/jam/{}", "0".repeat(4_000)),
    ] {
        // Asked for as a page and as a socket.
        for extra in ["", &format!("Origin: {ORIGIN}\r\n{UPGRADE}")] {
            let answer = ask(&rig, &format!("GET {target} HTTP/1.1\r\n{MARK}{extra}\r\n")).await;
            assert_eq!((answer.status, answer.body.len()), (400, 0), "{target}");
            answer.is_a_jams();
        }
    }
    // Beside the path, nothing is a Jam's: answered as any address not in plain form.
    for target in [format!("/{id}"), "/jam".into(), format!("/jams/{id}"), format!("/JAM/{id}"), format!("/%6aam/{id}"), format!("//jam/{id}"), format!("/nexus/../jam/{id}"), format!("{ORIGIN}/jam/{id}")] {
        let answer = get(&rig, &target).await;
        assert_eq!((answer.status, answer.one("content-security-policy")), (400, None), "{target}");
    }
    assert_eq!(get(&rig, &format!("/nexus/jam/{id}")).await.status, 404);
    assert_eq!(rig.jams().totals(), (1, 0));
}

#[tokio::test]
async fn every_other_method_and_any_body_is_refused() {
    let rig = Rig::with_jams("door-methods", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let id = host.start().await.link.invitation();
    for tail in ["", "/live"] {
        let request = |method: &str, extra: &str, body: &str| format!("{method} {}{tail} HTTP/1.1\r\n{MARK}Origin: {ORIGIN}\r\n{UPGRADE}{extra}\r\n{body}", path(id));
        for method in ["HEAD", "POST", "PUT", "DELETE", "OPTIONS", "PATCH", "TRACE", "CONNECT", "get", "GETT"] {
            let answer = ask(&rig, &request(method, "", "")).await;
            assert_eq!((answer.status, answer.body.len()), (405, 0), "{method} {tail}");
            answer.is_a_jams();
        }
        for (extra, body, status) in [
            ("Content-Length: 1\r\n", "x", 413),
            ("Content-Length: 1048576\r\n", "", 413),
            ("Content-Length: 99999999999999999999\r\n", "", 413),
            ("Content-Length: 0\r\nContent-Length: 0\r\n", "", 400),
            ("Content-Length: -1\r\n", "", 400),
            ("Transfer-Encoding: chunked\r\n", "0\r\n\r\n", 400),
            ("Expect: 100-continue\r\n", "", 400),
            ("", "GET /nexus/api/hello HTTP/1.1\r\n\r\n", 400),
        ] {
            let answer = ask(&rig, &request("GET", extra, body)).await;
            assert_eq!((answer.status, answer.body.len()), (status, 0), "{extra:?} {tail}");
            answer.is_a_jams();
        }
    }
    assert_eq!(rig.jams().totals(), (1, 0));
}

#[tokio::test]
async fn the_page_is_asked_for_plainly_or_refused() {
    let rig = Rig::with_jams("door-plain", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let id = host.start().await.link.invitation();
    let bearer = rig.devices[0].bearer.authorization().as_str().to_owned();
    let ordinary = "User-Agent: Mozilla/5.0\r\nAccept: text/html\r\nAccept-Encoding: gzip, br\r\nConnection: keep-alive\r\nSec-Fetch-Site: cross-site\r\nReferer: https://chat.invalid/\r\nX-Forwarded-For: 203.0.113.9\r\nContent-Length: 0\r\n";
    let request = |head: &str| format!("GET {} HTTP/1.1\r\n{head}\r\n", path(id));
    assert_eq!(ask(&rig, &request(&format!("{MARK}{ordinary}"))).await.status, 200);
    for head in [
        "X-Nexus-Scheme: https\r\n".to_owned(),
        format!("{MARK}Host: other.invalid\r\n"),
        "Host: \r\nX-Nexus-Scheme: https\r\n".into(),
        format!("{MARK}Authorization: {bearer}\r\n"),
        format!("{MARK}Authorization: Basic YTpi\r\n"),
        format!("{MARK}Cookie: a=b\r\n"),
        format!("{MARK}{UPGRADE}"),
        format!("{MARK}Upgrade: h2c\r\n"),
    ] {
        let answer = ask(&rig, &request(&head)).await;
        assert_eq!((answer.status, answer.body.len()), (400, 0), "{head}");
        answer.is_a_jams();
    }
    // The request line itself, to the letter.
    for before in [format!("GET {} HTTP/1.0\r\n", path(id)), format!("\r\nGET {} HTTP/1.1\r\n", path(id)), format!("GET {} HTTP/1.1\n", path(id))] {
        let answer = ask(&rig, &format!("{before}{MARK}\r\n")).await;
        assert_eq!((answer.status, answer.body.len()), (400, 0), "{before:?}");
    }
}

#[tokio::test]
async fn a_socket_is_opened_exactly_as_the_page_opens_it_or_refused() {
    let rig = Rig::with_jams("door-opening", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let id = host.start().await.link.invitation();
    let good = socket_opening(id);
    let swap = |from: &str, to: &str| {
        assert!(good.contains(from), "{from}");
        good.replace(from, to)
    };
    let with = |extra: &str| swap(BROWSER, &format!("{BROWSER}{extra}"));
    let origin = format!("Origin: {ORIGIN}\r\n");
    let other = |text: &str| swap(&origin, &format!("Origin: {text}\r\n"));
    for (status, bad) in [
        (403, swap(&origin, "")),
        (403, with(&origin)),
        (403, other("")),
        (403, other("null")),
        (403, other("*")),
        (403, other("http://fixture.invalid:8443")),
        (403, other("https://fixture.invalid")),
        (403, other("https://fixture.invalid:443")),
        (403, other("https://fixture.invalid:8443/")),
        (403, other("https://fixture.invalid:84430")),
        (403, other("https://FIXTURE.invalid:8443")),
        (403, other("https://fixture.invalid:8443.evil.invalid")),
        (403, other("https://evil.invalid")),
        (403, other(&format!("{ORIGIN}, https://evil.invalid"))),
        (403, with("Origin: https://evil.invalid\r\n")),
        (400, with("Cookie: a=b\r\n")),
        (400, with(&format!("Authorization: {}\r\n", rig.devices[0].bearer.authorization().as_str()))),
        (400, with("Sec-WebSocket-Protocol: jam\r\n")),
        (400, with("Host: fixture.invalid:8443\r\n")),
        (400, swap("Host: fixture.invalid:8443\r\n", "")),
        (400, with("Upgrade: websocket\r\n")),
        (400, with("Connection: Upgrade\r\n")),
        (400, with("Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n")),
        (400, with("Sec-WebSocket-Version: 13\r\n")),
        (400, swap("Upgrade: websocket\r\n", "")),
        (400, swap("Upgrade: websocket\r\n", "Upgrade: h2c\r\n")),
        (400, swap("Connection: keep-alive, Upgrade\r\n", "Connection: keep-alive\r\n")),
        (400, swap("Version: 13", "Version: 8")),
        (400, swap("dGhlIHNhbXBsZSBub25jZQ==", "c2hvcnQ=")),
        (400, swap("dGhlIHNhbXBsZSBub25jZQ==", "not base64 at all!!")),
        (400, swap("HTTP/1.1", "HTTP/1.0")),
        (400, format!("{good}\u{1}")),
    ] {
        let answer = ask(&rig, &bad).await;
        assert_eq!((answer.status, answer.body.len()), (status, 0), "{bad}");
        answer.is_a_jams();
    }
    assert_eq!(rig.jams().totals(), (1, 0));
    // And the one it opens is let in, with everything a caller may claim of itself ignored.
    let claims = "X-Forwarded-For: 203.0.113.9\r\nX-Real-IP: 203.0.113.9\r\nCF-Connecting-IP: 203.0.113.9\r\nForwarded: for=203.0.113.9\r\nRemote-User: admin\r\n";
    let mut sam = Browser::open_with(&rig, &with(claims), None).await;
    sam.enter("Sam").await.unwrap();
}

/// The rest of the server with Jams on is the rest of the server with them off.
#[tokio::test]
async fn every_other_route_answers_as_it_did() {
    let (off, on) = (Rig::new("door-rest-off", 2, &[1], false).await, Rig::with_jams("door-rest-on", &[1]).await);
    let host = async { let mut host = on.open_jam(0).await; host.start().await; host }.await;
    let mut requests = Vec::new();
    for method in ["GET", "HEAD", "POST", "OPTIONS"] {
        for path in ["/", "/nexus/", "/nexus/api/hello", "/nexus/admin/", "/nexus/api/live", "/nexus/api/signin", "/nexus/api/signout", "/nexus/api/devices", "/nexus/api/admin/accounts", "/nexus/api/requests", "/nexus/api/nothing", "/nexus/jam/", "/jamx", "/favicon.ico", "/robots.txt", "/.well-known/nexus"] {
            for extra in ["", "Origin: https://fixture.invalid:8443\r\n", "Content-Length: 2\r\n"] {
                let body = if extra.starts_with("Content") { "{}" } else { "" };
                requests.push(format!("{method} {path} HTTP/1.1\r\n{MARK}{extra}Connection: close\r\n\r\n{body}"));
            }
        }
    }
    requests.push("GET /nexus/api/hello HTTP/1.1\r\nHost: x\r\n\r\n".into());
    for request in requests {
        let mut said = Vec::new();
        for rig in [&off, &on] {
            let text = String::from_utf8_lossy(&whole(rig, request.as_bytes()).await).replace(r#","jams3""#, "").replace(&rig.accounts.backend.to_hex(), "BACKEND");
            said.push(text.split("\r\n").filter(|line| {
                let line = line.to_ascii_lowercase();
                !line.starts_with("date:") && !line.starts_with("x-nexus-time:") && !(request.contains("/hello") && line.starts_with("content-length:"))
            }).collect::<Vec<_>>().join("\n"));
        }
        assert_eq!(said[0], said[1], "{request}");
    }
    drop(host);
}

// ----- What a guest may say ------------------------------------------------------------------

#[tokio::test]
async fn one_frame_out_of_form_closes_the_socket() {
    let rig = Rig::with_jams("door-frames", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let text = |text: &str| Wire::masked_bytes(0x81, text.as_bytes());
    let long = format!(r#"{{"join":{{"name":"{}","terms":1}}}}"#, "a".repeat(limits::FROM_GUEST_MAX - 29));
    assert_eq!(long.len(), limits::FROM_GUEST_MAX + 1);
    let mut unmasked = vec![0x81, 12];
    unmasked.extend(br#"{"beat":{}}"#);
    unmasked.push(b' ');
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("nothing", text("")),
        ("not JSON", text("join")),
        ("no word", text("{}")),
        ("two words", text(r#"{"beat":{},"leave":{}}"#)),
        ("one word twice", text(r#"{"beat":{},"beat":{}}"#)),
        ("two messages", text(r#"{"beat":{}}{"beat":{}}"#)),
        ("a list", text(r#"[{"beat":{}}]"#)),
        ("more in it", text(r#"{"beat":{"a":1}}"#)),
        ("a field more", text(r#"{"join":{"name":"Sam","terms":1,"account":1}}"#)),
        ("a field twice", text(r#"{"join":{"name":"Sam","name":"Ann","terms":1}}"#)),
        ("a field less", text(r#"{"join":{"name":"Sam"}}"#)),
        ("a number as text", text(r#"{"join":{"name":"Sam","terms":"1"}}"#)),
        ("not whole", text(r#"{"join":{"name":"Sam","terms":1.5}}"#)),
        ("less than none", text(r#"{"search":{"n":-1,"text":"a"}}"#)),
        ("too large a number", text(r#"{"search":{"n":99999999999999999999,"text":"a"}}"#)),
        ("too deep", text(r#"{"join":{"name":[[[["a"]]]],"terms":1}}"#)),
        ("a thousand deep", text(&"[".repeat(1_000))),
        ("a handle that is none", text(r#"{"add":{"n":1,"run":"00","generation":1,"handle":"../x"}}"#)),
        ("the host's word", text(r#"{"publish":{}}"#)),
        ("the app's word", text(r#"{"jam":{"v":1,"read":{"ask":1}}}"#)),
        ("a device's word", text(r#"{"peer":{}}"#)),
        ("play", text(r#"{"play":{}}"#)),
        ("not text in it", Wire::masked_bytes(0x81, b"{\"join\":{\"name\":\"\xff\",\"terms\":1}}")),
        ("too long", text(&long)),
        ("far too long", text(&"a".repeat(70_000))),
        ("binary", Wire::masked_bytes(0x82, br#"{"beat":{}}"#)),
        ("compressed", Wire::masked_bytes(0xc1, br#"{"beat":{}}"#)),
        ("a kind there is not", Wire::masked_bytes(0x83, br#"{"beat":{}}"#)),
        ("the end of nothing", Wire::masked_bytes(0x80, br#"{"beat":{}}"#)),
        ("unmasked", unmasked),
        ("a length of sixty-four bits", vec![0x81, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 2, 3, 4]),
    ];
    for (what, bytes) in &cases {
        let mut browser = Browser::open(&rig, started.link.invitation()).await;
        browser.wire.send(bytes).await.unwrap();
        match browser.told().await {
            // A frame that cannot be read is told so; what is not even a frame may only be cut.
            Some(ToGuest::Over(over)) => {
                assert_eq!(over.why, Closing::Unreadable, "{what}");
                assert!(browser.told().await.is_none(), "{what}");
            }
            None => {}
            other => panic!("{what}: {other:?}"),
        }
    }
    assert_eq!(rig.jams().totals(), (1, 0), "and nobody came in");
    // Nor does one who is in get any further with it, or anyone else lose by it.
    let mut ann = Browser::join(&rig, &started, "Ann").await;
    let mut sam = Browser::join(&rig, &started, "Sam").await;
    sam.wire.send(&cases[0].1).await.unwrap();
    assert_eq!(sam.over().await, Closing::Unreadable);
    ann.view(|view| view.here == 1).await;
    assert_eq!(rig.jams().totals(), (1, 2), "its way back is held");
}

#[tokio::test]
async fn four_frames_a_second_and_no_more() {
    let rig = Rig::with_jams("door-rate", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let mut ann = Browser::join(&rig, &started, "Ann").await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    for _ in 0..2 {
        for _ in 0..4 {
            ann.say(&FromGuest::Beat(Default::default())).await;
        }
        tokio::time::sleep(Duration::from_millis(1_500)).await;
    }
    // The socket's own small frames are counted with the rest.
    for opcode in [0x81, 0x89, 0x8a] {
        let mut sam = Browser::join(&rig, &started, "Sam").await;
        for _ in 0..5 {
            let beat: &[u8] = if opcode == 0x81 { br#"{"beat":{}}"# } else { b"" };
            let _ = sam.wire.masked(opcode, beat).await;
        }
        loop {
            match sam.frame().await {
                Some((0x81, text)) => {
                    if let ToGuest::Over(over) = ToGuest::read(&text).unwrap() {
                        assert_eq!(over.why, Closing::TooMany);
                        // Its place is held, and its connection let go, before it is told.
                        assert_eq!(rig.jams().here(), 1);
                        break;
                    }
                }
                Some((0x8a, _)) => {}
                other => panic!("{other:?}"),
            }
        }
    }
    ann.view(|view| view.here == 1).await;
}

/// A message in endless empty pieces is never a message, so it is its bytes that are counted.
#[tokio::test]
async fn a_message_that_never_ends_is_cut_off() {
    let rig = Rig::with_jams("door-pieces", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let mut sam = Browser::join(&rig, &started, "Sam").await;
    sam.wire.masked(0x01, b"{").await.unwrap();
    let pieces = Wire::masked_bytes(0x00, b"").repeat(2_000);
    let mut sent = 0;
    let cut = timeout(WAIT, async {
        while sam.wire.0.get_mut().write_all(&pieces).await.is_ok() {
            sent += pieces.len();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await;
    assert!(cut.is_ok(), "still taken after {sent} bytes");
    let mut host_still = Browser::join(&rig, &started, "Ann").await;
    host_still.view(|_| true).await;
}

#[tokio::test]
async fn five_seconds_to_join_and_nothing_before_it() {
    let rig = Rig::with_jams("door-join", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let mut early = Browser::open(&rig, started.link.invitation()).await;
    let (run, handle) = (started.run, Handle::from_bytes([1; 16]));
    // (A sign of life from one that has not come in has no answer: the next is the next one's.)
    early.say(&FromGuest::Beat(Default::default())).await;
    for said in [FromGuest::Read(Read { n: None }), FromGuest::Search(guest::Ask { n: 1, text: Typed::new("a") }), FromGuest::Add(Add { n: 1, run, generation: 1, handle, next: false })] {
        early.say(&said).await;
        assert!(matches!(early.told().await, Some(ToGuest::No(no)) if no.why == guest::Why::OutOfOrder), "and no state is told");
    }
    let mut named = Browser::open(&rig, started.link.invitation()).await;
    assert_eq!(named.enter("\u{202e}\u{200b} ").await, Err(guest::Why::Name));
    named.say(&FromGuest::Join(Join { name: Typed::new("Sam"), terms: guest::TERMS + 1 })).await;
    assert_eq!(named.welcomed().await, Err(guest::Why::Terms));
    named.enter("Sam").await.unwrap();
    pass(&mut host, 5_000).await;
    assert_eq!(early.over().await, Closing::TooSlow);
    assert_eq!(rig.jams().totals(), (1, 1));
}

#[tokio::test]
async fn a_guest_silent_for_a_minute_is_closed_and_one_that_beats_is_not() {
    let rig = Rig::with_jams("door-silent", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let (mut sam, mut ann) = (Browser::join(&rig, &started, "Sam").await, Browser::join(&rig, &started, "Ann").await);
    for _ in 0..2 {
        pass(&mut host, 25_000).await;
        ann.say(&FromGuest::Beat(Default::default())).await;
        // The server beats too, so that a browser knows a dead line from a quiet one.
        for guest in [&mut ann, &mut sam] {
            guest.until(|told| matches!(told, ToGuest::Beat(_)).then_some(())).await;
        }
    }
    pass(&mut host, 10_000).await;
    assert_eq!(sam.over().await, Closing::Silent);
    ann.view(|view| view.here == 1).await;
}

// ----- Coming back ---------------------------------------------------------------------------

#[tokio::test]
async fn coming_back_takes_the_place_of_the_old_connection() {
    let rig = Rig::with_jams("door-back", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let mut sam = Browser::join(&rig, &started, "Sam").await;
    let first = sam.me().clone();
    let mut again = Browser::resume(&rig, &started, first.proof).await.unwrap();
    assert_eq!(sam.over().await, Closing::Replaced);
    assert_eq!((again.me().participant, again.me().name.as_str()), (first.participant, "Sam"));
    assert!(again.me().proof != first.proof, "a proof is used once");
    again.say(&FromGuest::Read(Read { n: None })).await;
    for _ in 0..2 {
        again.view(|_| true).await;
    }
    assert_eq!(Browser::resume(&rig, &started, first.proof).await.err(), Some(guest::Why::PlaceGone));
    // Another by the same name is another, with nothing of the first's.
    let other = Browser::join(&rig, &started, "Sam").await;
    assert_ne!((other.me().participant, other.me().name.as_str()), (first.participant, "Sam"));
    // Held in memory with no clock on it, as a phone in a pocket is: back after longer than the
    // two minutes there once were, twice over (J5b).
    let proof = again.me().proof;
    drop(again);
    connected(&rig, 1).await;
    pass(&mut host, 115_000).await;
    let back = Browser::resume(&rig, &started, proof).await.unwrap();
    let proof = back.me().proof;
    drop(back);
    // (The other has been silent for a minute by now, and is held too.)
    connected(&rig, 0).await;
    pass(&mut host, 125_000).await;
    let back = Browser::resume(&rig, &started, proof).await.expect("held still");
    assert_eq!(back.me().name.as_str(), "Sam");
    drop(back);
    // Leaving is at once, and for good.
    let mut ann = Browser::join(&rig, &started, "Ann").await;
    let proof = ann.me().proof;
    ann.say(&FromGuest::Leave(Default::default())).await;
    assert_eq!(ann.over().await, Closing::Left);
    assert_eq!(Browser::resume(&rig, &started, proof).await.err(), Some(guest::Why::PlaceGone));
}

// ----- How many ------------------------------------------------------------------------------

#[tokio::test]
async fn the_places_are_counted_and_the_host_manages_a_full_jam() {
    let rig = Rig::with_jams("door-full", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let mut guests = Vec::new();
    for _ in 0..limits::PLACES {
        guests.push(Browser::join(&rig, &started, "Sam").await);
    }
    // Turned away, and the socket closed at once: there are few that may wait to join.
    let mut late = Browser::open(&rig, started.link.invitation()).await;
    let at = Instant::now();
    assert_eq!(late.enter("Ann").await, Err(guest::Why::Full));
    assert!(late.told().await.is_none());
    // (It has five seconds to join, and would else be closed by those.)
    assert!(at.elapsed() < Duration::from_secs(3), "{:?}", at.elapsed());
    // A held place gives way to somebody new: the one away the longest (J5b).
    drop(guests.pop());
    host_hears(&mut host, |people| people.iter().filter(|person| person.here).count() == limits::PLACES - 1).await;
    guests.push(Browser::join(&rig, &started, "Ann").await);
    assert_eq!(Browser::open(&rig, started.link.invitation()).await.enter("Bea").await, Err(guest::Why::Full));
    // Every attempt a minute has is spent, by someone who has the link.
    flood(&rig, started.link.invitation()).await;
    let mut wire = Wire::connect(rig.at, None).await;
    assert_eq!(wire.request(&socket_opening(started.link.invitation())).await.status, 429, "before a socket is made");
    // The host has none of that to wait for.
    let run = host.run();
    let gone = guests[0].me().participant;
    let at = Instant::now();
    assert!(matches!(host.ask(FromHost::Remove(Remove { ask: 3, run, participant: gone })).await, ToHost::Done(_)));
    let ToHost::Replaced(replaced) = host.ask(FromHost::Replace(Replace { ask: 4, run, generation: 1 })).await else { panic!() };
    assert!(at.elapsed() < Duration::from_secs(5), "its minute is nothing to the host");
    assert_eq!(guests[0].over().await, Closing::Removed);
    for guest in &mut guests[1..] {
        assert_eq!(guest.over().await, Closing::LinkReplaced);
    }
    assert_eq!(rig.jams().totals(), (1, 0));
    // The old link and every proof with it are nothing; room comes back with the minute.
    pass(&mut host, 60_000).await;
    let mut old = Browser::open(&rig, started.link.invitation()).await;
    assert!(matches!(old.told().await, Some(ToGuest::No(no)) if no.why == guest::Why::Unavailable));
    let renewed = Started { link: replaced.link, ..started };
    assert_eq!(Browser::resume(&rig, &renewed, guests[1].me().proof).await.err(), Some(guest::Why::PlaceGone));
    Browser::join(&rig, &renewed, "Ann").await;
    assert!(matches!(host.ask(FromHost::End(EndRun { ask: 5, run, record: None, last: None })).await, ToHost::Done(_)));
}

/// Ask for this link's page until the server will hear no more of it.
async fn flood(rig: &Rig, id: Invitation) {
    for _ in 0..limits::ATTEMPTS_PER_MINUTE + 1 {
        let answer = get(rig, &path(id)).await;
        if answer.status == 429 {
            return answer.is_a_jams();
        }
    }
    panic!("still answered");
}

/// Strangers with no link spend what is theirs to spend, and nothing that people who have one
/// join or come back by.
#[tokio::test]
async fn a_flood_of_links_that_are_nobodys_keeps_no_guest_from_coming_back() {
    let rig = Rig::with_jams("door-strangers", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let sam = Browser::join(&rig, &started, "Sam").await;
    flood(&rig, unknown()).await;
    let mut wire = Wire::connect(rig.at, None).await;
    assert_eq!(wire.request(&socket_opening(unknown())).await.status, 429);
    let (me, proof) = (sam.me().participant, sam.me().proof);
    drop(sam);
    let mut back = Browser::resume(&rig, &started, proof).await.expect("its place");
    assert_eq!(back.me().participant, me);
    back.view(|view| view.here == 1).await;
    assert_eq!(get(&rig, &path(started.link.invitation())).await.status, 200);
    Browser::join(&rig, &started, "Ann").await;
}

/// One person with the link who opens every place there is and says nothing: whoever joins or
/// comes back takes the place of the oldest.
#[tokio::test]
async fn openings_that_say_nothing_keep_no_guest_from_coming_back() {
    let rig = Rig::with_jams("door-silent-openings", &[1]).await;
    rig.jams().stop_the_clock();
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let sam = Browser::join(&rig, &started, "Sam").await;
    let proof = sam.me().proof;
    drop(sam);
    connected(&rig, 0).await;
    let mut held = Vec::new();
    for _ in 0..limits::OPENINGS {
        held.push(Browser::open(&rig, started.link.invitation()).await);
    }
    connected(&rig, limits::OPENINGS).await;
    rig.jams().later(limits::OPENING_KEPT_MS);
    let back = Browser::resume(&rig, &started, proof).await.expect("its place");
    assert_eq!(held[0].over().await, Closing::TooSlow);
    assert_eq!(rig.jams().here(), limits::OPENINGS);
    drop(back);
}

/// One that keeps its end open after it was sent away takes no room from anybody: as many as a
/// link may open in a moment leave every place but the eight openings'.
#[tokio::test]
async fn openings_that_will_not_go_hold_no_room() {
    let rig = Rig::with_jams("door-lingering", &[1]).await;
    rig.jams().stop_the_clock();
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let sam = Browser::join(&rig, &started, "Sam").await;
    let mut held = Vec::new();
    for number in 0..limits::GUESTS + 3 * limits::OPENINGS {
        let mut wire = Wire::connect(rig.at, None).await;
        let head = wire.request(&socket_opening(started.link.invitation())).await;
        assert_eq!(head.status, 101, "the {number}th");
        held.push(wire);
    }
    // And once the eight have had their moment, whoever comes is let in.
    rig.jams().later(limits::OPENING_KEPT_MS);
    Browser::join(&rig, &started, "Ann").await;
    assert_eq!(rig.jams().here(), 1 + limits::OPENINGS);
    drop((sam, held));
}

/// The answer to a way back is lost with its connection: the proof it was asked for by, which
/// is all the browser has, is still good.
#[tokio::test]
async fn a_way_back_whose_answer_was_lost_is_there_still() {
    let rig = Rig::with_jams("door-lost", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let sam = Browser::join(&rig, &started, "Sam").await;
    let (me, proof) = (sam.me().participant, sam.me().proof);
    drop(sam);
    let unheard = Browser::resume(&rig, &started, proof).await.unwrap();
    let never = unheard.me().proof;
    drop(unheard);
    let mut back = Browser::resume(&rig, &started, proof).await.expect("as good as before");
    assert_eq!(back.me().participant, me);
    assert_eq!(Browser::resume(&rig, &started, never).await.err(), Some(guest::Why::PlaceGone));
    back.say(&FromGuest::Beat(Default::default())).await;
    back.say(&FromGuest::Read(Read { n: None })).await;
    back.view(|_| true).await;
    back.view(|_| true).await;
    assert_eq!(Browser::resume(&rig, &started, proof).await.err(), Some(guest::Why::PlaceGone), "and once it is heard, no more");
}

/// Until the server has seen the connections that are gone go.
async fn connected(rig: &Rig, guests: usize) {
    timeout(WAIT, async {
        while rig.jams().here() != guests {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("as many guests as that");
}

async fn host_hears(host: &mut JamHost, wanted: impl Fn(&[app::Person]) -> bool) {
    loop {
        if let ToHost::People(people) = host.told().await
            && wanted(&people.people)
        {
            return;
        }
    }
}

#[tokio::test]
async fn eight_openings_and_sixty_four_guests_over_all_jams() {
    let rig = Rig::with_jams("door-all", &[1, 1, 1, 1]).await;
    rig.jams().stop_the_clock();
    let (mut hosts, mut runs) = (Vec::new(), Vec::new());
    for index in 0..4 {
        let mut host = rig.open_jam(index).await;
        runs.push(host.start().await);
        hosts.push(host);
    }
    let mut openings = Vec::new();
    for index in 0..limits::OPENINGS {
        openings.push(Browser::open(&rig, runs[index % 4].link.invitation()).await);
    }
    // A ninth takes the place of the first of its own Jam.
    rig.jams().later(limits::OPENING_KEPT_MS);
    let ninth = Browser::open(&rig, runs[3].link.invitation()).await;
    assert_eq!(openings[3].over().await, Closing::TooSlow);
    assert_eq!(rig.jams().here(), limits::OPENINGS);
    drop((openings, ninth));
    connected(&rig, 0).await;
    let mut guests = Vec::new();
    for index in 0..limits::GUESTS {
        guests.push(Browser::join(&rig, &runs[index / limits::PLACES], &format!("Guest {index}")).await);
    }
    assert_eq!(rig.jams().totals(), (4, limits::GUESTS));
    assert_eq!(Browser::open(&rig, runs[3].link.invitation()).await.enter("Ann").await, Err(guest::Why::Busy));
    // Every one of them is shown its own Jam.
    for (index, guest) in guests.iter_mut().enumerate() {
        assert_eq!(guest.view(|_| true).await.run, runs[index / limits::PLACES].run);
    }
}

/// With every place at the guests' own door taken, they wait and nobody else does.
#[tokio::test]
async fn the_guests_door_is_apart_from_everybody_elses() {
    let rig = Rig::with_jams("door-lane", &[2]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let held = rig.jams().fill_door();
    let answer = get(&rig, &path(started.link.invitation())).await;
    assert_eq!(answer.status, 503);
    answer.is_a_jams();
    let mut wire = Wire::connect(rig.at, None).await;
    assert_eq!(wire.request(&socket_opening(started.link.invitation())).await.status, 503);
    assert_eq!(rig.shell.serving(), 0, "none of it is the accounts' room");
    assert_eq!(get(&rig, proto::HELLO).await.status, 200);
    let (_line, _) = rig.open(1).await;
    assert!(host.has_one().await);
    drop(held);
    Browser::join(&rig, &started, "Sam").await;
}

/// One that stops reading is closed in its own time, and nobody else waits for it.
#[tokio::test]
async fn a_guest_that_does_not_read_is_closed_and_holds_up_nobody() {
    let rig = Rig::with_jams("door-slow", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let mut slow = Browser::open_with(&rig, &socket_opening(started.link.invitation()), Some(2048)).await;
    slow.enter("Slow").await.unwrap();
    let mut ann = Browser::join(&rig, &started, "Ann").await;
    let long = "long words ".repeat(10);
    let begun = Instant::now();
    while rig.jams().here() == 2 {
        assert!(begun.elapsed() < Duration::from_secs(60), "still held");
        host.publish(1, |view| {
            let pick = |number: u8| app::Pick { pick: SongId::from_bytes([number; 16]), by: 1, title: shown(&long), artist: shown(&long) };
            view.picks = Upto::new((1..=40).map(pick).collect()).unwrap();
        }).await;
        let (revision, sent) = (host.view.revision, Instant::now());
        ann.view(|view| view.later.len() == 40).await;
        // One write to the slow one may take five seconds: nobody waits for that.
        assert!(sent.elapsed() < Duration::from_secs(3), "revision {revision}");
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
}

/// The same, for what the network itself holds for it: a guest that speaks and never reads is
/// closed after less than a megabyte, not after all that the system would keep for it.
#[tokio::test]
async fn little_is_held_for_a_guest_that_speaks_and_does_not_read() {
    let rig = Rig::with_jams("door-held", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let mut slow = Browser::open_with(&rig, &socket_opening(started.link.invitation()), Some(64 * 1024)).await;
    slow.enter("Slow").await.unwrap();
    let mut ann = Browser::join(&rig, &started, "Ann").await;
    let long = "long words ".repeat(10);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let (begun, mut sent, mut size) = (Instant::now(), 0, 0);
    while rig.jams().here() == 2 {
        assert!(begun.elapsed() < Duration::from_secs(50), "still held, after {sent} states of {size} bytes");
        if sent % 2 == 0 {
            let _ = slow.wire.masked(0x81, br#"{"beat":{}}"#).await;
        }
        host.publish(1, |view| {
            let pick = |number: u8| app::Pick { pick: SongId::from_bytes([number; 16]), by: 1, title: shown(&long), artist: shown(&long) };
            view.picks = Upto::new((1..=40).map(pick).collect()).unwrap();
        }).await;
        let seen = ann.view(|view| view.later.len() == 40).await;
        size = ToGuest::View(seen).encode().unwrap().bytes().len();
        sent += 1;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // (The five seconds its last write is given are some twenty states more, none of them held.)
    println!("closed after {sent} states of {size} bytes, {:?}", begun.elapsed());
    assert!(sent * size < 1024 * 1024, "{sent} states of {size} bytes");
}

// ----- Once, or not at all -------------------------------------------------------------------

#[tokio::test]
async fn a_change_is_asked_of_the_host_once_however_often_it_is_said() {
    let rig = Rig::with_jams("door-once", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let mut sam = Browser::join(&rig, &started, "Sam").await;
    let handle = sam.find(&mut host, 1, 5).await;
    let n = sam.add(handle).await;
    sam.until(|told| matches!(told, ToGuest::Pending(pending) if pending.n == n).then_some(())).await;
    let asked = apply(&mut host).await;
    // The same number again, by the page or by the network, is the same press. (Four frames fit
    // in a second, and this is the fifth.)
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    sam.n -= 1;
    sam.add(handle).await;
    sam.until(|told| matches!(told, ToGuest::Pending(pending) if pending.n == n).then_some(())).await;
    applied(&mut host, &asked, 5).await;
    assert_eq!(sam.result(n).await, Outcome::Added);
    sam.n -= 1;
    sam.add(handle).await;
    assert_eq!(sam.result(n).await, Outcome::Added, "what became of it, not another");
    // The answer lost with the connection is there on the way back.
    let mut back = Browser::resume(&rig, &started, sam.me().proof).await.unwrap();
    assert_eq!(back.n, n);
    back.say(&FromGuest::Read(Read { n: Some(n) })).await;
    assert_eq!(back.result(n).await, Outcome::Added);
    // The host was asked once.
    host.say(&FromHost::Read(app::Ask { ask: 70 })).await;
    loop {
        match host.told().await {
            ToHost::Apply(_) => panic!("asked twice"),
            ToHost::Mine(_) => break,
            _ => {}
        }
    }
    // Its own song it may take back.
    let gone = back.withdraw(SongId::from_bytes([5; 16])).await;
    let asked = apply(&mut host).await;
    assert!(matches!(&asked.change, app::Change::Withdraw(it) if it.pick == SongId::from_bytes([5; 16])));
    host.view.revision += 1;
    host.view.picks = Upto::none();
    let (run, view) = (host.run(), host.view.clone());
    host.say(&FromHost::Applied(app::Applied { run, op: asked.op, pick: Some(SongId::from_bytes([5; 16])), view })).await;
    assert_eq!(back.result(gone).await, Outcome::Withdrawn);
}

#[tokio::test]
async fn no_answer_is_could_not_confirm_and_nothing_is_sent_again() {
    let rig = Rig::with_jams("door-unknown", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let mut sam = Browser::join(&rig, &started, "Sam").await;
    let handle = sam.find(&mut host, 1, 5).await;
    let n = sam.add(handle).await;
    let asked = apply(&mut host).await;
    pass(&mut host, limits::CHANGE_WITHIN_MS + 100).await;
    assert_eq!(sam.result(n).await, Outcome::Unknown);
    assert!(matches!(host.ask(FromHost::Read(app::Ask { ask: 70 })).await, ToHost::Mine(_)), "and the host is not asked again");
    // It had been done after all: the list shows it, whoever looks.
    applied(&mut host, &asked, 5).await;
    host.publish(1, |_| {}).await;
    sam.view(|view| view.later.len() == 1).await;
}

#[tokio::test]
async fn one_guest_cannot_take_back_anothers_or_have_more_than_five() {
    let rig = Rig::with_jams("door-forged", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let (mut sam, mut other) = (Browser::join(&rig, &started, "Sam").await, Browser::join(&rig, &started, "Sam").await);
    host.publish(1, |view| {
        let pick = |number: u8| app::Pick { pick: SongId::from_bytes([number; 16]), by: 1, title: shown("River"), artist: shown("A band") };
        view.picks = Upto::new((1..=5).map(pick).collect()).unwrap();
    }).await;
    for guest in [&mut sam, &mut other] {
        guest.view(|view| view.later.len() == 5).await;
    }
    let n = other.withdraw(SongId::from_bytes([1; 16])).await;
    assert_eq!(other.result(n).await, Outcome::NotYours);
    let handle = sam.find(&mut host, 1, 9).await;
    let n = sam.add(handle).await;
    assert_eq!(sam.result(n).await, Outcome::FiveWaiting);
    // Nor use what the other found.
    let n = other.add(handle).await;
    assert_eq!(other.result(n).await, Outcome::SearchAgain);
    assert!(matches!(host.ask(FromHost::Read(app::Ask { ask: 70 })).await, ToHost::Mine(_)), "the host heard none of it");
}

// ----- Searches and the picture --------------------------------------------------------------

#[tokio::test]
async fn what_is_found_goes_to_the_one_who_asked() {
    let rig = Rig::with_jams("door-search", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let (mut sam, mut ann) = (Browser::join(&rig, &started, "Sam").await, Browser::join(&rig, &started, "Ann").await);
    sam.find(&mut host, 1, 5).await;
    // Ann was told of everything but that.
    ann.say(&FromGuest::Read(Read { n: None })).await;
    let mut views = 0;
    while views < 2 {
        match ann.told().await.unwrap() {
            ToGuest::View(_) => views += 1,
            ToGuest::Matches(_) => panic!("another's search"),
            _ => {}
        }
    }
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let wrong = |text: &str, n| FromGuest::Search(guest::Ask { n, text: Typed::new(text) });
    for (n, text) in [(1, String::new()), (2, " \t ".into()), (3, "a".repeat(65)), (4, "\u{1f3b5}".repeat(49))] {
        ann.say(&wrong(&text, n)).await;
        ann.until(|told| matches!(told, ToGuest::No(no) if no.n == Some(n) && no.why == guest::Why::Text).then_some(())).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    // Nobody at the host answers: two seconds, and it says so.
    ann.say(&wrong("lake", 5)).await;
    pass(&mut host, limits::SEARCH_WITHIN_MS).await;
    ann.until(|told| matches!(told, ToGuest::No(no) if no.n == Some(5) && no.why == guest::Why::SearchSlow).then_some(())).await;
}

#[tokio::test]
async fn the_picture_is_the_playing_songs_and_sent_once() {
    let rig = Rig::with_jams("door-cover", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let sound = host.line.sound(Some(1), true, false);
    host.line.send(sound).await;
    (host.view.state, host.view.now) = (Playing::Playing, now_playing(8));
    let started = host.start().await;
    let mut sam = Browser::join(&rig, &started, "Sam").await;
    let run = host.run();
    let cover = |number: u8, shade: u8| FromHost::Cover(Cover { run, song: SongId::from_bytes([number; 16]), pixels: Pixels::new(&[shade; Pixels::BYTES]) });
    // Another song's, then the right one's, then that again.
    host.say(&cover(7, 1)).await;
    host.say(&cover(8, 2)).await;
    host.say(&cover(8, 3)).await;
    assert!(host.has_one().await);
    let mut ann = Browser::join(&rig, &started, "Ann").await;
    for guest in [&mut sam, &mut ann] {
        guest.say(&FromGuest::Read(Read { n: None })).await;
        guest.say(&FromGuest::Leave(Default::default())).await;
        let mut covers = Vec::new();
        loop {
            match guest.told().await.unwrap() {
                ToGuest::Cover(cover) => covers.push((cover.song, cover.pixels)),
                ToGuest::Over(_) => break,
                _ => {}
            }
        }
        assert_eq!(covers, [(SongId::from_bytes([8; 16]), Pixels::new(&[2; Pixels::BYTES]))]);
    }
    // One of any other size is no message, and costs the host nothing but the answer.
    let pixels = "A".repeat(64 * 64 * 4 - 4);
    let wrong = format!(r#"{{"jam":{{"v":1,"cover":{{"run":"{}","song":"{}","pixels":"{pixels}"}}}}}}"#, run.to_hex(), "08".repeat(16));
    host.line.wire.masked(0x81, wrong.as_bytes()).await.unwrap();
    loop {
        match host.told().await {
            ToHost::No(no) => break assert_eq!(no.why, Why::Unreadable),
            ToHost::People(_) => {}
            other => panic!("{other:?}"),
        }
    }
    // The next song begins with none.
    host.publish(1, |view| view.now = now_playing(9)).await;
    let mut eve = Browser::join(&rig, &started, "Eve").await;
    eve.view(|view| view.now.as_ref().is_some_and(|now| now.song == SongId::from_bytes([9; 16]))).await;
    eve.say(&FromGuest::Leave(Default::default())).await;
    while let Some(told) = eve.told().await {
        assert!(!matches!(told, ToGuest::Cover(_)));
    }
}

/// A host gone for a moment, a restart of the run, and the end, as a browser sees them.
#[tokio::test]
async fn the_host_away_and_the_end_are_told() {
    let rig = Rig::with_jams("door-away", &[1]).await;
    let mut host = rig.open_jam(0).await;
    let started = host.start().await;
    let mut sam = Browser::join(&rig, &started, "Sam").await;
    let view: HostView = host.view.clone();
    drop(host);
    assert!(!sam.view(|view| view.state == State::HostAway).await.open);
    let mut host = rig.open_jam(0).await;
    host.view = view;
    host.run = Some(started.clone());
    host.attach(started.run, started.proof).await.unwrap();
    sam.view(|view| view.state == State::Waiting && view.open).await;
    let run = host.run();
    host.view.revision += 1;
    let view = host.view.clone();
    host.say(&FromHost::Publish(Publish { run, grant: 2, view })).await;
    host.ask(FromHost::End(EndRun { ask: 9, run, record: None, last: None })).await;
    assert_eq!(sam.over().await, Closing::Ended);
}
