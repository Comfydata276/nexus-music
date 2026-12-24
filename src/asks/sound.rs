//! The sound of something heard before it is in the library: thirty seconds of a song, from the
//! place its shop keeps them, or a file that the server holds for a check. Fetched for a player
//! of its own (`crate::controller::sampling`). Neither address nor ticket is ever written down.

use std::io::Read;
use std::sync::LazyLock;
use std::time::Duration;

use nexus_core::nexus::asks::{ClipAddress, SOUND_HEADER, Ticket};

/// Thirty seconds are never this much: more than this is something else.
const CLIP_BYTES: u64 = 16 * 1024 * 1024;
/// How often a clip's address may send the app on.
const HOPS: u32 = 3;

#[derive(Clone)]
pub(crate) enum SoundAt {
    /// On the public web: fetched without a sign-in.
    Clip(ClipAddress),
    /// On the Nexus server.
    Held { address: String, ticket: Ticket },
}

/// The body, and how long it is where that is said.
pub(crate) type Opened = (Box<dyn Read + Send>, Option<u64>);

impl SoundAt {
    /// What it can be told to be, before it is opened.
    pub fn suffix(&self) -> &'static str {
        match self {
            Self::Clip(_) => "mp3",
            Self::Held { .. } => "",
        }
    }

    pub fn open(&self, range: Option<(u64, Option<u64>)>, idle: Duration) -> Result<Opened, String> {
        static PUBLIC: LazyLock<ureq::Agent> = LazyLock::new(|| crate::subsonic::make_public_agent(Duration::from_secs(60)));
        static OURS: LazyLock<ureq::Agent> = LazyLock::new(crate::subsonic::make_agent_without_redirects);
        match self {
            Self::Held { address, ticket } => opened(&OURS, address, Some(ticket), range, idle)?.ok_or_else(|| "The server sent it elsewhere.".into()),
            Self::Clip(clip) => {
                let mut at = clip.clone();
                for _ in 0..=HOPS {
                    match opened_or_sent(&PUBLIC, at.as_str(), None, range, idle)? {
                        Sent::Here((body, length)) => {
                            if length.is_some_and(|length| length > CLIP_BYTES) { return Err("That is no preview.".into()); }
                            return Ok((Box::new(body.take(CLIP_BYTES)), length));
                        }
                        Sent::On(next) => at = sent_on(&next).ok_or("The preview is not where it may be fetched from.")?,
                    }
                }
                Err("The preview was sent on too often.".into())
            }
        }
    }
}

/// Only to a place core would have fetched it from in the first place.
fn sent_on(next: &str) -> Option<ClipAddress> {
    ClipAddress::new(next)
}

enum Sent {
    Here(Opened),
    On(String),
}

fn opened(agent: &ureq::Agent, address: &str, ticket: Option<&Ticket>, range: Option<(u64, Option<u64>)>, idle: Duration) -> Result<Option<Opened>, String> {
    Ok(match opened_or_sent(agent, address, ticket, range, idle)? {
        Sent::Here(opened) => Some(opened),
        Sent::On(_) => None,
    })
}

fn opened_or_sent(agent: &ureq::Agent, address: &str, ticket: Option<&Ticket>, range: Option<(u64, Option<u64>)>, idle: Duration) -> Result<Sent, String> {
    let mut request = agent.get(address);
    if let Some(ticket) = ticket { request = request.header(SOUND_HEADER, ticket.as_str()); }
    if let Some((start, end)) = range {
        request = request.header("Range", format!("bytes={start}-{}", end.map(|end| end.to_string()).unwrap_or_default()));
    }
    // (The error's own words name the address.)
    let response = request.config().timeout_recv_response(Some(Duration::from_secs(15))).timeout_per_read(Some(idle)).build().call()
        .map_err(|_| "It couldn't be fetched.".to_owned())?;
    let said = |name: &str| response.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
    let status = response.status().as_u16();
    if (300..400).contains(&status) {
        return said("location").map(Sent::On).ok_or_else(|| "It couldn't be fetched.".into());
    }
    let part = range.is_some_and(|(start, _)| start > 0);
    if status != 206 && (part || status != 200) {
        return Err(format!("HTTP status {status}."));
    }
    let length = response.body().content_length();
    Ok(Sent::Here((Box::new(response.into_body().into_reader()), length)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file the server holds is asked for with its ticket in a header, never in the address,
    /// from where it is wanted; and nowhere else if the answer points elsewhere.
    #[test]
    fn a_held_file_is_asked_for_with_its_ticket_and_followed_nowhere() {
        use std::io::Write;
        let ticket = "ab".repeat(32);
        let serve = |answer: &'static str| {
            let at = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}{}", at.local_addr().unwrap(), nexus_core::nexus::asks::SOUND_PATH);
            let heard = std::thread::spawn(move || {
                let (mut stream, _) = at.accept().unwrap();
                let (mut said, mut buf) = (Vec::new(), [0; 1024]);
                while !said.ends_with(b"\r\n\r\n") {
                    let n = stream.read(&mut buf).unwrap();
                    said.extend_from_slice(&buf[..n]);
                }
                stream.write_all(answer.as_bytes()).unwrap();
                String::from_utf8(said).unwrap()
            });
            (address, heard)
        };
        let idle = Duration::from_secs(5);
        let (address, heard) = serve("HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nConnection: close\r\n\r\nwxyz");
        let held = SoundAt::Held { address, ticket: Ticket::new(&ticket).unwrap() };
        let (mut body, length) = held.open(Some((10, None)), idle).unwrap();
        let mut got = String::new();
        body.read_to_string(&mut got).unwrap();
        assert_eq!((got.as_str(), length), ("wxyz", Some(4)));
        let said = heard.join().unwrap().to_lowercase();
        assert!(said.starts_with(&format!("get {} http", nexus_core::nexus::asks::SOUND_PATH)), "{said}");
        assert!(said.contains(&format!("{SOUND_HEADER}: {ticket}")) && said.contains("range: bytes=10-"), "{said}");

        for answer in ["HTTP/1.1 302 Found\r\nLocation: https://elsewhere.example.org/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nwxyz"] {
            let (address, heard) = serve(answer);
            let held = SoundAt::Held { address, ticket: Ticket::new(&ticket).unwrap() };
            assert!(held.open(Some((10, None)), idle).is_err(), "{answer}");
            heard.join().unwrap();
        }
    }

    /// A clip is sent on only to a public place: never to this machine or its network.
    #[test]
    fn a_clip_is_sent_on_only_to_a_public_place() {
        assert!(sent_on("https://cdn.example.org/a.mp3").is_some());
        for next in ["http://cdn.example.org/a.mp3", "https://127.0.0.1/a.mp3", "https://nas.lan/a.mp3", "/a.mp3", "https://cdn.example.org:8443/a.mp3"] {
            assert!(sent_on(next).is_none(), "{next}");
        }
    }
}
