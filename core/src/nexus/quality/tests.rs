use super::*;

const LIST: &str = "0123456789abcdef";

fn flac() -> Quality { Quality { format: Some("FLAC".into()), hz: Some(96_000), bits: Some(24), lossless: Some(true) } }

fn answer() -> Answer {
    Answer { list: LIST.into(), upto: 7, more: true, kinds: vec![flac(), Quality::default()], songs: vec![Song("song:recording:a".into(), 900, 0), Song("song:recording:a".into(), 901, 1)] }
}

#[test]
fn a_request_and_an_answer_are_read_as_they_were_written() {
    let head = || RequestHead { speaks: super::super::proto::SPEAKS, restore: 2 };
    for (list, after) in [(None, 0), (Some(LIST.to_string()), 9_000)] {
        let bytes = wire::encode(&Request { head: head(), list: list.clone(), after }).unwrap();
        let read = wire::read::<Request>(bytes.bytes()).unwrap();
        assert_eq!((read.list, read.after), (list, after));
    }
    assert!(wire::encode(&Request { head: head(), list: Some("a list".into()), after: 0 }).is_err());
    let bytes = wire::encode(&answer()).unwrap();
    assert_eq!(wire::read::<Answer>(bytes.bytes()).unwrap(), answer());
    let text = String::from_utf8(bytes.bytes().to_vec()).unwrap();
    assert!(text.contains(r#""kinds":[{"format":"FLAC","hz":96000,"bits":24,"lossless":true},{}]"#), "{text}");
    assert!(text.contains(r#"["song:recording:a",900,0]"#), "{text}");
}

#[test]
fn an_answer_that_contradicts_itself_is_refused() {
    let wrong: [fn(&mut Answer); 9] = [
        |it| it.songs[0].2 = 2,
        |it| it.songs[1].1 = 900,
        |it| it.songs[0].0 = "album-song:4:recording:a".into(),
        |it| it.songs[0].1 = 0,
        |it| it.songs.clear(),
        |it| it.list = "another".into(),
        // A lossy file has no bit depth, and one whose kind isn't known claims none.
        |it| it.kinds[0].lossless = Some(false),
        |it| it.kinds[0].format = None,
        |it| it.kinds[0].hz = Some(0),
    ];
    for (at, wrong) in wrong.into_iter().enumerate() {
        let mut it = answer();
        wrong(&mut it);
        assert!(wire::encode(&it).is_err(), "{at}");
    }
    let mut last = answer();
    (last.more, last.songs, last.kinds) = (false, Vec::new(), Vec::new());
    assert!(wire::encode(&last).is_ok(), "nothing new");
}
