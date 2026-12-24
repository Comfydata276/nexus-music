//! What somebody pastes to ask for: one link, or a list of songs.

use super::{Refusal, Song, Text, Words};
use crate::nexus::events::TEXT_CHARS;
use std::collections::HashSet;

/// The parts of a link's query that say what it is of: a song on an Apple Music album, and a
/// video and a list of YouTube Music. Everything else follows who shared it.
const TELLING: [&str; 3] = ["i", "v", "list"];

/// Whether the search box holds one address and nothing else. If so nothing is looked for in
/// the library by it: it goes to the server as the words of a `find`, as it is given here,
/// without what a service adds to follow it from one person to the next. `Err`: an address
/// that could never be one of an album, an artist or a song; say so at once.
///
/// The server uses this too, to tell a link from words (a link stays as it is).
pub fn link(text: &str) -> Option<Result<Words, Refusal>> {
    let text = text.trim();
    let is_one = |scheme: &str| text.get(..scheme.len()).is_some_and(|start| start.eq_ignore_ascii_case(scheme));
    if text.contains(char::is_whitespace) || !(is_one("https://") || is_one("http://")) {
        return None;
    }
    Some(trimmed(text).ok_or(Refusal::LinkNotKnown))
}

fn trimmed(text: &str) -> Option<Words> {
    let url = url::Url::parse(text).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return None;
    }
    let mut kept = format!("https://{}{}", url.domain()?, url.path());
    for (name, value) in url.query_pairs().filter(|(name, _)| TELLING.contains(&&**name)) {
        kept.push(if kept.contains('?') { '&' } else { '?' });
        kept.push_str(&format!("{name}={}", crate::text::encode(&value)));
    }
    Words::new(&kept).filter(|words| words.as_str() == kept)
}

impl Refusal {
    /// What Aurral's `code` for a link it could not look up means (`GET /api/search/link`,
    /// 3.5.2). Any other failure of that call is [`Refusal::LinkNotReached`] too.
    pub fn of_link(code: &str) -> Self {
        match code {
            "LINK_UNSUPPORTED" => Self::LinkNotKnown,
            "LINK_NOT_FOUND" => Self::LinkNotFound,
            _ => Self::LinkNotReached,
        }
    }
}

/// A list somebody typed or pasted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listed {
    /// Each song once, in the order of the list.
    pub songs: Vec<Song>,
    /// The lines that could not be read, as they were: they stay in the box.
    pub left: Vec<String>,
}

/// Reads a list with one song on each line: `Artist - Song`, or with bars, `Artist | Song` and
/// `Artist | Album | Song` (an album may be left empty).
///
/// The dash needs a space on both sides, and the first one counts: a title often has another
/// (`Low Tide - Live`), an artist hardly ever.
pub fn lines(text: &str) -> Listed {
    let (mut listed, mut seen) = (Listed::default(), HashSet::new());
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        match song(line) {
            Some(song) => {
                if seen.insert((song.title.as_str().to_lowercase(), song.artist.as_str().to_lowercase())) {
                    listed.songs.push(song);
                }
            }
            None => listed.left.push(line.to_owned()),
        }
    }
    listed
}

fn song(line: &str) -> Option<Song> {
    let (artist, album, title) = match line.split('|').collect::<Vec<_>>()[..] {
        [artist, title] => (artist, "", title),
        [artist, album, title] => (artist, album, title),
        [line] => [" - ", " \u{2013} ", " \u{2014} "]
            .iter()
            .filter_map(|dash| line.split_once(dash))
            .min_by_key(|(artist, _)| artist.len())
            .map(|(artist, title)| (artist, "", title))?,
        _ => return None,
    };
    // A name cut short is another name, and there is nothing else here to find it by.
    if [artist, title].iter().any(|name| name.trim().chars().count() > TEXT_CHARS) {
        return None;
    }
    Some(Song { album: Text::new(album), ..Song::named(Text::new(title)?, Text::new(artist)?) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_address_and_nothing_else_is_a_link() {
        for (pasted, sent) in [
            ("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=0a1b2c3d4e5f&utm_source=copy", "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC"),
            ("  https://open.spotify.com/intl-de/album/4uLU6hMCjMI75M1A2tKUQC\n", "https://open.spotify.com/intl-de/album/4uLU6hMCjMI75M1A2tKUQC"),
            // The song on the album, not the album.
            ("https://music.apple.com/au/album/low-tide/1500000001?i=1500000007&uo=4&ls=1#top", "https://music.apple.com/au/album/low-tide/1500000001?i=1500000007"),
            ("https://music.youtube.com/watch?si=AbC&v=a1B2c3D4e5F&list=RDAMVM", "https://music.youtube.com/watch?v=a1B2c3D4e5F&list=RDAMVM"),
            ("HTTP://TIDAL.com/browse/track/123456789?u", "https://tidal.com/browse/track/123456789"),
            ("https://brindlehollow.bandcamp.com", "https://brindlehollow.bandcamp.com/"),
            ("https://song.link/s/4uLU6hMCjMI75M1A2tKUQC", "https://song.link/s/4uLU6hMCjMI75M1A2tKUQC"),
        ] {
            let words = link(pasted).unwrap().unwrap();
            assert_eq!(words.as_str(), sent);
            assert_eq!(link(words.as_str()), Some(Ok(words.clone())), "the server finds the same");
        }
        for words in ["", "low tide", "https", "open.spotify.com/track/1", "look: https://song.link/s/1", "https://song.link/s/1 https://song.link/s/2", "ftp://song.link/s/1", "https:/", "春"] {
            assert_eq!(link(words), None, "{words}");
        }
        let long = format!("https://song.link/{}", "x".repeat(300));
        for never in ["https://", "https://ana:secret@song.link/s/1", "https://song.link:8443/s/1", "http://10.0.0.7/admin", long.as_str()] {
            assert_eq!(link(never), Some(Err(Refusal::LinkNotKnown)), "{never}");
        }
    }

    #[test]
    fn what_became_of_a_link_is_one_of_three() {
        for (code, refusal) in [
            ("LINK_UNSUPPORTED", Refusal::LinkNotKnown),
            ("LINK_NOT_FOUND", Refusal::LinkNotFound),
            ("LINK_SERVICE_UNAVAILABLE", Refusal::LinkNotReached),
            ("LINK_SERVICE_RATE_LIMITED", Refusal::LinkNotReached),
            ("", Refusal::LinkNotReached),
        ] {
            assert_eq!(Refusal::of_link(code), refusal, "{code}");
        }
    }

    #[test]
    fn a_list_is_read_line_by_line() {
        let listed = lines("Brindle Hollow - Low Tide\r\n\n  Saffron Pylon \u{2013} Isobar - Live \u{2014} 2019 \nJuniper Static | Cartography | Rain\nJuniper Static||Isobar\nJuniper Static | Snow\nBRINDLE HOLLOW - low tide\n");
        let read: Vec<(&str, Option<&str>, &str)> = listed.songs.iter().map(|song| (song.artist.as_str(), song.album.as_ref().map(Text::as_str), song.title.as_str())).collect();
        assert_eq!(read, [
            ("Brindle Hollow", None, "Low Tide"),
            ("Saffron Pylon", None, "Isobar - Live \u{2014} 2019"),
            ("Juniper Static", Some("Cartography"), "Rain"),
            ("Juniper Static", None, "Isobar"),
            ("Juniper Static", None, "Snow"),
        ]);
        assert!(listed.left.is_empty());
        let unread = ["Low Tide", "Brindle-Hollow", "Brindle Hollow -", "- Low Tide", "| Low Tide", "a | b | c | d", "Brindle Hollow | Lanterns |"];
        assert_eq!(lines(&unread.join("\n")), Listed { songs: Vec::new(), left: unread.map(str::to_owned).to_vec() });
        assert_eq!(lines(" \n\n"), Listed::default());
        let long = format!("Brindle Hollow - {}", "x".repeat(TEXT_CHARS + 1));
        assert_eq!(lines(&long).left, [long]);
    }
}
