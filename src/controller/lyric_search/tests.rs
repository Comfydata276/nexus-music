//! All content is invented. No service, disk cache or real library.
use super::*;
use crate::search::Library;
use nexus_core::nexus::lyrics::Hit;

fn song(id: &str) -> Song {
    Song { id: id.into(), title: format!("Harbour {id}"), artist: "Copper Vale".into(), ..Default::default() }
}

fn library() -> Library {
    Library { count: 6, songs: ["a", "b", "c", "d", "e", "f"].map(song).to_vec(), ..Default::default() }
}

fn found() -> Matches {
    let hits = ["gone", "e", "b", "f"].map(|id| Hit {
        id: id.into(), line: (id != "f").then(|| "Blue lantern above the gate".into()),
    });
    Matches::resolve(&library(), Answer { hits: hits.into_iter().collect() })
}

#[test]
fn lyric_search_only_runs_on_an_eligible_copy() {
    let mut source = library();
    assert!(eligible(&source, "blue lantern"));
    assert!(!eligible(&source, "blue"));
    assert!(!eligible(&source, "a b"));
    source.count = u64::MAX;
    assert!(!eligible(&source, "blue lantern"));
    source.count = 9;
    assert!(!eligible(&source, "blue lantern"));
    assert!(!eligible(&Library::default(), "blue lantern"));
}

#[test]
fn lyric_search_reprojects_after_outside_updates_without_mutating_the_original() {
    let mut original = PageData {
        songs: ["a", "b", "c", "d", "e"].map(song).to_vec(),
        outside_search: Some(Default::default()), ..Default::default()
    };
    let hits = found();
    for note in ["Looking for more matches…", "Outside is ready"] {
        original.offers_note = note.into();
        let mut all = pages::search_view(&original, 0);
        hits.project(&original, &mut all, 0);
        assert_eq!(all.songs.iter().map(|s| s.id.as_str()).collect::<String>(), "abcdef");
        assert_eq!(all.lyric_matches["b"], "Blue lantern above the gate");
        assert_eq!(all.lyric_matches["f"], "");
        assert_eq!(all.tracks_route, "filter:1");
        assert_eq!(all.offers_note, note);
        let mut artists = pages::search_view(&original, 2);
        hits.project(&original, &mut artists, 2);
        assert!(artists.songs.is_empty() && artists.lyric_matches.is_empty());
        assert!(original.lyric_matches.is_empty() && original.songs.len() == 5);
        assert!(!serde_json::to_string(&original).unwrap().contains("lantern"));
        assert!(!serde_json::to_string(&all).unwrap().contains("lantern"));
    }
}

#[test]
fn lyric_search_empty_state_and_overflow_follow_the_active_tab() {
    let mut base = PageData { empty: "No local matches".into(), ..Default::default() };
    let hits = Matches::resolve(&library(), Answer {
        hits: ["f", "d", "c", "a", "b"].map(|id| Hit { id: id.into(), line: None }).into_iter().collect(),
    });
    for filter in [0, 1] {
        let mut view = pages::search_view(&base, filter);
        hits.project(&base, &mut view, filter);
        assert_eq!(view.songs.len(), if filter == 0 { 4 } else { 5 });
        assert_eq!(view.tracks_route == "filter:1", filter == 0);
        assert!(view.empty.is_empty());
    }
    base.songs.push(song("d"));
    let mut view = pages::search_view(&base, 1);
    hits.project(&base, &mut view, 1);
    assert_eq!(view.songs.iter().map(|s| s.id.as_str()).collect::<String>(), "dfcab");
}

#[test]
fn lyric_search_preview_keeps_card_positions_and_the_keyboard_target() {
    let _event_loop = test_loop::take();
    let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("lyric-popup")));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    ctl.show_preview(crate::search::Results {
        songs: vec![song("b")],
        albums: vec![CardData { title: "Copper".into(), kind: Kind::Album, ..Default::default() }],
        ..Default::default()
    });
    let search = ctl.ui.global::<ui::Search>();
    search.set_highlight(1);
    let rows = search.get_items();
    found().preview(&ctl, 3);
    assert_eq!(search.get_highlight(), 1);
    assert_eq!(rows.row_count(), 3);
    assert_eq!(ctl.ordinary_suggestions.get(), 2);
    assert!(rows.row_data(0).unwrap().subtitle.starts_with("Lyrics match"));
    assert_eq!(rows.row_data(1).unwrap().title, "Copper");
    assert_eq!(rows.row_data(2).unwrap().title, "Harbour e");
    assert!(matches!(&ctl.suggestions.borrow()[2], Suggestion::Song(s) if s.id == "e"));
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(folder);
}

fn lookup(words: &str, number: u64) -> Lookup {
    use crate::app_nexus_calls::{AccountId, BackendId, SessionId};
    let who = Context {
        backend: BackendId::from_bytes([9; 16]), account: AccountId::new(2).unwrap(),
        generation: 5, session: SessionId::new(4).unwrap(), restore: 1, life: 1,
        verified: true, offline: false, checking: false,
    };
    Lookup {
        ticket: Arc::new(Ticket { words: words.into(), who, number, cancelled: Arc::new(AtomicBool::new(false)) }),
        matches: None,
        visible: false,
    }
}

#[test]
fn lyric_search_enter_moves_the_live_lookup_and_rejects_a_previous_identical_edit() {
    let state = State::default();
    let first = lookup("blue lantern", 4);
    let late = first.ticket.clone();
    state.preview.replace(Some(first));
    state.preview.replace(Some(lookup("yellow umbrellas", 4)));
    let latest = lookup("blue lantern", 4);
    let ticket = latest.ticket.clone();
    state.preview.replace(Some(latest));
    assert!(late.cancelled.load(Ordering::Acquire));
    assert!(state.carry("blue lantern", |t| t.number == 4));
    assert!(state.preview.borrow().is_none());
    assert!(!ticket.cancelled.load(Ordering::Acquire));
    assert!(state.accept(&late, found()).is_none());
    assert!(state.page.borrow().as_ref().unwrap().matches.is_none());
    assert!(matches!(state.accept(&ticket, found()), Some(Target::Page)));
    assert!(state.page.borrow().as_ref().unwrap().matches.is_some());
    state.page.take();
    assert!(ticket.cancelled.load(Ordering::Acquire));
}

#[test]
fn lyric_search_keeps_a_finished_preview_only_for_the_same_copy_and_words() {
    let state = State::default();
    let latest = lookup("blue lantern", 4);
    let ticket = latest.ticket.clone();
    state.preview.replace(Some(latest));
    assert!(matches!(state.accept(&ticket, found()), Some(Target::Popup)));
    assert!(state.carry("blue lantern", |t| t.number == 4));
    assert!(state.page.borrow().as_ref().unwrap().visible);
    assert!(!state.carry("blue lantern", |t| t.number == 5));
    assert!(ticket.cancelled.load(Ordering::Acquire));
    state.preview.replace(Some(lookup("blue lantern", 5)));
    assert!(!state.carry("blue meadow", |_| true));
    assert!(state.page.borrow().is_none() && state.preview.borrow().is_none());
}
