//! The music server's ids in this app: core's one rule for them (`nexus_core::ids`), and the
//! name of a file kept for one.
//!
//! **Never put an id in a file's name, nor an id with characters taken out**: Aurral's hold
//! `:` and `%`, are up to a thousand characters long, and two that differ only in what was
//! taken out would share a file.

pub use nexus_core::ids::{ok, one_of_each, recording, same};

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
    const FIRST: &str = "b8bb7d4b43b58746648da3b6426e50cc";
}
