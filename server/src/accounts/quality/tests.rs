use super::*;
use crate::{accounts::bench::{self, Bench}, head::Callers};
use axum::http::Request as Asked;
use tower::ServiceExt;

/// Who gets the list is in `accounts/tests.rs`, with a music login; here is who does not.
#[test]
fn the_list_is_for_apps_with_a_music_login_only() {
    assert_eq!((ROUTE.callers, ROUTE.body_max), (Callers::App, 4096));
    let (bench, made) = Bench::new("quality-sessions", &[("reader@example.test", true)]);
    let pass = format!("Fixture-{:x}", u128::from_ne_bytes(*crate::accounts::setup::random().unwrap()));
    let app = bench::signed_in(&bench.sign_in(bench::with_code(&made[0].code, &pass), 1));
    let page = bench::signed_in(&bench.sign_in_at_the_page(bench::with_password(made[0].email, &pass), 2));
    let (list, _rig) = crate::quality::tests::prepared();
    let service = router(Router::new(), bench.accounts.clone(), list);
    let send = |session: Option<&nexus_core::nexus::account::SignedIn>, browser: bool| {
        let mut request = Asked::post(quality::PATH).header("content-type", "application/json");
        if let Some(who) = session { request = request.header("authorization", who.session.authorization().as_str()); }
        if browser { request = request.header("origin", "https://fixture.example.test"); }
        let body = serde_json::json!({"head": bench::head(app.restore), "list": null, "after": 0});
        bench.runtime.block_on(service.clone().oneshot(request.body(Body::from(body.to_string())).unwrap())).unwrap().status().as_u16()
    };
    assert_eq!(send(None, false), 401);
    for refused in [send(Some(&page), false), send(Some(&app), true), send(Some(&app), false)] { assert!((400..500).contains(&refused), "{refused}"); }
}
