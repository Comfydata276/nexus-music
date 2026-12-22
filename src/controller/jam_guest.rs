//! The Jam this person is in as a guest, at the window: every press meant for a player goes
//! through [`Controller::guest_takes`] first, which hands it to the Jam while in one, and what the
//! window shows of it is painted from one [`Shown`]. Where a press goes is core's
//! (`nexus_core::nexus::jam::joined::aims`); nothing is decided here. With a build that has none of
//! it ([`crate::jam_guest::offered`]) the stage is always [`Stage::Door`], and every way in below
//! does nothing.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use nexus_core::nexus::jam::joined::aims::{self, Aim, Aims, Brief, Control, OwnMusic};
use nexus_core::nexus::jam::joined::shown::{Line, Press, Shown, Stage};
use nexus_core::nexus::jam::joined::words;
use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer};

use super::Controller;
use crate::subsonic::Song;
use crate::ui;
use crate::ways::Who;

#[derive(Default)]
pub(super) struct GuestSide {
    /// What the window shows, and so what a press is meant for.
    shown: RefCell<Arc<Shown>>,
    aims: RefCell<Aims>,
    /// The question "Leave the Jam and play here?", by the number its window had.
    question: Cell<Option<i32>>,
    /// The last [`nexus_core::nexus::jam::joined::shown::Message`] said.
    said: Cell<u64>,
    account: Cell<Option<u64>>,
    /// The small picture of what plays, drawn once for each.
    picture: RefCell<(Option<Arc<[u8]>>, Image)>,
    screen: screen::Screen,
}

/// A side of the picture.
const PICTURE: u32 = 64;

impl Controller {
    /// In a Jam as a guest: the player, the queue and the places that show what plays are its.
    pub(crate) fn in_a_jam(&self) -> bool {
        self.guest.shown.borrow().stage == Stage::In
    }

    /// The small places' view of it; None: not in one.
    pub(crate) fn guest_brief(&self) -> Option<Brief> {
        self.guest.shown.borrow().jam.as_ref().map(|jam| jam.brief())
    }

    // ----- What is pressed ---------------------------------------------------------------------

    /// True: this was the Jam's, and nothing here or on a followed device is to come of it.
    /// **Only what a person pressed is asked about**: what the app does by itself (the sleep
    /// timer's pause) and what is carried out for another device touch only this PC's player.
    pub(crate) fn guest_takes(self: &Rc<Self>, control: Control<'_>) -> bool {
        self.guest_takes_or(control, |_| {})
    }

    /// `again`: the same, done on this PC, if the person would rather leave the Jam for it.
    pub(crate) fn guest_takes_or(self: &Rc<Self>, control: Control<'_>, again: impl FnOnce(&Rc<Self>) + 'static) -> bool {
        if self.ways.whose().is_some() {
            return false;
        }
        let aim = {
            let shown = self.guest.shown.borrow();
            let Some(jam) = &shown.jam else { return false };
            self.guest.aims.borrow_mut().aim(control, jam, crate::jam_guest::now())
        };
        match aim {
            Aim::Jam(press) => self.guest_press(press),
            Aim::Say(words) => self.toast_note(words),
            Aim::AskToLeave => self.guest_asks_to_leave(again),
            Aim::Nothing => {}
        }
        true
    }

    /// Songs for the queue: `next`, or at its end. (A station is no song to ask for.)
    pub(crate) fn guest_adds(self: &Rc<Self>, songs: &[Song], next: bool) -> bool {
        if !self.in_a_jam() {
            return false;
        }
        let songs: Vec<_> = songs.iter().filter(|song| song.radio_url.is_empty()).map(of).collect();
        self.guest_takes(Control::Add { songs: &songs, next })
    }

    /// Songs to be played: the chosen one, or `whole` as a list.
    pub(crate) fn guest_plays(self: &Rc<Self>, songs: &[Song], start: usize, whole: bool, again: impl FnOnce(&Rc<Self>) + 'static) -> bool {
        if !self.in_a_jam() {
            return false;
        }
        match songs.get(start) {
            None => self.guest_takes(Control::NotInAJam),
            Some(song) if !whole && song.radio_url.is_empty() => self.guest_takes(Control::Song(of(song))),
            Some(_) => self.guest_takes_or(Control::List, again),
        }
    }

    pub(crate) fn guest_press(self: &Rc<Self>, press: Press) {
        crate::jam_guest::press(press);
        self.guest_show();
    }

    /// "Leave and play" plays on this PC whatever device was followed before the Jam: the play is
    /// begun as a choice made here, which no route to another device takes up.
    fn guest_asks_to_leave(self: &Rc<Self>, play: impl FnOnce(&Rc<Self>) + 'static) {
        self.confirm_action(words::LEAVE_QUESTION, "", words::LEAVE_AND_PLAY, move |ctl| {
            ctl.guest_press(Press::Leave);
            let _choice = ctl.begin_player_action(Who::Here, false);
            play(ctl);
        });
        let prompt = self.ui.global::<ui::Prompt>();
        prompt.set_cancel_label(words::STAY.into());
        prompt.set_danger(false);
        self.guest.question.set(Some(prompt.get_revision()));
    }

    // ----- What becomes of it ------------------------------------------------------------------

    /// How the rules have it now: from their thread, and straight after a press.
    pub(crate) fn guest_show(self: &Rc<Self>) {
        let now = crate::jam_guest::shown();
        let was = self.guest.shown.replace(now.clone());
        if Arc::ptr_eq(&was, &now) {
            return;
        }
        let (before, inside) = (was.stage == Stage::In, now.stage == Stage::In);
        if inside != before {
            self.guest_own_music();
        }
        if !inside {
            // Over by itself: there is nothing left to answer.
            let prompt = self.ui.global::<ui::Prompt>();
            if self.guest.question.take() == Some(prompt.get_revision()) && prompt.get_open() {
                self.dismiss_prompt();
            }
        }
        if let Some(message) = now.message.as_ref().filter(|message| message.n > self.guest.said.get()) {
            self.guest.said.set(message.n);
            self.toast_note(message.words.as_str());
        }
        self.guest_screen(&was, &now);
        self.guest_paint(&was, &now);
    }

    // ----- The small places ----------------------------------------------------------------------

    /// The tray, the taskbar, the mini player, the card and the pages' own marks. This PC's own
    /// song, and a followed device's, are painted there by functions that ask first whether this
    /// is on ([`Self::in_a_jam`]), so that neither is ever drawn over it; and are painted anew when
    /// it is over.
    fn guest_paint(self: &Rc<Self>, was: &Shown, now: &Shown) {
        let brief = |shown: &Shown| shown.jam.as_ref().map(|jam| jam.brief());
        if (was.stage == Stage::In) != (now.stage == Stage::In) {
            self.sync_playing();
            self.hearts_look();
        } else if (brief(was), &was.message, was.jam.as_ref().map(|jam| &jam.working)) == (brief(now), &now.message, now.jam.as_ref().map(|jam| &jam.working)) {
            return;
        }
        self.sync_tray();
        self.sync_mini_link();
        self.sync_mini();
        #[cfg(windows)]
        self.guest_card();
        if now.stage != Stage::In {
            if let (Some(mini), false) = (self.mini.borrow().as_ref(), self.link_steering()) {
                mini.set_playing(self.playback.borrow().playing);
            }
        }
    }

    #[cfg(windows)]
    fn guest_card(self: &Rc<Self>) {
        match self.guest_brief() {
            Some(brief) => self.media_jam(&brief, self.guest_position_ms() as f64 / 1_000.0),
            None => self.media_jam_over(),
        }
    }

    /// Where the Jam's song is now.
    fn guest_position_ms(&self) -> u64 {
        let shown = self.guest.shown.borrow();
        shown.jam.as_ref().and_then(|jam| jam.song.as_ref()).map_or(0, |song| song.position.now(crate::jam_guest::now(), song.duration_ms))
    }

    fn guest_picture(&self) -> Image {
        let shown = self.guest.shown.borrow();
        let pixels = shown.jam.as_ref().and_then(|jam| jam.song.as_ref()).and_then(|song| song.picture.as_ref());
        let mut drawn = self.guest.picture.borrow_mut();
        let same = match (&drawn.0, pixels) {
            (Some(drawn), Some(pixels)) => Arc::ptr_eq(drawn, pixels),
            (None, None) => true,
            _ => false,
        };
        if !same {
            let whole = pixels.filter(|pixels| pixels.len() == (PICTURE * PICTURE * 3) as usize);
            *drawn = (pixels.cloned(), whole.map(|pixels| Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(pixels, PICTURE, PICTURE))).unwrap_or_default());
        }
        drawn.1.clone()
    }

    /// The mini player's words about where the music is; false: it is not a Jam's.
    pub(super) fn guest_mini_line(&self, mini: &ui::MiniPlayer) -> bool {
        let shown = self.guest.shown.borrow();
        let Some(jam) = &shown.jam else { return false };
        for unset in [
            ui::MiniPlayer::set_steering, ui::MiniPlayer::set_remote_sound, ui::MiniPlayer::set_held_reason, ui::MiniPlayer::set_host_trouble, ui::MiniPlayer::set_device_status,
        ] {
            unset(mini, "".into());
        }
        mini.set_awaiting_full(false);
        mini.set_following_host(false);
        mini.set_dimmed(jam.line != Line::Steady);
        mini.set_transport_waiting(jam.working.as_str().into());
        mini.set_device_line(jam.strip.as_str().into());
        mini.set_press_notice(shown.message.as_ref().map(|message| message.words.as_str()).unwrap_or_default().into());
        true
    }

    /// What it shows of the song, four times a second while it is open; false: it is not a Jam's.
    pub(super) fn guest_mini(&self, mini: &ui::MiniPlayer) -> bool {
        let Some(brief) = self.guest_brief() else { return false };
        let at = self.guest_position_ms();
        let clock = |ms: u64| super::clock((ms / 1_000) as u32);
        mini.set_has_track(true);
        mini.set_playing(brief.playing);
        mini.set_song(brief.title.into());
        mini.set_artist(brief.artist.into());
        mini.set_starred(false);
        mini.set_star_pending(false);
        mini.set_can_like(false);
        let timed = brief.duration_ms > 0;
        mini.set_progress(if timed { at as f32 / brief.duration_ms as f32 } else { 0.0 });
        mini.set_elapsed(if timed { clock(at).into() } else { "".into() });
        mini.set_total(if timed { clock(brief.duration_ms).into() } else { "".into() });
        mini.set_picture(self.guest_picture());
        true
    }

    /// Four times a second, and as a Jam begins and ends.
    pub(crate) fn guest_tick(self: &Rc<Self>) {
        if self.in_a_jam() {
            self.guest_own_music();
            self.guest_clock();
            #[cfg(windows)]
            self.guest_card();
        }
    }

    /// This PC's own player pauses as the Jam begins, by the app and not by a press, and is left as
    /// it is when the Jam ends. If it sounds again meanwhile, by whatever way, the Jam is left.
    fn guest_own_music(self: &Rc<Self>) {
        let (_, sounds) = self.jam_sound();
        #[cfg(test)]
        let sounds = tests::SOUNDS.with(Cell::get).unwrap_or(sounds);
        let owed = self.guest.aims.borrow_mut().own_music(self.in_a_jam(), sounds);
        match owed {
            Some(OwnMusic::Pause) => {
                let _choice = self.begin_player_action(Who::Nobody, true);
                self.set_playing_here(false);
            }
            Some(OwnMusic::Leave) => self.guest_press(Press::Leave),
            None => {}
        }
    }

    // ----- The way in, and every way out -------------------------------------------------------

    /// Who is signed in, looked at whenever the link looks at it.
    pub(crate) fn guest_account(self: &Rc<Self>, generation: Option<u64>) {
        #[cfg(test)]
        let generation = tests::ACCOUNT.with(Cell::get).unwrap_or(generation);
        if crate::jam_guest::offered() && self.guest.account.replace(generation) != generation {
            crate::jam_guest::account(generation.and_then(|_| crate::nexus::account_name()).as_deref());
            // (Its numbers begin again with it.)
            self.guest.said.set(0);
            self.guest_screen_anew();
            self.guest_show();
        }
    }

    /// Joins, or says why not.
    pub(crate) fn guest_joins(self: &Rc<Self>, link: &str, name: &str) -> Option<&'static str> {
        let not = aims::kept_out(crate::jam::is_on(), self.settings.borrow().offline);
        if not.is_none() {
            self.guest_press(Press::Join { link: link.to_owned(), name: name.to_owned() });
        }
        not
    }

    pub(super) fn guest_keeps_from_hosting(&self) -> Option<&'static str> {
        aims::kept_from_hosting(self.guest.shown.borrow().stage)
    }

    /// The app is about to cut every line it has (offline mode, the end of the app): the server is
    /// told first that the place is free, and no longer than a moment is waited for that.
    pub(crate) fn guest_goes(self: &Rc<Self>) {
        if matches!(self.guest.shown.borrow().stage, Stage::In | Stage::Joining) {
            crate::jam_guest::part();
            self.guest_show();
            crate::jam_guest::wait_until_said();
        }
    }
}

fn of(song: &Song) -> aims::Song<'_> {
    aims::Song { title: &song.title, artist: song.artist_label() }
}

mod screen;
#[cfg(test)]
pub(crate) mod tests;
