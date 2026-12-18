//! What is left of the secret the devices of an account once shared through a hidden
//! playlist: how its record is read, why a look came to nothing, and the names it keeps.

use std::fmt;

use zeroize::Zeroizing;

use super::text;

pub use crate::playlists::{PLAYLIST_NAME, RESERVED, is_record, kept_name, page_may_be_kept, reserved, unlisted};
use crate::playlists::{LINK_LAYOUT as LAYOUT, LINK_MARK as MARK, LinkComment, link_comment};

/// The secret. It is wiped when dropped, and says nothing of itself when printed.
#[derive(Clone, PartialEq)]
pub struct Secret(Zeroizing<[u8; 32]>);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Secret {
    /// A new secret, from 32 bytes the system's source of randomness gave. An app that
    /// cannot get them makes no secret at all.
    pub fn new(random: [u8; 32]) -> Secret {
        Secret(Zeroizing::new(random))
    }

    /// The comment that holds it.
    pub fn comment(&self) -> String {
        format!(r#"{{"{MARK}":{LAYOUT},"secret":"{}"}}"#, text::base64(self.0.as_slice()))
    }
}

/// What the playlist's comment turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub enum Record {
    /// The empty text: a device made the playlist and stopped before writing into it.
    Empty,
    /// Not a record of this kind, or one with no secret in it that can be read.
    Broken,
    /// A record in a later layout than this version knows. Never written over.
    Later(u64),
    Is(Secret),
}

/// Reads the comment. The layout number is read first, by itself: a later layout is
/// [`Record::Later`] whatever else it holds.
pub fn read(comment: &str) -> Record {
    match link_comment(comment) {
        LinkComment::Empty => Record::Empty,
        LinkComment::Broken => Record::Broken,
        LinkComment::Later(layout) => Record::Later(layout),
        LinkComment::Current(bytes) => Record::Is(Secret::new(*bytes)),
    }
}

/// Why a look came to nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stop {
    /// The server did not say whose a playlist is, or whether it is private. Such a server
    /// cannot be used for linking.
    NotStated,
    /// The record is in a later layout: this version of the app is too old to link.
    Later,
    /// The answer was not about the playlist that was asked for, or it is not ours after
    /// all. Nothing is concluded from it.
    Mismatch,
    /// The playlist of that name has songs in it: it is a playlist of the person's own,
    /// made before linking kept the name, and is left exactly as it is. Linking does not
    /// start until it has been renamed or deleted, and the person is told so.
    HasSongs,
    /// The playlist of that name has a description that is not a record: it is the
    /// person's own as much as one with songs in it, and is left exactly as it is. Nothing
    /// is written into it and it is not made private. Linking does not start until it has
    /// been renamed or deleted, and the person is told so.
    Taken,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn released_playlist_protection_names_forward_to_playlists() {
        assert_eq!(kept_name(PLAYLIST_NAME, true), crate::playlists::kept_name(PLAYLIST_NAME, true));
        assert_eq!(unlisted(PLAYLIST_NAME, false), crate::playlists::unlisted(PLAYLIST_NAME, false));
        assert_eq!(page_may_be_kept("Renamed elsewhere", COMMENT), crate::playlists::page_may_be_kept("Renamed elsewhere", COMMENT));
    }

    const COMMENT: &str = r#"{"nexus_music_link":1,"secret":"ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8"}"#;

    fn secret() -> Secret {
        let mut bytes = [0u8; 32];
        for (at, byte) in bytes.iter_mut().enumerate() {
            *byte = 0x20 + at as u8;
        }
        Secret::new(bytes)
    }

    #[test]
    fn each_feature_keeps_its_own_name_with_its_own_words() {
        assert!(reserved("Nexus Music link") && reserved(" Nexus Music link ") && !reserved("Nexus Music sync") && !reserved("Morning mix"));
        // The record that keeps devices in step has nothing to say about this name, nor this
        // about that one: an app with linking off refuses only the first.
        assert!(crate::step::reserved("Nexus Music sync") && !crate::step::reserved("Nexus Music link"));
        assert!(RESERVED.contains("linking") && crate::step::RESERVED.contains("in step"));
        // Only the name itself is kept from a playlist of the person's own, where linking
        // is in use: there is no second name.
        assert_eq!((kept_name("Nexus Music link (being set up)", true), unlisted("Nexus Music link (being set up)", true)), (None, false));
    }

    #[test]
    fn the_comment_is_written_and_read_one_way() {
        assert_eq!(secret().comment(), COMMENT);
        assert_eq!(read(COMMENT), Record::Is(secret()));
        assert_eq!(format!("{:?}", secret()), "Secret(..)");
        // Fields this version doesn't know are no obstacle; the order is not either.
        assert_eq!(read(r#"{"note":"x","secret":"ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8","nexus_music_link":1}"#), Record::Is(secret()));
    }

    #[test]
    fn what_is_not_a_record_is_told_from_one_that_is_later() {
        assert_eq!(read(""), Record::Empty);
        for broken in [" ", "my notes", "[]", "7", "{}", r#"{"nexus_music_sync":1}"#, r#"{"nexus_music_link":"1","secret":"x"}"#, r#"{"nexus_music_link":0}"#, r#"{"nexus_music_link":1}"#, r#"{"nexus_music_link":1,"secret":7}"#, r#"{"nexus_music_link":1,"secret":"ICEi"}"#, r#"{"nexus_music_link":1,"secret":"ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8="}"#, r#"{"nexus_music_link":1,"secret":"ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj9"}"#] {
            assert_eq!(read(broken), Record::Broken, "{broken}");
        }
        // A later layout is later whatever else it holds, even nothing this version can read.
        assert_eq!(read(r#"{"nexus_music_link":2}"#), Record::Later(2));
        assert_eq!(read(r#"{"nexus_music_link":9,"secret":["new shape"]}"#), Record::Later(9));
    }

}
