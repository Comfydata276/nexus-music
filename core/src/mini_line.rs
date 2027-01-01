//! What a small player says in the artist's place while this device's own music has stopped:
//! there is no room in it for the sentence or the line the big window has.

/// The words of the big window's bar while the song's stream is asked for again.
pub const RECONNECTING: &str = "Reconnecting…";

/// The line in the artist's place; empty: the artist.
///
/// `notice`: the short words for the sentence the big window shows at this moment, if it has any
/// ("Waiting for server…"). They go first, as that sentence is the newer word of the two.
/// `reconnecting`: the stream stopped, and is asked for again. Said only of a song that is
/// `playing`, as the bar does: under a paused one nothing is waited for.
pub fn in_place_of_artist(notice: &str, playing: bool, reconnecting: bool) -> &str {
    if !notice.is_empty() {
        notice
    } else if playing && reconnecting {
        RECONNECTING
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAITING: &str = "Waiting for server…";

    #[test]
    fn a_song_asked_for_again_says_so_while_it_is_to_play() {
        assert_eq!(in_place_of_artist("", true, true), RECONNECTING);
        assert_eq!(in_place_of_artist("", false, true), "", "paused, nothing is waited for");
        assert_eq!(in_place_of_artist("", true, false), "", "it goes on: the artist is back");
        assert_eq!(in_place_of_artist("", false, false), "");
    }

    #[test]
    fn what_the_big_window_says_now_goes_first() {
        for (playing, reconnecting) in [(true, true), (true, false), (false, true), (false, false)] {
            assert_eq!(in_place_of_artist(WAITING, playing, reconnecting), WAITING);
        }
    }
}
