//! Windows media integration: keyboard media keys and the system's now-playing overlay.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::ComponentHandle;
use souvlaki::{MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig, SeekDirection};

use crate::controller::{Controller, post};
use crate::diagnostics::{self, Line, Note};
use crate::subsonic::Song;
use nexus_core::link::view::Press;
use nexus_core::nexus::jam::joined::aims::{Brief, Control};

pub struct MediaKeys {
    controls: MediaControls,
    /// The position last reported, to avoid chattering at the system four times a second.
    reported: f64,
    reported_playing: Option<bool>,
    track_revision: u64,
    /// The song of the Jam this person is in, while it is the one on the card.
    jam: Option<(String, String, u64)>,
}

/// The app's own icon as a file, which is what the card takes. The Jam's small picture is not put
/// there, and with none at all the card keeps the last song's.
fn icon_file() -> Option<PathBuf> {
    static FILE: std::sync::LazyLock<Option<PathBuf>> = std::sync::LazyLock::new(|| {
        let icon = include_bytes!("../assets/app-icon.png");
        let path = std::env::temp_dir().join("nexus-music-icon.png");
        let there = std::fs::read(&path).is_ok_and(|bytes| bytes == icon);
        (there || std::fs::write(&path, icon).is_ok()).then_some(path)
    });
    FILE.clone()
}

impl MediaKeys {
    fn tell_playing(&mut self, playing: bool, position: f64) {
        // (Whatever number it is handed: turning one that is too large into a length
        // of time stops the app.)
        let progress = Some(MediaPosition(nexus_core::queue::span(position)));
        self.reported = position;
        self.reported_playing = Some(playing);
        let _ = self.controls.set_playback(if playing {
            MediaPlayback::Playing { progress }
        } else {
            MediaPlayback::Paused { progress }
        });
    }
}

impl Controller {
    /// Attaches to the window once it exists. Safe to call repeatedly.
    fn media_ready(self: &Rc<Self>) -> bool {
        if self.media.borrow().is_some() {
            return true;
        }
        let window = self.ui.window().window_handle();
        let Ok(handle) = window.window_handle() else { return false };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else { return false };
        let config = PlatformConfig {
            display_name: "Nexus Music",
            dbus_name: "nexus_music",
            hwnd: Some(win32.hwnd.get() as *mut std::ffi::c_void),
        };
        let Ok(mut controls) = MediaControls::new(config) else { return false };
        let attached = controls.attach(|event| {
            post(move |ctl| match event {
                MediaControlEvent::Play => ctl.media_play(false),
                MediaControlEvent::Pause | MediaControlEvent::Stop => ctl.set_playing(false),
                MediaControlEvent::Toggle => ctl.media_play(true),
                MediaControlEvent::Next => ctl.next_track(),
                MediaControlEvent::Previous => ctl.previous_track(),
                MediaControlEvent::SetPosition(MediaPosition(at)) => ctl.seek(at.as_secs_f64()),
                MediaControlEvent::Seek(direction) => {
                    ctl.media_seek_by(if direction == SeekDirection::Forward { 10.0 } else { -10.0 });
                }
                MediaControlEvent::SeekBy(direction, amount) => {
                    let step = amount.as_secs_f64();
                    ctl.media_seek_by(if direction == SeekDirection::Forward { step } else { -step });
                }
                _ => {}
            });
        });
        if attached.is_err() {
            return false;
        }
        *self.media.borrow_mut() = Some(MediaKeys { controls, reported: 0.0, reported_playing: None, track_revision: 0, jam: None });
        true
    }

    fn media_seek_by(self: &Rc<Self>, seconds: f64) {
        if !self.guest_takes(Control::SeekBy { ms: (seconds * 1_000.0) as i64 }) {
            self.seek(self.media_seek_position() + seconds);
        }
    }

    fn media_seek_position(&self) -> f64 {
        if self.link_controls_remote() {
            return f64::from(self.ui.global::<crate::ui::Player>().get_position());
        }
        self.playback.borrow().position
    }

    fn media_play(self: &Rc<Self>, toggle: bool) {
        if self.link_press(if toggle { Press::Toggle } else { Press::Play(true) }) {
            return;
        }
        let was_playing = {
            let playback = self.playback.borrow();
            if playback.current().is_none() {
                diagnostics::observe(Line::Note(Note::MediaButtonNothingToResume));
                return;
            }
            playback.playing
        };
        let can_play = self.client().is_some();
        if toggle {
            self.toggle_play_here();
        } else {
            self.set_playing_here(true);
        }
        if !was_playing && can_play && self.playback.borrow().playing {
            diagnostics::observe(Line::Note(Note::MediaButtonStarted));
        }
    }

    /// The Jam's song and whether it plays, as a followed device's are: with this PC's own paused
    /// song there the play key would only ever say Play. Told again only when something of it is
    /// another, or the place is five seconds out.
    pub(crate) fn media_jam(self: &Rc<Self>, brief: &Brief, position: f64) {
        if !self.media_ready() {
            return;
        }
        let mut media = self.media.borrow_mut();
        let Some(media) = media.as_mut() else { return };
        let song = (brief.title.clone(), brief.artist.clone(), brief.duration_ms);
        if media.jam.as_ref() != Some(&song) {
            // (A cover still being fetched for this PC's own song is for a card that has gone.)
            media.track_revision = media.track_revision.wrapping_add(1);
            media.reported_playing = None;
            let of = |cover| MediaMetadata {
                title: Some(&brief.title), artist: Some(&brief.artist), album: Some(""), cover_url: cover,
                duration: (brief.duration_ms > 0).then(|| Duration::from_millis(brief.duration_ms)),
            };
            let icon = icon_file().map(|path| format!("file://{}", path.display()));
            // (With a picture it cannot open it would tell nothing at all.)
            if media.controls.set_metadata(of(icon.as_deref())).is_err() {
                let _ = media.controls.set_metadata(of(None));
            }
            media.jam = Some(song);
        }
        if media.reported_playing != Some(brief.playing) || (position - media.reported).abs() >= 5.0 {
            media.tell_playing(brief.playing, position);
        }
    }

    /// Out of the Jam: the card is this PC's song's again, or the followed device's.
    pub(crate) fn media_jam_over(self: &Rc<Self>) {
        let was = self.media.borrow_mut().as_mut().is_some_and(|media| media.jam.take().is_some());
        if !was {
            return;
        }
        if self.link_steering() {
            // (Whether it plays comes with the next look at that device, which is soon.)
            let song = self.link_song(-1);
            return self.media_track(song.as_ref());
        }
        let (song, playing, position) = {
            let pb = self.playback.borrow();
            (pb.current().cloned(), pb.playing, pb.position)
        };
        self.media_track(song.as_ref());
        self.media_playing(playing, position);
    }

    pub fn media_track(self: &Rc<Self>, song: Option<&Song>) {
        if self.in_a_jam() || !self.media_ready() {
            return;
        }
        let revision = {
            let mut media = self.media.borrow_mut();
            let Some(media) = media.as_mut() else { return };
            media.track_revision = media.track_revision.wrapping_add(1);
            media.reported_playing = None;
            if song.is_none() {
                let _ = media.controls.set_playback(MediaPlayback::Stopped);
            }
            media.track_revision
        };
        let Some(song) = song else { return };
        self.media_metadata(song, None);
        // Artwork comes from the on-disk cache, fetched first if this cover hasn't been seen.
        if song.cover_art.is_empty() {
            return;
        }
        let Some(client) = self.client() else { return };
        let (dir, song) = (self.covers.dir().to_path_buf(), song.clone());
        self.art_pool.spawn(move || {
            if let Some(path) = crate::covers::ensure_file(&client, &dir, &song.cover_art) {
                post(move |ctl| {
                    let still_current = ctl.media.borrow().as_ref()
                        .is_some_and(|media| media.track_revision == revision);
                    if still_current {
                        ctl.media_metadata(&song, Some(path));
                    }
                });
            }
        });
    }

    fn media_metadata(&self, song: &Song, cover: Option<PathBuf>) {
        let cover_url = cover.map(|path| format!("file://{}", path.display()));
        if let Some(media) = self.media.borrow_mut().as_mut() {
            let _ = media.controls.set_metadata(MediaMetadata {
                title: Some(&song.title),
                artist: Some(song.artist_label()),
                album: Some(&song.album),
                cover_url: cover_url.as_deref(),
                duration: (song.duration > 0).then(|| Duration::from_secs(song.duration as u64)),
            });
        }
    }

    pub fn media_playing(self: &Rc<Self>, playing: bool, position: f64) {
        let steering = self.link_steering();
        let has_track = if steering {
            self.ui.global::<crate::ui::Player>().get_has_track()
        } else {
            self.playback.borrow().current().is_some()
        };
        if self.in_a_jam() || !has_track || !self.media_ready() {
            return;
        }
        if let Some(media) = self.media.borrow_mut().as_mut() {
            if steering && media.reported_playing == Some(playing) && (position - media.reported).abs() < 5.0 {
                return;
            }
            media.tell_playing(playing, position);
        }
    }

    /// Keeps the system's progress bar roughly in step without updating it on every tick.
    pub fn media_position(self: &Rc<Self>, position: f64) {
        let stale = self.media.borrow().as_ref().is_some_and(|m| (position - m.reported).abs() >= 5.0);
        if stale && !self.link_steering() {
            self.media_playing(true, position);
        }
    }
}
