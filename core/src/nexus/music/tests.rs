use super::e3::*;
use super::*;

use super::super::account::SALT_BYTES;

fn pair() -> SaltedToken {
    SaltedToken::from_password(
        b"Example password",
        MusicSalt::from_random([0x2b; SALT_BYTES]),
    )
}

fn outcome(ping: &[u8], user: &[u8], name: &str) -> Result<(), Outcome> {
    ping_answer(Some((200, ping)))?;
    user_answer(Some((200, user)), name)
}

#[test]
fn a_token_requires_a_salt_and_covers_both_byte_sequences_in_order() {
    // Independently computed using Python hashlib over password bytes and the
    // actual hex salt, including lengths on both sides of the MD5 padding boundary.
    let cases = [
        (vec![b'x'; 0], "04fa475d966e0de92f609e98eb23225b"),
        (vec![b'x'; 1], "052adda21a989ef8474c05355f08a807"),
        (vec![b'x'; 55], "dc96c90b2b3492653e931ad56f204dba"),
        (vec![b'x'; 56], "18dbdc31f5947fd81bacc853df572caa"),
        (vec![b'x'; 63], "60af6ce67cc133c4c706bb5f5d136b11"),
        (vec![b'x'; 64], "8fe6828e9b3aab08ba70db1ac75fc4f6"),
        (vec![b'x'; 119], "7c587d7653b0b00f337baf9aad71f2b0"),
        (vec![b'x'; 120], "cc417f88c75658f2f4671e2ae35210ee"),
        (vec![b'x'; 128], "b7832b8fe11fc208c4f71df47d6061ac"),
        (vec![b'x'; 1000], "7bf3c5e76b80243aca5596babf08747c"),
        (
            "Example 密碼".as_bytes().to_vec(),
            "1a38628e96838ae63a8d4797308a5090",
        ),
    ];
    for (password, expected) in cases {
        let salt = MusicSalt::from_random([0x2b; SALT_BYTES]);
        let pair = SaltedToken::from_password(&password, salt);
        assert_eq!(pair.salt().as_str(), &"2b".repeat(SALT_BYTES));
        assert_eq!(&*pair.token().expose_hex(), expected);
        assert_eq!(pair.token().expose_hex().len(), 32);
    }
    let empty_bytes = MusicSalt::from_random([0; SALT_BYTES]);
    let pair = SaltedToken::from_password(b"Example password", empty_bytes);
    assert_eq!(pair.salt().as_str(), &"00".repeat(SALT_BYTES));
    assert_ne!(
        &*pair.token().expose_hex(),
        "f6b97dc773771138cd1eabbef027b6fc"
    );
}

#[test]
fn approved_login_posts_have_fixed_paths_and_escape_the_bound_name() {
    let pair = pair();
    let name = "alice & + 山";
    let address = "https://music.example.test";
    let post = login_post(address, name, &pair, false);
    let credentials = format!(
        "u=alice%20%26%20%2B%20%E5%B1%B1&s={}&t={}",
        pair.salt().as_str(),
        *pair.token().expose_hex()
    );
    assert_eq!(post.path(), "/rest/ping");
    assert_eq!(post.form(), format!("{FORM}&{credentials}"));

    let post = login_post(address, name, &pair, true);
    assert_eq!(post.path(), "/rest/getUser");
    assert_eq!(
        post.form(),
        format!("{FORM}&username=alice%20%26%20%2B%20%E5%B1%B1&{credentials}")
    );
    let account =
        br#"{"subsonic-response":{"status":"ok","user":{"username":"alice & + \u5c71"}}}"#;
    assert_eq!(user_answer(Some((200, account)), name), Ok(()));
}

#[test]
fn a_stream_classifies_a_complete_refusal_apart_from_other_failures() {
    assert_eq!(classify_start(200, REFUSED, true), ReplyStart::Refused);
    assert_eq!(classify_start(200, REFUSED, false), ReplyStart::Other);
    assert_eq!(classify_start(401, REFUSED, true), ReplyStart::Other);
    assert_eq!(classify_start(200, FORBIDDEN, true), ReplyStart::NotAllowed);
    assert_eq!(classify_start(403, b"", false), ReplyStart::NotAllowed);
    for status in [429, 503] {
        assert_eq!(classify_start(status, b"<html>", false), ReplyStart::Busy);
    }
    assert_eq!(
        classify_start(416, b"", false),
        ReplyStart::RangeUnavailable
    );
    for (status, prefix) in [
        (200, XML_REFUSED),
        (200, b"ID3"),
        (206, b"ID3"),
        (502, b"<html>"),
    ] {
        assert_eq!(classify_start(status, prefix, true), ReplyStart::Other);
    }
}

#[test]
fn all_measured_e3_replies_are_classified_in_their_request_context() {
    for (reply, name) in [(ALICE, "Alice"), (BOB, "bob smith"), (ADMIN, "Exp-Admin")] {
        assert_eq!(outcome(OK_WITH_VERSION, reply, name), Ok(()));
        assert_eq!(outcome(OK, reply, name), Ok(()));
        assert_eq!(outcome(reply, ALICE, "Alice"), Err(Outcome::CouldNotAsk));
    }
    for response in [REFUSED, REFUSED_WITH_VERSION] {
        // E3.2 and E3.4 measured the same code for bad credentials and lockout.
        assert_eq!(outcome(response, ALICE, "Alice"), Err(Outcome::Refused));
        assert_eq!(outcome(OK, response, "Alice"), Err(Outcome::Refused));
    }
    for response in [
        MISSING_C,
        MISSING_U,
        MISSING_V,
        FORBIDDEN,
        SONG_MISSING,
        SONG,
        XML_LARGE,
        XML_MISSING_C,
        XML_MISSING_U,
        XML_MISSING_V,
        XML_OK,
        XML_REFUSED,
    ] {
        assert_eq!(outcome(response, ALICE, "Alice"), Err(Outcome::CouldNotAsk));
        assert_eq!(outcome(OK, response, "Alice"), Err(Outcome::CouldNotAsk));
    }
    assert_eq!(
        outcome(OK, OK_WITH_VERSION, "Alice"),
        Err(Outcome::CouldNotAsk)
    );
    for name in ["alice", "ALICE", "Alice ", "Bob Smith", "bob  smith"] {
        assert_eq!(outcome(OK, ALICE, name), Err(Outcome::NameDiffers));
        assert_eq!(outcome(OK, BOB, name), Err(Outcome::NameDiffers));
    }
}

#[test]
fn malformed_ambiguous_oversized_or_incomplete_envelopes_never_authenticate() {
    let oversized = [b' '; ANSWER_MAX_BYTES + 1];
    let deep = format!(
        r#"{{"subsonic-response":{{"status":"ok","user":{{"username":"Alice","deep":{}0{}}}}}}}"#,
        "[".repeat(proto::HELLO_MAX_DEPTH),
        "]".repeat(proto::HELLO_MAX_DEPTH)
    );
    for body in [
        b"".as_slice(),
        b"[]",
        b"null",
        br#"{"subsonic-response":{"status":"ok"}"#,
        br#"{"subsonic-response":{"status":"ok"}} {}"#,
        br#"{"subsonic-response":{"status":"ok","status":"ok"}}"#,
        br#"{"subsonic-response":{"status":"ok","user":{"username":"Alice","x":{"a":0,"\u0061":1}}}}"#,
        b"{\"subsonic-response\":{\"status\":\"ok\",\"user\":{\"username\":\"Alice\",\"x\":\"\xff\"}}}",
        br#"{"subsonic-response":{"status":"ok","user":{"username":3}}}"#,
        br#"{"subsonic-response":{"status":"ok","user":{"username":""}}}"#,
        br#"{"subsonic-response":{"status":"ok","version":1}}"#,
        br#"{"subsonic-response":{"status":"ok","openSubsonic":"true"}}"#,
        br#"{"subsonic-response":{"status":"ok","error":{"code":40,"message":"x"}}}"#,
        br#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"x"},"user":{"username":"Alice"}}}"#,
        br#"{"subsonic-response":{"status":"failed","error":{"code":"40","message":"x"}}}"#,
        br#"{"subsonic-response":{"status":"failed","error":{"code":40}}}"#,
        br#"{"subsonic-response":{"status":"ok"},"extra":0}"#,
        &oversized,
        deep.as_bytes(),
    ] {
        assert_eq!(outcome(body, ALICE, "Alice"), Err(Outcome::CouldNotAsk));
        assert_eq!(outcome(OK, body, "Alice"), Err(Outcome::CouldNotAsk));
    }
    for status in [201, 302, 400, 401, 429, 500] {
        assert_eq!(ping_answer(Some((status, OK))), Err(Outcome::CouldNotAsk));
        assert_eq!(
            user_answer(Some((status, ALICE)), "Alice"),
            Err(Outcome::CouldNotAsk)
        );
    }
    assert_eq!(ping_answer(None), Err(Outcome::CouldNotAsk));
    assert_eq!(user_answer(None, "Alice"), Err(Outcome::CouldNotAsk));
}

#[test]
fn secrets_and_secret_bearing_forms_have_redacted_debug() {
    let pair = pair();
    let post = login_post("https://music.example.test", "Alice", &pair, false);
    let text = format!("{:?} {pair:?} {post:?}", pair.salt());
    for secret in [
        pair.salt().as_str(),
        &*pair.token().expose_hex(),
        post.form(),
    ] {
        assert!(!text.contains(secret));
    }
}

#[test]
fn a_sealed_password_opens_only_under_every_part_of_its_current_binding() {
    let key = SealingKey::new([7; 32]);
    let bind = CredentialBinding {
        backend: BackendId::from_bytes([1; 16]),
        account: AccountId::new(2).unwrap(),
        internal: "http://navidrome.example.test:4533".into(),
        name: Name::new("Alice").unwrap(),
        count: 4,
    };
    let password = b"Example password";
    let sealed = key.seal(&bind, password, [5; NONCE_BYTES]).unwrap();
    assert_eq!(&*key.open(&bind, &sealed).unwrap(), password);
    let decoded = SealedCredential::from_bytes(sealed.as_bytes()).unwrap();
    assert_eq!(decoded, sealed);
    for moved in [
        CredentialBinding {
            backend: BackendId::from_bytes([2; 16]),
            ..bind.clone()
        },
        CredentialBinding {
            account: AccountId::new(3).unwrap(),
            ..bind.clone()
        },
        CredentialBinding {
            internal: "http://other.example.test:4533".into(),
            ..bind.clone()
        },
        CredentialBinding {
            name: Name::new("Bob").unwrap(),
            ..bind.clone()
        },
        CredentialBinding {
            count: 5,
            ..bind.clone()
        },
    ] {
        assert!(key.open(&moved, &sealed).is_none());
    }
    let mut tampered = sealed.as_bytes().to_vec();
    *tampered.last_mut().unwrap() ^= 1;
    assert!(
        key.open(&bind, &SealedCredential::from_bytes(&tampered).unwrap())
            .is_none()
    );
    assert!(SealedCredential::from_bytes(&[0; NONCE_BYTES]).is_none());
    assert!(key.seal(&bind, b"", [6; NONCE_BYTES]).is_none());
    assert_eq!(
        format!("{key:?} {sealed:?}"),
        "SealingKey(..) SealedCredential(..)"
    );
}

#[test]
fn a_password_sealed_by_this_server_still_opens_from_the_bytes_it_kept() {
    // Independently computed using Python: HChaCha20 written from
    // draft-irtf-cfrg-xchacha-03 (checked against its vector A.3.1) and the
    // cryptography package's ChaCha20-Poly1305, over this binding's bytes.
    let kept = "050505050505050505050505050505050505050505050505b4c214806d1bac0fab1fd56090f4caac49b54cffb48efc646e69658594317b5c";
    let key = SealingKey::new([7; 32]);
    let bind = CredentialBinding {
        backend: BackendId::from_bytes([1; 16]),
        account: AccountId::new(2).unwrap(),
        internal: "http://navidrome.example.test:4533".into(),
        name: Name::new("Alice").unwrap(),
        count: 4,
    };
    let sealed = key.seal(&bind, b"Example password", [5; NONCE_BYTES]).unwrap();
    let written: String = sealed.as_bytes().iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(written, kept);
    let bytes: Vec<u8> = (0..kept.len()).step_by(2).map(|at| u8::from_str_radix(&kept[at..at + 2], 16).unwrap()).collect();
    let read = SealedCredential::from_bytes(&bytes).unwrap();
    assert_eq!(&*key.open(&bind, &read).unwrap(), b"Example password");
}

#[test]
fn hand_out_uses_only_the_current_account_and_seal_and_takes_a_fresh_salt() {
    let backend = BackendId::from_bytes([5; 16]);
    let account = AccountId::new(1).unwrap();
    let internal = "http://navidrome.example.test:4533";
    let public = MusicAddress::new("https://music.example.test").unwrap();
    let new_public = MusicAddress::new("https://Music2.example.test/subsonic/").unwrap();
    let binding = CredentialBinding {
        backend,
        account,
        internal: internal.into(),
        name: Name::new("Alice").unwrap(),
        count: 1,
    };
    let key = SealingKey::new([6; 32]);
    let login = MusicInstallation {
        sealed: key.seal(&binding, b"Example password", [7; 24]).unwrap(),
        binding,
    };
    let mut state = AccountState::new(
        backend,
        1,
        account,
        crate::nexus::account::Email::new("alice@example.test").unwrap(),
        None,
    );
    let salt = |n| MusicSalt::from_random([n; SALT_BYTES]);
    assert_eq!(
        hand_out(&state, SessionKind::App, None, &key, internal, None, salt(1)),
        MusicLoginResult::NoneSetYet
    );
    state.music_login = 1;
    for (n, address) in [(2, &public), (3, &new_public)] {
        let MusicLoginResult::Login(handed) = hand_out(
            &state,
            SessionKind::App,
            Some(&login),
            &key,
            internal,
            Some(address),
            salt(n),
        ) else {
            panic!("current credential was not handed out");
        };
        assert_eq!(handed.address.as_str(), address.as_str());
        assert_eq!(handed.count, 1);
        assert_eq!(handed.salt, salt(n));
        assert_eq!(
            &handed.token,
            SaltedToken::from_password(b"Example password", salt(n)).token()
        );
    }
    assert_eq!(
        hand_out(
            &state,
            SessionKind::App,
            Some(&login),
            &key,
            "http://other.example.test:4533",
            Some(&public),
            salt(4)
        ),
        MusicLoginResult::UnusableNow
    );
    assert_eq!(
        hand_out(
            &state,
            SessionKind::App,
            Some(&login),
            &SealingKey::new([8; 32]),
            internal,
            Some(&public),
            salt(5)
        ),
        MusicLoginResult::UnusableNow
    );
    assert_eq!(
        hand_out(
            &state,
            SessionKind::App,
            Some(&login),
            &key,
            internal,
            None,
            salt(6),
        ),
        MusicLoginResult::UnusableNow
    );
    state.music_login += 1;
    assert_eq!(
        hand_out(
            &state,
            SessionKind::App,
            Some(&login),
            &key,
            internal,
            Some(&public),
            salt(7)
        ),
        MusicLoginResult::UnusableNow
    );
}

#[test]
fn the_admin_page_gets_no_music_login_even_with_a_current_valid_seal() {
    let backend = BackendId::from_bytes([5; 16]);
    let account = AccountId::new(1).unwrap();
    let internal = "http://navidrome.example.test:4533";
    let public = MusicAddress::new("https://music.example.test").unwrap();
    let binding = CredentialBinding {
        backend,
        account,
        internal: internal.into(),
        name: Name::new("Alice").unwrap(),
        count: 1,
    };
    let key = SealingKey::new([6; 32]);
    let install = MusicInstallation {
        sealed: key.seal(&binding, b"Example password", [7; 24]).unwrap(),
        binding,
    };
    let mut state = AccountState::new(
        backend,
        1,
        account,
        crate::nexus::account::Email::new("alice@example.test").unwrap(),
        None,
    );
    state.admin = true;
    state.music_login = 1;
    let salt = || MusicSalt::from_random([8; SALT_BYTES]);
    assert_eq!(
        hand_out(
            &state,
            SessionKind::AdminPage,
            Some(&install),
            &key,
            internal,
            Some(&public),
            salt()
        ),
        MusicLoginResult::NoneSetYet
    );
    assert!(matches!(
        hand_out(
            &state,
            SessionKind::App,
            Some(&install),
            &key,
            internal,
            Some(&public),
            salt()
        ),
        MusicLoginResult::Login(_)
    ));
}

/// Aurral 3.5.2's own answers to a sign-in it refused: a token, a password and a key.
#[test]
fn every_refusal_of_a_sign_in_by_aurral_is_one() {
    let refused = |code: u64| {
        format!(
            r#"{{"subsonic-response":{{"status":"failed","version":"1.16.1","type":"aurral","serverVersion":"3.5.2","openSubsonic":true,"error":{{"code":{code},"message":"Wrong username or password","helpUrl":"https://aurral.example.test/help"}}}}}}"#
        )
    };
    for code in [40, 41, 44] {
        assert!(sign_in_refused(code));
        let answer = refused(code);
        let answer = answer.as_bytes();
        assert_eq!(ping_answer(Some((200, answer))), Err(Outcome::Refused), "{code}");
        assert_eq!(user_answer(Some((200, answer)), "mira"), Err(Outcome::Refused), "{code}");
        assert_eq!(classify_start(200, answer, true), ReplyStart::Refused, "{code}");
    }
    for code in [0, 10, 20, 30, 42, 43, 50, 70] {
        assert!(!sign_in_refused(code));
        assert_eq!(ping_answer(Some((200, refused(code).as_bytes()))), Err(Outcome::CouldNotAsk), "{code}");
    }
    assert_eq!(classify_start(200, refused(50).as_bytes(), true), ReplyStart::NotAllowed);
    // Too many calls: plain text, not an envelope.
    assert_eq!(classify_start(429, b"Too many requests", true), ReplyStart::Busy);
}

#[test]
fn too_many_calls_say_how_long_to_wait() {
    for (after, seconds) in [(Some("12"), 12), (Some(" 7 "), 7), (Some("0"), 1), (Some("86400"), 900), (Some("Fri, 25 Dec"), 30), (None, 30)] {
        assert_eq!(wait_s(429, after), Some(seconds));
    }
    for status in [200, 403, 404, 500, 503] {
        assert_eq!(wait_s(status, Some("12")), None);
    }
}

#[test]
fn the_server_may_ask_as_a_person_only_while_the_login_is_theirs_and_only_there() {
    let (backend, account) = (BackendId::from_bytes([5; 16]), AccountId::new(1).unwrap());
    let internal = "http://aurral.example.test:3001";
    let key = SealingKey::new([9; 32]);
    let install = |name: &str, password: &[u8]| {
        let binding = CredentialBinding { backend, account, internal: internal.into(), name: Name::new(name).unwrap(), count: 1 };
        MusicInstallation { sealed: key.seal(&binding, password, [7; 24]).unwrap(), binding }
    };
    let mut state = AccountState::new(backend, 1, account, crate::nexus::account::Email::new("mira@example.test").unwrap(), None);
    let login = install("mira", b"Example password");
    assert!(own_login(&state, Some(&login), &key, internal).is_none(), "none set yet");
    state.music_login = 1;
    let own = own_login(&state, Some(&login), &key, internal).unwrap();
    // Python: base64.b64encode(b"mira:Example password")
    assert_eq!(own.authorization(internal), Some("Basic bWlyYTpFeGFtcGxlIHBhc3N3b3Jk"));
    assert_eq!(own.authorization("http://aurral.example.test"), None);
    assert_eq!(format!("{own:?}"), "OwnLogin(..)");
    // Every length of the last four, and the two letters the plain alphabet differs in.
    for (password, header) in [(&b"a"[..], "Basic bTph"), (b"ab", "Basic bTphYg=="), (b"abc", "Basic bTphYmM="), (b"???", "Basic bTo/Pz8="), ("\u{3ff}\u{7ef}~".as_bytes(), "Basic bTrPv9+vfg==")] {
        let own = own_login(&state, Some(&install("m", password)), &key, internal).unwrap();
        assert_eq!(own.authorization(internal), Some(header));
    }
    assert!(own_login(&state, Some(&install("mi:ra", b"x")), &key, internal).is_none());
    // Not for another server, by another key, or with none kept.
    assert!(own_login(&state, Some(&login), &key, "http://other.example.test").is_none());
    assert!(own_login(&state, Some(&login), &SealingKey::new([8; 32]), internal).is_none());
    assert!(own_login(&state, None, &key, internal).is_none());
    // Not of an account that is off, nor with a login since replaced.
    state.status = Status::Off;
    assert!(own_login(&state, Some(&login), &key, internal).is_none());
    state.status = Status::On;
    assert!(own_login(&state, Some(&login), &key, internal).is_some());
    state.music_login = 2;
    assert!(own_login(&state, Some(&login), &key, internal).is_none());
}

/// The same tests as for the header; what is made is a form with a salt and a token of its own,
/// and the password is not in it.
#[test]
fn the_server_reads_as_a_person_with_a_token_and_only_there() {
    let (backend, account) = (BackendId::from_bytes([5; 16]), AccountId::new(1).unwrap());
    let internal = "http://aurral.example.test:3001";
    let key = SealingKey::new([9; 32]);
    let binding = CredentialBinding { backend, account, internal: internal.into(), name: Name::new("mira+one").unwrap(), count: 1 };
    let login = MusicInstallation { sealed: key.seal(&binding, b"Example password", [7; 24]).unwrap(), binding };
    let salt = || MusicSalt::from_random([0x2b; SALT_BYTES]);
    let mut state = AccountState::new(backend, 1, account, crate::nexus::account::Email::new("mira@example.test").unwrap(), None);
    assert!(own_rest(&state, Some(&login), &key, internal, salt()).is_none(), "none set yet");
    state.music_login = 1;
    let own = own_rest(&state, Some(&login), &key, internal, salt()).unwrap();
    let form = own.form(internal, &[("id", "shared:0a&u=x"), ("count", "30")]).unwrap();
    let pair = pair();
    assert_eq!(*form, format!("v=1.16.1&c=nexus-music&f=json&u=mira%2Bone&s={}&id=shared%3A0a%26u%3Dx&count=30&t={}",
        pair.salt().as_str(), *pair.token().expose_hex()));
    assert!(own.form("http://aurral.example.test", &[]).is_none());
    assert!(own.is("mira+one") && own.is("Mira+One") && !own.is("mira"));
    assert_eq!(format!("{own:?}"), "OwnRest(..)");
    assert!(own_rest(&state, Some(&login), &key, "http://other.example.test", salt()).is_none());
    assert!(own_rest(&state, None, &key, internal, salt()).is_none());
    state.status = Status::Off;
    assert!(own_rest(&state, Some(&login), &key, internal, salt()).is_none());
    (state.status, state.music_login) = (Status::On, 2);
    assert!(own_rest(&state, Some(&login), &key, internal, salt()).is_none(), "replaced since");
}
