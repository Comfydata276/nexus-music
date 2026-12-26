use super::*;
use serde::de::DeserializeOwned;
use std::fmt::Debug;

/// Read as the text it came as, and as the app does it, out of a reply that was read before.
fn read<T: DeserializeOwned + Debug>(answer: &str) -> T {
    let text = serde_json::from_str::<T>(answer).unwrap_or_else(|why| panic!("{answer}: {why}"));
    let value = serde_json::from_value::<T>(serde_json::from_str(answer).unwrap()).unwrap_or_else(|why| panic!("{answer}: {why}"));
    assert_eq!(format!("{text:?}"), format!("{value:?}"), "{answer}");
    text
}

/// A file "20241224153000 - Snow.wav" with no track tag: Aurral 3.5.2 takes the digits its name
/// begins with for its track number.
#[test]
fn one_song_with_an_impossible_track_number_does_not_lose_the_rest() {
    let songs = r#"[{"id":"s1","title":"Low Tide","track":1},{"id":"s2","title":"Snow","album":"Field Notes","track":20241224153000,"duration":61},{"id":"s3","title":"Isobar","track":3}]"#;
    let album: Album = read(&format!(r#"{{"id":"al1","name":"Field Notes","songCount":3,"song":{songs}}}"#));
    let page: Found = read(&format!(r#"{{"artist":[{{"id":"ar1","name":"Brindle Hollow","albumCount":1}}],"album":[{{"id":"al1","songCount":3}}],"song":{songs}}}"#));
    assert_eq!((page.artists.len(), page.albums.len(), album.song_count), (1, 1, 3));
    for songs in [&album.songs, &page.songs] {
        assert_eq!(songs.iter().map(|song| (song.id.as_str(), song.track)).collect::<Vec<_>>(), [("s1", 1), ("s2", 0), ("s3", 3)]);
        assert_eq!((songs[1].title.as_str(), songs[1].album.as_str(), songs[1].duration), ("Snow", "Field Notes", 61));
    }
}

/// Each of these fields with each thing that is not a number it can be: read as when it isn't there.
fn unknown<T: DeserializeOwned + Default + Debug>(fields: &[&str], not: &[&str]) {
    for field in fields {
        for not in not {
            let answer = format!(r#"{{"{field}":{not}}}"#);
            assert_eq!(format!("{:?}", read::<T>(&answer)), format!("{:?}", T::default()), "{answer}");
        }
    }
}

#[test]
fn a_number_that_cannot_be_right_is_not_known() {
    // Beyond every field, below nothing, a fraction, no number at all, and nothing.
    let not = ["99999999999999999999999", "1e300", "-1", "-9223372036854775808", "2.5", r#""soon""#, r#""""#, r#""-1""#, r#""2.5""#, "null"];
    unknown::<Song>(&["track", "discNumber", "year", "duration", "size", "bitRate", "samplingRate", "bitDepth", "playCount", "userRating"], &not);
    unknown::<Album>(&["songCount", "duration", "year"], &not);
    unknown::<Artist>(&["albumCount"], &not);
    unknown::<Playlist>(&["songCount", "duration"], &not);
    unknown::<Genre>(&["albumCount", "songCount"], &not);
    unknown::<ScanStatus>(&["count"], &not);
    // One more than fits.
    unknown::<Song>(&["track", "discNumber", "year", "duration", "bitRate", "samplingRate", "bitDepth", "playCount"], &["4294967296"]);
    unknown::<Song>(&["userRating"], &["256"]);
    // A line of lyrics may be before the start, by the file's own offset; a gain is a fraction.
    unknown::<LyricLine>(&["start"], &["99999999999999999999999", "2.5", r#""soon""#, "null"]);
    unknown::<ReplayGain>(&["trackGain", "albumGain", "trackPeak", "albumPeak"], &["1e300", r#""loud""#, r#""nan""#, "null"]);
}

#[test]
fn a_number_that_fits_is_read_as_it_is() {
    let song: Song = read(r#"{"track":0,"discNumber":4294967295,"year":20241224,"duration":86400,"size":18446744073709551615,"userRating":255}"#);
    assert_eq!((song.track, song.disc_number, song.year, song.duration, song.size, song.user_rating), (0, u32::MAX, 20_241_224, 86_400, u64::MAX, 255));
    assert_eq!(read::<ScanStatus>(r#"{"scanning":true,"count":5000000000}"#), ScanStatus { scanning: true, count: 5_000_000_000 });
    assert_eq!([read::<LyricLine>(r#"{"start":-40}"#).start, read::<LyricLine>(r#"{"start":0}"#).start], [Some(-40), Some(0)]);
    let gain: ReplayGain = read(r#"{"trackGain":-6.5,"albumGain":-7,"trackPeak":1}"#);
    assert_eq!(gain, ReplayGain { track_gain: Some(-6.5), album_gain: Some(-7.0), track_peak: Some(1.0), album_peak: None });
    // Written as text it is the same number.
    let song: Song = read(r#"{"track":"12","replayGain":{"trackGain":"-6.5"}}"#);
    assert_eq!((song.track, song.replay_gain.and_then(|gain| gain.track_gain)), (12, Some(-6.5)));
}

/// The copy of the library, the queue and the downloads are kept in this form: read and written
/// again, not a byte of it changes.
#[test]
fn what_the_app_keeps_is_written_as_it_was() {
    let songs = [
        r#"{"id":"s1","title":"Low Tide","album":"Field Notes","artist":"Brindle Hollow","albumId":"al1","artistId":"ar1","displayArtist":"","artists":[],"track":7,"discNumber":2,"year":1998,"coverArt":"c1","duration":215,"suffix":"flac","size":31457280,"bitRate":1011,"samplingRate":96000,"bitDepth":24,"genre":"Folk","genres":[{"name":"Folk"}],"starred":"2026-12-01T00:00:00Z","created":"2026-11-30T00:00:00Z","playCount":12,"played":"2026-12-02T00:00:00Z","userRating":4,"replayGain":{"trackGain":-6.5,"albumGain":null,"trackPeak":0.5,"albumPeak":null},"radioUrl":"","queued":true}"#,
        r#"{"id":"","title":"","album":"","artist":"","albumId":"","artistId":"","displayArtist":"","artists":[],"track":0,"discNumber":0,"year":0,"coverArt":"","duration":0,"suffix":"","size":0,"bitRate":0,"samplingRate":0,"bitDepth":0,"genre":"","starred":null,"created":"","playCount":0,"played":"","userRating":0,"replayGain":null,"radioUrl":""}"#,
    ];
    for song in songs {
        assert_eq!(serde_json::to_string(&read::<Song>(song)).unwrap(), song);
    }
    let list = format!(r#"{{"id":"pl1","name":"Moving","comment":"","owner":"me","songCount":2,"duration":215,"coverArt":"","changed":"2026-12-24T02:24:24.964Z","entry":[{}]}}"#, songs.join(","));
    assert_eq!(serde_json::to_string(&read::<Playlist>(&list)).unwrap(), list);
    let lyrics = r#"{"synced":true,"line":[{"start":-40,"value":"la"},{"start":null,"value":""}]}"#;
    assert_eq!(serde_json::to_string(&read::<Lyrics>(lyrics)).unwrap(), lyrics);
}
