//! Every way into the player with a Jam on, at the window's own functions: the server is the
//! test's, and what the Jam is told is read back in its real form.

use super::*;
use std::time::Instant;

use nexus_core::nexus::asks::What;
use nexus_core::nexus::jam::Upto;
use nexus_core::nexus::jam::app::Repeat;
use nexus_core::nexus::jam::guest::{Entry, FromGuest, Now, Over, Person, State, ToGuest, View, Welcome};
use nexus_core::nexus::jam::ids::{Proof, RunId, SongId};
use nexus_core::nexus::jam::joined::Heard;
use nexus_core::nexus::jam::text::{Label, Shown as Text};

use crate::config::Paths;
use crate::jam_guest::stage;

pub(crate) const LINK: &str = "https://jams.example.org/jam/0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a";

thread_local! {
    /// Nothing sounds in a test: it is said to.
    pub(crate) static SOUNDS: Cell<Option<bool>> = const { Cell::new(None) };
    /// And nobody is signed in, which the window looks at with every tick.
    pub(crate) static ACCOUNT: Cell<Option<Option<u64>>> = const { Cell::new(None) };
}

pub(crate) fn id(title: &str) -> SongId {
    let mut out = [0; 16];
    out.iter_mut().zip(title.as_bytes()).for_each(|(to, byte)| *to = *byte);
    SongId::from_bytes(out)
}

pub(crate) fn entry(title: &str, by: Option<u64>) -> Entry {
    Entry { entry: id(title), title: Text::new(title), artist: Text::new("Band"), by, name: by.map(|by| Label::kept(if by == 1 { "Sam" } else { "Ann" }).unwrap()) }
}

/// The host's Tune plays, 200 s long and 10 s in; Bright (the host's), Cloud (Ann's) and Dawn (Sam's own) are ahead.
pub(crate) fn view(n: u64, steer: bool) -> View {
    View {
        run: RunId::from_bytes([7; 16]), generation: 1, n, revision: n + 10, state: State::Playing, open: true, search: true, steer, here: 2,
        people: Upto::new([(1, "Sam"), (2, "Ann")].map(|(participant, name)| Person { participant, name: Label::kept(name).unwrap() }).to_vec()).unwrap(),
        now: Some(Now {
            song: id("Tune"), title: Text::new("Tune"), artist: Text::new("Band"), duration_ms: 200_000, position_ms: 10_000, ago_ms: 0, sounding: true, by: None, name: None,
        }),
        queue: Upto::new(vec![entry("Bright", None), entry("Cloud", Some(2)), entry("Dawn", Some(1))]).unwrap(),
        more: 0, later: Upto::none(), shuffle: false, repeat: Repeat::Off,
    }
}

/// The Jam's server, and the app's one guest of it.
pub(crate) struct Server<'a> {
    pub ctl: &'a Rc<Controller>,
    n: u64,
    read: (usize, usize),
    /// The number of the last search it was asked for.
    pub search: u64,
}

impl<'a> Server<'a> {
    pub fn new(ctl: &'a Rc<Controller>) -> Self {
        signed_in(ctl, Some(1));
        Self { ctl, n: 0, read: (0, 0), search: 0 }
    }

    pub fn tells(&self, message: ToGuest) {
        stage::hears(Heard::Message(message.encode().expect("in form").bytes()));
        self.ctl.guest_show();
    }

    pub fn shows(&mut self, view: impl FnOnce(&mut View), steer: bool) {
        self.n += 1;
        let mut now = self::view(self.n, steer);
        view(&mut now);
        self.tells(ToGuest::View(now));
    }

    pub fn joined(ctl: &'a Rc<Controller>, steer: bool) -> Self {
        let mut server = Self::new(ctl);
        assert_eq!(ctl.guest_joins(LINK, "Sam"), None);
        server.lets_in(steer);
        server
    }

    pub fn lets_in(&mut self, steer: bool) {
        self.read = (stage::sockets(|all| all.len() - 1), 0);
        stage::hears(Heard::Opened);
        self.tells(ToGuest::Welcome(Welcome {
            participant: 1, name: Label::kept("Sam").unwrap(), proof: Proof::from_bytes([5; 32]), run: RunId::from_bytes([7; 16]), generation: 1, next: 1, next_search: 1,
            picks_max: 5, terms: 1,
        }));
        self.shows(|_| {}, steer);
        self.hears(1_000);
    }

    /// What it was told in this time, but for the signs of life, which it answers. The window's
    /// clock ticks along.
    pub fn hears(&mut self, ms: u64) -> Vec<FromGuest> {
        let mut told = Vec::new();
        for _ in 0..ms.div_ceil(250) {
            stage::later(250);
            loop {
                let said = stage::sockets(|all| all[self.read.0].said.get(self.read.1).cloned());
                let Some(said) = said else { break };
                self.read.1 += 1;
                match FromGuest::read(said.as_bytes()).expect("one the server reads") {
                    FromGuest::Beat(_) => stage::hears(Heard::Message(br#"{"beat":{}}"#)),
                    word => told.push(word),
                }
            }
            self.ctl.guest_show();
            self.ctl.guest_tick();
        }
        told
    }

    /// The names of the presses that came, each answered as done.
    pub fn presses(&mut self) -> Vec<String> {
        self.hears(1_500).into_iter().map(|word| {
            let whole = String::from_utf8(word.encode().unwrap().bytes().to_vec()).unwrap();
            let parsed: serde_json::Value = serde_json::from_str(&whole).unwrap();
            let (name, body) = parsed.as_object().and_then(|it| it.iter().next()).expect("one word");
            let answers = |outcome: &str| {
                let n = body["n"].as_u64().unwrap();
                stage::hears(Heard::Message(format!(r#"{{"result":{{"n":{n},"outcome":"{outcome}"}}}}"#).as_bytes()));
            };
            match name.as_str() {
                "withdraw" => {
                    answers("withdrawn");
                    name.clone()
                }
                "steer" => {
                    answers("done");
                    body["do"].as_object().and_then(|it| it.iter().next()).map(|(name, with)| match with.get("to_ms").or(with.get("on")).or(with.get("mode")) {
                        Some(with) => format!("{name} {with}"),
                        None => name.clone(),
                    }).expect("a press")
                }
                "search" => {
                    self.search = body["n"].as_u64().unwrap();
                    format!("search {}", body["text"].as_str().unwrap())
                }
                other => other.to_owned(),
            }
        }).collect()
    }

    /// (The goodbye keeps the distance between two words that the server asks for.)
    pub fn is_let_go(&mut self) -> bool {
        let said = self.hears(500);
        let closed = stage::sockets(|all| all[self.read.0].closed);
        assert_eq!(said.iter().any(|word| matches!(word, FromGuest::Leave(_))), closed);
        closed
    }
}

pub(crate) fn song(id: &str) -> Song {
    Song { id: id.into(), title: format!("Title {id}"), artist: "Made up".into(), album: "Unseen".into(), duration: 200, ..Song::default() }
}

/// A window with three songs of its own, the second on and playing.
///
/// In a thread of its own, which a window has for good: a test may have several, one after another.
pub(crate) fn with_window(run: impl FnOnce(&Rc<Controller>) + Send) {
    std::thread::scope(|threads| {
        if let Err(why) = threads.spawn(|| in_a_window(run)).join() {
            std::panic::resume_unwind(why);
        }
    });
}

fn in_a_window(run: impl FnOnce(&Rc<Controller>)) {
    let event_loop = crate::controller::test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-jam-guest")));
    let ctl = Controller::test_window(Paths::in_dir(&dir));
    ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "made-up", "made-up"));
    ctl.wire_playback();
    ctl.play_songs(["A", "B", "C"].map(song).to_vec(), 1, "", Asked::Song);
    let stage = stage::set();
    SOUNDS.set(Some(true));
    run(&ctl);
    SOUNDS.set(None);
    ACCOUNT.set(None);
    drop(stage);
    ctl.release_test_window();
    drop((ctl, event_loop));
    let _ = std::fs::remove_dir_all(dir);
}

pub(crate) fn signed_in(ctl: &Rc<Controller>, account: Option<u64>) {
    ACCOUNT.set(Some(account));
    ctl.guest_account(None);
}

/// What plays here, and whether it does.
pub(crate) fn own(ctl: &Controller) -> (String, bool) {
    let pb = ctl.playback.borrow();
    (pb.order.iter().skip(pb.cursor).map(|&at| pb.queue[at].id.clone()).collect::<Vec<_>>().join(" "), pb.playing)
}

fn asked(ctl: &Controller) -> bool {
    let prompt = ctl.ui.global::<ui::Prompt>();
    prompt.get_open() && prompt.get_title() == words::LEAVE_QUESTION
}

pub(crate) fn forget_toast(ctl: &Controller) {
    ctl.ui.global::<ui::Toast>().set_text("".into());
}

pub(crate) fn toast(ctl: &Controller) -> String {
    ctl.ui.global::<ui::Toast>().get_text().into()
}

#[test]
fn where_the_build_has_none_nothing_of_it_is_reached() {
    with_window(|ctl| {
        let _shut = stage::shut();
        signed_in(ctl, Some(1));
        ctl.guest_joins(LINK, "Sam");
        ctl.guest_tick();
        ctl.guest_goes();
        assert!(!ctl.in_a_jam() && ctl.guest_brief().is_none() && stage::sockets(|all| all.is_empty()));
        assert_eq!(*crate::jam_guest::shown(), Shown::default());
        ctl.toggle_play();
        assert_eq!(own(ctl), ("B C".into(), false));
        ctl.next_track();
        assert_eq!(own(ctl).0, "C");
    });
}

#[test]
fn the_own_music_pauses_as_the_jam_begins_and_is_never_begun_again_by_the_app() {
    with_window(|ctl| {
        let mut server = Server::new(ctl);
        ctl.guest_joins(LINK, "Sam");
        stage::hears(Heard::Opened);
        ctl.guest_show();
        assert_eq!(own(ctl), ("B C".into(), true), "nothing of it is touched while joining");
        assert!(!ctl.in_a_jam());
        server.lets_in(true);
        assert!(ctl.in_a_jam());
        assert_eq!(own(ctl), ("B C".into(), false));
        // It takes a moment to be silent, and that is nobody's choice.
        assert!(!server.is_let_go());
        SOUNDS.set(Some(false));
        server.hears(500);

        server.tells(ToGuest::Over(Over { why: nexus_core::nexus::jam::guest::Closing::Ended }));
        assert!(!ctl.in_a_jam());
        server.hears(5_000);
        assert_eq!(own(ctl), ("B C".into(), false));
    });
}

#[test]
fn music_that_sounds_here_again_leaves_the_jam_whatever_began_it() {
    with_window(|ctl| {
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        server.hears(500);
        // As a command from another device, or "Play on this computer", begins it.
        {
            let _choice = ctl.begin_player_action(Who::Elsewhere, true);
            ctl.set_playing(true);
        }
        assert_eq!(own(ctl).1, true);
        assert!(ctl.in_a_jam(), "until it is heard");
        SOUNDS.set(Some(true));
        assert!(server.is_let_go());
        assert!(!ctl.in_a_jam());
        assert_eq!(own(ctl), ("B C".into(), true));
        assert_eq!(toast(ctl), "You left the Jam.");
    });
}

/// Every control of the bar, the keys, the tray, the taskbar and the media keys ends in one of
/// these. `followed`: another of the person's devices was followed when they joined.
#[test]
fn what_a_person_presses_is_the_jams_and_nothing_here_moves() {
    for followed in [false, true] {
        with_window(|ctl| {
            let mut server = Server::joined(ctl, true);
            ctl.set_link_steering(followed);
            SOUNDS.set(Some(false));
            let player = ctl.ui.global::<ui::Player>();
            let pages = ctl.playback.borrow().queue.clone();
            let (before, volume) = (own(ctl), ctl.playback.borrow().volume);
            let presses: [(&dyn Fn(), &[&str]); 18] = [
                (&|| ctl.toggle_play(), &["pause"]),
                (&|| player.invoke_toggle(), &["pause"]),
                (&|| ctl.set_playing(false), &["pause"]),
                (&|| ctl.set_playing(true), &[]), // (It plays.)
                (&|| ctl.next_track(), &["skip"]),
                (&|| ctl.previous_track(), &["back"]),
                (&|| ctl.seek(42.0), &["seek 42000"]),
                (&|| ctl.toggle_shuffle(), &["shuffle true"]),
                (&|| player.invoke_cycle_repeat(), &["repeat \"all\""]),
                (&|| ctl.set_volume(0.1), &[]),
                (&|| player.invoke_change_volume(0.05), &[]),
                (&|| player.invoke_toggle_mute(), &[]),
                (&|| ctl.toggle_current_star(), &[]),
                (&|| ctl.remove_upcoming(0), &[]),
                (&|| ctl.move_upcoming(0, 1, false), &[]),
                (&|| ctl.jump_to_upcoming(0), &[]),
                (&|| player.invoke_clear_queue(false, false), &[]),
                (&|| player.invoke_save_queue(), &[]),
            ];
            for (at, (press, told)) in presses.into_iter().enumerate() {
                press();
                assert_eq!(server.presses(), told, "press {at}, followed {followed}");
                assert_eq!(own(ctl), before, "press {at}, followed {followed}");
                assert!(ctl.in_a_jam() && !ctl.ui.global::<ui::Prompt>().get_open(), "press {at}");
                assert!(!pages.iter().any(|song| ctl.is_starred(song)), "press {at} liked this PC's own song");
            }
            assert!(ctl.playback.borrow().volume == volume && !ctl.playback.borrow().muted, "the volume here");

            // The keys that go on by five seconds: from where the Jam's song is.
            player.invoke_seek_by(5.0);
            player.invoke_seek_by(5.0);
            let sought = server.presses();
            assert!(sought.len() == 1 && sought[0].starts_with("seek ") && sought[0] != "seek 42000", "the newest alone: {sought:?}");

            // The song that was tapped, and never the rest of its page.
            ctl.play_songs(pages.clone(), 2, "", Asked::Song);
            assert_eq!(server.presses(), ["search Title C Made up"]);
            assert_eq!(own(ctl), before);
        });
    }
}

#[test]
fn with_steering_off_a_press_says_why_and_a_guest_adds_all_the_same() {
    with_window(|ctl| {
        let mut server = Server::joined(ctl, false);
        SOUNDS.set(Some(false));
        let before = own(ctl);
        for press in [&(|| ctl.toggle_play()) as &dyn Fn(), &|| ctl.next_track(), &|| ctl.previous_track(), &|| ctl.toggle_shuffle(), &|| ctl.ui.global::<ui::Player>().invoke_seek_by(5.0), &|| ctl.seek(42.0)] {
            forget_toast(ctl);
            press();
            assert_eq!((server.presses(), toast(ctl).as_str()), (vec![], words::NOT_ALLOWED));
            assert_eq!(own(ctl), before);
        }

        ctl.enqueue(vec![song("D")], false);
        assert_eq!(server.presses(), ["search Title D Made up"]);
        ctl.enqueue(vec![song("E"), song("F")], true);
        assert_eq!((server.presses(), toast(ctl).as_str()), (vec![], words::ONE_AT_A_TIME));
        assert_eq!(own(ctl), before);
    });
}

/// What the app does by itself is not the person's press.
#[test]
fn the_sleep_timer_pauses_only_this_pc() {
    with_window(|ctl| {
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        server.hears(500);
        ctl.playback.borrow_mut().playing = true;
        ctl.sleep_at.set(Some(Instant::now()));
        ctl.tick();
        assert_eq!(own(ctl).1, false, "this PC");
        assert_eq!(server.presses(), Vec::<String>::new());
        assert!(ctl.in_a_jam());
    });
}

#[test]
fn a_whole_list_asks_to_leave_and_plays_here_only_if_told_so() {
    with_window(|ctl| {
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let before = own(ctl);
        let prompt = ctl.ui.global::<ui::Prompt>();
        let page = ["D", "E"].map(song).to_vec();
        for (songs, what) in [(page.clone(), Asked::List), (page.clone(), Asked::Radio)] {
            ctl.play_songs(songs, 0, "", what);
            assert!(asked(ctl));
            assert_eq!((prompt.get_confirm_label().as_str(), prompt.get_cancel_label().as_str(), prompt.get_danger()), (words::LEAVE_AND_PLAY, words::STAY, false));
            ctl.dismiss_prompt();
            assert_eq!((server.presses(), own(ctl)), (vec![], before.clone()));
        }
        // (Whatever device was followed before.)
        ctl.set_link_steering(true);
        ctl.play_songs(page.clone(), 0, "", Asked::List);
        ctl.prompt_confirmed("");
        assert!(!ctl.in_a_jam());
        assert!(server.is_let_go());
        assert!(own(ctl).1 && own(ctl).0.contains('D') && !own(ctl).0.contains('A'), "{:?}", own(ctl));
        ctl.set_link_steering(false);
        assert_eq!(ctl.ways.whose(), None);

        // Over by itself while it is asked: there is nothing to answer, and nothing plays.
        ctl.set_playing_here(false);
        ctl.guest_joins(LINK, "Sam");
        server.lets_in(true);
        ctl.play_songs(page, 0, "", Asked::List);
        assert!(asked(ctl));
        server.tells(ToGuest::Over(Over { why: nexus_core::nexus::jam::guest::Closing::Removed }));
        assert!(!prompt.get_open() && !own(ctl).1);
        // Any other question stays.
        ctl.guest_joins(LINK, "Sam");
        server.lets_in(true);
        ctl.confirm_action("Something else?", "", "Yes", |_| {});
        server.tells(ToGuest::Over(Over { why: nexus_core::nexus::jam::guest::Closing::Ended }));
        assert!(prompt.get_open());
        ctl.dismiss_prompt();
    });
}

/// "Play" on the Requests page: on an album it is a list's, which asks; on a song it is that song's.
#[test]
fn an_album_that_arrived_asks_to_leave_and_a_song_goes_to_the_jam() {
    use crate::asks::scene;
    with_window(|ctl| {
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let before = own(ctl);
        let album = scene::album(100, "Cartography of Rain").album;
        let home = format!("album:release-group:{}", album.album_id.as_str());
        let songs = [1, 2].map(|n| Song {
            id: format!("song:recording:{}", scene::mbid(n).as_str()), title: format!("Rain {n}"), artist: "Brindle Hollow".into(), album_id: home.clone(), track: n as u32, duration: 200, ..Song::default()
        });
        let ids = songs.each_ref().map(|song| song.id.clone()).join(" ");
        let list = format!("album:{home}");
        let albums = vec![crate::pages::CardData { kind: crate::pages::Kind::Album, id: home, title: "Cartography of Rain".into(), ..Default::default() }];
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: songs.to_vec(), albums, ..Default::default() })));

        ctl.play_arrived(&What::Album(album.clone()));
        assert_eq!((server.presses(), asked(ctl)), (Vec::<String>::new(), true));
        ctl.dismiss_prompt();
        assert_eq!((server.presses(), own(ctl), ctl.in_a_jam()), (vec![], before.clone(), true));

        ctl.play_arrived(&What::Song(scene::song(1, "Rain 1")));
        assert_eq!((server.presses(), asked(ctl), own(ctl)), (vec!["search Rain 1 Brindle Hollow".to_owned()], false, before));

        // (Here it is that album's list, and shuffled only if that album is.)
        ctl.playback.borrow_mut().shuffle = true;
        ctl.play_arrived(&What::Album(album));
        ctl.prompt_confirmed("");
        assert!(!ctl.in_a_jam() && server.is_let_go());
        assert_eq!((ctl.playback.borrow().source.clone(), ctl.playback.borrow().shuffle), (list, false));
        assert_eq!(own(ctl), (ids, true));
        crate::search::set_current(None);
    });
}

/// Two things of a page that are not one song: neither is ever done to the host's music.
#[test]
fn a_radio_asks_to_leave_and_sends_the_jam_nothing() {
    with_window(|ctl| {
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let before = own(ctl);
        ctl.play_radio_of(song("D"), ["E", "F"].map(song).to_vec());
        assert_eq!(server.presses(), Vec::<String>::new());
        assert!(asked(ctl));
        ctl.dismiss_prompt();
        assert_eq!((server.presses(), own(ctl), ctl.in_a_jam()), (vec![], before, true));
        ctl.play_radio_of(song("D"), ["E", "F"].map(song).to_vec());
        ctl.prompt_confirmed("");
        assert!(server.is_let_go());
        assert_eq!(own(ctl), ("D E F".into(), true));
    });
}

#[test]
fn a_pages_shuffle_is_this_pcs_even_when_its_list_is_the_paused_one() {
    for steer in [true, false] {
        with_window(|ctl| {
            ctl.navigate(crate::controller::Route::Album("x".into()));
            ctl.playback.borrow_mut().source = "album:x".into();
            let mut server = Server::joined(ctl, steer);
            SOUNDS.set(Some(false));
            for on in [true, false] {
                forget_toast(ctl);
                ctl.toggle_page_shuffle();
                assert_eq!((server.presses(), toast(ctl).as_str()), (vec![], ""), "steering {steer}");
                assert_eq!((ctl.playback.borrow().shuffle, ctl.ui.global::<ui::View>().get_shuffle()), (on, on), "steering {steer}");
                assert!(ctl.in_a_jam() && own(ctl).0.starts_with('B') && !own(ctl).1);
            }
        });
    }
}

/// A song found and played is the one song: its radio does not fill this PC's own queue.
#[test]
fn a_song_that_brings_its_radio_is_only_itself_in_a_jam() {
    with_window(|ctl| {
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        let before = own(ctl);
        ctl.play_radio(song("D"), "title");
        assert_eq!(server.presses(), ["search Title D Made up"]);
        assert_eq!(own(ctl), before);
        assert!(!ctl.playback.borrow().autoplay_loading, "songs like the own queue's last were asked for");
        ctl.guest_press(Press::Leave);
        server.hears(500);
        ctl.play_radio(song("D"), "title");
        assert!(ctl.playback.borrow().autoplay_loading, "as ever outside one");
    });
}

#[test]
fn no_page_is_the_one_that_plays_while_in_a_jam() {
    with_window(|ctl| {
        ctl.playback.borrow_mut().source = "album:x".into();
        ctl.sync_playing();
        assert!(ctl.is_playing_from("album:x"));
        let mut server = Server::joined(ctl, true);
        SOUNDS.set(Some(false));
        ctl.sync_playing();
        assert!(!ctl.is_playing_from("album:x") && ctl.ui.global::<ui::App>().get_playing_source().is_empty());
        // (Of a card drawn before.)
        ctl.play_card(&ui::Card { kind: ui::CardKind::Album, id: "x".into(), ..Default::default() }, false);
        ctl.play_page(false);
        assert_eq!(server.presses(), Vec::<String>::new());
        ctl.guest_press(Press::Leave);
        assert!(ctl.is_playing_from("album:x"));
        assert_eq!(ctl.ui.global::<ui::App>().get_playing_source(), "album:x");
    });
}

/// Another person, nobody, offline mode, and the end of the app: the place is given back.
#[test]
fn every_way_out_of_the_account_is_a_way_out_of_the_jam() {
    with_window(|ctl| {
        let ways: [&dyn Fn(); 5] = [
            &|| signed_in(ctl, Some(2)), &|| signed_in(ctl, None), &|| ctl.switch_offline(true), &|| { ctl.link_host_leave_word(); },
            &|| ctl.guest_press(Press::Leave),
        ];
        for (at, way) in ways.into_iter().enumerate() {
            let mut server = Server::joined(ctl, true);
            assert!(ctl.in_a_jam());
            forget_toast(ctl);
            way();
            assert!(server.is_let_go(), "way {at}");
            assert!(!ctl.in_a_jam() && ctl.guest_brief().is_none(), "way {at}");
            if at == 2 {
                assert_eq!(toast(ctl), "Offline mode: only downloaded songs will play", "said last, and so what is read");
            }
            // (By the way it went on: that switch is the whole process's, and the next test's too.)
            ctl.switch_offline(false);
            signed_in(ctl, None);
        }
        // What a line of the last account's still says is for nobody.
        let _server = Server::joined(ctl, true);
        signed_in(ctl, Some(3));
        stage::hears(Heard::Message(br#"{"over":{"why":"ended"}}"#));
        assert_eq!(crate::jam_guest::shown().stage, Stage::Door);
    });
}

#[test]
fn one_jam_at_a_time_and_none_offline() {
    with_window(|ctl| {
        let _server = Server::new(ctl);
        ctl.set_offline_mode(true);
        ctl.settings.borrow_mut().offline = true;
        assert_eq!(ctl.guest_joins(LINK, "Sam"), Some(words::OFFLINE));
        ctl.settings.borrow_mut().offline = false;
        assert_eq!(ctl.guest_joins("not a link", "Sam"), None);
        assert_eq!(ctl.guest.shown.borrow().door.link_wrong.as_deref(), Some(words::NOT_A_LINK));
        assert!(stage::sockets(|all| all.is_empty()));
        assert_eq!(ctl.guest_keeps_from_hosting(), None);
        ctl.guest_joins(LINK, "Sam");
        assert_eq!(ctl.guest_keeps_from_hosting(), Some(words::IN_ONE));
        ctl.wire_jam();
        ctl.ui.global::<ui::Jam>().invoke_start();
        assert_eq!(toast(ctl), words::IN_ONE);
        assert!(!crate::jam::is_on());
    });
}
