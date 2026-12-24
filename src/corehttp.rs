//! Pictures from elsewhere on the web: covers and artist pictures the server gives only an
//! address for.

/// How many redirects in a row a picture is followed through.
const HOPS: usize = 5;

/// A picture on the web: over HTTPS at every step, never from an address on this machine or its
/// network (one written so: `next`; a name that leads there: the agent's own resolver,
/// `subsonic::dns::PublicResolver`), and only a picture. With no more than `limit` bytes. If there
/// is none, the status that said so, where it got as far as one.
pub fn picture(address: &str, limit: u64) -> Result<Vec<u8>, Option<u16>> {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    if !address.starts_with("https://") {
        return Err(None);
    }
    let agent = AGENT.get_or_init(|| crate::subsonic::make_public_agent(std::time::Duration::from_secs(50)));
    picture_by(address, limit, |address| agent.get(address).config().timeout_global(Some(std::time::Duration::from_secs(45))).build().call())
}

/// `picture`, each address asked for by `ask` (a test's stand-in).
fn picture_by(address: &str, limit: u64, ask: impl Fn(&str) -> Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Vec<u8>, Option<u16>> {
    let mut address = address.to_string();
    let mut answer = ask(&address).map_err(|_| None)?;
    for _ in 0..HOPS {
        if !matches!(answer.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            break;
        }
        let place = answer.headers().get("location").and_then(|place| place.to_str().ok()).and_then(|place| next(&address, place));
        address = place.ok_or(None)?;
        answer = ask(&address).map_err(|_| None)?;
    }
    let status = answer.status().as_u16();
    let kind = answer.headers().get("content-type").and_then(|kind| kind.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
    if status != 200 || !kind.starts_with("image/") {
        return Err(Some(status));
    }
    answer.body_mut().with_config().limit(limit).read_to_vec().map_err(|_| None)
}

/// Where a redirect from `from` to `location` leads, if it's to be followed.
fn next(from: &str, location: &str) -> Option<String> {
    let from: ureq::http::Uri = from.parse().ok()?;
    if from.scheme_str()? != "https" {
        return None;
    }
    // Resolved against the address that answered as the old client (ureq) resolved it, then
    // judged.
    let to = join(&from, location)?;
    let uri: ureq::http::Uri = to.parse().ok()?;
    if !uri.scheme_str()?.eq_ignore_ascii_case("https") || uri.authority()?.as_str().contains('@') {
        return None;
    }
    let host = uri.host()?.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return None;
    }
    // (A name is judged where it's connected to: see `PublicResolver`.)
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => crate::subsonic::far_away(ip).then_some(to),
        Err(_) => Some(to),
    }
}

/// Where a redirect from `base` to `location` leads, resolved as ureq-proto 0.7.1 (the client
/// 0.40.10 followed redirects with) resolves it (`client::amended::join`): a whole address as it
/// is; "//host/path" that host on the base's scheme; "/path" a path on the base's host; anything
/// else against the base's folder, "." passed over and ".." a folder up, and refused above the
/// root (so "?query" lands in the folder, as there). `None` where it refused.
fn join(base: &ureq::http::Uri, location: &str) -> Option<String> {
    if location.parse::<ureq::http::Uri>().ok().is_some_and(|uri| uri.scheme().is_some()) {
        return Some(location.to_string());
    }
    let scheme = base.scheme_str()?;
    if location.starts_with("//") {
        let joined: ureq::http::Uri = format!("{scheme}:{location}").parse().ok()?;
        return Some(joined.to_string());
    }
    let authority = base.authority()?;
    let path = if location.starts_with('/') {
        location.to_string()
    } else {
        let mut joiner: Vec<&str> = base.path().split('/').collect();
        if joiner.len() > 1 {
            joiner.pop();
        }
        for segment in location.split('/') {
            match segment {
                "." => {}
                ".." if joiner.len() == 1 => return None,
                ".." => {
                    joiner.pop();
                }
                _ => joiner.push(segment),
            }
        }
        joiner.join("/")
    };
    let joined: ureq::http::Uri = format!("{scheme}://{authority}{path}").parse().ok()?;
    Some(joined.to_string())
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::subsonic::fake;

    /// A picture on the web: redirects are followed over HTTPS on the open internet only, and
    /// nothing but a whole picture within the limit is taken.
    #[test]
    fn a_picture_on_the_web_is_fetched_safely() {
        let asked = Arc::new(AtomicUsize::new(0));
        let seen = asked.clone();
        let server = fake::server(move |target, _, stream| {
            seen.fetch_add(1, Ordering::SeqCst);
            let (status, more, body) = match target {
                "/a.jpg" => ("200 OK", "Content-Type: image/jpeg\r\n", "picture"),
                "/page" => ("200 OK", "Content-Type: text/html\r\n", "<html>"),
                "/moved" => ("307 Temporary Redirect", "Location: https://other.example/a.jpg\r\n", ""),
                "/clear" => ("302 Found", "Location: http://other.example/a.jpg\r\n", ""),
                "/inside" => ("302 Found", "Location: https://192.168.0.10/a.jpg\r\n", ""),
                "/round" => ("302 Found", "Location: /round\r\n", ""),
                _ => ("404 Not Found", "Content-Type: text/html\r\n", "no"),
            };
            let _ = write!(stream, "HTTP/1.1 {status}\r\n{more}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        let agent = crate::subsonic::make_agent();
        let get = |path: &str, limit: u64| {
            let before = asked.load(Ordering::SeqCst);
            let got = picture_by(&format!("https://pictures.example{path}"), limit, |address| {
                let path = address.splitn(4, '/').nth(3).unwrap_or_default();
                agent.get(&format!("{server}/{path}")).config().max_redirects(0).build().call()
            });
            (got, asked.load(Ordering::SeqCst) - before)
        };
        assert_eq!(get("/a.jpg", 100), (Ok(b"picture".to_vec()), 1));
        assert_eq!(get("/moved", 100), (Ok(b"picture".to_vec()), 2));
        assert_eq!(get("/a.jpg", 3), (Err(None), 1), "too large");
        assert_eq!(get("/page", 100), (Err(Some(200)), 1), "not a picture");
        assert_eq!(get("/gone", 100), (Err(Some(404)), 1));
        assert_eq!(get("/clear", 100), (Err(None), 1), "not in the clear");
        assert_eq!(get("/inside", 100), (Err(None), 1), "not at home");
        let (round, times) = get("/round", 100);
        assert!(round.is_err() && times <= HOPS + 1, "{times} requests");
        assert_eq!(picture("http://pictures.example/a.jpg", 100), Err(None));
    }

    #[test]
    fn the_agent_for_pictures_never_so_much_as_opens_a_connection_here() {
        // A name with more than one answer on this machine ("localhost": 127.0.0.1 and ::1)
        // is one the app's resolver would probe, connecting to each to see which answers
        // first. For pictures, what's on this machine is left out before that.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let public = crate::subsonic::make_public_agent(Duration::from_secs(5));
        let names: Vec<std::net::SocketAddr> = std::net::ToSocketAddrs::to_socket_addrs(&("localhost", port)).unwrap().collect();
        assert!(names.len() > 1, "this test needs \"localhost\" to have more than one answer: {names:?}");
        assert!(public.get(&format!("http://localhost:{port}/a.jpg")).call().is_err());
        std::thread::sleep(Duration::from_millis(300));
        let mut opened = 0;
        while listener.accept().is_ok() {
            opened += 1;
        }
        assert_eq!(opened, 0, "a connection was opened to this machine");
    }

    #[test]
    fn the_agent_for_pictures_never_connects_to_this_machine_or_its_network() {
        // A server here, on this machine: asked by its address and by a name that leads to
        // it, it is never reached. What's judged is what the agent connects to.
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let address = fake::server(move |_, _, stream| {
            count.fetch_add(1, Ordering::SeqCst);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        });
        let public = crate::subsonic::make_public_agent(Duration::from_secs(5));
        for url in [address.clone(), address.replace("127.0.0.1", "localhost")] {
            assert!(public.get(&format!("{url}/a.jpg")).call().is_err(), "{url}");
        }
        assert_eq!(asked.load(Ordering::SeqCst), 0);
        // The app's other agents still reach it (the music server is often on this network).
        assert!(crate::subsonic::make_agent().get(&address).call().is_ok());
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        // A proxy on this machine is the person's own choice: it's reached (asked to connect
        // on to the picture's server, which it then looks up itself; this stand-in can't,
        // which is no matter here).
        let _ = crate::subsonic::make_public_agent_through(&address).get("http://pictures.invalid/a.jpg").call();
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    /// What a picture at `https://a.example/start` comes to, and every address asked for, where
    /// each of `to` answers with a redirect and any other address with a picture.
    fn hops(to: Vec<(&'static str, &'static str)>) -> (Result<(), Option<u16>>, Vec<String>) {
        let asked = std::cell::RefCell::new(Vec::new());
        let got = picture_by("https://a.example/start", 100, |address| {
            asked.borrow_mut().push(address.to_string());
            let answer = ureq::http::Response::builder();
            let answer = match to.iter().find(|(from, _)| *from == address) {
                Some((_, to)) => answer.status(302).header("location", *to),
                None => answer.status(200).header("content-type", "image/png"),
            };
            Ok(answer.body(ureq::Body::builder().data("picture")).unwrap())
        });
        (got.map(drop), asked.into_inner())
    }

    #[test]
    fn a_pictures_redirects_follow_the_rule() {
        // Five redirects from HTTPS to HTTPS on the open internet are followed; a sixth isn't.
        let five = vec![
            ("https://a.example/start", "https://b.example/1"),
            ("https://b.example/1", "/2"),
            ("https://b.example/2", "https://c.example/3"),
            ("https://c.example/3", "https://d.example/4"),
            ("https://d.example/4", "https://e.example/5"),
        ];
        let (got, asked) = hops(five.clone());
        assert_eq!((got, asked.last().map(String::as_str)), (Ok(()), Some("https://e.example/5")));
        let mut six = five;
        six.push(("https://e.example/5", "https://f.example/6"));
        let (got, asked) = hops(six);
        assert_eq!((got, asked.len()), (Err(Some(302)), 6));
        // Not to plain HTTP, nor anywhere written as on this machine or its network (a name
        // that leads there is the resolver's: see the test above); a "//host" place is judged
        // by the same rule.
        for to in [
            "http://b.example/", "https://127.0.0.1/", "https://[::1]/", "https://10.0.0.5/", "https://169.254.1.1/", "https://[fe80::1]/",
            "https://[fd00::1]/", "https://localhost/", "https://user@b.example/", "//127.0.0.1/x", "//localhost/x", "//user@b.example/x",
        ] {
            let (got, asked) = hops(vec![("https://a.example/start", to)]);
            assert_eq!((got, asked.len()), (Err(None), 1), "a redirect to {to}");
        }
        // A relative place is resolved against the address that answered ("?query" in the
        // place's folder).
        for (to, lands) in [("//b.example/x", "https://b.example/x"), ("next", "https://a.example/next"), ("?page=2", "https://a.example/?page=2")] {
            let (got, asked) = hops(vec![("https://a.example/start", to)]);
            assert_eq!((got, asked.last().map(String::as_str)), (Ok(()), Some(lands)), "a redirect to {to}");
        }
        // "../" and "./" are walked, then judged; above the root is not followed.
        for (to, lands) in [("../g", Some("https://a.example/d/g")), ("./h", Some("https://a.example/d/e/h")), ("../../../x", None)] {
            let (got, asked) = hops(vec![("https://a.example/start", "/d/e/f"), ("https://a.example/d/e/f", to)]);
            match lands {
                Some(lands) => assert_eq!((got, asked.last().map(String::as_str)), (Ok(()), Some(lands)), "a redirect to {to}"),
                None => assert_eq!((got, asked.len()), (Err(None), 2), "a redirect to {to}"),
            }
        }
    }
}
