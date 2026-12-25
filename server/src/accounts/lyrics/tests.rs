use super::*;
use crate::{accounts::bench::{self, Bench}, head::Callers};
use axum::http::{Request, StatusCode};
use serde_json::json;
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

/// The reader's file is written by hand, once: which of its mistakes it is stands in the log,
/// and nothing of what the file holds does.
#[cfg(unix)]
#[test]
fn each_mistake_in_the_readers_file_has_words_of_its_own_and_none_of_its_content() {
    use std::os::unix::fs::PermissionsExt;
    use crate::lyrics::source::Reader;
    let (bench, _) = Bench::new("lyrics-reader-words", &[]);
    let nonce = u128::from_ne_bytes(*crate::accounts::setup::random().unwrap());
    let root = std::env::temp_dir().join(format!("lyrics-reader-words-{nonce:x}"));
    std::fs::create_dir(&root).unwrap();
    let load = |name: &str, text: &str, mode: u32| {
        let path = root.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        Reader::load(&path, &bench.accounts).map(|reader| reader.is_some())
    };
    let internal = &bench.accounts.music.internal;
    let file = |internal: &str, name: &str, password: &str| json!({"internal": internal, "name": name, "password": password}).to_string();
    let good = file(internal, "Sample-Reader", "sample secret words");
    assert_eq!(load("good", &good, 0o400), Ok(true));
    std::fs::create_dir(root.join("folder")).unwrap();
    std::os::unix::fs::symlink(root.join("good"), root.join("link")).unwrap();
    let long = "x".repeat(1025);
    let mistakes = [
        ("0400", load("open", &good, 0o440)),
        ("0400", load("writable", &good, 0o600)),
        ("JSON", load("text", "Sample-Reader sample secret words", 0o400)),
        ("JSON", load("field", &good.replace("internal", "address"), 0o400)),
        ("4 KB", load("long", &" ".repeat(4097), 0o400)),
        ("NEXUS_MUSIC_SERVER", load("slash", &file(&format!("{internal}/"), "Sample-Reader", "sample secret words"), 0o400)),
        ("`name`", load("email", &file(internal, "Sample@Reader", "sample secret words"), 0o400)),
        ("`password` is empty", load("empty", &file(internal, "Sample-Reader", ""), 0o400)),
        ("1,024", load("password", &file(internal, "Sample-Reader", &long), 0o400)),
        ("a folder is there", Reader::load(&root.join("folder"), &bench.accounts).map(|reader| reader.is_some())),
        ("a link", Reader::load(&root.join("link"), &bench.accounts).map(|reader| reader.is_some())),
    ];
    for (words, said) in mistakes {
        let said = said.expect_err(words);
        assert!(said.contains(words), "{words}: {said}");
        assert!(!said.contains("ample") && !said.contains(internal.as_str()), "{said}");
    }
    assert_eq!(Reader::load(&root.join("none"), &bench.accounts).map(|reader| reader.is_some()), Ok(false));
    std::fs::remove_dir_all(root).unwrap();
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
