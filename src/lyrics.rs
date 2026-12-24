//! Lyrics kept on this PC so they show the instant they're wanted.
//!
//! Lyrics come from the server (embedded in a song, or in a file beside it). Asking takes a
//! moment, long enough to see an empty page first. So whatever the server says is kept here,
//! and fetched ahead for the songs coming up in the queue: opening the lyrics then shows
//! what's kept at once, and the server is asked again in the background in case they've
//! changed. It's a copy, cleared with the rest of the cache.
//!
//! Aurral answers the same, "none", for a song without lyrics and for one it no longer has: a
//! download that has left its flow, or an id that has changed. So "none" replaces what is kept
//! only for a song the library has.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::subsonic::{ApiResult, Client, Lyrics};

/// What's kept for a song, and how long ago the server was asked.
pub struct Kept {
    /// `None` if the server had no lyrics for it.
    pub lyrics: Option<Lyrics>,
    pub age: Duration,
}

fn file(dir: &Path, song: &str) -> PathBuf {
    dir.join(format!("{}.json", crate::ids::file_key(song)))
}

pub fn kept(dir: &Path, song: &str) -> Option<Kept> {
    let path = file(dir, song);
    let lyrics: Option<Lyrics> = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let age = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok().and_then(|at| at.elapsed().ok()).unwrap_or(Duration::MAX);
    Some(Kept { lyrics, age })
}

/// Keeps what the server said of a song, including that it has none.
fn keep(dir: &Path, song: &str, lyrics: &Option<Lyrics>) {
    let _ = std::fs::create_dir_all(dir);
    if let Ok(json) = serde_json::to_vec(lyrics) {
        let path = file(dir, song);
        let temp = path.with_extension("tmp");
        if std::fs::write(&temp, json).is_ok() {
            let _ = std::fs::rename(&temp, &path);
        }
    }
}

/// Asks the server for a song's lyrics and keeps its answer (`dir`: where, if anywhere). Gives what
/// there is now: for a song that isn't in this PC's copy of the library, as far as is known, what
/// was kept stays if the server says there are none.
pub fn ask(client: &Client, dir: Option<&Path>, song: &str) -> ApiResult<Option<Lyrics>> {
    let found = client.lyrics(song)?;
    let Some(dir) = dir else { return Ok(found) };
    if found.is_none()
        && let Some(had) = kept(dir, song).and_then(|kept| kept.lyrics)
        && crate::search::current().is_none_or(|index| !index.library.songs.iter().any(|listed| listed.id == song))
    {
        return Ok(Some(had));
    }
    keep(dir, song, &found);
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subsonic::LyricLine;

    #[test]
    fn keeps_what_the_server_said() {
        let dir = std::env::temp_dir().join(format!("nexus-lyrics-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(kept(&dir, "a/1").is_none());
        let lyrics = Lyrics { synced: true, line: vec![LyricLine { start: Some(1200), value: "One".into() }, LyricLine { start: None, value: "".into() }] };
        keep(&dir, "a/1", &Some(lyrics.clone()));
        keep(&dir, "b", &None);
        let one = kept(&dir, "a/1").unwrap();
        assert_eq!(one.lyrics, Some(lyrics));
        assert!(one.age < Duration::from_secs(60));
        // That a song has none is kept too, which is different from never having asked.
        assert_eq!(kept(&dir, "b").map(|kept| kept.lyrics), Some(None));
        assert!(file(&dir, "a/1").exists());
        // A file a power cut emptied or cut short (it is renamed in place without being
        // flushed) is nothing kept, not "the song has none": the server is asked again.
        let whole = std::fs::read(file(&dir, "a/1")).unwrap();
        for cut in [&whole[..0], &whole[..whole.len() / 2], &b"nul"[..]] {
            std::fs::write(file(&dir, "a/1"), cut).unwrap();
            assert!(kept(&dir, "a/1").is_none(), "{}", String::from_utf8_lossy(cut));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
