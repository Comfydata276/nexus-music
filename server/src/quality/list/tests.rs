use super::*;
use nexus_core::nexus::quality::Quality;
use serde_json::{Value, json};

fn recorded() -> Value { serde_json::from_str(include_str!("../../../tests/fixtures/aurral-3.5.2/songs.json")).unwrap() }

fn page(tracks: Value, more: bool) -> Page { read(json!({"tracks": tracks, "hasMore": more}).to_string().as_bytes()).unwrap() }

fn flac(hz: u32, bits: u8) -> Fact { Fact::Known(facts::quality("FLAC", Some(hz), Some(bits), Some(true))) }

#[test]
fn aurrals_own_list_and_its_subsonic_answers_name_the_same_files() {
    let recorded = recorded();
    let page = read(recorded["library"].to_string().as_bytes()).unwrap();
    assert_eq!((page.songs, page.more), (3, true));
    let apps: Vec<_> = recorded["subsonic"].as_array().unwrap().iter().map(|song| (song["id"].as_str().unwrap(), song["size"].as_u64().unwrap())).collect();
    assert_eq!(page.files.iter().map(|file| (file.recording.as_str(), file.size)).collect::<Vec<_>>(), apps);
    assert!(page.files.iter().all(|file| file.fact == flac(44_100, 16) && file.album == 148));
}

#[test]
fn an_id_is_made_of_a_key_as_aurral_makes_it() {
    let recorded = recorded();
    let keys = recorded["keys"].as_array().unwrap();
    assert!(keys.len() >= 5);
    for pair in keys { assert_eq!(song_id(pair[0].as_str().unwrap()), pair[1].as_str().unwrap()); }
    assert_eq!(song_id("name:Ø & 100% (a/b)?"), "song:name:%C3%98%20%26%20100%25%20(a%2Fb)%3F");
    assert_eq!(File::id("song:recording:a", 7), "album-song:7:recording:a");
    assert_eq!(File::id("song:recording:a", 0), "song:recording:a");
}

fn copy(size: u64, album: u64, quality: Value) -> Value {
    json!({"id": 1, "albumId": album, "size": size, "mtimeMs": 1798077601190.613, "format": "flac", "quality": quality, "available": true})
}

fn cd() -> Value { json!({"format": "FLAC", "bitrate": 900000, "sampleRate": 44100, "bitsPerSample": 16}) }

fn studio() -> Value { json!({"format": "FLAC", "bitrate": 2900000, "sampleRate": 96000, "bitsPerSample": 24}) }

#[test]
fn each_file_of_a_song_has_its_own_facts_and_two_alike_in_size_only_what_both_have() {
    let song = |files: Value| page(json!([{"identityKey": "recording:a", "files": files}]), false).files;
    let two = song(json!([copy(900, 3, cd()), copy(2900, 4, studio())]));
    assert_eq!(two.iter().map(|file| (file.size, file.album, &file.fact)).collect::<Vec<_>>(), [(900, 3, &flac(44_100, 16)), (2900, 4, &flac(96_000, 24))]);
    assert_eq!(song(json!([copy(900, 3, cd()), copy(900, 4, cd())])).iter().map(|file| &file.fact).collect::<Vec<_>>(), [&flac(44_100, 16)]);
    assert_eq!(song(json!([copy(900, 3, cd()), copy(900, 4, studio())])).iter().map(|file| &file.fact).collect::<Vec<_>>(), [&Fact::Nothing]);
    // Not there now, nothing in it, or never read.
    let mut away = copy(900, 3, cd());
    away["available"] = json!(false);
    assert!(song(json!([away, copy(0, 3, cd())])).is_empty());
    for unread in [Value::Null, json!({}), json!("lossless"), json!({"format": "FLAC", "sampleRate": "a lot"})] {
        assert_eq!(song(json!([copy(900, 3, unread)]))[0].fact, Fact::Nothing);
    }
    assert_eq!(song(json!([copy(900, 3, json!({"format": "FLAC", "sampleRate": null, "bitsPerSample": null}))]))[0].fact,
        Fact::Known(Quality { format: Some("FLAC".into()), lossless: Some(true), ..Quality::default() }));
}

#[test]
fn the_mark_of_a_file_changes_with_anything_that_is_said_of_it() {
    let mark = |file: Value| page(json!([{"identityKey": "recording:a", "files": [file]}]), false).files.remove(0).mark;
    let first = mark(copy(900, 3, cd()));
    assert_eq!(mark(copy(900, 3, cd())), first);
    assert_ne!(mark(copy(900, 3, studio())), first);
    let mut later = copy(900, 3, cd());
    later["mtimeMs"] = json!(1798077601191.0);
    assert_ne!(mark(later), first);
}

#[test]
fn a_song_no_device_could_be_told_of_is_left_out_alone() {
    let long = "x".repeat(4000);
    let page = page(json!([{"identityKey": long, "files": [copy(1, 1, cd())]}, {"identityKey": "recording:a", "files": [copy(1, 1, cd())]}]), true);
    assert_eq!((page.songs, page.files.len()), (2, 1));
    assert!(read(b"{}").is_none() && read(b"<html>").is_none());
}

#[test]
fn a_smaller_page_begins_where_a_larger_one_would_have() {
    for (place, size, number) in [(0, 100, 1), (300, 100, 4), (300, 20, 16), (320, 4, 81), (321, 1, 322)] {
        assert!(path(place, size).ends_with(&format!("&pageSize={size}&page={number}")));
    }
    assert!(PAGES.windows(2).all(|two| two[0] % two[1] == 0));
}
