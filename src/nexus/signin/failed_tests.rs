//! A sign-in that failed has an update looked for: this version may be what can't sign in.

use super::*;
use nexus_core::nexus::client::{DevicesShown, PasswordShown, SignInShown};

fn answer(state: SignInState) -> Shown {
    Shown {
        screen: Screen::SignIn,
        sign_in: SignInShown {
            state, words: String::new(), address: String::new(), email: String::new(), ask_permission: false, wait_s: None,
        },
        row: String::new(),
        who: None,
        signed_in_as: None,
        music: None,
        music_needs_attention: false,
        car: None,
        notice: None,
        recording_notice_version: None,
        recording_notice_last_known: false,
        devices: DevicesShown { state: ListState::NotAsked, rows: Vec::new(), words: String::new() },
        password: PasswordShown { attempt: 0, state: PasswordState::Idle, words: String::new(), wait_s: None },
        music_ask_permission: false,
        ask_permission: false,
        plays: false,
    }
}

#[test]
fn a_sign_in_that_failed_has_an_update_looked_for() {
    let _loop = crate::controller::test_loop::take();
    // What the form shows, one after another, and whether that has an update looked for.
    let cases = [
        ("the form as it opens", vec![SignInState::Idle], false),
        ("being tried", vec![SignInState::Working], false),
        ("the server can't be reached", vec![SignInState::Working, SignInState::CantReach], true),
        ("refused", vec![SignInState::Working, SignInState::WrongLogin], true),
        ("nothing was sent", vec![SignInState::BadAddress], false),
        ("ended from elsewhere", vec![SignInState::Working, SignInState::ForcedOut], false),
    ];
    for (at, (what, states, looks)) in cases.into_iter().enumerate() {
        let shown = crate::keyboard::tests::Shown::new(&format!("nexus-failed-{at}"), 820.0, 560.0);
        shown.ctl.ui.global::<ui::App>().set_signed_in(false);
        for state in states {
            show(answer(state));
        }
        assert_eq!(shown.ctl.an_update_is_to_be_looked_for(), looks, "{what}");
    }
}
