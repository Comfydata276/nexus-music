//! The music server's ids in this app: core's one rule for them (`nexus_core::ids`), and the
//! name of a file kept for one.
//!
//! **Never put an id in a file's name, nor an id with characters taken out**: Aurral's hold
//! `:` and `%`, are up to a thousand characters long, and two that differ only in what was
//! taken out would share a file.

pub use nexus_core::ids::{ok, one_of_each, plays_for, recording, release_group, same};

/// Whether this entry of a playlist stands for a song that isn't in the library (core's rule,
/// `ids::absent`). It is shown, dimmed; it may be moved and taken out; it is never played,
/// queued, downloaded, liked or added elsewhere (all of them would be answered 70 or 404).
pub fn not_in_library(song: &crate::subsonic::Song) -> bool {
    nexus_core::ids::absent(&song.id, song.size)
}

/// Whether the heart, the stars and "Add to playlist" are for this song (core's rule): not one
/// that Aurral picked for a playlist of its own making, which plays, queues and downloads.
pub fn may_like_or_add(song: &crate::subsonic::Song) -> bool {
    nexus_core::ids::may_like_or_add(&song.id, song.size)
}

/// Said at a press for such a song that gets there all the same.
pub const NOT_YOURS: &str = "Songs your music server picks by itself can't be liked or added to a playlist";

/// Those of `songs` that may go in a playlist, and whether any had to be left out; or, of songs of
/// which none may, why not.
pub fn for_a_playlist(songs: Vec<crate::subsonic::Song>) -> Result<(Vec<crate::subsonic::Song>, bool), &'static str> {
    let asked = songs.len();
    let missing = asked > 0 && songs.iter().all(not_in_library);
    let songs: Vec<_> = songs.into_iter().filter(may_like_or_add).collect();
    if asked > 0 && songs.is_empty() {
        return Err(if missing { NOT_IN_LIBRARY } else { NOT_YOURS });
    }
    let left_out = songs.len() < asked;
    Ok((songs, left_out))
}

/// Said of a new playlist, or beside "Added to ...", when some of the songs were left out: the
/// phone's words.
pub const LEFT_OUT: &str = "Songs that aren't in your library are left out.";

/// `songs` without the entries that stand for no song of the library.
pub fn in_library(mut songs: Vec<crate::subsonic::Song>) -> Vec<crate::subsonic::Song> {
    songs.retain(|song| !not_in_library(song));
    songs
}

/// Said when that leaves nothing to play, queue or download.
pub const NOT_IN_LIBRARY: &str = "Not in your library";

/// The name of whatever is kept on this PC for `id`: 32 digits of a hash of the whole of it.
pub fn file_key(id: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(id.as_bytes()).iter().take(16).map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_named_by_the_whole_id_and_nothing_a_disk_refuses() {
        let long = format!("song:name:track:{}", "%E6%BD%AE".repeat(112));
        // Pairs that were one file when characters were taken out, cut off, or case ignored.
        let ids = [
            "song:recording:0f3b1c2d", "song-recording-0f3b1c2d", "songrecording0f3b1c2d", "Song:recording:0f3b1c2d",
            "album-song:12:recording:0f3b1c2d", "album-song:1:2recording:0f3b1c2d", &long, &format!("{long}a"),
        ];
        let names: std::collections::HashSet<String> = ids.iter().map(|id| file_key(id)).collect();
        assert_eq!(names.len(), ids.len());
        assert!(names.iter().all(|name| name.len() == 32 && name.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))));
        // The same on every run and every device.
        assert_eq!(file_key("song:recording:0f3b1c2d"), FIRST);
    }

    #[test]
    fn an_entry_with_no_file_is_no_song_of_the_library() {
        let entry = |id: &str, size: u64| crate::subsonic::Song { id: id.into(), size, ..Default::default() };
        assert!(not_in_library(&entry("shared-song:6f0d2f2e:81c0a9f8", 0)));
        // Matched since; a song Aurral picked for a playlist of its own; one whose size the
        // server doesn't say; a row with no id.
        for there in [entry("flow-song:6f0d2f2e:81c0a9f8", 0), entry("shared-song:6f0d2f2e:81c0a9f8", 5), entry("song:recording:0f3b1c2d", 0), entry("", 0)] {
            assert!(!not_in_library(&there), "{}", there.id);
        }
        let left = in_library(vec![entry("a", 1), entry("shared-song:p:1", 0), entry("b", 0)]);
        assert_eq!(left.iter().map(|song| song.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }

    const FIRST: &str = "b8bb7d4b43b58746648da3b6426e50cc";
}
