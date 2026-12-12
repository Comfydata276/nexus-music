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
    assert!(query_words(&"ha ".repeat(13)).is_none());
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
    assert!(wire::read::<Request>(br#"{"head":{"speaks":[1,1],"restore":1},"words":"a b c","words":"other words"}"#).is_err());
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
