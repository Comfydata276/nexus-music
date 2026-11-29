//! Match an account's request records to albums and songs in this device's library.

use crate::import::Matcher;
use crate::search::Index;

pub use nexus_core::asked::{Arrival, Asked, Fill};

#[cfg(test)]
static FIXTURE: std::sync::RwLock<Vec<Asked>> = std::sync::RwLock::new(Vec::new());

#[cfg(test)]
pub fn shared() -> Vec<Asked> {
    FIXTURE.read().unwrap().clone()
}

#[cfg(test)]
pub fn set_shared(asked: Vec<Asked>) {
    *FIXTURE.write().unwrap() = asked;
}

/// Looks through the library for the albums in `asked` that are still awaited, and for the
/// ones that arrived lately with songs still to go into playlists. For each that's there
/// now, finds the songs its playlists were missing.
pub fn arrivals(index: &Index, asked: &[Asked], now: i64) -> Vec<Arrival> {
    if !asked.iter().any(|asked| nexus_core::asked::due(asked, now)) {
        return Vec::new();
    }
    let matcher = Matcher::new(index);
    nexus_core::asked::arrivals(
        asked,
        now,
        // The album an arrival is, by the library's rule (the same words, the same artist).
        |title, artist| nexus_core::requests::Library::same_album(index, title, artist),
        |wanted| matcher.find(wanted).map(|song| song.id.clone()),
    )
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::pages::{CardData, Kind};
    use crate::search::Library;
    use crate::subsonic::Song;

    fn index() -> Index {
        let album = |id: &str, title: &str, artist: &str| CardData { kind: Kind::Album, id: id.into(), title: title.into(), subtitle: artist.into(), cover: format!("al-{id}") };
        let song = |id: &str, title: &str, artist: &str, album: &str| Song { id: id.into(), title: title.into(), artist: artist.into(), album: album.into(), duration: 200, ..Default::default() };
        Index::new(Library {
            albums: vec![album("a1", "…Something to Be", "Rob Thomas"), album("a2", "Parachutes", "Coldplay")],
            songs: vec![song("s1", "Lonely No More", "Rob Thomas", "…Something to Be"), song("s2", "Yellow", "Coldplay", "Parachutes")],
            ..Default::default()
        })
    }

    #[test]
    fn spots_what_has_arrived() {
        let fill = Fill { playlist: "p1".into(), playlist_name: "Road Trip".into(), title: "Lonely No More".into(), artists: vec!["Rob Thomas".into()], seconds: 200, added: 1_700_000_000 };
        let asked = vec![
            Asked { title: "...Something to Be".into(), artist: "Rob Thomas".into(), fills: vec![fill.clone(), Fill { title: "Not On It".into(), ..fill.clone() }], ..Default::default() },
            Asked { title: "Cradlesong".into(), artist: "Rob Thomas".into(), ..Default::default() },
            Asked { title: "Parachutes".into(), artist: "Coldplay".into(), arrived: 5, ..Default::default() },
            Asked { title: "Parachutes".into(), artist: "Someone Else".into(), ..Default::default() },
        ];
        let found = arrivals(&index(), &asked, 1000);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].place, found[0].library_album.as_str(), found[0].cover.as_str()), (0, "a1", "al-a1"));
        assert_eq!(found[0].fills, vec![("p1".to_string(), "Road Trip".to_string(), "s1".to_string(), 1_700_000_000)]);
        // One of the two songs its playlist wanted isn't in the library (yet).
        assert_eq!(found[0].missing, 1);
    }

    #[test]
    fn goes_on_filling_playlists_after_an_album_arrives() {
        use nexus_core::asked::{FILLED_WITHIN, filled, mark, waiting};
        let fill = Fill { playlist: "p1".into(), playlist_name: "Road Trip".into(), title: "Lonely No More".into(), artists: vec!["Rob Thomas".into()], seconds: 200, added: 0 };
        let mut items = vec![Asked { title: "...Something to Be".into(), artist: "Rob Thomas".into(), at: 50, fills: vec![fill], ..Default::default() }];
        let first = arrivals(&index(), &items, 1000);
        mark(&mut items, &first, 1000);
        // If filling fails or the app closes, the next look at the library offers it again.
        assert!(items[0].arrived == 1000 && items[0].unfilled && waiting(&items));
        let again = arrivals(&index(), &items, 2000);
        assert_eq!((again.len(), again[0].fills.len()), (1, 1));
        mark(&mut items, &again, 2000);
        assert_eq!(items[0].arrived, 1000);
        filled(&mut items, 50, "...Something to Be", 0);
        assert!(!items[0].unfilled && !waiting(&items));
        assert!(arrivals(&index(), &items, 3000).is_empty());
        items[0].unfilled = true;
        assert!(arrivals(&index(), &items, 1000 + FILLED_WITHIN + 1).is_empty());
    }

}
