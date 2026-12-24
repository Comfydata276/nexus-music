use super::*;

#[test]
fn two_folded_words_minimum_including_unspaced_scripts() {
    for query in ["Ember", "café!!!", "won’t", "a b", ""] {
        assert!(query_words(query).is_none());
    }
    assert_eq!(query_words("  Won’t — CAFÉ ").unwrap(), ["wont", "cafe"]);
    assert_eq!(query_words("Cafe\u{301} hinge").unwrap(), ["cafe", "hinge"]);
    assert_eq!(query_words("白い雲").unwrap(), ["白", "い", "雲"]);
    assert_eq!(query_words("Кедровый ветер").unwrap(), ["кедровый", "ветер"]);
    assert!(query_words(&format!("{} b", "x".repeat(199))).is_none());
}

#[test]
fn the_reader_and_writer_enforce_the_same_bounds() {
    let request = Request {
        head: RequestHead { speaks: super::super::proto::SPEAKS, restore: 2 },
        words: "copper kites".into(),
    };
    let bytes = wire::encode(&request).unwrap();
    assert_eq!(wire::read::<Request>(bytes.bytes()).unwrap().words, request.words);
    assert!(wire::read::<Request>(br#"{"head":{"speaks":[2,2],"restore":1},"words":"a b c","words":"other words"}"#).is_err());
    assert!(wire::read::<Request>(&[b' '; REQUEST_BYTES + 1]).is_err());

    let mut answer = Answer { hits: vec![Hit { id: "one".into(), line: Some("Copper kites".into()) }] };
    let bytes = wire::encode(&answer).unwrap();
    assert_eq!(wire::read::<Answer>(bytes.bytes()).unwrap().hits[0].id, "one");
    answer.hits.push(Hit { id: "one".into(), line: None });
    assert!(wire::encode(&answer).is_err());
    answer.hits = (0..=MAX_HITS).map(|i| Hit { id: i.to_string(), line: None }).collect();
    assert!(wire::encode(&answer).is_err());
    for body in [r#"{"hits":[{"id":"x","line":"one\ntwo"}]}"#, r#"{"hits":[{"id":""}]}"#] {
        assert!(wire::read::<Answer>(body.as_bytes()).is_err());
    }
}

#[test]
fn long_lines_use_the_first_twelve_folded_words() {
    let prefix = words("a1 a2 a3 a4 a5 a6 a7 a8 a9 a10 a11 a12");
    for count in [12, 13, 40] {
        let line = (1..=count).map(|i| format!("a{i}")).collect::<Vec<_>>().join(" ");
        assert_eq!(query_words(&line).unwrap(), prefix);
    }
    assert_eq!(query_words(&"ha ".repeat(13)).unwrap(), ["ha"; 12]);
    assert_eq!(query_words("一二三四五六七八九十天地人").unwrap(), words("一二三四五六七八九十天地"));
}

#[test]
fn a_full_answer_of_the_longest_ids_fits() {
    use crate::ids::samples;
    let line = Some("\u{6625}".repeat(LINE_CHARS));
    let hits = (0..MAX_HITS).map(|n| Hit { id: samples::longest(n), line: line.clone() }).collect();
    let bytes = wire::encode(&Answer { hits }).unwrap();
    assert_eq!(wire::read::<Answer>(bytes.bytes()).unwrap().hits.len(), MAX_HITS);
    let hits = samples::ALL.iter().map(|id| Hit { id: id.to_string(), line: None }).collect();
    let bytes = wire::encode(&Answer { hits }).unwrap();
    let ids: Vec<String> = wire::read::<Answer>(bytes.bytes()).unwrap().hits.into_iter().map(|hit| hit.id).collect();
    assert_eq!(ids, samples::ALL);
}
