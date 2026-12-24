use super::*;
use crate::nexus::proto::SPEAKS;

const LIST: &str = "0123456789abcdef";
const OTHER: &str = "fedcba9876543210";
const ISOBAR: &str = "song:recording:bc26c623-4555-44ca-ac53-ea8d9851c0d9";
const TRAM: &str = "song:recording:30ca25a5-0000-4000-a000-000000000001";

fn head() -> RequestHead {
    RequestHead { speaks: SPEAKS, restore: 3 }
}

fn flac(hz: u32, bits: u8) -> Quality {
    Quality { format: Some("FLAC".into()), hz: Some(hz), bits: Some(bits), lossless: Some(true) }
}

fn answer(list: &str, upto: u64, more: bool, songs: &[(&str, u64, Quality)]) -> Answer {
    Answer {
        list: list.into(), upto, more, kinds: songs.iter().map(|(.., kind)| kind.clone()).collect(),
        songs: songs.iter().enumerate().map(|(at, (id, size, _))| Song((*id).into(), *size, at as u32)).collect(),
    }
}

/// Asked and answered.
fn told(looks: &mut Looks, book: &mut Book, answer: Answer, now_ms: u64) -> bool {
    let (number, _) = looks.begin(book, head(), true, now_ms).expect("due");
    looks.ended(book, number, Some(answer), now_ms)
}

#[test]
fn a_fact_is_of_one_file_of_a_recording() {
    let (mut looks, mut book) = (Looks::default(), Book::default());
    assert!(told(&mut looks, &mut book, answer(LIST, 2, false, &[(ISOBAR, 100, flac(96_000, 24)), (ISOBAR, 70, flac(44_100, 16))]), 0));
    assert_eq!(book.of(ISOBAR, 100), Some(&flac(96_000, 24)));
    assert_eq!(book.of(ISOBAR, 70), Some(&flac(44_100, 16)), "the same recording on another album");
    assert_eq!((book.of(ISOBAR, 71), book.of(ISOBAR, 0), book.of(TRAM, 100)), (None, None, None), "a file that was replaced, or a song not heard of");
    // As the songs of an album are listed.
    let on_album = ISOBAR.replacen("song:", "album-song:12:", 1);
    assert_eq!(book.of(&on_album, 100), Some(&flac(96_000, 24)));
}

#[test]
fn what_is_new_is_put_to_what_was_known() {
    let (mut looks, mut book) = (Looks::default(), Book::default());
    told(&mut looks, &mut book, answer(LIST, 2, true, &[(ISOBAR, 100, flac(96_000, 24)), (TRAM, 50, flac(44_100, 16))]), 0);
    assert_eq!(looks.next_ms(), Some(0), "there is more");
    let (number, asked) = looks.begin(&book, head(), true, 0).unwrap();
    assert_eq!((asked.list.as_deref(), asked.after), (Some(LIST), 2));
    let next = answer(LIST, 4, false, &[(ISOBAR, 100, flac(44_100, 16)), (TRAM, 50, Quality::default())]);
    assert!(looks.ended(&mut book, number, Some(next), 0));
    assert_eq!((book.of(ISOBAR, 100), book.of(TRAM, 50)), (Some(&flac(44_100, 16)), None), "the later one holds, and one is known no more");
    assert_eq!(looks.next_ms(), None);
    // Nothing new, as nearly always.
    looks.library_read(9);
    assert!(!told(&mut looks, &mut book, answer(LIST, 4, false, &[]), 9));
    // The server has another list (another library, or made anew): nothing of the old one stays.
    looks.library_read(10);
    assert!(told(&mut looks, &mut book, answer(OTHER, 1, false, &[(TRAM, 50, flac(48_000, 24))]), 10));
    assert_eq!((book.of(ISOBAR, 100), book.of(TRAM, 50)), (None, Some(&flac(48_000, 24))));
}

#[test]
fn it_is_read_back_as_it_was_saved_or_not_at_all() {
    let (mut looks, mut book) = (Looks::default(), Book::default());
    told(&mut looks, &mut book, answer(LIST, 7, false, &[(ISOBAR, 100, flac(96_000, 24)), (ISOBAR, 70, flac(44_100, 16)), (TRAM, 50, flac(44_100, 16))]), 0);
    assert_eq!(book.kinds.len(), 2, "each kind once");
    let file = book.write();
    assert_eq!(Book::read(&file).as_ref(), Some(&book));
    assert_eq!(Book::read(&Book::default().write()), Some(Book::default()));
    let text = String::from_utf8(file).unwrap();
    let another = text.replace("\"form\":1", "\"form\":2");
    let no_such_kind = text.replace(",50,", ",50,9");
    assert!(another != text && no_such_kind != text);
    for broken in [&text[..text.len() - 9], "", &another, &no_such_kind] {
        assert_eq!(Book::read(broken.as_bytes()), None);
    }
}

#[test]
fn it_asks_at_the_start_after_the_library_and_for_a_new_song() {
    let (mut looks, mut book) = (Looks::default(), Book::default());
    assert!(looks.begin(&book, head(), false, 0).is_none(), "offline, or a server without the list");
    assert_eq!(looks.next_ms(), Some(0));
    told(&mut looks, &mut book, answer(LIST, 1, false, &[(ISOBAR, 100, flac(96_000, 24))]), 0);
    assert!(looks.begin(&book, head(), true, u64::MAX).is_none(), "nothing is wanted");
    looks.shown(&book, ISOBAR, 100, 1_000);
    looks.shown(&book, TRAM, 0, 1_000);
    assert_eq!(looks.next_ms(), None, "it is known, or no file that could be");
    looks.shown(&book, TRAM, 50, 1_000);
    looks.shown(&book, TRAM, 50, 200_000);
    assert_eq!(looks.next_ms(), Some(1_000 + NEW_SONG_MS));
    assert!(looks.begin(&book, head(), true, NEW_SONG_MS).is_none());
    assert!(!told(&mut looks, &mut book, answer(LIST, 1, false, &[]), 1_000 + NEW_SONG_MS));
    looks.shown(&book, TRAM, 50, 900_000);
    assert_eq!(looks.next_ms(), None, "once for a song");
    looks.library_read(900_000);
    assert_eq!(looks.next_ms(), Some(900_000));
}

#[test]
fn one_ask_at_a_time_and_seldom_where_there_is_no_answer() {
    let (mut looks, mut book) = (Looks::default(), Book::default());
    let (first, _) = looks.begin(&book, head(), true, 0).unwrap();
    looks.library_read(1);
    assert!(looks.begin(&book, head(), true, LOST_MS - 1).is_none(), "one is out");
    let (second, _) = looks.begin(&book, head(), true, LOST_MS).expect("the first is lost");
    assert!(!looks.ended(&mut book, first, Some(answer(LIST, 1, false, &[(TRAM, 50, flac(44_100, 16))])), LOST_MS), "too late");
    assert_eq!(book, Book::default());
    let mut now = LOST_MS;
    assert!(!looks.ended(&mut book, second, None, now));
    for wait in [1, 2, 4, 8, 16, 32, 60, 60] {
        looks.library_read(now);
        assert_eq!(looks.next_ms(), Some(now + wait * 60_000), "{wait}");
        now += wait * 60_000;
        let (number, _) = looks.begin(&book, head(), true, now).unwrap();
        assert!(!looks.ended(&mut book, number, None, now));
    }
    now += 60 * 60_000;
    assert!(told(&mut looks, &mut book, answer(LIST, 1, true, &[(TRAM, 50, flac(44_100, 16))]), now));
    // "More", and no further: not for ever.
    let (number, _) = looks.begin(&book, head(), true, now).unwrap();
    looks.ended(&mut book, number, Some(answer(LIST, 1, true, &[(TRAM, 50, flac(44_100, 16))])), now);
    assert_eq!(looks.next_ms(), None);
}
