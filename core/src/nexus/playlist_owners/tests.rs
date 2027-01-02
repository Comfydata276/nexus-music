use super::*;
use crate::nexus::proto::SPEAKS;
use serde_json::Value;

const HERE: &str = "http://aurral.test:3001";
const MINUTE: u64 = 60 * 1000;
const START: u64 = 7_000_000;

fn owner(login: &str, name: &str) -> Owner { Owner { login: login.into(), name: name.into() } }

fn known<'a>(login: &'a str, name: &'a str) -> Known<'a> { Known { login, internal: HERE, name } }

/// Login and name of whom the server names, for somebody who signs in as "cleo".
fn told(owners: &[&str], known: &[Known<'_>]) -> Vec<(String, String)> {
    named(owners.iter().copied(), |login| same(login, "cleo"), HERE, known).into_iter().map(|one| (one.login, one.name)).collect()
}

fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> { of.iter().map(|&(login, name)| (login.into(), name.into())).collect() }

#[test]
fn each_other_owner_is_named_once_and_the_one_who_asks_is_not() {
    let people = [known("ana", "Ana Example"), known("ben", "Ben"), known("cleo", "Cleo")];
    assert_eq!(told(&["ben", "cleo", "ana", "", "ben", "Cleo"], &people), pairs(&[("ana", "Ana Example"), ("ben", "Ben")]));
    // Nobody is told of a person whose playlist they do not see.
    assert_eq!(told(&["ana"], &people), pairs(&[("ana", "Ana Example")]));
    assert_eq!(told(&["cleo", ""], &people), pairs(&[]));
}

#[test]
fn a_login_is_the_same_in_capitals_and_in_small_letters() {
    // What Aurral gives comes back as it was, and only once.
    assert_eq!(told(&["ana", "ANA"], &[known("Ana", "Ana Example")]), pairs(&[("ana", "Ana Example")]));
    assert_eq!(told(&["ana"], &[known("anab", "Somebody else"), known("an", "And another")]), pairs(&[]));
}

#[test]
fn nobody_is_named_on_a_guess() {
    let ben = || known("ben", "Ben");
    let one = pairs(&[("ben", "Ben")]);
    let asked = ["ana", "ben"];
    assert_eq!(told(&asked, &[ben()]), one, "a login that is nobody's here");
    assert_eq!(told(&asked, &[ben(), known("ana", "Ana"), known("Ana", "Her brother")]), one, "two people's");
    assert_eq!(told(&asked, &[ben(), known("ana", "Ana"), known("ana", "")]), one, "two people's, of whom one has no name");
    let before = || Known { internal: "http://before.test:3001", ..known("ana", "Ana of before") };
    assert_eq!(told(&asked, &[ben(), before()]), one, "checked at another address");
    assert_eq!(told(&asked, &[ben(), before(), known("ana", "Ana")]), pairs(&[("ana", "Ana"), ("ben", "Ben")]), "only this address counts");
    for name in ["", "  ", "two\nlines", "n".repeat(NAME_MAX_BYTES + 1).as_str()] {
        assert_eq!(told(&asked, &[ben(), known("ana", name)]), one, "{name:?}");
    }
}

#[test]
fn a_hundred_are_named_and_the_answer_can_always_be_sent() {
    // The longest there can be, of letters that take two bytes each in the message.
    let logins: Vec<String> = (0..MAX_OWNERS + 5).map(|n| format!("{n:03}{}", "\"".repeat(NAME_MAX_BYTES - 3))).collect();
    let name = "\\".repeat(NAME_MAX_BYTES);
    let people: Vec<Known<'_>> = logins.iter().map(|login| known(login, &name)).collect();
    let all = named(logins.iter().rev().map(String::as_str), |_| false, HERE, &people);
    assert_eq!((all.len(), &all[0].login, &all[99].login), (MAX_OWNERS, &logins[0], &logins[99]));
    assert!(wire::encode(&Answer::Owners(all)).is_ok());
}

#[test]
fn the_others_in_a_reading_are_each_there_once() {
    assert_eq!(others(["ben", "cleo", "", "ana", "Ben", "CLEO"], "Cleo"), ["ana", "ben"]);
    assert!(others(["cleo", ""], "cleo").is_empty());
}

#[test]
fn an_app_asks_once_somebody_elses_playlist_is_there() {
    assert!(should_ask(&["ana"], Last::Never, START));
    for last in [Last::Never, Last::Asking, Last::Failed { at_ms: 0 }, Last::Answered { others: &["ana"], at_ms: 0 }] {
        assert!(!should_ask(&[], last, 100 * AGAIN_MS), "nobody to name: {last:?}");
    }
    assert!(!should_ask(&["ana"], Last::Asking, 100 * AGAIN_MS), "one at a time");
}

#[test]
fn after_an_answer_it_asks_for_somebody_new_or_an_hour_later() {
    let last = Last::Answered { others: &["ana", "ben"], at_ms: START };
    for same in [&["ana", "ben"][..], &["ben"], &["Ana"]] {
        assert!(!should_ask(same, last, START), "{same:?}");
        assert!(!should_ask(same, last, START + 60 * MINUTE - 1), "{same:?}");
        assert!(should_ask(same, last, START + 60 * MINUTE), "{same:?}");
    }
    assert!(should_ask(&["ana", "dora"], last, START + 1));
    // Somebody without a name is not asked about again each time: the question was for them too.
    assert!(!should_ask(&["nobody"], Last::Answered { others: &["nobody"], at_ms: START }, START + 30_000));
    // A time before the answer's is no reason to ask.
    assert!(!should_ask(&["ana"], last, START - 1));
}

#[test]
fn after_a_question_that_got_no_names_it_waits_five_minutes() {
    let last = Last::Failed { at_ms: START };
    assert!(!should_ask(&["ana"], last, START));
    assert!(!should_ask(&["ana", "dora"], last, START + 5 * MINUTE - 1), "for somebody new too");
    assert!(should_ask(&["ana"], last, START + 5 * MINUTE));
}

#[test]
fn beside_a_playlist_that_is_not_ones_own_is_a_name_or_else_the_login() {
    let names = [owner("ana", "Ana Example"), owner("ben", "cleo")];
    assert!(beside("ana", "cleo", &names) == Beside::Name("Ana Example"));
    assert!(beside("ANA", "cleo", &names) == Beside::Name("Ana Example"));
    // Told apart from a name: a row in a list does not show it.
    assert!(beside("dora", "cleo", &names) == Beside::Login("dora"), "no name is known");
    assert!(beside("Ana", "cleo", &[]) == Beside::Login("Ana"), "a server that has no names");
    assert!(beside("", "cleo", &names) == Beside::Nothing, "nobody is given for it");
    // Whose it is goes by the login. Ben is called what the person signs in as.
    assert!(beside("ben", "cleo", &names) == Beside::Name("cleo"));
    for own in ["cleo", "Cleo"] { assert!(beside(own, "cleo", &[owner("cleo", "Cleo")]) == Beside::Nothing); }
}

#[test]
fn an_app_that_does_not_know_its_own_login_asks_nothing_and_names_nobody() {
    // Any of them may be the person's own.
    let others = others(["ana", "", "cleo"], "");
    assert!(others.is_empty());
    for last in [Last::Never, Last::Failed { at_ms: 0 }, Last::Answered { others: &[], at_ms: 0 }] {
        assert!(!should_ask(&others, last, 100 * AGAIN_MS), "{last:?}");
    }
    // Names it may still have are not used: a row says nothing, and a page what Aurral gives.
    let names = [owner("ana", "Ana Example"), owner("cleo", "Cleo")];
    for login in ["ana", "cleo", "dora"] { assert!(beside(login, "", &names) == Beside::Login(login), "{login}"); }
    assert!(beside("", "", &names) == Beside::Nothing);
}

#[test]
fn ones_own_login_is_known_in_capitals_of_any_alphabet() {
    // Typed so at the sign-in; the music server has it in small letters.
    for (owner, mine) in [("élodie", "Élodie"), ("ÉLODIE", "élodie"), ("жанна", "Жанна")] {
        assert!(others([owner], mine).is_empty(), "{mine}");
        assert_eq!(others([owner, "ana"], mine), ["ana"], "{mine}");
        let names = [self::owner(owner, "Somebody Example")];
        assert!(beside(owner, mine, &[]) == Beside::Nothing && beside(owner, mine, &names) == Beside::Nothing, "{mine}");
    }
    // Another letter is another person.
    assert_eq!(others(["elodie"], "Élodie"), ["elodie"]);
    assert!(beside("elodie", "Élodie", &[]) == Beside::Login("elodie"));
}

#[test]
fn the_messages_are_these_and_no_others() {
    let request = Request::new(RequestHead { speaks: SPEAKS, restore: 1 });
    let body = wire::encode(&request).unwrap();
    assert_eq!(body.bytes(), br#"{"head":{"speaks":[2,2],"restore":1}}"#);
    assert_eq!(wire::read::<Request>(body.bytes()).unwrap().head.restore, 1);
    assert!(wire::read::<Request>(b"{}").is_err());

    for (answer, text) in [
        (Answer::Owners(vec![owner("ana", "Ana Example"), owner("ben", "Ben")]),
            r#"{"owners":[{"login":"ana","name":"Ana Example"},{"login":"ben","name":"Ben"}]}"#),
        (Answer::Owners(Vec::new()), r#"{"owners":[]}"#),
        (Answer::None(Why::Later), r#"{"none":"later"}"#),
    ] {
        assert_eq!(wire::encode(&answer).unwrap().bytes(), text.as_bytes());
        assert_eq!(wire::read::<Answer>(text.as_bytes()).unwrap(), answer);
        let more = text.replace('{', r#"{"more":1,"#);
        assert_eq!(wire::read::<Answer>(more.as_bytes()).unwrap(), answer, "what a later server adds is passed over");
    }
    let many: Vec<Value> = (0..=MAX_OWNERS).map(|n| serde_json::json!({"login": format!("p{n}"), "name": "P"})).collect();
    let many = serde_json::json!({ "owners": many }).to_string();
    for wrong in [
        "{}", r#"{"none":"tired"}"#, r#"{"owners":[],"none":"later"}"#, r#"{"owners":[{"login":"ana"}]}"#,
        r#"{"owners":[{"login":"","name":"Ana"}]}"#, r#"{"owners":[{"login":"ana","name":" "}]}"#,
        r#"{"owners":[{"login":"ana","name":"a\nb"}]}"#,
        r#"{"owners":[{"login":"ana","name":"Ana"},{"login":"Ana","name":"Another"}]}"#, many.as_str(),
    ] {
        assert!(wire::read::<Answer>(wrong.as_bytes()).is_err(), "{wrong}");
    }
}

#[test]
fn neither_a_login_nor_a_name_is_printed() {
    let names = [owner("ana", "Ana Example")];
    for said in [
        format!("{:?}", Answer::Owners(names.to_vec())),
        format!("{:?}", Last::Answered { others: &["ana"], at_ms: START }),
        format!("{:?} {:?}", beside("ana", "cleo", &names), beside("ana", "cleo", &[])),
    ] {
        assert!(!said.to_lowercase().contains("ana"), "{said}");
    }
}
