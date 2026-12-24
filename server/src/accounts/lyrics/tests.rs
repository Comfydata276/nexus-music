use super::*;
use crate::{accounts::bench::{self, Bench}, head::Callers};
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

#[test]
fn routes_are_separated_before_the_body_is_read() {
    assert_eq!(ROUTES[0].callers, Callers::App);
    assert_eq!(ROUTES[0].body_max, 4096);
    assert_eq!(ROUTES[1].callers, Callers::Page);
    assert_eq!(ROUTES[2].callers, Callers::Page);
}

#[test]
fn disabled_by_default_and_only_the_admin_page_can_read_status() {
    let (bench, made) = Bench::new("lyric-sessions", &[("reader@example.test", true)]);
    let pass = format!("Fixture-{:x}", u128::from_ne_bytes(*crate::accounts::setup::random().unwrap()));
    let app = bench::signed_in(&bench.sign_in(bench::with_code(&made[0].code, &pass), 1));
    let page = bench::signed_in(&bench.sign_in_at_the_page(bench::with_password(made[0].email, &pass), 2));
    let origin = "https://fixture.example.test";
    let service = router(Router::new(), bench.accounts.clone(), Some(Arc::from(origin)), Lyrics::disabled(), Quality::disabled());
    let send = |path: &str, who: &account::SignedIn, browser: bool| {
        let mut request = Request::post(path)
            .header("content-type", "application/json")
            .header("authorization", who.session.authorization().as_str());
        if browser { request = request.header("origin", origin).header("x-nexus-admin", "1"); }
        let body = serde_json::json!({"head":bench::head(who.restore),"words":"copper kites"});
        bench.runtime.block_on(service.clone().oneshot(request.body(Body::from(body.to_string())).unwrap())).unwrap()
    };
    assert_eq!(send(STATUS, &page, true).status(), StatusCode::OK);
    assert_ne!(send(STATUS, &page, false).status(), StatusCode::OK);
    assert_ne!(send(REBUILD, &app, true).status(), StatusCode::OK);
    assert_ne!(send(lyrics::PATH, &page, false).status(), StatusCode::OK);
    assert_ne!(send(lyrics::PATH, &app, true).status(), StatusCode::OK);
    // Even a valid app session without a current music login cannot see the shared index.
    assert_ne!(send(lyrics::PATH, &app, false).status(), StatusCode::OK);
}

#[test]
fn missing_and_misbound_reader_files_do_not_enable_search() {
    let (bench, _) = Bench::new("lyrics-reader", &[]);
    let nonce = u128::from_ne_bytes(*crate::accounts::setup::random().unwrap());
    let file = std::env::temp_dir().join(format!("missing-lyrics-reader-{nonce:x}"));
    let dir = std::env::temp_dir();
    let missing = Lyrics::from_file(&bench.accounts, dir.clone(), &file);
    assert!(!missing.configured());
    assert_eq!(missing.status().state, "off");
    let mut output = crate::store::private::create(&file).unwrap();
    std::io::Write::write_all(&mut output, br#"{"internal":"http://wrong.example.test","name":"fixture","password":"unused"}"#).unwrap();
    drop(output);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
    }
    let wrong = Lyrics::from_file(&bench.accounts, dir, &file);
    std::fs::remove_file(file).unwrap();
    assert!(!wrong.configured());
    assert_eq!(wrong.status().state, "configuration");
}
