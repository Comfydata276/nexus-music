//! Changing a playlist that something else may have changed too.
//!
//! The page shows a copy of a playlist as it was when the page loaded. Another device, or
//! another app, can add or remove songs after that. So a change made on the page is never
//! sent as "song number 7" or as the page's whole list: it's described by the songs
//! themselves, and carried out on the playlist as the server has it at that moment. It is sent
//! as core works it out (`nexus_core::playlists::sending`), never as a whole new list, which
//! would lose the songs that Aurral leaves out of its answer.

// How a change is described, and what it makes of a playlist as it is now, are the library's.
pub use nexus_core::playlists::{Edit, apply, moving, positions, restoring, spot};
use nexus_core::playlists::{Sending, Step, sending};

use crate::subsonic::{ApiError, ApiResult, Client, Playlist};

/// Said for a song that is in the playlist: Aurral keeps a song once in each.
pub const ALREADY: &str = "Already in this playlist";

/// How a change to a playlist went on the server.
#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    /// Whether the playlist had changed since the page took its copy.
    pub elsewhere: bool,
    /// The playlist as the change was worked out from.
    pub before: Vec<String>,
    /// Whether anything had to be sent.
    pub changed: bool,
}

/// Carries out an edit on the playlist as the server has it now. `expected` is what the page
/// took it to hold before the change.
pub fn carry_out(client: &Client, id: &str, expected: &[String], edit: &Edit) -> ApiResult<Done> {
    let before = listed(client, id)?;
    let next = apply(&before, edit);
    // (What the change did is worked out from `before` and the change itself, not read
    // back afterwards: a later read can show another device's change as well.)
    let changed = send(client, id, before.clone(), sending(&before, &next))?;
    Ok(Done { elsewhere: before != expected, before, changed })
}

/// Puts songs at the end of a playlist, but for those that are in it, and gives the ones that
/// were put in. `read`: what it holds, if that was read just now.
pub fn add(client: &Client, id: &str, read: Option<Vec<String>>, songs: &[String]) -> ApiResult<Vec<String>> {
    let now = match read {
        Some(now) => now,
        None => listed(client, id)?,
    };
    let new = not_in(&now, songs.iter().map(String::as_str));
    let next = [now.clone(), new.clone()].concat();
    send(client, id, now.clone(), sending(&now, &next))?;
    Ok(new)
}

/// Makes a playlist of these songs, in as many calls as they need.
pub fn create(client: &Client, name: &str, songs: &[String]) -> ApiResult<Playlist> {
    let mut sending = sending(&[], songs);
    let first = sending.step(&[]).unwrap_or_default().add;
    let made = client.create_playlist(name, &first).map_err(|refused| match refused {
        // Of a playlist that isn't there yet, only a song can be "not found".
        ApiError::Server { code: 70, .. } if !first.is_empty() => ApiError::SongGone,
        refused => refused,
    })?;
    if first.len() < not_in(&[], songs.iter().map(String::as_str)).len() {
        send(client, &made.id, listed(client, &made.id)?, sending)?;
    }
    Ok(made)
}

/// `songs` without those that are in `now`, each once.
pub fn not_in<'a>(now: &[String], songs: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut there: std::collections::HashSet<&str> = now.iter().map(String::as_str).collect();
    songs.filter(|id| there.insert(id)).map(str::to_owned).collect()
}

fn listed(client: &Client, id: &str) -> ApiResult<Vec<String>> {
    Ok(client.playlist(id)?.songs.into_iter().map(|song| song.id).collect())
}

/// Sends a change call by call, `now` being the list as just read. Whether there was anything
/// to send.
fn send(client: &Client, id: &str, mut now: Vec<String>, mut sending: Sending) -> ApiResult<bool> {
    let mut changed = false;
    while let Some(step) = sending.step(&now) {
        if let Err(refused) = client.change_playlist(id, &step) {
            // "Not found" is said of the playlist and of a song alike: it is the song if the
            // playlist can still be read.
            let song = matches!(refused, ApiError::Server { code: 70, .. }) && !step.add.is_empty() && listed(client, id).is_ok();
            return Err(if song { ApiError::SongGone } else { refused });
        }
        changed = true;
        // Between two calls the list is read again; after the last there is nothing to read it for.
        if sending.clone().step(&carried(&now, &step)).is_none() {
            break;
        }
        now = listed(client, id)?;
    }
    Ok(changed)
}

/// What a call makes of the list, if nothing else happens to it.
fn carried(now: &[String], step: &Step) -> Vec<String> {
    let kept = now.iter().enumerate().filter(|(place, _)| !step.remove.contains(place)).map(|(_, id)| id.clone());
    kept.chain(step.add.iter().cloned()).collect()
}

/// A playlist as a spreadsheet file: one line per song, with the column names Spotify
/// exports use, so it can be read back by this app's import or by other tools.
pub fn csv(songs: &[crate::subsonic::Song], added: &[i64]) -> String {
    let cell = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
    let mut out = String::from("Track Name,Artist Name(s),Album Name,Duration (ms),Added At\r\n");
    for (index, song) in songs.iter().enumerate() {
        let when = added
            .get(index)
            .filter(|at| **at > 0)
            .and_then(|at| chrono::DateTime::from_timestamp(*at, 0))
            .map(|at| at.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_default();
        out.push_str(&format!(
            "{},{},{},{},{}\r\n",
            cell(&song.title),
            cell(&song.artist_label()),
            cell(&song.album),
            song.duration as u64 * 1000,
            when
        ));
    }
    out
}

/// A name that's safe to give a file.
pub fn file_name(name: &str) -> String {
    let safe: String = name.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let safe = safe.trim().trim_end_matches('.').to_string();
    if safe.is_empty() { "Playlist".into() } else { safe }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    /// A pretend Aurral holding one playlist, "p1": its songs as stored, each with whether its
    /// file is missing, and the changes it was sent. It leaves the missing ones out of its
    /// answer and of the places it counts by, keeps a song once, and lists the missing ones
    /// again, under another name, at any change.
    struct Stored {
        songs: Vec<(String, bool)>,
        writes: Vec<(Vec<usize>, Vec<String>)>,
        reads: usize,
    }

    fn aurral(songs: &[(&str, bool)]) -> (Client, std::sync::Arc<std::sync::Mutex<Stored>>) {
        use crate::subsonic::fake;
        let stored = std::sync::Arc::new(std::sync::Mutex::new(Stored {
            songs: songs.iter().map(|(id, missing)| (id.to_string(), *missing)).collect(), writes: Vec::new(), reads: 0,
        }));
        let held = stored.clone();
        let address = fake::server(move |target, _, stream| {
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            let pairs: Vec<(&str, &str)> = query.split('&').filter_map(|pair| pair.split_once('=')).collect();
            let all = |name: &str| pairs.iter().filter(|(key, _)| *key == name).map(|(_, value)| value.replace("%3A", ":")).collect::<Vec<_>>();
            let mut stored = held.lock().unwrap();
            let refused = |stream: &mut std::net::TcpStream| {
                use std::io::Write;
                let body = r#"{"subsonic-response":{"status":"failed","error":{"code":70,"message":"Not found"}}}"#;
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            };
            match path {
                "/rest/getPlaylist" if all("id") != ["p1"] => refused(stream),
                "/rest/getPlaylist" => {
                    stored.reads += 1;
                    let shown: Vec<String> = stored.songs.iter().filter(|(_, missing)| !missing).map(|(id, _)| format!(r#"{{"id":"{id}","title":"Song {id}"}}"#)).collect();
                    fake::ok(stream, &format!(r#""playlist":{{"id":"p1","name":"Mine","songCount":{},"entry":[{}]}}"#, shown.len(), shown.join(",")));
                }
                "/rest/updatePlaylist" => {
                    let (gone, added) = (all("songIndexToRemove"), all("songIdToAdd"));
                    if added.iter().any(|id| id == "unknown") {
                        return refused(stream);
                    }
                    let mut gone: Vec<usize> = gone.iter().map(|at| at.parse().unwrap()).collect();
                    gone.sort_unstable();
                    stored.writes.push((gone.clone(), added.clone()));
                    let places: Vec<usize> = stored.songs.iter().enumerate().filter(|(_, (_, missing))| !missing).map(|(at, _)| at).collect();
                    for at in gone.into_iter().rev() {
                        stored.songs.remove(places[at]);
                    }
                    for id in added {
                        if !stored.songs.iter().any(|(there, _)| *there == id) { stored.songs.push((id, false)); }
                    }
                    for (id, missing) in &mut stored.songs {
                        if std::mem::take(missing) { *id = format!("shared-song:p1:{id}"); }
                    }
                    fake::ok(stream, "");
                }
                _ => panic!("{path}"),
            }
        });
        (Client::new(&address, "someone", "secret"), stored)
    }

    fn held(stored: &std::sync::Mutex<Stored>) -> Vec<String> {
        stored.lock().unwrap().songs.iter().map(|(id, _)| id.clone()).collect()
    }

    #[test]
    fn every_change_keeps_a_song_whose_file_is_missing_and_changes_what_was_meant() {
        let shown = list("a b c");
        let edits = [
            (Edit::Remove(vec![spot(&shown, 1).unwrap()]), list("shared-song:p1:x a c")),
            (moving(&shown, 2, 0), list("shared-song:p1:x c a b")),
            (restoring(&list("a d b c"), &[1]), list("shared-song:p1:x a d b c")),
        ];
        for (edit, after) in edits {
            let (client, stored) = aurral(&[("x", true), ("a", false), ("b", false), ("c", false)]);
            let done = carry_out(&client, "p1", &shown, &edit).unwrap();
            assert_eq!(done, Done { elsewhere: false, before: shown.clone(), changed: true }, "{edit:?}");
            assert_eq!(held(&stored), after, "{edit:?}");
            let stored = stored.lock().unwrap();
            assert_eq!((stored.writes.len(), stored.reads), (1, 1), "one call is enough: {edit:?}");
        }
        // Changed elsewhere meanwhile, and nothing left to do: nothing is sent.
        let (client, stored) = aurral(&[("a", false), ("c", false)]);
        let done = carry_out(&client, "p1", &shown, &Edit::Remove(vec![spot(&shown, 1).unwrap()])).unwrap();
        assert_eq!((done.elsewhere, done.changed, stored.lock().unwrap().writes.len()), (true, false, 0));
    }

    /// More than one call: the list is read again between them, since the first can have put a
    /// missing song back into the list and so moved every place after it.
    #[test]
    fn a_long_change_is_read_again_between_its_calls() {
        let long = |n: usize| format!("{}{n:04}", "s".repeat(200));
        let all: Vec<String> = (0..900).map(long).collect();
        let songs: Vec<(&str, bool)> = std::iter::once(("x", true)).chain(all.iter().map(|id| (id.as_str(), false))).collect();
        let (client, stored) = aurral(&songs);
        // The last to the top: Aurral only adds at the end, so every other goes out and in again.
        carry_out(&client, "p1", &all, &moving(&all, 899, 0)).unwrap();
        let mut after = vec!["shared-song:p1:x".to_owned(), all[899].clone()];
        after.extend_from_slice(&all[..899]);
        assert_eq!(held(&stored), after);
        let stored = stored.lock().unwrap();
        assert!(stored.writes.len() > 1);
        assert_eq!(stored.reads, stored.writes.len(), "once before each call");
    }

    #[test]
    fn a_song_that_is_there_is_not_added_again() {
        let (client, stored) = aurral(&[("a", false), ("b", false)]);
        assert_eq!(add(&client, "p1", None, &list("b c c a d")).unwrap(), list("c d"));
        assert_eq!(held(&stored), list("a b c d"));
        assert_eq!(add(&client, "p1", Some(list("a b c d")), &list("d a")).unwrap(), Vec::<String>::new());
        assert_eq!(stored.lock().unwrap().writes.len(), 1);
    }

    #[test]
    fn not_found_is_told_apart_for_the_playlist_and_for_a_song() {
        let (client, _stored) = aurral(&[("a", false)]);
        let gone = add(&client, "p2", None, &list("b")).unwrap_err();
        assert!(matches!(gone, ApiError::Server { code: 70, .. }), "{gone}");
        let gone = add(&client, "p2", Some(list("a")), &list("unknown")).unwrap_err();
        assert!(matches!(gone, ApiError::Server { code: 70, .. }), "{gone}");
        assert!(matches!(add(&client, "p1", None, &list("unknown")).unwrap_err(), ApiError::SongGone));
    }

    #[test]
    fn writes_a_playlist_as_a_spreadsheet() {
        use crate::subsonic::Song;
        let song = Song { title: "Say \"Hello\", Wave".into(), artist: "Them".into(), album: "One, Two".into(), duration: 185, ..Default::default() };
        let text = csv(&[song], &[1_700_000_000]);
        assert_eq!(
            text,
            "Track Name,Artist Name(s),Album Name,Duration (ms),Added At\r\n\"Say \"\"Hello\"\", Wave\",\"Them\",\"One, Two\",185000,2023-11-14T22:13:20Z\r\n"
        );
        assert_eq!(file_name("AC/DC: Best?"), "AC_DC_ Best_");
        assert_eq!(file_name(" .. "), "Playlist");
    }
}
