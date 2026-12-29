use super::*;
use crate::nexus::asks::{ALBUM_WAIT_MS, ARRIVED_SHOWN_MS, Album, Held, HeldId, Look, Mbid, RowId, Song, Text, What};

const DAY: u64 = 24 * 60 * 60 * 1000;

fn row(n: u64, state: State) -> Row {
    Row {
        row: RowId(n.try_into().unwrap()), what: What::Song(Song::named(Text::new(&format!("Song {n}")).unwrap(), Text::new("Saffron Pylon").unwrap())),
        picture: None, asked_ms: n * DAY, arrived_ms: (state == State::Here).then_some(n * DAY), state, why: None, here: 0, of: 1, percent: None,
        held: Vec::new(), may_decide: false, may_take_back: false, may_try_again: false,
    }
    .with_buttons()
}

fn look(known: &mut Known) -> Look {
    known.look(0).unwrap()
}

fn known(rows: Vec<Row>) -> Known {
    let mut known = Known::default();
    known.select(7);
    let look = look(&mut known);
    known.took(look, rows, false, 0);
    known
}

fn drawn(page: &Page<'_>) -> Vec<(String, Vec<u64>)> {
    page.sections.iter().map(|section| (section.title.clone(), section.rows.iter().map(|shown| shown.row.row.0.get()).collect())).collect()
}

#[test]
fn the_page_lists_the_parts_there_are() {
    use State::*;
    let mut known = known(vec![
        row(30, Here), row(29, Here), row(28, Failed), row(27, Here), row(26, Coming), row(25, TakenBack), row(24, Here), row(23, Here), row(2, Waiting),
    ]);
    let page = known.page(30 * DAY, false);
    assert_eq!(drawn(&page), [("Arrived".into(), vec![30, 29, 27, 24]), ("On their way (2)".into(), vec![26, 2]), ("Couldn't get (1)".into(), vec![28])]);
    assert_eq!((page.opening, page.more_arrived, page.words), (false, true, None));
    let failed = &page.sections[2].rows[0];
    assert_eq!((failed.line.as_str(), failed.may_take_back, failed.may_try_again, failed.here), ("Couldn't get it. It may be looked for again later", true, true, false));
    let all = known.page(30 * DAY, true);
    assert_eq!((drawn(&all)[0].1.len(), all.more_arrived), (5, false));
    known.change(RowId(28.try_into().unwrap()));
    let page = known.page(30 * DAY, false);
    let failed = &page.sections[2].rows[0];
    assert_eq!((failed.may_take_back, failed.may_try_again), (false, false), "the call for it is out");
}

#[test]
fn a_held_file_can_be_decided_until_a_call_for_its_row_is_out() {
    let held = Held { held: HeldId::new("1").unwrap(), found_ms: 1, title: Text::new("Song 5").unwrap(), doubts: Vec::new() };
    let mut known = known(vec![Row { held: vec![held], ..row(5, State::Check) }.with_buttons()]);
    assert!(known.page(DAY, false).sections[0].rows[0].may_decide);
    known.change(RowId(5.try_into().unwrap()));
    assert!(!known.page(DAY, false).sections[0].rows[0].may_decide);
}

#[test]
fn an_empty_page_says_nothing_before_it_knows() {
    let mut known = Known::default();
    known.select(7);
    let said = |known: &Known| {
        let page = known.page(0, false);
        (page.opening, page.words)
    };
    assert_eq!(said(&known), (true, None));
    let first = look(&mut known);
    known.failed(first, Trouble::NoAnswer, 0);
    assert_eq!(said(&known), (false, Some(RETRYING)));
    let first = look(&mut known);
    known.failed(first, Trouble::Refused { reason: Refusal::NotSetUp }, 0);
    assert_eq!(said(&known), (false, Some(Refusal::NotSetUp.sentence())));
    let first = look(&mut known);
    known.took(first, vec![row(1, State::TakenBack)], false, 0);
    assert_eq!(said(&known), (false, Some(NOTHING_ASKED)));
}

#[test]
fn what_was_known_stays_with_the_words_for_why_it_may_be_old() {
    let mut known = known(vec![row(1, State::Waiting)]);
    let next = look(&mut known);
    known.failed(next, Trouble::Busy { wait_ms: 1_000 }, 0);
    let page = known.page(0, false);
    assert_eq!((page.sections.len(), page.opening, page.words), (1, false, Some(RETRYING)));
    assert_eq!((entry(known.on_their_way()), entry(0)), ("Requests (1)".into(), "Requests".into()));
}

#[test]
fn an_arrived_album_waits_for_library_refresh_before_play() {
    struct AlbumCopy(u32);
    impl Own for AlbumCopy {
        fn song(&self, _: &str) -> Option<String> { None }
        fn named(&self, _: &str, _: &str) -> Vec<String> { Vec::new() }
        fn album(&self, _: &str) -> bool { self.0 > 0 }
        fn album_songs(&self, _: &str) -> Option<u32> { Some(self.0) }
    }

    let mbid = |n: u64| Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}")).unwrap();
    let album = What::Album(Album {
        album_id: mbid(100), artist_id: mbid(1),
        title: Text::new("Cartography of Rain").unwrap(), artist: Text::new("Saffron Pylon").unwrap(),
    });
    let mut known = known(vec![Row { what: album.clone(), here: 4, of: 12, ..row(1, State::Coming) }]);
    let pre = known.library_started();
    let next = look(&mut known);
    known.took(next, vec![Row { what: album.clone(), here: 12, of: 12, ..row(1, State::Here) }], false, 1_000);
    let page = known.page_in(DAY, false, &AlbumCopy(4), Here::Pc);
    let shown = &page.sections[0].rows[0];
    assert_eq!(shown.line, "Updating your library");
    assert!(!shown.here, "album Play is held until the post-arrival library refresh finishes");

    // Pre-arrival refresh finishing does not release Play.
    assert!(!known.library_read(pre, &AlbumCopy(4), 1_500));
    assert!(!known.page_in(DAY, false, &AlbumCopy(4), Here::Pc).sections[0].rows[0].here);

    // First post-arrival refresh already has all 12 songs: releases immediately.
    let first = known.library_started();
    assert!(!known.library_read(first, &AlbumCopy(12), 2_000));
    let shown = &known.page_in(DAY, false, &AlbumCopy(12), Here::Pc).sections[0].rows[0];
    assert_eq!((shown.line.as_str(), shown.here), ("In your library", true));

    // Two unchanged post-arrival refreshes still short (4 of 12): automatic checking stops,
    // Play stays withheld with "4 of 12 songs on this PC", and unlocks when a later copy has 12.
    let mut short = self::known(vec![Row { what: album.clone(), here: 4, of: 12, ..row(2, State::Coming) }]);
    let next = look(&mut short);
    short.took(next, vec![Row { what: album.clone(), here: 12, of: 12, ..row(2, State::Here) }], false, 1_000);
    let r1 = short.library_started();
    assert!(short.library_read(r1, &AlbumCopy(4), 2_000));
    let shown = &short.page_in(DAY, false, &AlbumCopy(4), Here::Pc).sections[0].rows[0];
    assert_eq!((shown.line.as_str(), shown.here), ("Updating your library", false));
    let r2 = short.library_started();
    assert!(!short.library_read(r2, &AlbumCopy(4), 3_000), "automatic checking stops after 2 refreshes");
    let shown = &short.page_in(DAY, false, &AlbumCopy(4), Here::Pc).sections[0].rows[0];
    assert_eq!((shown.line.as_str(), shown.here), ("4 of 12 songs on this PC", false), "must not release Play while still short");
    assert_eq!(short.album_short_line(&album, &AlbumCopy(4), Here::Pc).as_deref(), Some("4 of 12 songs on this PC"));
    let shown = &short.page_in(DAY, false, &AlbumCopy(12), Here::Pc).sections[0].rows[0];
    assert_eq!((shown.line.as_str(), shown.here), ("In your library", true), "later library update with all 12 unlocks Play");

    // Same for 11 of 12 after 2 refreshes: says "11 of 12 songs on this PC" and keeps here = false.
    let shown = &short.page_in(DAY, false, &AlbumCopy(11), Here::Pc).sections[0].rows[0];
    assert_eq!((shown.line.as_str(), shown.here), ("11 of 12 songs on this PC", false));

    // Bounded wait 2: hard time limit (ALBUM_WAIT_MS) ends automatic checking, but keeps Play
    // withheld while still short ("4 of 12 songs on this PC").
    let mut stalled = self::known(vec![Row { what: album.clone(), here: 4, of: 12, ..row(3, State::Coming) }]);
    let next = look(&mut stalled);
    stalled.took(next, vec![Row { what: album.clone(), here: 12, of: 12, ..row(3, State::Here) }], false, 1_000);
    assert!(!stalled.expire_album_waits(1_000 + ALBUM_WAIT_MS - 1));
    let shown = &stalled.page_in(DAY, false, &AlbumCopy(4), Here::Pc).sections[0].rows[0];
    assert_eq!((shown.line.as_str(), shown.here), ("Updating your library", false));
    assert!(stalled.expire_album_waits(1_000 + ALBUM_WAIT_MS));
    let shown = &stalled.page_in(DAY, false, &AlbumCopy(4), Here::Pc).sections[0].rows[0];
    assert_eq!((shown.line.as_str(), shown.here), ("4 of 12 songs on this PC", false), "timeout must not release Play while short");

    // Unknown track total (of == 0): still held until post-arrival refresh completes, then released.
    let mut unknown = self::known(vec![Row { what: album.clone(), here: 4, of: 0, ..row(4, State::Coming) }]);
    let next = look(&mut unknown);
    unknown.took(next, vec![Row { what: album, here: 0, of: 0, ..row(4, State::Here) }], false, 1_000);
    let shown = &unknown.page_in(DAY, false, &AlbumCopy(4), Here::Pc).sections[0].rows[0];
    assert_eq!((shown.line.as_str(), shown.here), ("Updating your library", false));
    let r = unknown.library_started();
    assert!(!unknown.library_read(r, &AlbumCopy(4), 2_000));
    let shown = &unknown.page_in(DAY, false, &AlbumCopy(4), Here::Pc).sections[0].rows[0];
    assert_eq!((shown.line.as_str(), shown.here), ("In your library", true));
}

#[test]
fn an_empty_page_says_no_requests_to_show() {
    let expected = Some("No requests to show. Search for something that isn't in your library.");
    assert_eq!(known(Vec::new()).page(0, false).words, expected, "genuinely empty");
    assert_eq!(known(vec![row(1, State::TakenBack)]).page(DAY, false).words, expected, "only row taken off");
    assert_eq!(known(vec![row(1, State::Here)]).page(DAY + ARRIVED_SHOWN_MS + 1, false).words, expected, "only row aged past 14 days");
}

#[test]
fn short_album_lines_name_this_phone_or_this_pc() {
    struct AlbumCopy(u32);
    impl Own for AlbumCopy {
        fn song(&self, _: &str) -> Option<String> { None }
        fn named(&self, _: &str, _: &str) -> Vec<String> { Vec::new() }
        fn album(&self, _: &str) -> bool { self.0 > 0 }
        fn album_songs(&self, _: &str) -> Option<u32> { Some(self.0) }
    }

    let mbid = |n: u64| Mbid::new(&format!("a5000000-0000-4000-a000-{n:012}")).unwrap();
    let album = What::Album(Album {
        album_id: mbid(100), artist_id: mbid(1),
        title: Text::new("Cartography of Rain").unwrap(), artist: Text::new("Saffron Pylon").unwrap(),
    });
    let arrived = Row { what: album.clone(), here: 12, of: 12, ..row(1, State::Here) };
    let known = known(vec![arrived.clone()]);

    for (count, pc, phone) in [
        (4, "4 of 12 songs on this PC", "4 of 12 songs on this phone"),
        (11, "11 of 12 songs on this PC", "11 of 12 songs on this phone"),
    ] {
        let copy = AlbumCopy(count);
        let phone_row = &known.page_in(DAY, false, &copy, Here::Phone).sections[0].rows[0];
        assert_eq!((phone_row.line.as_str(), phone_row.here), (phone, false));
        assert_eq!(known.album_short_line(&album, &copy, Here::Phone).as_deref(), Some(phone));
        assert_eq!(arrived.short_line(&copy, Here::Phone).as_deref(), Some(phone));

        let pc_row = &known.page_in(DAY, false, &copy, Here::Pc).sections[0].rows[0];
        assert_eq!((pc_row.line.as_str(), pc_row.here), (pc, false));
        assert_eq!(known.album_short_line(&album, &copy, Here::Pc).as_deref(), Some(pc));
        assert_eq!(arrived.short_line(&copy, Here::Pc).as_deref(), Some(pc));
    }

    let full = AlbumCopy(12);
    let phone_full = &known.page_in(DAY, false, &full, Here::Phone).sections[0].rows[0];
    assert_eq!((phone_full.line.as_str(), phone_full.here), ("In your library", true));
    assert_eq!(known.album_short_line(&album, &full, Here::Phone), None);
}
