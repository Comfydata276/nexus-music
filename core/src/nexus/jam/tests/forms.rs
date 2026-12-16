//! The strict forms, the secrets that do not show, and what typed text becomes.

use super::*;
use crate::nexus::jam::ids::{Invitation, Target};
use crate::nexus::line::{ClientFrame, Envelope, ServerFrame};

fn envelope(inside: &str) -> Vec<u8> {
    format!(r#"{{"v":1,{inside}}}"#).into_bytes()
}

#[test]
fn the_words_of_the_document_are_the_words_on_the_wire() {
    let start = FromHost::Start(app::Start { ask: 2, draft: crate::nexus::jam::ids::DraftId::from_bytes([10; 16]), view: HostView { state: Playing::Playing, now: playing(3), ..waiting_view() }, record: Some(1) });
    let text = String::from_utf8(start.encode().unwrap().bytes().to_vec()).unwrap();
    assert_eq!(text, concat!(
        r#"{"v":1,"start":{"ask":2,"draft":"0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a","view":{"revision":1,"clock":1000,"library":1,"search":true,"state":"playing","#,
        r#""now":{"song":"03030303030303030303030303030303","title":"A song","artist":"A band","duration_ms":200000,"position_ms":1000,"age_ms":5,"sounding":true,"by":null},"picks":[],"queue":[],"more":0,"shuffle":false,"repeat":"off","steer":true},"record":1}}"#,
    ));
    assert_eq!(FromHost::read(text.as_bytes()), Ok(start.clone()));
    // Through the line and back, the line reading none of it.
    let frame = ClientFrame::Jam(Envelope::new(&start.encode().unwrap()).unwrap()).encode().unwrap();
    assert!(frame.bytes().starts_with(br#"{"jam":{"v":1,"start":{"#));
    let Ok(ClientFrame::Jam(carried)) = ClientFrame::read(frame.bytes()) else { panic!("a Jam frame") };
    assert_eq!(FromHost::read(carried.bytes()), Ok(start));

    let end = FromHost::End(app::EndRun { ask: 3, run: RunId::from_bytes([1; 16]), record: None, last: Some(7) });
    assert_eq!(std::str::from_utf8(end.encode().unwrap().bytes()).unwrap(),
        r#"{"v":1,"end":{"ask":3,"run":"01010101010101010101010101010101","record":null,"last":7}}"#);
    assert!(FromHost::read(&envelope(r#""end":{"ask":3,"run":"01010101010101010101010101010101","record":null}"#)).is_err());

    let add = FromGuest::Add(guest::Add { n: 1, run: RunId::from_bytes([1; 16]), generation: 1, handle: handle(2), next: false });
    assert_eq!(std::str::from_utf8(add.encode().unwrap().bytes()).unwrap(),
        r#"{"add":{"n":1,"run":"01010101010101010101010101010101","generation":1,"handle":"02020202020202020202020202020202","next":false}}"#);
    // J6: a page that does not say `next` means no; one that says it is read as it says.
    let release_1 = r#"{"add":{"n":1,"run":"01010101010101010101010101010101","generation":1,"handle":"02020202020202020202020202020202"}}"#;
    assert_eq!(FromGuest::read(release_1.as_bytes()), Ok(add));
    let next = r#"{"add":{"n":1,"run":"01010101010101010101010101010101","generation":1,"handle":"02020202020202020202020202020202","next":true}}"#;
    assert!(matches!(FromGuest::read(next.as_bytes()), Ok(FromGuest::Add(guest::Add { next: true, .. }))));
    for bad in [r#""next":1"#, r#""next":null"#, r#""later":true"#] {
        let said = format!(r#"{{"add":{{"n":1,"run":"01010101010101010101010101010101","generation":1,"handle":"02020202020202020202020202020202",{bad}}}}}"#);
        assert!(FromGuest::read(said.as_bytes()).is_err(), "{bad}");
    }
    for word in ["leave", "beat"] {
        assert!(FromGuest::read(format!(r#"{{"{word}":{{}}}}"#).as_bytes()).is_ok(), "{word}");
    }
}

#[test]
fn every_form_is_exact() {
    for bad in [
        r#""read":{}"#, r#""read":{"ask":1,"more":1}"#, r#""read":{"ask":1,"ask":1}"#, r#""read":{"ask":"1"}"#, r#""read":{"ask":-1}"#,
        r#""read":{"ask":9007199254740992}"#, r#""read":{"ask":1},"end":{"ask":1}"#, r#""other":{"ask":1}"#, r#""read":[1]"#, r#""read":null"#,
    ] {
        assert!(FromHost::read(&envelope(bad)).is_err(), "{bad}");
    }
    assert!(FromHost::read(&envelope(r#""read":{"ask":1}"#)).is_ok());
    for bad in [r#"{"read":{"ask":1}}"#, r#"{"v":2,"read":{"ask":1}}"#, r#"{"v":1}"#, r#"{"v":1,"v":1,"read":{"ask":1}}"#, "", "[]", "{", r#"{"v":1,"read":{"ask":1}} x"#] {
        assert!(FromHost::read(bad.as_bytes()).is_err(), "{bad}");
    }
    for bad in [
        r#"{"join":{"name":"Sam"}}"#, r#"{"join":{"name":"Sam","terms":1,"account":1}}"#, r#"{"skip":{}}"#, r#"{"leave":{"x":1}}"#, r#"{"leave":{},"beat":{}}"#,
        r#"{"read":{"n":[[[1]]]}}"#, r#"{"add":{"n":1,"run":"01","generation":1,"handle":"02"}}"#,
        r#"{"add":{"n":1,"run":"0101010101010101010101010101010A","generation":1,"handle":"02020202020202020202020202020202"}}"#, "\u{0}", r#""join""#,
    ] {
        assert!(FromGuest::read(bad.as_bytes()).is_err(), "{bad}");
    }
    let long = format!(r#"{{"join":{{"name":"{}","terms":1}}}}"#, "a".repeat(FROM_GUEST_MAX));
    assert!(FromGuest::read(long.as_bytes()).is_err());
    assert!(FromGuest::read(&[0xff, 0xfe]).is_err());
}

/// J6: a guest's steer, every one of the eleven as the words say it, and the same change as the
/// server hands it on to the host.
#[test]
fn every_steer_is_read_as_its_words_say() {
    let one = "01010101010101010101010101010101";
    let two = "02020202020202020202020202020202";
    let steer = |act: &str| format!(r#"{{"steer":{{"n":3,"run":"{one}","generation":1,"revision":7,"do":{{{act}}}}}}}"#);
    use crate::nexus::jam::app::{MoveTo, OnEntry, OnSong, RepeatTo, SeekTo, Switch};
    use crate::nexus::jam::form::Nothing;
    use crate::nexus::jam::guest::Act;
    let (on, none) = (|| OnSong { song: Some(song(1)) }, || OnSong { song: None });
    let every = [
        (format!(r#""play":{{"song":"{one}"}}"#), Act::Play(on())),
        (r#""play":{"song":null}"#.to_owned(), Act::Play(none())),
        (format!(r#""pause":{{"song":"{one}"}}"#), Act::Pause(on())),
        (r#""pause":{"song":null}"#.to_owned(), Act::Pause(none())),
        (format!(r#""skip":{{"song":"{one}"}}"#), Act::Skip(on())),
        (r#""skip":{"song":null}"#.to_owned(), Act::Skip(none())),
        (format!(r#""back":{{"song":"{one}"}}"#), Act::Back(on())),
        (format!(r#""seek":{{"song":"{one}","to_ms":93000}}"#), Act::Seek(SeekTo { song: song(1), to_ms: 93_000 })),
        (format!(r#""jump":{{"entry":"{two}"}}"#), Act::Jump(OnEntry { entry: song(2) })),
        (format!(r#""remove":{{"entry":"{two}"}}"#), Act::Remove(OnEntry { entry: song(2) })),
        (format!(r#""move":{{"entry":"{two}","after":"{one}"}}"#), Act::Move(MoveTo { entry: song(2), after: Some(song(1)) })),
        (format!(r#""move":{{"entry":"{two}","after":null}}"#), Act::Move(MoveTo { entry: song(2), after: None })),
        (r#""clear":{}"#.to_owned(), Act::Clear(Nothing {})),
        (r#""shuffle":{"on":true}"#.to_owned(), Act::Shuffle(Switch { on: true })),
        (r#""repeat":{"mode":"one"}"#.to_owned(), Act::Repeat(RepeatTo { mode: app::Repeat::One })),
    ];
    let mut kinds = std::collections::BTreeSet::new();
    for (text, act) in every {
        let said = FromGuest::Steer(guest::Steer { n: 3, run: RunId::from_bytes([1; 16]), generation: 1, revision: 7, r#do: act.clone() });
        assert_eq!(std::str::from_utf8(said.encode().unwrap().bytes()).unwrap(), steer(&text), "{text}");
        assert_eq!(FromGuest::read(steer(&text).as_bytes()), Ok(said), "{text}");
        kinds.insert(text.split('"').nth(1).unwrap().to_owned());
        // The same change, as the server says it to the host.
        let crate::nexus::jam::room::Asked::Steer(change, 7) = crate::nexus::jam::room::Asked::of(act, 7) else { panic!("a steer") };
        let apply = ToHost::Apply(Apply {
            run: RunId::from_bytes([1; 16]), op: 1, grant: 1, generation: 1, participant: 2, name: Label::typed("Sam").unwrap(), mode: Mode::Playing,
            change, revision: 7, clock: 1_000, since_ms: 0, within_ms: 6_000,
        });
        let body = apply.encode().unwrap();
        assert!(std::str::from_utf8(body.bytes()).unwrap().contains(&format!(r#""change":{{{text}}}"#)), "{text}");
        assert_eq!(ToHost::read(body.bytes()), Ok(apply), "{text}");
    }
    assert_eq!(kinds.len(), 11, "all eleven: {kinds:?}");
    // Four deep is the most a guest's message may be, and a seek is that deep; five is not read.
    assert_eq!(wire_depth(&steer(&format!(r#""seek":{{"song":"{one}","to_ms":0}}"#))), 4);
    let five = steer(&format!(r#""seek":{{"song":"{one}","to_ms":0,"x":{{}}}}"#));
    assert_eq!(wire_depth(&five), 5);
    assert!(FromGuest::read(five.as_bytes()).is_err());
    // (No form a guest may send is five deep, so the gate is asked itself: it lets four through
    // and stops five before a member is read.)
    let gate = |text: &str| crate::nexus::wire::read_raw_at_depth(text.as_bytes(), FROM_GUEST_MAX, FROM_GUEST_DEPTH).is_ok();
    assert!(gate(&steer(&format!(r#""seek":{{"song":"{one}","to_ms":0}}"#))));
    assert!(!gate(&five));
    let five = format!(r#"{{"steer":{{"n":3,"run":"{one}","generation":1,"revision":7,"do":{{"clear":{{"x":[]}}}}}}}}"#);
    assert!(FromGuest::read(five.as_bytes()).is_err());
    for bad in [
        // A move after itself is no move.
        format!(r#""move":{{"entry":"{two}","after":"{two}"}}"#),
        format!(r#""move":{{"entry":"{two}"}}"#),
        format!(r#""seek":{{"song":"{one}","to_ms":-1}}"#),
        format!(r#""seek":{{"song":"{one}","to_ms":1.5}}"#),
        format!(r#""seek":{{"song":"{one}","to_ms":"1"}}"#),
        format!(r#""seek":{{"song":"{one}","to_ms":{}}}"#, WHOLE_MAX + 1),
        format!(r#""seek":{{"song":null,"to_ms":0}}"#),
        format!(r#""jump":{{"entry":null}}"#),
        r#""clear":{"revision":7}"#.to_owned(),
        r#""clear":null"#.to_owned(),
        r#""shuffle":{"on":1}"#.to_owned(),
        r#""repeat":{"mode":"two"}"#.to_owned(),
        r#""play":{}"#.to_owned(),
        r#""add":{}"#.to_owned(),
        format!(r#""skip":{{"song":"{one}"}},"back":{{"song":"{one}"}}"#),
    ] {
        assert!(FromGuest::read(steer(&bad).as_bytes()).is_err(), "{bad}");
    }
    assert!(FromGuest::read(steer(&format!(r#""seek":{{"song":"{one}","to_ms":{WHOLE_MAX}}}"#)).as_bytes()).is_ok());
    let unwhole = format!(r#"{{"steer":{{"n":3,"run":"{one}","generation":1,"revision":{},"do":{{"clear":{{}}}}}}}}"#, WHOLE_MAX + 1);
    assert!(FromGuest::read(unwhole.as_bytes()).is_err());
    let without = format!(r#"{{"steer":{{"n":3,"run":"{one}","generation":1,"do":{{"clear":{{}}}}}}}}"#);
    assert!(FromGuest::read(without.as_bytes()).is_err(), "a steer names the state it was pressed on");
}

/// How deep the objects and lists of a text go.
fn wire_depth(text: &str) -> usize {
    let (mut inside, mut most, mut quoted, mut escaped) = (0usize, 0usize, false, false);
    for c in text.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '{' | '[' if !quoted => {
                inside += 1;
                most = most.max(inside);
            }
            '}' | ']' if !quoted => inside -= 1,
            _ => {}
        }
    }
    most
}

#[test]
fn a_host_state_that_contradicts_itself_is_refused() {
    let good = HostView { state: Playing::Playing, now: playing(1), ..waiting_view() };
    let pick = |number| Pick { pick: song(number), by: 1, title: shown("x"), artist: shown("y") };
    let publish = |view: &HostView| FromHost::Publish(app::Publish { run: RunId::from_bytes([1; 16]), grant: 1, view: view.clone() }).encode();
    assert!(publish(&good).is_ok());
    for (what, bad) in [
        ("a song while waiting", HostView { state: Playing::Waiting, ..good.clone() }),
        ("a song while changing", HostView { state: Playing::Changing, ..good.clone() }),
        ("a station's song", HostView { state: Playing::Radio, ..good.clone() }),
        ("playing nothing", HostView { now: None, ..good.clone() }),
        ("revision nothing", HostView { revision: 0, ..good.clone() }),
        ("one pick twice", HostView { picks: Upto::new(vec![pick(2), pick(2)]).unwrap(), ..good.clone() }),
        ("a pick that is playing", HostView { picks: Upto::new(vec![pick(1)]).unwrap(), ..good.clone() }),
        ("a number too large", HostView { clock: WHOLE_MAX + 1, ..good.clone() }),
    ] {
        assert!(publish(&bad).is_err(), "{what}");
    }
    assert!(Upto::<Pick, PICKS>::new((0..41).map(pick).collect()).is_none());
}

#[test]
fn a_full_list_always_fits_and_only_what_is_shown_is_cut() {
    // Nothing costs more on the wire than quotation marks: two bytes each.
    let long = "\"".repeat(SHOWN_CHARS);
    let picks = (0..PICKS as u8).map(|number| Pick { pick: song(number), by: 1, title: shown(&long), artist: shown(&long) }).collect();
    let view = HostView { state: Playing::Waiting, picks: Upto::new(picks).unwrap(), ..waiting_view() };
    assert!(serde_json::to_vec(&view).unwrap().len() < HOST_VIEW_MAX, "ASCII titles fit as they are");
    let wide: Vec<Pick> = (0..PICKS as u8).map(|number| Pick { pick: song(number), by: 1, title: shown(&"歌".repeat(200)), artist: shown(&"\"é".repeat(200)) }).collect();
    let view = HostView { picks: Upto::new(wide).unwrap(), ..waiting_view() }.fitted();
    assert!(serde_json::to_vec(&view).unwrap().len() <= HOST_VIEW_MAX);
    assert_eq!(view.picks.iter().map(|pick| pick.pick).collect::<Vec<_>>(), (0..PICKS as u8).map(song).collect::<Vec<_>>());

    // And with every name as costly, what the guests are sent fits too.
    let mut rig = Rig::new();
    let quotes = "\"".repeat(NAME_CHARS);
    let mut guests: Vec<Guest> = (0..8).map(|_| rig.join(&quotes)).collect();
    rig.publish(|view| view.picks = Upto::new((0..PICKS as u8).map(|number| Pick { pick: song(number), by: u64::from(number % 8) + 1, title: shown(&long), artist: shown(&"\"é".repeat(120)) }).collect()).unwrap());
    let views = rig.views(guests.pop().unwrap().conn);
    let view = ToGuest::View(views.last().unwrap().clone());
    assert!(view.encode().unwrap().bytes().len() <= GUEST_VIEW_MAX);
}

/// J6: the whole first stretch of the queue, every entry a guest's, and forty requests waiting
/// past it, all at the longest titles and names there can be, in a Jam of twenty: what each
/// guest is sent still fits, and holds every entry, its own included.
#[test]
fn a_full_stretch_and_every_request_past_it_fit_for_the_guests() {
    let long = "\"".repeat(SHOWN_CHARS);
    let wide = "\"é".repeat(120);
    let mut rig = Rig::new();
    let quotes = "\"".repeat(NAME_CHARS);
    let guests: Vec<Guest> = (0..PLACES).map(|_| rig.join(&quotes)).collect();
    let handle = |number: usize| SongId::from_bytes([[1, 2][number / 200], (number % 200) as u8, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7]);
    let by = |number: usize| Some(guests[number % PLACES].welcome.participant);
    rig.publish(|view| {
        view.queue = Upto::new((0..QUEUE_SHOWN).map(|number| app::Entry { entry: handle(number), title: shown(&long), artist: shown(&wide), by: by(number) }).collect()).unwrap();
        view.more = 500;
        view.picks = Upto::new((0..PICKS).map(|number| Pick { pick: handle(200 + number), by: by(number).unwrap(), title: shown(&long), artist: shown(&wide) }).collect()).unwrap();
        // As the PC sends it: within the host's own size.
        *view = view.clone().fitted();
    });
    // (Read for each guest from what was sent to all of them: `views` reads once.)
    let seen = std::mem::take(&mut rig.seen);
    for guest in &guests {
        let view = told(&seen, guest.conn).into_iter().filter_map(|told| match told { ToGuest::View(view) => Some(view), _ => None }).next_back().expect("a view");
        assert_eq!((view.queue.iter().count(), view.later.iter().count()), (QUEUE_SHOWN, PICKS));
        assert!(view.later.iter().all(|entry| entry.by.is_some() && entry.name.is_some()));
        let told = ToGuest::View(view).encode().unwrap();
        assert!(told.bytes().len() <= GUEST_VIEW_MAX, "{} bytes", told.bytes().len());
        assert!(ToGuest::read(told.bytes()).is_ok());
    }
}

/// `queue` and `later` are always in a guest's view, as `[]` when nothing waits: never left out.
#[test]
fn an_empty_queue_is_still_sent_as_an_empty_list() {
    let mut rig = Rig::new();
    let guest = rig.join("Ottoline");
    rig.publish(|view| {
        view.queue = Upto::new(Vec::new()).unwrap();
        view.more = 0;
        view.picks = Upto::new(Vec::new()).unwrap();
    });
    let view = rig.views(guest.conn).pop().expect("a view");
    let told = ToGuest::View(view).encode().unwrap();
    let text = std::str::from_utf8(told.bytes()).unwrap();
    for field in ["\"queue\":[]", "\"more\":0", "\"later\":[]"] {
        assert!(text.contains(field), "{field} in {text}");
    }
}

#[test]
fn a_link_has_one_spelling_and_shows_itself_nowhere() {
    let id = "0123456789abcdef".repeat(3);
    let link = Link::parse(&format!("  {ORIGIN}/jam/{id}\n")).unwrap();
    assert_eq!((link.origin(), link.text().as_str()), (ORIGIN, format!("{ORIGIN}/jam/{id}").as_str()));
    for bad in [
        format!("http://jams.example.org/jam/{id}"), format!("jams.example.org/jam/{id}"), format!("{ORIGIN}/jam/{id}/"), format!("{ORIGIN}/jam/{id}?x"),
        format!("{ORIGIN}/jam/{id}#x"), format!("{ORIGIN}/jam/{}", id.to_uppercase()), format!("{ORIGIN}/jam/{}", &id[1..]), format!("{ORIGIN}/x/jam/{id}"),
        format!("https://someone@jams.example.org/jam/{id}"), format!("{ORIGIN}:443/jam/{id}"), format!("https://JAMS.example.org/jam/{id}"), format!("look {ORIGIN}/jam/{id}"), id.clone(),
    ] {
        assert!(Link::parse(&bad).is_none(), "{bad}");
    }
    let page = Target::read(&format!("/jam/{id}"));
    assert!(matches!(page, Some(Target::Page(_))) && matches!(Target::read(&format!("/jam/{id}/live")), Some(Target::Live(_))));
    for bad in [
        format!("/jam/{id}/"), format!("/jam/{id}/live/"), format!("/jam/{id}?"), format!("/jam/{id}/live?x=1"), format!("/jam//{id}"), format!("/jam/{id}//live"),
        format!("//jam/{id}"), format!("/jam/./{id}"), format!("/jam/../jam/{id}"), format!("/Jam/{id}"), format!("/jam/{}", id.to_uppercase()), format!("/jam/{id}0"),
        format!("/jam/{}", &id[1..]), format!("/jam/%30{}", &id[1..]), format!("/jam/{id}#x"), format!("/jam/{id}/live#"), format!("/jam/{id}/LIVE"), format!("{ORIGIN}/jam/{id}"),
        "/jam/".into(), "/jam".into(), "/jam/live".into(), format!("/jam/{}/live", &id[..47]), format!("/jam/{}é", &id[..46]),
    ] {
        assert!(Target::read(&bad).is_none(), "{bad}");
    }

    let mut rig = Rig::new();
    let guest = rig.join("Marker Name");
    let invitation: Invitation = rig.link.invitation();
    rig.search(&mut Guest { conn: guest.conn, welcome: guest.welcome.clone(), n: 0, search: 0 }, "marker search");
    rig.publish(|view| (view.state, view.now) = (Playing::Waiting, None));
    let said = format!("{:?} {:?} {:?} {:?} {invitation:?} {:?}", rig.link, rig.seen, guest.welcome, rig.proof, Typed::new("marker typed"));
    for secret in ["arker", &rig.link.invitation().to_hex(), &guest.welcome.proof.to_hex(), "A song"] {
        assert!(!said.contains(secret), "{secret} shows in {said}");
    }
}

#[test]
fn a_digest_is_of_its_own_kind() {
    let invitation = Invitation::from_bytes([7; 24]);
    assert_eq!(invitation.digest(), Invitation::from_bytes([7; 24]).digest());
    assert_ne!(invitation.digest(), Invitation::from_bytes([8; 24]).digest());
    assert_ne!(Proof::from_bytes([7; 32]).digest(), Proof::from_bytes([8; 32]).digest());
}

#[test]
fn a_nickname_is_visible_short_and_never_the_host_nor_you() {
    let name = |text: &str| Label::typed(text).map(|label| label.as_str().to_owned());
    for (typed, seen) in [
        ("Sam", "Sam"), ("  Sam \t  B  ", "Sam B"), ("S\u{0}a\u{7}m\n", "Sam"), ("\u{202E}Sam\u{202C}", "Sam"), ("Sa\u{200B}m\u{FEFF}", "Sam"), ("Sam\u{200D}", "Sam"),
        ("Zoë", "Zoë"), ("👩\u{200D}🎤", "👩\u{200D}🎤"), ("❤\u{FE0F}", "❤\u{FE0F}"), ("e\u{301}\u{301}\u{301}\u{301}", "e\u{301}\u{301}"),
        ("a\u{2028}b", "a b"), ("Hostess", "Hostess"), ("Ghost", "Ghost"), ("Høst", "Høst"), ("Нина", "Нина"),
        ("Young", "Young"), ("Youssef", "Youssef"), ("Yo", "Yo"), ("Yu", "Yu"), ("Somebody", "Somebody"),
    ] {
        assert_eq!(name(typed).as_deref(), Some(seen), "{typed:?}");
    }
    for bad in ["", "   ", "\u{200B}\u{200D}", "\u{3164}", "\u{2800}", "Host", "HOST", " h o s t ", "host.", "★ Host ★", "Ｈｏｓｔ", "Hоst", "ho\u{200D}st",
        // Letters of other alphabets drawn as these are: Cyrillic, Greek, Armenian, Cherokee,
        // Lisu, Coptic; and the styled and ringed forms of our own.
        "\u{41D}ost", "\u{397}ost", "\u{41D}\u{41E}\u{405}\u{422}", "\u{397}\u{39F}S\u{3A4}", "\u{4BA}ost", "\u{570}\u{585}st", "\u{13BB}o\u{13DA}\u{13A2}", "\u{A4E7}\u{A4F3}\u{A4E2}\u{A4D4}", "\u{2C8E}\u{2C9E}s\u{2CA6}",
        "\u{1D407}\u{1D428}\u{1D42C}\u{1D42D}", "\u{210B}\u{1D4DE}\u{1D4E2}\u{1D4E3}", "\u{210D}ost", "\u{210C}ost", "\u{210E}ost", "\u{24BD}\u{24DE}\u{24E2}\u{24E3}", "\u{1F137}\u{1F13E}\u{1F142}\u{1F143}", "\u{1F177}\u{1F17E}\u{1F182}\u{1F183}", "\u{1F157}ost", "\u{24A3}ost",
        "\u{29C}\u{1D0F}\u{A731}\u{1D1B}", "\u{2B0}\u{1D52}\u{2E2}\u{1D57}", "ho\u{17F}t", "H0st", "H\u{332}ost",
        // The page's word for whoever is looking, plain, dressed, and in other alphabets: Cyrillic,
        // Greek (whose small upsilon is drawn as a u, and the capital as a Y), Armenian, Lisu.
        "you", "You", "YOU", " y o u ", "· you", "(you)", "y0u", "\u{FF59}\u{FF4F}\u{FF55}", "\u{443}\u{43E}u", "\u{4AF}ou", "\u{3A5}\u{39F}U", "yo\u{3C5}", "y\u{585}\u{57D}",
        "\u{A4EC}\u{A4F3}\u{A4F4}", "\u{28F}\u{1D0F}\u{1D1C}", "\u{2B8}\u{1D52}\u{1D58}", "\u{24E8}\u{24DE}\u{24E4}", "\u{1D432}\u{1D428}\u{1D42E}"] {
        assert_eq!(name(bad), None, "{bad:?}");
    }
    assert_eq!(name(&"a".repeat(60)).unwrap().len(), NAME_CHARS);
    assert_eq!(name(&"🎸".repeat(60)).unwrap(), "🎸".repeat(24));
    assert!(name(&"e\u{301}".repeat(60)).unwrap().chars().count() <= NAME_CHARS);
}

#[test]
fn two_of_a_name_are_told_apart() {
    // Only typing one is judged: the two sides are released apart, and a name one of them
    // knows better than to allow must not make what the other sends unreadable.
    let read = |name: &str| ToHost::read(&envelope(&format!(r#""people":{{"run":"{}","n":1,"people":[{{"participant":1,"name":"{name}","here":true}}]}}"#, "0".repeat(32))));
    for name in ["Sam", "Host", "Hоst", "ᴴᵒˢᵗ"] {
        assert!(matches!(&read(name), Ok(ToHost::People(people)) if people.people[0].name.as_str() == name), "{name}");
    }
    for name in ["", " Sam", "Sam\u{200b}", "a\u{202e}b", &"a".repeat(25)] {
        assert!(read(name).is_err(), "{name}");
    }
    let label = |text: &str| Label::typed(text).unwrap();
    let taken = [label("Sam"), label("Sam (2)"), label(&"w".repeat(24))];
    for (typed, seen) in [("Ann", "Ann"), ("sam", "sam (3)"), ("S a m", "S a m (3)"), ("Ｓam", "Ｓam (3)"), ("Sаm", "Sаm (3)")] {
        assert_eq!(label(typed).free(taken.iter()).as_str(), seen);
    }
    let long = label(&"w".repeat(24)).free(taken.iter());
    assert_eq!(long.as_str(), format!("{} (2)", "w".repeat(20)));
    // What the server makes of a name is one the host's strict reader takes.
    assert_eq!(Label::typed(long.as_str()), Some(long));
}

#[test]
fn cleaning_twice_is_cleaning_once() {
    // A cheap run of every mixture of the characters the rules are about.
    let parts = ["a", " ", "é", "\u{301}", "\u{200D}", "\u{FE0F}", "🎸", "\u{202E}", "\u{200C}", "ن", "\u{0}", "\"", "Ｈ"];
    let mut state = 7u64;
    for length in 0..30_000 {
        let text: String = (0..length % 50).map(|_| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            parts[(state >> 33) as usize % parts.len()]
        }).collect();
        let once = Shown::new(&text);
        assert_eq!(Shown::new(once.as_str()), once, "{text:?}");
        if let Some(label) = Label::typed(&text) {
            let free = label.clone().free([label.clone()].iter());
            assert!(!free.alike(&label), "{text:?}");
            assert_eq!(Label::typed(free.as_str()).as_ref(), Some(&free), "{text:?}");
        }
    }
}

#[test]
fn a_search_is_a_few_visible_characters_or_refused() {
    let query = |text: &str| Query::typed(text).map(|query| query.as_str().to_owned());
    assert_eq!(query("  river   song ").as_deref(), Some("river song"));
    for bad in ["", "  ", "\u{200B}", &"a".repeat(65), &"🎸".repeat(49)] {
        assert_eq!(query(bad), None, "{bad:?}");
    }
    assert!(query(&"a".repeat(64)).is_some() && query(&"🎸".repeat(48)).is_some());
    assert!(Query::typed("X").unwrap().whole_title_only() && !Query::typed("XO").unwrap().whole_title_only());
}

#[test]
fn a_picture_is_exactly_its_size() {
    let mut rgb = [0u8; Pixels::BYTES];
    rgb[..3].copy_from_slice(&[0xff, 0x00, 0x3f]);
    let pixels = Pixels::new(&rgb);
    let cover = |text: String| FromHost::read(&envelope(&format!(r#""cover":{{"run":"{}","song":"{}","pixels":"{text}"}}"#, "0".repeat(32), "1".repeat(32)))).is_ok();
    let text = serde_json::to_string(&pixels).unwrap();
    assert!(text.starts_with("\"/wA/AAAA") && text.len() == 16_386);
    let text = text.trim_matches('"').to_owned();
    assert!(cover(text.clone()));
    for bad in [text[1..].to_owned(), format!("{text}A"), text.replacen('/', "=", 1), text.replacen('/', "-", 1), String::new()] {
        assert!(!cover(bad));
    }
}

/// A word that a newer version has written into a history is read as one, and the rest of the
/// page with it.
#[test]
fn a_word_of_a_newer_version_in_a_history_is_read() {
    use crate::nexus::jam::history::{Did, Gone, past::{Done, Person}};
    use crate::nexus::wire::Value;
    let raw = |text: &str| serde_json::value::RawValue::from_string(text.to_owned()).unwrap();
    let done = |what: &str| Done::read(&raw(&format!(
        r#"{{"n":1,"at_ms":5,"what":{what},"actor":null,"participant":null,"name":null,"title":null,"artist":null,"before":null,"after":null}}"#,
    )));
    let person = |gone: &str| Person::read(&raw(&format!(r#"{{"participant":1,"name":"Sam","joined_ms":5,"gone_ms":6,"gone":{gone}}}"#)));
    assert_eq!(done(r#""played""#).unwrap().what, Did::Played);
    assert_eq!(done(r#""danced""#).unwrap().what, Did::Other);
    assert_eq!(person(r#""left""#).unwrap().gone, Some(Gone::Left));
    assert_eq!(person(r#""carried_off""#).unwrap().gone, Some(Gone::Other));
    for bad in [r#""""#, "1", "{}"] {
        assert!(done(bad).is_err() && person(bad).is_err(), "{bad}");
    }
}

/// What ended a past Jam (J5b): a reader as Windows 0.41.30 published it passes the new word
/// over, and this one reads an answer without it, or with a word it does not know, as not known.
#[test]
fn what_ended_a_past_jam_is_read_by_old_and_new() {
    use crate::nexus::jam::app::Ending;
    use crate::nexus::jam::history::past::Past;
    use crate::nexus::jam::ids::JamId;
    use crate::nexus::wire::{self, Value};
    use serde::Serialize;
    // Past as 0.41.30 has it (v0.41.30:core/src/nexus/jam/history/past.rs), and its reader.
    wire::object!(Before { jam: JamId, started_ms: u64, until_ms: u64, on: bool, whole: bool, people: u64, songs: u64 });
    let raw = |text: String| serde_json::value::RawValue::from_string(text).unwrap();
    let past = Past { jam: JamId::from_bytes([7; 16]), started_ms: 5, until_ms: 9, on: false, whole: false, people: 2, songs: 3, ended: Some(Ending::Quiet) };
    let sent = serde_json::to_string(&past).unwrap();
    assert!(sent.contains(r#""ended":"quiet""#), "{sent}");
    let before = Before::read(&raw(sent.clone())).expect("0.41.30 reads it");
    assert_eq!((before.started_ms, before.until_ms, before.whole, before.people, before.songs), (5, 9, false, 2, 3));
    assert_eq!(Past::read(&raw(sent.clone())).unwrap(), past);
    let without = serde_json::to_string(&before).unwrap();
    assert_eq!(Past::read(&raw(without)).unwrap(), Past { ended: None, ..past }, "from a server before J5b");
    for other in [r#""swept_away""#, "null", "7", r#""""#] {
        assert_eq!(Past::read(&raw(sent.replace(r#""quiet""#, other))).unwrap().ended, None, "{other}");
    }
}

/// What a past Jam's host reads first of it: the end in plain words when the server ended it, and
/// "Incomplete" only where the history may truly lack its end.
#[test]
fn how_a_past_jam_ended_is_said() {
    use crate::nexus::jam::app::Ending::{self, *};
    let said = Ending::past;
    for ended in [Ended, OtherDevice, HostLost, SignedOut, Restored, Left, Car, Quiet, TwelveHours] {
        assert_eq!(said(Some(ended), true), None, "{ended:?}: whole, nothing to say");
    }
    assert_eq!(said(Some(Quiet), false).as_deref(), Some("Ended after 15 minutes with nothing playing"));
    assert_eq!(said(Some(TwelveHours), false).as_deref(), Some("Ended after 12 hours"));
    // The history is the account's and names no device: read on another PC of the account, or on
    // the one that hosted, all the server knows is that it lost the host.
    assert_eq!(said(Some(HostLost), false).as_deref(), Some("Ended when the server lost contact with the host"));
    // The app's own end with something of it unwritten; data put back; a server that stopped; a
    // word unknown: what it says may be missing its end, or more.
    for ended in [Some(Ended), Some(OtherDevice), Some(SignedOut), Some(Left), Some(Car), Some(Restored), Some(Erased), None] {
        assert_eq!(said(ended, false).as_deref(), Some("Incomplete"), "{ended:?}");
    }
}

#[test]
fn an_envelope_is_one_bounded_object() {
    for bad in ["[]", "1", "null", r#"{"a":{"a":1,"a":1}}"#] {
        assert!(ClientFrame::read(format!(r#"{{"jam":{bad}}}"#).as_bytes()).is_err(), "{bad}");
        assert!(ServerFrame::read(format!(r#"{{"jam":{bad}}}"#).as_bytes()).is_err(), "{bad}");
    }
    // Wrong inside is not the line's to judge.
    assert!(matches!(ClientFrame::read(br#"{"jam":{"v":9}}"#), Ok(ClientFrame::Jam(_))));
    let large = |bytes: usize| format!(r#"{{"jam":{{"x":"{}"}}}}"#, "a".repeat(bytes));
    assert!(ClientFrame::read(large(FROM_HOST_MAX - 8).as_bytes()).is_ok());
    assert!(ClientFrame::read(large(FROM_HOST_MAX).as_bytes()).is_err());

    // Which of those the line passes over, as a Jam's and nothing else's.
    for meant in [r#"{"jam":[]}"#, r#"{"jam":{"a":{"a":1,"a":1}}}"#, r#" { "jam" : null } "#, &large(FROM_HOST_MAX), &format!(r#"{{"jam":{}{}}}"#, "[".repeat(100_000), "]".repeat(100_000))] {
        assert!(Envelope::meant(meant.as_bytes()), "{}", &meant[..20.min(meant.len())]);
    }
    for not in [
        "", "{}", "null", "[]", r#""jam""#, r#"{"jam":1"#, r#"{"jam":1}x"#, r#"{"jam":1}{"jam":1}"#, r#"{"jam":1,"jam":1}"#, r#"{"jam":1,"peer":1}"#, r#"{"peer":1,"jam":1}"#,
        r#"{"peer":{"jam":1}}"#, r#"{"Jam":1}"#, r#"{"jam":tru}"#, r#"{"jam":"\u{1}"}"#,
    ] {
        assert!(!Envelope::meant(not.as_bytes()), "{not}");
    }
}
