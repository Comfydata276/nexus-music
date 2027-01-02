//! The names of other people's playlists, through their own door (`accounts::playlist_owners`),
//! against the same stand-in.

use nexus_core::nexus::playlist_owners;

use super::*;

/// Ana's only, and nobody's.
const ANAS: &str = r#"{"owners":[{"login":"ana","name":"Ana Example"}]}"#;
const NOBODY: &str = r#"{"owners":[]}"#;
const LATER: &str = r#"{"none":"later"}"#;

/// Each person has a name, and Ana shares the list 41 with everybody.
fn named(test: &str) -> Rig {
    let rig = Rig::new(&format!("owners-{test}"));
    for (who, name) in ["Olive Operator", "Ana Example", "Ben Example"].into_iter().enumerate() {
        change(&rig, format!("UPDATE accounts SET shown = '{name}' WHERE number = {}", rig.people[who].0));
    }
    rig.world().lists.get_mut("41").unwrap().shared = true;
    rig
}

fn change(rig: &Rig, sql: String) {
    rig.bench.runtime.block_on(changing(rig, sql));
}

async fn changing(rig: &Rig, sql: String) {
    let rows = rig.bench.accounts.desk.ask(move |keeper| keeper.data().connection().execute(&sql, []).unwrap()).await.unwrap();
    assert_eq!(rows, 1);
}

async fn post(rig: &Rig, session: Option<&SignedIn>, browser: bool, body: Value) -> (u16, String) {
    let router = crate::accounts::playlist_owners::router(Router::new(), rig.bench.accounts.clone(), rig.service.clone());
    let mut request = Request::post(playlist_owners::PATH);
    if let Some(who) = session { request = request.header("authorization", who.session.authorization().as_str()); }
    if browser { request = request.header("origin", "https://nexus.example.test"); }
    let answer = router.oneshot(request.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = answer.status().as_u16();
    (status, String::from_utf8(axum::body::to_bytes(answer.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap())
}

async fn asking(rig: &Rig, who: usize) -> (u16, String) {
    let session = &rig.signed[who];
    post(rig, Some(session), false, json!({"head": bench::head(session.restore)})).await
}

fn ask(rig: &Rig, who: usize) -> String {
    let (status, body) = rig.bench.runtime.block_on(asking(rig, who));
    assert_eq!(status, 200, "{body}");
    body
}

#[test]
fn a_person_is_told_whose_the_playlists_are_that_they_see_and_of_nobody_else() {
    let rig = named("told");
    assert_eq!(ask(&rig, BEN), ANAS);
    // Nobody shares one with Ana.
    assert_eq!(ask(&rig, ANA), NOBODY);
    // An admin of Aurral's sees everybody's there, and is told whose they are.
    assert_eq!(ask(&rig, 0), r#"{"owners":[{"login":"ana","name":"Ana Example"},{"login":"ben","name":"Ben Example"}]}"#);
    rig.world().lists.get_mut("41").unwrap().shared = false;
    assert_eq!(ask(&rig, BEN), NOBODY, "she shares it no longer");
    let asked: Vec<_> = rig.world().calls.iter().map(|(who, what, _)| (who.clone(), what.clone())).collect();
    assert_eq!(asked, ["ben", "ana", "operator", "ben"].map(|who| (who.to_owned(), "getPlaylists".to_owned())), "each is asked for as themselves");
    assert!(rig.rows().is_empty(), "nothing is kept");
}

#[test]
fn nobody_is_named_on_a_guess() {
    let rig = named("guess");
    let (operator, ana) = (rig.people[0].0, rig.people[ANA].0);
    let login = |set: &str, account: u64| change(&rig, format!("UPDATE music_logins SET {set} WHERE account = {account}"));
    let shown = |name: &str| change(&rig, format!("UPDATE accounts SET shown = '{name}' WHERE number = {ana}"));
    login("name = 'ANA'", operator);
    assert_eq!(ask(&rig, BEN), NOBODY, "the login is two people's");
    login("name = 'operator'", operator);
    assert_eq!(ask(&rig, BEN), ANAS);
    login("name = 'Ana'", ana);
    assert_eq!(ask(&rig, BEN), ANAS, "capitals make no other login");
    shown("");
    assert_eq!(ask(&rig, BEN), NOBODY, "she has no name");
    shown("Ana Example");
    login("count = count + 1", ana);
    assert_eq!(ask(&rig, BEN), NOBODY, "the login is not the one in use");
    login("count = count - 1", ana);
    assert_eq!(ask(&rig, BEN), ANAS);
    login("internal = 'http://before.example.test'", ana);
    assert_eq!(ask(&rig, BEN), NOBODY, "it was checked at another address");
    change(&rig, format!("DELETE FROM music_logins WHERE account = {ana}"));
    assert_eq!(ask(&rig, BEN), NOBODY, "the login is nobody's here");
}

#[test]
fn only_an_app_with_a_music_login_is_told() {
    let rig = named("door");
    let page = bench::signed_in(&rig.bench.sign_in_at_the_page(bench::with_password("operator@example.test", PASSWORD), 9));
    let send = |session: Option<&SignedIn>, browser: bool, body: Value| rig.bench.runtime.block_on(post(&rig, session, browser, body));
    let body = || json!({"head": bench::head(rig.signed[BEN].restore)});
    let ben = Some(&rig.signed[BEN]);
    assert_eq!(send(None, false, body()), (401, r#"{"refused":{"not_signed_in":"session_ended"}}"#.to_owned()));
    assert_eq!(send(ben, true, body()), (400, r#"{"refused":"malformed"}"#.to_owned()));
    assert_eq!(send(ben, false, json!({})).0, 400);
    let denied = (403, r#"{"refused":{"not_allowed":"denied"}}"#.to_owned());
    assert_eq!(send(Some(&page), false, body()), denied);
    change(&rig, format!("DELETE FROM music_logins WHERE account = {}", rig.people[ANA].0));
    assert_eq!(send(Some(&rig.signed[ANA]), false, body()), denied);
    assert!(rig.world().calls.is_empty(), "Aurral is asked for none of them");
    assert_eq!(send(ben, false, body()).0, 200);
}

#[test]
fn a_music_login_that_changed_meanwhile_gets_no_names() {
    let rig = named("meanwhile");
    rig.world().slow_at = Some(("getPlaylists", Duration::from_secs(1)));
    let sql = format!("DELETE FROM music_logins WHERE account = {}", rig.people[BEN].0);
    let ((status, body), ()) = rig.bench.runtime.block_on(async {
        tokio::join!(asking(&rig, BEN), async {
            for _ in 0..90 {
                if !rig.world().calls.is_empty() { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            changing(&rig, sql).await;
        })
    });
    assert_eq!((status, body.contains("denied"), body.contains("Ana")), (403, true, false));
}

#[test]
fn with_aurral_away_or_slow_it_is_later_and_then_there() {
    let rig = named("later");
    rig.world().away = true;
    assert_eq!(ask(&rig, BEN), LATER);
    rig.world().away = false;
    rig.world().slow_at = Some(("getPlaylists", Duration::from_secs(30)));
    let began = Instant::now();
    assert_eq!(ask(&rig, BEN), LATER);
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    rig.world().slow_at = None;
    assert_eq!(ask(&rig, BEN), ANAS);
}

#[test]
fn a_login_that_aurral_refused_is_let_be_for_a_while() {
    let rig = named("refused");
    rig.world().refuse = Some("ben");
    for _ in 0..3 { assert_eq!(ask(&rig, BEN), LATER); }
    assert_eq!(rig.world().calls.len(), 1);
    rig.world().refuse = None;
    assert_eq!(ask(&rig, BEN), LATER);
    rig.bench.advance(TURNED_AWAY_MS);
    assert_eq!(ask(&rig, BEN), ANAS);
}

#[test]
fn a_login_refused_here_is_let_be_by_recommended_as_well_and_the_other_way_round() {
    for here_first in [true, false] {
        let rig = named(if here_first { "refused-here" } else { "refused-there" });
        let here = || ask(&rig, BEN);
        let there = || rig.ask(BEN, "51", true);
        let none = Answer::None(Why::Later);
        rig.world().refuse = Some("ben");
        if here_first { assert_eq!(here(), LATER); } else { assert_eq!(there(), none); }
        rig.world().refuse = None;
        let calls = rig.world().calls.len();
        assert_eq!((here(), there()), (LATER.to_owned(), none), "here first: {here_first}");
        assert_eq!((calls, rig.world().calls.len()), (1, 1), "Aurral is asked once, here first: {here_first}");
        rig.bench.advance(TURNED_AWAY_MS);
        assert_eq!(here(), ANAS);
        assert!(matches!(there(), Answer::Songs(songs) if songs.len() == SHOWN));
    }
}

#[test]
fn a_person_who_was_switched_off_is_told_nothing() {
    let rig = named("off");
    assert_eq!(ask(&rig, BEN), ANAS);
    let calls = rig.world().calls.len();
    switch_off(&rig, BEN);
    let (status, body) = rig.bench.runtime.block_on(asking(&rig, BEN));
    assert_eq!((status, body.as_str()), (401, r#"{"refused":{"not_signed_in":"session_ended"}}"#));
    assert_eq!(rig.world().calls.len(), calls, "Aurral is not asked");
}

/// As the admin does it on their page.
fn switch_off(rig: &Rig, who: usize) {
    use nexus_core::nexus::{account::{self, AccountId, RequestId}, admin};
    // (There is no admin's login at Aurral here, with which the person's password would be changed.)
    change(rig, format!("UPDATE music_logins SET owner = NULL WHERE account = {}", rig.people[who].0));
    let page = bench::signed_in(&rig.bench.sign_in_at_the_page(bench::with_password("operator@example.test", PASSWORD), 9));
    let session = || account::Session::from_bytes(*page.session.expose_bytes());
    let off = || admin::AccountEnabled { account: AccountId::new(rig.people[who].0).unwrap(), enabled: false };
    let request_id = RequestId::new(900).unwrap();
    let request = admin::RequestGrant {
        head: bench::head(page.restore), change: admin::NamedChange { request_id, action: admin::Action::SetAccountEnabled(off()) },
        password: account::Password::presented(PASSWORD).unwrap(),
    };
    let granted = rig.bench.runtime.block_on(rig.bench.accounts.admin_grant(session(), request));
    let admin::Reply::Done(account::GrantIssued { grant }) = admin::read_reply(granted.status, granted.body.bytes()).unwrap() else { panic!("no grant") };
    let request = admin::SetAccountEnabled { head: bench::head(page.restore), request_id, grant, change: off() };
    assert_eq!(rig.bench.runtime.block_on(rig.bench.accounts.set_enabled_with_aurral(session(), request)).status, 200);
}
