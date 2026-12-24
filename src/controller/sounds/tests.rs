use nexus_core::nexus::quality::{Codec, Heard, Quality, Song as Listed};
use slint::ComponentHandle as _;

use super::*;
use crate::audio::engine::Event;
use crate::config::Paths;
use crate::controller::test_loop;
use crate::ui;

const ID: &str = "song:recording:a5000000-0000-4000-a000-000000000001";

fn song(suffix: &str, bit_rate: u32) -> Song {
    Song { id: ID.into(), title: "Marsh Bell".into(), suffix: suffix.into(), bit_rate, size: 9_000, duration: 200, ..Default::default() }
}

fn kind(format: &'static str, hz: u32, bits: u8) -> Quality {
    Quality { format: Some(format.into()), hz: (hz > 0).then_some(hz), bits: (bits > 0).then_some(bits), lossless: Some(bits > 0) }
}

fn answer(upto: u64, more: bool, kind: Quality) -> Answer {
    Answer { list: "0123456789abcdef".into(), upto, more, kinds: vec![kind], songs: vec![Listed(ID.into(), 9_000, 0)] }
}

struct Window {
    ctl: Rc<Controller>,
    dir: PathBuf,
}

impl Window {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(config::temp_for(Path::new(name)));
        Self { ctl: Controller::test_window(Paths::in_dir(&dir)), dir }
    }

    /// This one is on the player bar, and the engine has it under this token.
    fn plays(&self, song: Song, token: u64) {
        let mut pb = self.ctl.playback.borrow_mut();
        let form = self.ctl.form(&pb, &song);
        (pb.queue, pb.order, pb.cursor, pb.current_token) = (vec![song], vec![0], 0, token);
        pb.opening(token, form);
        drop(pb);
        self.ctl.show_format();
    }

    /// The song is downloaded, as a file of this ending and size.
    fn saved(&self, suffix: &str, bytes: u64) {
        let entry = crate::downloads::Entry { song: song("", 0), file: format!("saved.{suffix}"), bytes, at: 0 };
        self.ctl.downloads.borrow_mut().add(entry);
    }

    /// The server's list has this of the file of [`song`].
    fn listed(&self, kind: Quality) {
        let file = self.dir.join("sounds.json");
        self.ctl.sounds.borrow_mut().file = Some(file.clone());
        let (number, _) = self.ctl.next_sounds(crate::asks::scene::who(), 0).unwrap();
        self.ctl.sounds_answered(&file, number, Some(answer(1, false, kind)), 1);
    }

    fn hears(&self, token: u64, codec: Codec, hz: u32, bits: u8, bitrate: u32) {
        self.ctl.on_engine_event(Event::Heard { token, heard: Heard { codec, hz, bits, bitrate }, size: None });
    }

    /// The line under the song, whether it is in the accent colour, and Settings' sentence.
    fn says(&self) -> (String, bool, String) {
        let player = self.ctl.ui.global::<ui::Player>();
        (player.get_format().into(), player.get_lossless(), self.ctl.ui.global::<ui::Settings>().get_now_format().into())
    }

    fn line(&self) -> (String, bool) {
        let (line, lossless, _) = self.says();
        (line, lossless)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.ctl.saver.flush();
        self.ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// What the server's list says is there from the start, and the player's own word goes beside it.
#[test]
fn the_line_says_what_the_file_holds() {
    let _events = test_loop::take();
    let window = Window::new("nexus-sounds-line");
    let ctl = &window.ctl;
    window.plays(song("m4a", 2890), 7);
    assert_eq!(window.line(), ("M4A · 2890 kbps".into(), false), "nothing is known of it: nothing is claimed");
    let file = window.dir.join("sounds.json");
    ctl.sounds.borrow_mut().file = Some(file.clone());
    let (number, _) = ctl.next_sounds(crate::asks::scene::who(), 0).unwrap();
    ctl.sounds_answered(Path::new("elsewhere"), number, Some(answer(1, false, kind("FLAC", 48_000, 16))), 1);
    assert_eq!(window.line().0, "M4A · 2890 kbps", "another account's answer");
    ctl.sounds_answered(&file, number, Some(answer(1, false, kind("ALAC", 96_000, 24))), 1);
    assert_eq!(window.says(), (
        "M4A · 96 kHz · 24-bit".into(), true, "“Marsh Bell” is playing as stored: M4A, 96 kHz, 24-bit, 2890 kbps.".into(),
    ));
    // The file was changed since: the player knows, for this song and no other.
    window.hears(6, Codec::Alac, 44_100, 16, 0);
    assert_eq!(window.line().0, "M4A · 96 kHz · 24-bit", "that is of a song before");
    window.hears(7, Codec::Alac, 44_100, 16, 0);
    assert_eq!(window.line(), ("M4A · 44.1 kHz · 16-bit".into(), true));
    // A file of another size is another file.
    assert_eq!((ctl.listed_quality(&song("m4a", 0), 9_001), ctl.listed_quality(&song("m4a", 0), 9_000).is_some()), (None, true));
}

/// 24 bits kept in 32, which the list has as 32: one of the two is wrong, and no depth is said.
#[test]
fn a_depth_the_list_and_the_file_differ_on_is_left_out() {
    let _events = test_loop::take();
    let window = Window::new("nexus-sounds-depth");
    window.listed(kind("WAV", 48_000, 32));
    window.plays(song("wav", 0), 7);
    window.hears(7, Codec::Pcm, 48_000, 24, 0);
    assert_eq!(window.line(), ("WAV · 48 kHz".into(), true));
}

/// The server has a better file by now; the copy on this PC is the one from before.
#[test]
fn a_copy_on_this_pc_is_not_said_to_be_the_servers_newer_file() {
    let _events = test_loop::take();
    let window = Window::new("nexus-sounds-copy");
    let ctl = &window.ctl;
    window.listed(kind("FLAC", 44_100, 24));
    window.plays(song("flac", 0), 7);
    // (A player that doesn't know the depth leaves the list to say it.)
    let heard = |size| ctl.on_engine_event(Event::Heard { token: 7, heard: Heard { codec: Codec::Flac, hz: 44_100, bits: 0, bitrate: 0 }, size });
    heard(Some(9_000));
    assert_eq!(window.line().0, "FLAC · 44.1 kHz · 24-bit");
    heard(Some(6_000));
    assert_eq!(window.line(), ("FLAC · 44.1 kHz".into(), true), "of that file the list says nothing");
    let (_, _, said) = window.says();
    assert_eq!(said, "“Marsh Bell” is FLAC, 44.1 kHz, 24-bit. The copy kept on this PC is FLAC, 44.1 kHz, and that is what's playing.");
}

/// It is of another kind than the server's file is now: it is said to be what it is.
#[test]
fn a_copy_kept_on_this_pc_has_the_name_of_what_is_in_it() {
    let _events = test_loop::take();
    let window = Window::new("nexus-sounds-other-kind");
    window.plays(song("flac", 0), 7);
    let heard = Heard { codec: Codec::Mp3, hz: 44_100, bits: 0, bitrate: 256_000 };
    window.ctl.on_engine_event(Event::Heard { token: 7, heard, size: Some(6_400_000) });
    assert_eq!(window.line(), ("MP3".into(), false));
    let (_, _, said) = window.says();
    assert!(said.contains("The copy kept on this PC is MP3"), "{said}");
}

/// A downloaded copy is the server's file only if it has its ending and its size (A2's M1, S1).
#[test]
fn a_downloaded_copy_speaks_for_itself() {
    let _events = test_loop::take();
    let window = Window::new("nexus-sounds-saved");
    for (token, (name, ours, copy, line, said)) in (7..).zip([
        // An MP3 made of an MP3, for the limit on downloads.
        ("made", song("mp3", 320), ("mp3", 4_812_000), "MP3 · 192 kbps", "MP3, 320 kbps. The copy downloaded to this PC is a 192 kbps MP3, and that is what's playing."),
        ("odd", song("mp3", 320), ("mp3", 5_990_000), "MP3", "MP3, 320 kbps. The copy downloaded to this PC is an MP3, and that is what's playing."),
        // The server's was replaced since.
        ("before", song("flac", 2890), ("m4a", 6_000), "M4A", "FLAC, 2890 kbps. The copy downloaded to this PC is M4A, and that is what's playing."),
        ("worse", song("flac", 2890), ("flac", 6_000), "FLAC", "FLAC, 2890 kbps. The copy downloaded to this PC is FLAC, and that is what's playing."),
        // And this is it.
        ("same", song("flac", 2890), ("flac", 9_000), "FLAC", "playing as stored: FLAC, 2890 kbps."),
    ]) {
        window.saved(copy.0, copy.1);
        window.plays(ours, token);
        assert_eq!((window.line().0.as_str(), window.says().2.ends_with(said)), (line, true), "{name}: {}", window.says().2);
    }
}

/// What plays is what was opened, whatever comes or goes meanwhile (A2's S2); Song details stay
/// with the server's file.
#[test]
fn a_download_that_ends_does_not_change_what_plays() {
    let _events = test_loop::take();
    let window = Window::new("nexus-sounds-meanwhile");
    let ctl = &window.ctl;
    window.listed(kind("FLAC", 96_000, 24));
    let there = Some(kind("FLAC", 96_000, 24));
    ctl.settings.borrow_mut().bitrate = 192;
    window.plays(song("flac", 2890), 7);
    window.hears(7, Codec::Mp3, 44_100, 0, 192_000);
    window.saved("flac", 9_000);
    ctl.show_format();
    assert_eq!((window.line().0.as_str(), ctl.file_quality(&song("flac", 2890))), ("MP3 · 192 kbps", there.clone()));
    // Played again it is the download, and that stays so when it is removed.
    window.plays(song("flac", 2890), 8);
    window.hears(8, Codec::Flac, 96_000, 24, 0);
    let downloads = std::mem::replace(&mut *ctl.downloads.borrow_mut(), crate::downloads::Downloads::load(window.dir.join("none"), "someone"));
    drop(downloads);
    ctl.show_format();
    assert_eq!((window.line(), ctl.file_quality(&song("flac", 2890))), (("FLAC · 96 kHz · 24-bit".into(), true), there));
}

/// A conversion is said to have the rate it came at, and its file what the server's list says.
#[test]
fn a_conversion_says_the_rate_it_came_at() {
    let _events = test_loop::take();
    let window = Window::new("nexus-sounds-converted");
    let ctl = &window.ctl;
    window.listed(kind("FLAC", 96_000, 24));
    ctl.settings.borrow_mut().bitrate = 192;
    window.plays(song("flac", 2890), 7);
    assert_eq!(window.says(), (
        "MP3".into(), false, "“Marsh Bell” is FLAC, 96 kHz, 24-bit, 2890 kbps, converted to MP3 for streaming.".into(),
    ), "not open yet: no rate is claimed");
    window.hears(7, Codec::Mp3, 24_000, 0, 160_000);
    assert_eq!(window.says(), (
        "MP3 · 160 kbps".into(), false, "“Marsh Bell” is FLAC, 96 kHz, 24-bit, 2890 kbps, converted to 160 kbps MP3 for streaming.".into(),
    ), "what came, not what was asked for; and the MP3's kHz are not the file's");
    // One that can't be decoded here.
    ctl.settings.borrow_mut().bitrate = 0;
    window.plays(song("wma", 0), 8);
    window.hears(8, Codec::Mp3, 44_100, 0, 320_000);
    let (line, _, said) = window.says();
    assert_eq!((line.as_str(), said.ends_with("so the server converts it to 320 kbps MP3.")), ("MP3 · 320 kbps", true), "{said}");
}

/// What was found is there after a restart, and for its account alone.
#[test]
fn the_list_is_kept_beside_the_library() {
    let events = test_loop::take();
    let window = Window::new("nexus-sounds-kept");
    let ctl = &window.ctl;
    let run = |what: &str, until: &dyn Fn() -> bool| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !until() {
            events.jobs.recv_timeout(end.saturating_duration_since(std::time::Instant::now())).unwrap_or_else(|_| panic!("{what}"))();
        }
    };
    let sign_in = |who: &str| {
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:1", who, "fixture"));
        ctl.look_at_sounds(0);
        assert_eq!(ctl.listed_quality(&song("flac", 0), 9_000), None, "not read yet");
        run("read", &|| ctl.sounds.borrow().read);
    };
    sign_in("one");
    let file = ctl.sounds.borrow().file.clone().unwrap();
    let (number, _) = ctl.next_sounds(crate::asks::scene::who(), 0).unwrap();
    assert!(ctl.next_sounds(crate::asks::scene::who(), 0).is_none(), "one ask at a time");
    ctl.sounds_answered(&file, number, Some(answer(1, false, kind("FLAC", 96_000, 24))), 1);
    sign_in("another");
    assert_eq!(ctl.listed_quality(&song("flac", 0), 9_000), None);
    sign_in("one");
    assert_eq!(ctl.listed_quality(&song("flac", 0), 9_000), Some(kind("FLAC", 96_000, 24)));
    events.finish();
}
