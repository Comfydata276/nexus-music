use super::heard::{self, Heard};
use super::set::{ALIKE, LASTS_MS, Look, SEEDS, SPARE, Set, basis, due, genre, pick, seeds, worth_keeping};
use super::*;
use crate::model::Song;

const NOW: u64 = 1_800_000_000_000;
const DAY: u64 = 24 * 60 * 60 * 1000;

fn song(id: &str, title: &str, artist: &str) -> Song {
    Song {
        id: format!("song:recording:{id}"), title: title.into(), artist: artist.into(), size: 9,
        artist_id: format!("artist:name:{artist}"), ..Default::default()
    }
}

/// `count` songs of as many artists, named by `of`.
fn songs(of: &str, count: usize) -> Vec<Song> {
    (0..count).map(|n| song(&format!("{of}{n}"), &format!("Song {of}{n}"), &format!("Artist {of}{n}"))).collect()
}

fn ids(of: &str, numbers: impl IntoIterator<Item = usize>) -> Vec<String> {
    numbers.into_iter().map(|n| format!("song:recording:{of}{n}")).collect()
}

/// A set made at [`NOW`] for these songs, of 14 others: ten shown and four spare.
fn made(listed: &[Song]) -> Set {
    Set::of(pick(listed, &[], &[songs("a", 14)], &[]), listed, NOW)
}

/// The set after a look, with a library that has everything but `gone`.
fn looked(set: Set, listed: &[Song], gone: &[&str]) -> Set {
    let mut look = Look::new(set, listed);
    check(&mut look, gone);
    look.done()
}

fn check(look: &mut Look, gone: &[&str]) {
    let all = songs("a", 14);
    loop {
        let asked = look.to_check();
        if asked.is_empty() { return; }
        for id in asked {
            let found = all.iter().find(|song| song.id == id && !gone.contains(&&id["song:recording:".len()..]));
            look.checked(&id, found.map_or(Heard::Gone, |song| Heard::There(song.clone())));
        }
    }
}

#[test]
fn a_set_is_ten_and_thirty_more_one_from_each_list_in_turn() {
    let listed = songs("p", 20);
    let picks = pick(&listed, &[], &[songs("a", 30), songs("b", 30), songs("c", 30)], &songs("g", 40));
    assert_eq!(picks.len(), SHOWN + SPARE);
    assert_eq!(picks[..4], ["song:recording:a0", "song:recording:b0", "song:recording:c0", "song:recording:a1"]);
    let set = Set::of(picks, &listed, NOW);
    assert_eq!((set.songs.len(), set.spare.len(), set.basis.len(), set.made_ms), (10, 30, 20, NOW));
    // Songs of the genre come after, and only as many as there are places for.
    let picks = pick(&listed, &[], &[songs("a", 3)], &songs("g", 40));
    assert_eq!(picks[..5], ["song:recording:a0", "song:recording:a1", "song:recording:a2", "song:recording:g0", "song:recording:g1"]);
    assert!(pick(&listed, &[], &[], &[]).is_empty());
}

#[test]
fn what_is_in_the_playlist_is_never_picked_nor_more_than_two_by_one_artist() {
    let listed = [song("in", "Lantern Weir", "Vesna Karrow"), song("in2", "Slow Tide", "Juniper Static")];
    let mut other_album = song("in", "Lantern Weir (Live)", "Vesna Karrow");
    other_album.id = "album-song:7:recording:in".into();
    let flow = Song { id: "flow-song:f:1".into(), ..song("x", "Passing", "Passer") };
    let missing = Song { id: "shared-song:p:1".into(), size: 0, ..song("x", "Missing", "Misser") };
    let alike = [vec![
        other_album,
        // Another recording of a song that is there: the same title by the same artist.
        song("in3", "slow  tide", "juniper static"),
        flow, missing,
        song("quiet", "[Silence]", "Nobody"),
        song("k1", "One", "Vesna Karrow"), song("k1", "One", "Vesna Karrow"), song("k2", "One", "Vesna Karrow"),
        song("k3", "Two", "Vesna Karrow"), song("k4", "Three", "Vesna Karrow"), song("z", "Last", "Zed"),
    ]];
    assert_eq!(pick(&listed, &[], &alike, &[]), ["song:recording:k1", "song:recording:k3", "song:recording:z"]);
    // The rows that stay count.
    assert_eq!(pick(&listed, &[song("k0", "Zero", "Vesna Karrow")], &alike, &[]), ["song:recording:k1", "song:recording:z"]);
}

/// On a compilation the album's owner is "Various Artists": the performers count.
#[test]
fn songs_of_a_compilation_are_counted_by_their_performer() {
    use crate::model::Credit;
    let on = |id: &str, performer: &str| Song {
        artist_id: "artist:name:various".into(),
        artists: vec![Credit { id: format!("artist:name:{performer}"), name: performer.into(), ..Default::default() }],
        ..song(id, id, performer)
    };
    let alike = [vec![on("c1", "Ada"), on("c2", "Bo"), on("c3", "Cy"), on("c4", "Ada"), on("c5", "Ada")]];
    assert_eq!(pick(&songs("p", 1), &[], &alike, &[]), ids("c", 1..5));
}

#[test]
fn inside_the_week_a_plain_opening_changes_nothing() {
    let mut listed = songs("p", 20);
    let set = made(&listed);
    listed.reverse();
    listed.push(listed[3].clone());
    for later in [0, 1, 6 * DAY, LASTS_MS - 1] {
        assert!(!due(Some(&set), &listed, true, NOW + later), "{later}");
        assert_eq!(looked(set.clone(), &listed, &[]), set);
    }
    // A clock that went back a little is no reason either; one that was wrong by weeks is.
    assert!(!due(Some(&set), &listed, true, NOW - DAY));
    assert!(due(Some(&set), &listed, true, NOW - LASTS_MS));
}

#[test]
fn a_new_set_is_due_after_a_week_but_never_while_the_page_stays_open() {
    let listed = songs("p", 20);
    let set = made(&listed);
    assert!(due(Some(&set), &listed, true, NOW + LASTS_MS));
    assert!(!due(Some(&set), &listed, false, NOW + 9 * LASTS_MS));
    assert!(!due(Some(&set), &songs("q", 20), false, NOW), "wholly changed, and open");
    // With none, it is made whenever it is asked for: an empty playlist got its first songs.
    assert!(due(None, &listed, true, NOW) && due(None, &listed, false, NOW));
}

/// A third of the playlist, and at least three songs: what came or what went, whichever is more,
/// against the longer of the two.
#[test]
fn a_new_set_is_due_when_a_third_of_the_playlist_has_changed() {
    let changes = |before: usize, kept: usize, new: usize| {
        let was = songs("p", before);
        let now: Vec<Song> = was[..kept].iter().cloned().chain(songs("n", new)).collect();
        due(Some(&made(&was)), &now, true, NOW)
    };
    for (before, kept, new, due) in [
        (20, 20, 9, false), (20, 20, 10, true), // 9 of 29, 10 of 30
        (20, 14, 0, false), (20, 13, 0, true),  // 6 and 7 of 20 went
        (20, 14, 6, false), (20, 13, 7, true),  // and others came for them
        (5, 5, 2, false), (5, 5, 3, true),
        (1, 1, 2, false), (1, 1, 3, true),
        (2, 0, 2, false), (3, 0, 3, true),      // never for fewer than three
        (6, 6, 2, false), (6, 6, 3, true),
    ] {
        assert_eq!(changes(before, kept, new), due, "{before} songs, {kept} kept, {new} new");
    }
}

#[test]
fn a_song_put_in_the_playlist_gives_its_place_to_the_next_and_the_others_stay() {
    let mut listed = songs("p", 20);
    let set = made(&listed);
    listed.push(song("a2", "Song a2", "Artist a2"));
    let next = looked(set.clone(), &listed, &[]);
    assert_eq!(next.songs, ids("a", [0, 1, 10, 3, 4, 5, 6, 7, 8, 9]));
    assert_eq!(next.spare, ids("a", 11..14));
    assert_eq!((next.made_ms, &next.basis), (set.made_ms, &set.basis), "as old as it was, and measured from where it was");
    assert_eq!(looked(next.clone(), &listed, &[]), next, "and so it stays");
    // By another album's id, and as another recording of it.
    let last = listed.last_mut().unwrap();
    last.id = "album-song:3:recording:a2".into();
    assert_eq!(looked(set.clone(), &listed, &[]).songs, next.songs);
    listed.last_mut().unwrap().id = "song:recording:other".into();
    assert_eq!(looked(set, &listed, &[]).songs, next.songs);
}

#[test]
fn a_song_the_library_lost_goes_and_so_does_a_spare_one_it_lost() {
    let listed = songs("p", 20);
    let next = looked(made(&listed), &listed, &["a0", "a9", "a10", "a12"]);
    assert_eq!(next.songs, ids("a", [13, 1, 2, 3, 4, 5, 6, 7, 8, 11]));
    assert!(next.spare.is_empty());
}

#[test]
fn a_music_server_that_does_not_answer_takes_no_song_away() {
    let listed = songs("p", 20);
    let set = made(&listed);
    let mut look = Look::new(set.clone(), &listed);
    for id in look.to_check() {
        look.checked(&id, if id.ends_with('1') { Heard::Refused } else { Heard::Later });
    }
    assert!(look.to_check().is_empty() && !look.short());
    assert_eq!(look.done(), set);
}

#[test]
fn when_the_spare_ones_are_out_more_are_picked_for_the_same_places() {
    let listed = songs("p", 20);
    let mut set = made(&listed);
    set.spare.clear();
    let mut look = Look::new(set.clone(), &listed);
    check(&mut look, &["a4"]);
    assert!(look.short());
    let staying = look.staying();
    assert_eq!(staying.len(), 9);
    // One that is shown already is not picked again.
    look.add(pick(&listed, &staying, &[vec![staying[0].clone(), song("a13", "Song a13", "Artist a13")]], &[]));
    check(&mut look, &["a4"]);
    assert!(!look.short());
    let next = look.done();
    assert_eq!((next.songs, next.made_ms), (ids("a", [0, 1, 2, 3, 13, 5, 6, 7, 8, 9]), set.made_ms));
    // With none to be had the rest close up, and it is not asked about at every opening.
    let short = looked(set, &listed, &["a4"]);
    assert_eq!(short.songs, ids("a", [0, 1, 2, 3, 5, 6, 7, 8, 9]));
    let mut again = Look::new(short, &listed);
    check(&mut again, &["a4"]);
    assert!(!again.short());
}

/// Half an answer is not made the set of a week.
#[test]
fn a_short_set_is_kept_only_if_every_question_was_answered() {
    assert!(worth_keeping(10, false) && worth_keeping(4, true));
    assert!(!worth_keeping(9, false) && !worth_keeping(0, true));
}

#[test]
fn three_songs_that_are_there_are_asked_about_each_once() {
    let mut listed = songs("p", 5);
    listed.push(Song { id: "album-song:4:recording:p0".into(), ..listed[0].clone() });
    listed.push(Song { id: "shared-song:p:9".into(), size: 0, ..song("x", "Missing", "Misser") });
    // Always the last one left, and a number too large.
    let mut drawn = seeds(&listed, |left| left);
    assert_eq!(drawn.len(), SEEDS);
    drawn.sort_unstable();
    drawn.dedup();
    assert_eq!(drawn.len(), SEEDS);
    assert!(drawn.iter().all(|id| id.starts_with("song:recording:p")));
    assert_eq!(seeds(&listed[..1], |_| 0), ["song:recording:p0"]);
    assert!(seeds(&[], |_| 0).is_empty() && ALIKE >= SHOWN);
}

#[test]
fn the_genre_is_the_commonest_and_of_two_the_first_by_name() {
    let of = |genre: &str| Song { genre: genre.into(), ..song(genre, genre, genre) };
    assert_eq!(genre(&[of("Jazz"), of("Folk"), of("Jazz"), of("")]), Some("Jazz"));
    assert_eq!(genre(&[of("Jazz"), of("Folk")]), Some("Folk"));
    assert_eq!(genre(&[of("")]), None);
}

/// The numbers say how much changed and nothing else; they stay the same from one version to
/// the next, or every set would be made anew once.
#[test]
fn the_basis_is_a_number_for_each_recording() {
    let listed = [song("b", "B", "B"), song("a", "A", "A"), Song { id: "album-song:2:recording:b".into(), ..song("b", "B", "B") }];
    let numbers = basis(&listed);
    assert_eq!(numbers.len(), 2);
    assert!(numbers.is_sorted());
    // Python: int.from_bytes(hashlib.sha256(b"song:recording:a").digest()[:8], "big")
    assert_eq!(basis(&listed[1..2]), [0x7590_95bd_66e9_cd96]);
}

#[test]
fn a_page_shows_the_answer_and_without_one_what_it_had() {
    let (had, now) = (ids("a", 0..3), Answer::Songs(ids("b", 0..3)));
    let all = |_: &str| true;
    assert_eq!(shown(&had, Some(&now), &[], all), ids("b", 0..3));
    assert_eq!(shown(&had, None, &[], all), had);
    assert_eq!(shown(&had, Some(&Answer::None(Why::Later)), &[], all), had);
    for why in [Why::Nothing, Why::NotYours] {
        assert!(shown(&had, Some(&Answer::None(why)), &[], all).is_empty());
    }
    // Whatever the server could not look at: in the playlist now, or not in this copy.
    assert_eq!(shown(&had, None, &["album-song:9:recording:a1"], all), ids("a", [0, 2]));
    assert_eq!(shown(&had, Some(&now), &[], |id| !id.ends_with('2')), ids("b", 0..2));
}

#[test]
fn while_a_song_is_being_added_its_row_keeps_its_place_and_no_other_row_moves() {
    let all = |_: &str| true;
    let had = ids("a", 0..6);
    let with = |changed: &[(usize, &str)]| {
        let mut songs = had.clone();
        for (place, id) in changed {
            songs[*place] = format!("song:recording:{id}");
        }
        songs
    };
    let adding = ids("a", [1]);
    let answer = |changed: &[(usize, &str)]| Answer::Songs(with(changed));
    let listed = ["song:recording:a1", "song:recording:a2", "song:recording:a4"];
    let now = |answer: Option<&Answer>| shown_while_adding(&had, answer, &listed, &adding, all);

    // The third and the fifth were added. The second waits: not done yet, or done and not answered.
    let after = with(&[(2, "b2"), (4, "b4")]);
    assert_eq!(now(Some(&answer(&[(2, "b2"), (4, "b4")]))), after);
    assert_eq!(now(Some(&answer(&[(1, "b1"), (2, "b2"), (4, "b4")]))), after, "its next song waits too");
    // By another album's id it is the same song.
    let by_album = ["album-song:9:recording:a1".to_string()];
    assert_eq!(shown_while_adding(&had, Some(&answer(&[(1, "b1"), (2, "b2"), (4, "b4")])), &listed, &by_album, all), after);
    // A row that nobody pressed does not change meanwhile, whatever the answer has there.
    assert_eq!(now(Some(&answer(&[(0, "b0"), (2, "b2"), (4, "b4"), (5, "b5")]))), after);

    // No new song for a place: the row stays as it is rather than that the ones below it move up.
    assert_eq!(now(Some(&answer(&[(2, "b2")]))), with(&[(2, "b2")]));
    for none in [None, Some(Answer::None(Why::Later)), Some(Answer::None(Why::Nothing)), Some(Answer::None(Why::NotYours))] {
        assert_eq!(now(none.as_ref()), had);
    }
    let short = Answer::Songs(ids("a", [0, 3, 5]));
    assert_eq!(now(Some(&short)), had);
    // Nor for one that this copy of the library does not have.
    assert_eq!(shown_while_adding(&had, Some(&answer(&[(2, "b2"), (4, "b4")])), &listed, &adding, |id| !id.ends_with("b4")), with(&[(2, "b2")]));

    // No row waits (nothing is added, or a song that has no row): as ever.
    let plain = answer(&[(1, "b1"), (2, "b2"), (4, "b4")]);
    for adding in [vec![], ids("c", [7])] {
        assert_eq!(shown_while_adding(&had, Some(&plain), &listed, &adding, all), shown(&had, Some(&plain), &listed, all));
    }
}

#[test]
fn nothing_is_asked_of_a_playlist_that_nobody_can_add_to() {
    let head = || RequestHead { speaks: crate::nexus::proto::SPEAKS, restore: 1 };
    assert!(Request::new(head(), "shared:0a", true).is_some_and(|request| request.opening && request.playlist == "shared:0a"));
    for id in ["flow:0a", "", "with a space"] { assert!(Request::new(head(), id, true).is_none(), "{id}"); }
}

#[test]
fn the_messages_are_these_and_no_others() {
    let request = Request::new(RequestHead { speaks: crate::nexus::proto::SPEAKS, restore: 1 }, "shared:0a", false).unwrap();
    let body = wire::encode(&request).unwrap();
    let read = wire::read::<Request>(body.bytes()).unwrap();
    assert_eq!((read.playlist.as_str(), read.opening), ("shared:0a", false));
    let without = String::from_utf8(body.bytes().to_vec()).unwrap().replace(r#","opening":false"#, "");
    assert!(wire::read::<Request>(without.as_bytes()).is_err());

    for (answer, text) in [
        (Answer::Songs(vec!["song:recording:a".into()]), r#"{"songs":["song:recording:a"]}"#),
        (Answer::None(Why::Later), r#"{"none":"later"}"#),
        (Answer::None(Why::Nothing), r#"{"none":"nothing"}"#),
        (Answer::None(Why::NotYours), r#"{"none":"not_yours"}"#),
    ] {
        assert_eq!(wire::encode(&answer).unwrap().bytes(), text.as_bytes());
        assert_eq!(wire::read::<Answer>(text.as_bytes()).unwrap(), answer);
        let more = text.replacen('{', r#"{"more":1,"#, 1);
        assert_eq!(wire::read::<Answer>(more.as_bytes()).unwrap(), answer, "what a later server adds is passed over");
    }
    let eleven = serde_json::json!({ "songs": ids("a", 0..11) }).to_string();
    for wrong in [
        "{}", r#"{"songs":[]}"#, r#"{"none":"tired"}"#, r#"{"songs":["song:recording:a"],"none":"later"}"#, r#"{"songs":["a b"]}"#,
        r#"{"songs":["song:recording:a","album-song:3:recording:a"]}"#, eleven.as_str(),
    ] {
        assert!(wire::read::<Answer>(wrong.as_bytes()).is_err(), "{wrong}");
    }
    // Ten of the longest ids there are.
    let long = Answer::Songs((0..SHOWN).map(|n| format!("{n}{}", "a".repeat(crate::ids::LONGEST - 1))).collect());
    assert!(wire::encode(&long).is_ok());
}

#[test]
fn what_the_music_server_says_is_told_apart() {
    let ok = |what: &str| format!(r#"{{"subsonic-response":{{"status":"ok","version":"1.16.1"{what}}}}}"#);
    let failed = |code: u16| format!(r#"{{"subsonic-response":{{"status":"failed","error":{{"code":{code},"message":"no"}}}}}}"#);
    let playlist = ok(r#","playlist":{"id":"shared:0a","owner":"ana","songCount":1,"entry":[{"id":"song:recording:a","title":"A","artist":"B","size":9,"isDir":false}]}"#);
    match heard::playlist(Some((200, Some(playlist.as_bytes())))) {
        Heard::There(found) => assert_eq!((found.owner.as_str(), found.songs.len(), found.songs[0].title.as_str()), ("ana", 1, "A")),
        other => panic!("{other:?}"),
    }
    let empty = ok(r#","playlist":{"id":"shared:0a","owner":"ana"}"#);
    assert!(matches!(heard::playlist(Some((200, Some(empty.as_bytes())))), Heard::There(found) if found.songs.is_empty()));
    let all = ok(r#","playlists":{"playlist":[{"id":"shared:0a","name":"x"},{"id":"flow:1","name":"y"}]}"#);
    assert_eq!(heard::playlists(Some((200, Some(all.as_bytes())))), Heard::There(vec!["shared:0a".into(), "flow:1".into()]));
    for word in ["similarSongs", "randomSongs"] {
        let songs = ok(&format!(r#","{word}":{{"song":[{{"id":"song:recording:a"}}]}}"#));
        assert!(matches!(heard::songs(Some((200, Some(songs.as_bytes())))), Heard::There(songs) if songs.len() == 1));
        assert_eq!(heard::songs(Some((200, Some(ok(&format!(r#","{word}":{{}}"#)).as_bytes())))), Heard::There(Vec::new()));
    }
    let said = |status, body: &str| heard::song(Some((status, Some(body.as_bytes()))));
    assert_eq!((said(200, &failed(70)), said(200, &failed(50))), (Heard::Gone, Heard::Gone));
    assert_eq!((said(200, &failed(41)), said(401, "")), (Heard::Refused, Heard::Refused));
    for (status, body) in [(200, failed(0)), (200, ok("")), (200, "<html>".into()), (429, String::new()), (502, String::new())] {
        assert_eq!(said(status, &body), Heard::Later, "{status} {body}");
    }
    assert_eq!((heard::song(None), heard::song(Some((200, None)))), (Heard::Later, Heard::Later));
}

#[test]
fn whose_each_playlist_is_is_read_from_the_list_of_them() {
    let all = r#"{"subsonic-response":{"status":"ok","playlists":{"playlist":[{"id":"shared:0a","owner":"ana"},{"id":"flow:1","owner":"ben"},{"id":"shared:0b","owner":""},{"id":"shared:0c"},{"id":"shared:0d","owner":null}]}}}"#;
    let all = Some((200, Some(all.as_bytes())));
    assert_eq!(heard::owners(all), Heard::There(vec!["ana".into(), "ben".into(), String::new()]));
    assert!(matches!(heard::playlists(all), Heard::There(ids) if ids.len() == 5), "one that says nothing of its owner is there all the same");
    let none = r#"{"subsonic-response":{"status":"ok","playlists":{}}}"#;
    assert_eq!(heard::owners(Some((200, Some(none.as_bytes())))), Heard::There(Vec::new()));
    assert_eq!((heard::owners(Some((401, None))), heard::owners(Some((502, None))), heard::owners(None)), (Heard::Refused, Heard::Later, Heard::Later));
}

#[test]
fn a_set_that_was_filled_up_has_no_more_spare_ones_than_a_new_one() {
    let listed = songs("p", 20);
    let set = Set { songs: ids("a", 0..10), spare: Vec::new(), basis: basis(&listed), made_ms: NOW };
    let mut look = Look::new(set, &listed);
    check(&mut look, &["a3"]);
    assert!(look.short());
    let picks = pick(&listed, &look.staying(), &[songs("b", 60)], &[]);
    assert_eq!(picks.len(), SHOWN + SPARE);
    look.add(picks);
    let set = look.done();
    assert_eq!((set.songs.len(), &*set.songs[3], set.spare.len()), (SHOWN, "song:recording:b0", SPARE));
}
